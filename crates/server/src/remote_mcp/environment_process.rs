//! Linux runtime processes. No AgentRun is created; receipts are owned by the MCP layer.
//! Stop and timeout target exactly one PID through a pidfd, never a process group.
use std::{
    collections::{HashMap, VecDeque},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};
use uuid::Uuid;

const OUTPUT_CAP: usize = 1024 * 1024;
const MAX_RECORDS: usize = 128;
#[derive(Default)]
pub struct ProcessRegistry {
    records: Mutex<HashMap<String, Arc<Mutex<Record>>>>,
}
struct Record {
    finished: tokio::sync::watch::Receiver<bool>,
    owner: String,
    identity: String,
    stdout: Buffer,
    stderr: Buffer,
    state: String,
    exit_code: Option<i32>,
    signal: Option<i32>,
}
#[derive(Default)]
struct Buffer {
    bytes: VecDeque<u8>,
    total: u64,
    capture_state: Option<&'static str>,
}
impl Buffer {
    fn append(&mut self, data: &[u8]) {
        self.total += data.len() as u64;
        self.bytes.extend(data);
        while self.bytes.len() > OUTPUT_CAP {
            self.bytes.pop_front();
        }
    }
    fn page(&self, offset: u64, limit: usize) -> Value {
        let start = self.total - self.bytes.len() as u64;
        let effective = offset.max(start).min(self.total);
        let bytes: Vec<u8> = self
            .bytes
            .iter()
            .skip((effective - start) as usize)
            .take(limit.clamp(1, 65536))
            .copied()
            .collect();
        json!({"capture_state":self.capture_state.unwrap_or("capturing"),"text":String::from_utf8_lossy(&bytes),"encoding":"utf-8-lossy","invalid_utf8":std::str::from_utf8(&bytes).is_err(),"offset":effective,"next_offset":effective+bytes.len() as u64,"total_bytes":self.total,"dropped_before":start,"cursor_lost":offset<start,"cursor_ahead":offset>self.total})
    }
}

#[derive(Debug)]
struct Observation {
    pid: u32,
    ppid: u32,
    ticks: u64,
    state: String,
    cwd: PathBuf,
    executable: PathBuf,
    identity: String,
}
fn stat(pid: u32) -> Result<(u32, u64, String)> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map_err(|_| anyhow!("process_not_found_or_unreadable"))?;
    let tail = text
        .rsplit_once(')')
        .ok_or_else(|| anyhow!("process_stat_invalid"))?
        .1;
    let fields: Vec<_> = tail.split_whitespace().collect();
    Ok((
        fields
            .get(1)
            .ok_or_else(|| anyhow!("process_stat_invalid"))?
            .parse()?,
        fields
            .get(19)
            .ok_or_else(|| anyhow!("process_stat_invalid"))?
            .parse()?,
        fields
            .first()
            .ok_or_else(|| anyhow!("process_stat_invalid"))?
            .to_string(),
    ))
}
fn observe(pid: u32) -> Result<Observation> {
    use std::os::unix::fs::MetadataExt;
    let base = PathBuf::from(format!("/proc/{pid}"));
    if std::fs::metadata(&base)?.uid() != unsafe { libc::geteuid() } {
        bail!("process_owner_denied");
    }
    let (ppid, ticks, state) = stat(pid)?;
    let cwd = std::fs::read_link(base.join("cwd"))?;
    let executable = std::fs::read_link(base.join("exe"))?;
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    if stat(pid)?.1 != ticks {
        bail!("process_identity_changed");
    }
    Ok(Observation {
        pid,
        ppid,
        ticks,
        state,
        cwd,
        executable,
        identity: format!("{}:{pid}:{ticks}", boot.trim()),
    })
}
fn protected(pid: u32) -> bool {
    let mut next = std::process::id();
    for _ in 0..256 {
        if pid == next {
            return true;
        }
        match stat(next) {
            Ok((parent, _, _)) if parent > 0 && parent != next => next = parent,
            _ => break,
        }
    }
    pid <= 1
}
fn safe_observation(pid: u32) -> Result<Observation> {
    let observation = observe(pid)?;
    if protected(pid) {
        bail!("process_protected");
    }
    Ok(observation)
}
fn pid_from(identity: &str) -> Result<u32> {
    identity
        .split(':')
        .nth(1)
        .ok_or_else(|| anyhow!("invalid_process_identity"))?
        .parse()
        .map_err(|_| anyhow!("invalid_process_identity"))
}
fn metadata(o: &Observation) -> Value {
    json!({"observed_at":chrono::Utc::now(),"identity":o.identity,"pid":o.pid,"parent_pid":o.ppid,"start_ticks":o.ticks,"state":o.state,"cwd":o.cwd,"executable":o.executable,"argv":"withheld","environment":"withheld","project_id":null,"workspace_id":null,"build_commit":"unknown","stdout_availability":"managed runs only; otherwise read configured log files"})
}

pub fn list(after_pid: u32, limit: usize) -> Result<Value> {
    let mut ids: Vec<u32> = std::fs::read_dir("/proc")?
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
        .filter(|p| *p > after_pid)
        .collect();
    ids.sort_unstable();
    let limit = limit.clamp(1, 200);
    let mut items = Vec::new();
    let mut next = None;
    for pid in ids {
        if let Ok(o) = safe_observation(pid) {
            if items.len() == limit {
                next = items.last().and_then(|v: &Value| v["pid"].as_u64());
                break;
            }
            items.push(metadata(&o));
        }
    }
    Ok(json!({"processes":items,"next_after_pid":next,"snapshot":false}))
}
pub fn inspect(identity: &str) -> Result<Value> {
    let o = safe_observation(pid_from(identity)?)?;
    if o.identity != identity {
        bail!("process_identity_changed");
    }
    Ok(metadata(&o))
}

fn process_io_error(error: std::io::Error) -> anyhow::Error {
    match error.raw_os_error() {
        Some(libc::ESRCH) => anyhow!("process_already_exited"),
        Some(libc::ENOENT) => anyhow!("process_or_executable_not_found"),
        Some(libc::EACCES | libc::EPERM) => anyhow!("process_permission_denied"),
        Some(libc::ENOSYS) => anyhow!("pidfd_not_supported_by_kernel"),
        _ => anyhow!("process_operation_unavailable"),
    }
}

/// Open the kernel handle before re-observing identity; no kill-by-reused-PID window.
fn signal_identity(identity: &str, signal: i32) -> Result<()> {
    signal_identity_handle(identity, signal).map(drop)
}

fn signal_identity_handle(identity: &str, signal: i32) -> Result<(OwnedFd, bool)> {
    let pid = pid_from(identity)?;
    let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) as i32 };
    if raw < 0 {
        return Err(process_io_error(std::io::Error::last_os_error()));
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    if observe(pid)?.identity != identity {
        bail!("process_identity_changed");
    }
    if unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    } < 0
    {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ESRCH) || !pidfd_exited(&fd).unwrap_or(false) {
            return Err(process_io_error(error));
        }
        return Ok((fd, false));
    }
    Ok((fd, true))
}

pub(super) fn pidfd_exited(fd: &OwnedFd) -> Result<bool> {
    let mut event = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // A live owned descriptor pins the process identity. A zero timeout keeps
    // this probe nonblocking and leaves the shared operation in charge of waiting.
    if unsafe { libc::poll(&mut event, 1, 0) } < 0
        || event.revents & (libc::POLLERR | libc::POLLNVAL) != 0
    {
        bail!("process_exit_observation_unavailable");
    }
    Ok(event.revents & (libc::POLLIN | libc::POLLHUP) != 0)
}
async fn capture<R: AsyncRead + Unpin>(mut reader: R, record: Arc<Mutex<Record>>, stderr: bool) {
    let mut bytes = [0; 8192];
    loop {
        match reader.read(&mut bytes).await {
            result @ (Ok(0) | Err(_)) => {
                let mut r = record.lock().unwrap();
                let buffer = if stderr { &mut r.stderr } else { &mut r.stdout };
                buffer.capture_state = Some(if result.is_err() { "read_error" } else { "eof" });
                break;
            }
            Ok(count) => {
                let mut r = record.lock().unwrap();
                if stderr {
                    r.stderr.append(&bytes[..count])
                } else {
                    r.stdout.append(&bytes[..count])
                }
            }
        }
    }
}
impl ProcessRegistry {
    #[allow(clippy::too_many_arguments)]
    #[cfg(test)]
    pub async fn run(
        &self,
        owner: &str,
        executable: &Path,
        args: &[String],
        cwd: &Path,
        lifetime_seconds: u64,
    ) -> Result<Value> {
        self.run_audited(
            owner,
            executable,
            args,
            cwd,
            Some(lifetime_seconds),
            None,
            &[],
        )
        .await
    }
    #[allow(clippy::too_many_arguments)]
    pub async fn run_audited(
        &self,
        owner: &str,
        executable: &Path,
        args: &[String],
        cwd: &Path,
        lifetime_seconds: Option<u64>,
        audit: Option<(sqlx::SqlitePool, String, Uuid)>,
        workspaces: &[PathBuf],
    ) -> Result<Value> {
        if !cwd.is_absolute()
            || lifetime_seconds.is_some_and(|s| !(1..=86400).contains(&s))
            || args.len() > 256
            || args.iter().map(String::len).sum::<usize>() > 65536
        {
            return Err(super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "invalid_process_parameters",
            ));
        }
        // Reserve capacity across spawn: this brief synchronous section has no await.
        let mut records = self.records.lock().unwrap();
        if records.len() >= MAX_RECORDS {
            if let Some(id) = records
                .iter()
                .find(|(_, r)| {
                    matches!(
                        r.lock().unwrap().state.as_str(),
                        "exited" | "lifetime_expired"
                    )
                })
                .map(|(id, _)| id.clone())
            {
                records.remove(&id);
            } else {
                return Err(super::errors::rejection_with_message(
                    utils::mcp_error::Category::Busy,
                    "runtime_process_capacity",
                ));
            }
        }
        use std::os::fd::AsRawFd;
        let relative = cwd.strip_prefix("/").map_err(|_| {
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "process_cwd_must_be_absolute",
            )
        })?;
        let directory = super::environment_files::open_directory(
            Path::new("/"),
            relative.to_str().ok_or_else(|| {
                super::errors::rejection_with_message(
                    utils::mcp_error::Category::Validation,
                    "process_cwd_not_utf8",
                )
            })?,
        )
        .map_err(super::environment::preflight_error)?;
        // Check the fd we actually use, not only the pre-open pathname.
        let pinned_cwd = std::fs::read_link(format!("/proc/self/fd/{}", directory.as_raw_fd()))
            .map_err(|error| super::environment::preflight_error(error.into()))?;
        if pinned_cwd != cwd {
            return Err(super::errors::rejection_with_message(
                utils::mcp_error::Category::Conflict,
                "process_cwd_changed; reobserve before launching",
            ));
        }
        super::environment::protect_workspace(&pinned_cwd, workspaces, false)?;
        let mut command = Command::new(executable);
        command
            .args(args)
            .current_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))
            .env_clear()
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("LANG", "C.UTF-8")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = command.spawn().map_err(|error| {
            let category = match error.kind() {
                std::io::ErrorKind::PermissionDenied => utils::mcp_error::Category::Permission,
                std::io::ErrorKind::NotFound => utils::mcp_error::Category::NotFound,
                _ => utils::mcp_error::Category::Internal,
            };
            super::errors::rejection_with_message(category, "Process could not be started")
        })?;
        let pid = child
            .id()
            .ok_or_else(|| anyhow!("process_pid_unavailable"))?;
        let identity = match stat(pid).and_then(|(_, ticks, _)| {
            Ok(format!(
                "{}:{pid}:{ticks}",
                std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?.trim()
            ))
        }) {
            Ok(identity) => identity,
            Err(e) => {
                let _ = child.start_kill();
                tokio::spawn(async move {
                    let _ = child.wait().await;
                });
                return Err(e);
            }
        };
        let id = Uuid::new_v4().to_string();
        let (finished, completion) = tokio::sync::watch::channel(false);
        let record = Arc::new(Mutex::new(Record {
            finished: completion,
            owner: owner.into(),
            identity: identity.clone(),
            stdout: Buffer::default(),
            stderr: Buffer::default(),
            state: "running".into(),
            exit_code: None,
            signal: None,
        }));
        records.insert(id.clone(), record.clone());
        drop(records);
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let out = tokio::spawn(capture(stdout, record.clone(), false));
        let err = tokio::spawn(capture(stderr, record.clone(), true));
        let monitor_identity = identity.clone();
        tokio::spawn(async move {
            use std::os::unix::process::ExitStatusExt;
            let result = match lifetime_seconds {
                Some(seconds) => {
                    tokio::time::timeout(Duration::from_secs(seconds), child.wait()).await
                }
                None => Ok(child.wait().await),
            };
            let (status, timed_out) = match result {
                Ok(result) => (result, false),
                Err(_) => {
                    let _ = signal_identity(&monitor_identity, libc::SIGTERM);
                    let result = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
                    match result {
                        Ok(result) => (result, true),
                        Err(_) => {
                            let _ = signal_identity(&monitor_identity, libc::SIGKILL);
                            (
                                tokio::time::timeout(Duration::from_secs(5), child.wait())
                                    .await
                                    .unwrap_or_else(|_| {
                                        Err(std::io::Error::other("termination_unconfirmed"))
                                    }),
                                true,
                            )
                        }
                    }
                }
            };
            // A detached descendant may keep pipes open. Capturing has a bounded drain period.
            let mut out = out;
            let mut err = err;
            let _ = tokio::time::timeout(Duration::from_millis(500), async {
                let _ = (&mut out).await;
                let _ = (&mut err).await;
            })
            .await;
            out.abort();
            err.abort();
            let outcome = {
                let mut r = record.lock().unwrap();
                if r.stdout.capture_state.is_none() {
                    r.stdout.capture_state = Some("drain_deadline");
                }
                if r.stderr.capture_state.is_none() {
                    r.stderr.capture_state = Some("drain_deadline");
                }
                match status {
                    Ok(status) => {
                        r.exit_code = status.code();
                        r.signal = status.signal();
                        r.state = if timed_out {
                            "lifetime_expired"
                        } else {
                            "exited"
                        }
                        .into();
                    }
                    Err(_) => r.state = "unknown".into(),
                }
                json!({"state":r.state,"identity":r.identity,"exit_code":r.exit_code,"signal":r.signal})
            };
            finished.send_replace(true);
            if let Some((pool, actor, operation)) = audit
                && sqlx::query("INSERT INTO access_audit(at,actor,channel,action,target,outcome) VALUES(?,?,'mcp','runtime_process_exit',?,?)")
                    .bind(chrono::Utc::now().timestamp()).bind(actor).bind(operation.to_string()).bind(outcome.to_string())
                    .execute(&pool).await.is_err() {
                    tracing::error!(operation_id=%operation, "Runtime exit audit unavailable; termination evidence is volatile");
            }
        });
        Ok(
            json!({"observed_at":chrono::Utc::now(),"evidence":"startup observation only; recheck output/process for current state","cwd":cwd,"executable":executable,"run_id":id,"identity":identity,"pid":pid,"state":"running","accepted":true,"completed":false,"lifetime_seconds":lifetime_seconds,"stop_scope":"exact_pid_only","descendants":"not managed; script exit is not service health","build_commit":"unknown"}),
        )
    }
    pub async fn wait_output(
        &self,
        owner: &str,
        id: &str,
        deadline: tokio::time::Instant,
    ) -> Option<Value> {
        let mut finished = {
            let records = self.records.lock().unwrap();
            let r = records.get(id)?.lock().unwrap();
            if r.owner != owner {
                return None;
            }
            r.finished.clone()
        };
        let _ = tokio::time::timeout_at(deadline, finished.wait_for(|done| *done)).await;
        let mut output = self.output(owner, id, "stdout", 0, 16384).ok()?;
        output["stdout"] = output["output"].take();
        output["stderr"] = self.output(owner, id, "stderr", 0, 16384).ok()?["output"].take();
        let fields = output.as_object_mut()?;
        fields.remove("output");
        fields.remove("stream");
        Some(output)
    }
    pub fn output(
        &self,
        owner: &str,
        id: &str,
        stream: &str,
        offset: u64,
        limit: usize,
    ) -> Result<Value> {
        let records = self.records.lock().unwrap();
        let r = records
            .get(id)
            .ok_or_else(|| anyhow!("process_output_unavailable_after_restart_or_eviction"))?
            .lock()
            .unwrap();
        if r.owner != owner {
            bail!("process_owner_denied");
        }
        let buffer = match stream {
            "stdout" => &r.stdout,
            "stderr" => &r.stderr,
            _ => bail!("invalid_output_stream"),
        };
        Ok(
            json!({"observed_at":chrono::Utc::now(),"run_id":id,"identity":r.identity,"state":r.state,"exit_code":r.exit_code,"signal":r.signal,"stream":stream,"output":buffer.page(offset,limit)}),
        )
    }
    pub(super) fn prepare_stop(&self, owner: &str, identity: &str) -> Result<PreparedStop> {
        let mut prepared = PreparedStop {
            identity: identity.to_owned(),
            record: None,
        };
        for (id, record) in self.records.lock().unwrap().iter() {
            let r = record.lock().unwrap();
            if r.identity == identity || id == identity {
                prepared.identity = r.identity.clone();
                prepared.record = Some(record.clone());
                if r.owner != owner {
                    return Err(super::errors::rejection_with_message(
                        utils::mcp_error::Category::Permission,
                        "process_owner_denied",
                    ));
                }
                if r.state == "unknown" && id == identity {
                    bail!(
                        "process_termination_unknown: reobserve and supply the exact observed identity"
                    );
                }
                if !matches!(r.state.as_str(), "running" | "unknown") {
                    return Ok(prepared);
                }
            }
        }
        let identity = prepared.identity.as_str();
        let o = safe_observation(pid_from(identity).map_err(super::environment::preflight_error)?)
            .map_err(super::environment::preflight_error)?;
        if o.identity != identity {
            return Err(super::errors::rejection_with_message(
                utils::mcp_error::Category::Conflict,
                "process_identity_changed",
            ));
        }
        Ok(prepared)
    }
}

pub(super) struct PreparedStop {
    identity: String,
    record: Option<Arc<Mutex<Record>>>,
}

impl PreparedStop {
    pub(super) fn signal(self, force: bool) -> Result<(Value, Option<OwnedFd>)> {
        let identity = self.identity;
        if let Some(record) = self.record {
            let r = record.lock().unwrap();
            if !matches!(r.state.as_str(), "running" | "unknown") {
                return Ok((
                    json!({"identity":identity,"stop_requested":false,"stopped":true,"state":r.state}),
                    None,
                ));
            }
        }
        let (fd, sent) =
            signal_identity_handle(&identity, if force { libc::SIGKILL } else { libc::SIGTERM })?;
        Ok((
            json!({"identity":identity,"stop_requested":sent,"stopped":false,"signal":if force {"SIGKILL"}else{"SIGTERM"},"scope":"exact_pid_only"}),
            Some(fd),
        ))
    }
}

/// Test-only panic cleanup: retain the kernel process handle, never signal a reused PID.
#[cfg(test)]
pub(super) struct TestProcessCleanup(std::os::fd::OwnedFd);
#[cfg(test)]
impl TestProcessCleanup {
    pub(super) fn new(identity: &str) -> Result<Self> {
        use std::os::fd::FromRawFd;
        let pid = pid_from(identity)?;
        let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) as i32 };
        if raw < 0 {
            bail!(
                "test cleanup pidfd unavailable: {}",
                std::io::Error::last_os_error()
            );
        }
        let fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(raw) };
        let (_, ticks, _) = stat(pid)?;
        let observed = format!(
            "{}:{pid}:{ticks}",
            std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?.trim()
        );
        if identity != observed {
            bail!("test cleanup process identity changed");
        }
        Ok(Self(fd))
    }
}
#[cfg(test)]
impl Drop for TestProcessCleanup {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        let raw = self.0.as_raw_fd();
        let mut pollfd = libc::pollfd {
            fd: raw,
            events: libc::POLLIN,
            revents: 0,
        };
        // Exit-ready handles need no signal. All operations are bound to the original pidfd.
        unsafe {
            if libc::poll(&mut pollfd, 1, 0) == 0 {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    raw,
                    libc::SIGKILL,
                    std::ptr::null::<libc::siginfo_t>(),
                    0,
                );
                libc::poll(&mut pollfd, 1, 1000);
            }
            // Tokio may already have reaped the child; ECHILD then simply means cleanup is done.
            // WNOHANG keeps panic cleanup bounded even when termination is not confirmed.
            let mut info: libc::siginfo_t = std::mem::zeroed();
            libc::waitid(
                libc::P_PIDFD,
                raw as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn output_is_bounded_and_reports_lost_cursor() {
        let mut b = Buffer::default();
        b.append(&vec![b'x'; OUTPUT_CAP + 100]);
        let p = b.page(0, 10);
        assert_eq!(p["dropped_before"], 100);
        assert_eq!(p["cursor_lost"], true);
        assert_eq!(p["next_offset"], 110);
    }
    #[test]
    fn self_is_protected_and_identity_mismatch_is_rejected() {
        let o = observe(std::process::id()).unwrap();
        assert!(protected(o.pid));
        assert!(inspect(&o.identity).is_err());
        assert!(
            ProcessRegistry::default()
                .prepare_stop("owner", &o.identity)
                .is_err()
        );
        assert!(signal_identity(&format!("wrong:{}:{}", o.pid, o.ticks), 0).is_err());
    }
    #[tokio::test]
    async fn unmanaged_stop_prepares_the_identity_before_signalling() {
        let mut child = Command::new("/bin/sleep")
            .arg("30")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        let observed = observe(pid).unwrap();
        let registry = ProcessRegistry::default();
        assert!(
            registry
                .prepare_stop("owner", &format!("wrong:{pid}:{}", observed.ticks))
                .is_err()
        );
        let prepared = registry.prepare_stop("owner", &observed.identity).unwrap();
        assert!(child.try_wait().unwrap().is_none());
        let (result, _) = prepared.signal(false).unwrap();
        assert_eq!(result["stop_requested"], true);
        tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn managed_stop_reports_natural_exit_after_preparation() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let shell = Path::new("/bin/sh").canonicalize().unwrap();
        let registry = ProcessRegistry::default();
        let run = registry
            .run(
                "alice",
                &shell,
                &[
                    "-c".into(),
                    "while [ ! -f finish ]; do sleep 0.01; done".into(),
                ],
                &root,
                60,
            )
            .await
            .unwrap();
        let id = run["run_id"].as_str().unwrap();
        let identity = run["identity"].as_str().unwrap();
        let _cleanup = TestProcessCleanup::new(identity).unwrap();
        let prepared = registry.prepare_stop("alice", id).unwrap();

        std::fs::write(root.join("finish"), "").unwrap();
        let output = registry
            .wait_output(
                "alice",
                id,
                tokio::time::Instant::now() + Duration::from_secs(5),
            )
            .await
            .unwrap();
        assert_eq!(output["state"], "exited");

        let (result, handle) = prepared.signal(false).unwrap();
        assert!(handle.is_none());
        assert_eq!(
            result,
            json!({"identity":identity,"stop_requested":false,"stopped":true,"state":"exited"})
        );
    }

    #[tokio::test]
    async fn managed_run_output_owner_and_stop() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let shell = Path::new("/bin/sh").canonicalize().unwrap();
        let script = root.join("server.sh");
        std::fs::write(
            &script,
            "printf 'ready'; printf 'error' >&2; exec sleep 30\n",
        )
        .unwrap();
        let registry = ProcessRegistry::default();
        let run = registry
            .run(
                "alice",
                &shell,
                &[script.to_string_lossy().into()],
                &root,
                60,
            )
            .await
            .unwrap();
        let id = run["run_id"].as_str().unwrap();
        let identity = run["identity"].as_str().unwrap();
        let _cleanup = TestProcessCleanup::new(identity).unwrap();
        assert!(registry.output("bob", id, "stdout", 0, 100).is_err());
        for _ in 0..100 {
            if registry.output("alice", id, "stdout", 0, 100).unwrap()["output"]["text"] == "ready"
                && registry.output("alice", id, "stderr", 0, 100).unwrap()["output"]["text"]
                    == "error"
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            registry.output("alice", id, "stderr", 0, 100).unwrap()["output"]["text"],
            "error"
        );
        assert!(registry.prepare_stop("bob", identity).is_err());
        registry
            .prepare_stop("alice", identity)
            .unwrap()
            .signal(false)
            .unwrap();
        for _ in 0..100 {
            if registry.output("alice", id, "stdout", 0, 100).unwrap()["state"] != "running" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            registry
                .prepare_stop("alice", identity)
                .unwrap()
                .signal(false)
                .unwrap()
                .0["stopped"],
            true
        );
        assert!(
            ProcessRegistry::default()
                .output("alice", id, "stdout", 0, 100)
                .is_err()
        );
    }
    // Executable transitions preserve access without weakening PID/owner checks.
    #[tokio::test]
    async fn exec_transition_preserves_observation_stop_and_minimal_environment() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let shell = Path::new("/bin/sh").canonicalize().unwrap();
        let sleep = Path::new("/bin/sleep").canonicalize().unwrap();
        let script = root.join("existing-start.sh");
        std::fs::write(&script, "printf '%s|%s|%s|%s|%s|%s' \"$PATH\" \"$LANG\" \"${HOME-unset}\" \"${CARGO_HOME-unset}\" \"${NVM_DIR-unset}\" \"${VIRTUAL_ENV-unset}\"; exec /bin/sleep 30\n").unwrap();
        let registry = ProcessRegistry::default();
        let run = registry
            .run(
                "alice",
                &shell,
                &[script.to_string_lossy().into()],
                &root,
                60,
            )
            .await
            .unwrap();
        let id = run["run_id"].as_str().unwrap();
        let identity = run["identity"].as_str().unwrap();
        let _cleanup = TestProcessCleanup::new(identity).unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while observe(run["pid"].as_u64().unwrap() as u32)
                .unwrap()
                .executable
                != sleep
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(
            list(0, 200).unwrap()["processes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["identity"] == identity)
        );
        assert_eq!(inspect(identity).unwrap()["identity"], identity);
        assert!(registry.prepare_stop("bob", id).is_err());
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let text = registry.output("alice", id, "stdout", 0, 1024).unwrap();
                if text["output"]["text"]
                    == "/usr/local/bin:/usr/bin:/bin|C.UTF-8|unset|unset|unset|unset"
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        registry
            .prepare_stop("alice", id)
            .unwrap()
            .signal(false)
            .unwrap();
    }

    #[tokio::test]
    async fn existing_wrapper_can_prepare_explicit_nonsecret_environment() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let shell = Path::new("/bin/sh").canonicalize().unwrap();
        let script = root.join("existing-test.sh");
        // Fixture activation only; this does not claim to exercise nvm, Cargo or a real venv.
        std::fs::write(
            root.join("activate"),
            "VIRTUAL_ENV=$PWD/venv; export VIRTUAL_ENV; PATH=$VIRTUAL_ENV/bin:$PATH; export PATH\n",
        )
        .unwrap();
        std::fs::write(&script, "HOME=$PWD/home; CARGO_HOME=$PWD/cargo; NVM_DIR=$PWD/nvm; export HOME CARGO_HOME NVM_DIR; . ./activate; printf '%s\\n' \"$HOME\" \"$CARGO_HOME\" \"$NVM_DIR\" \"$VIRTUAL_ENV\" \"$PATH\"\n").unwrap();
        let registry = ProcessRegistry::default();
        let run = registry
            .run(
                "alice",
                &shell,
                &[script.to_string_lossy().into()],
                &root,
                10,
            )
            .await
            .unwrap();
        let _cleanup = TestProcessCleanup::new(run["identity"].as_str().unwrap()).unwrap();
        let id = run["run_id"].as_str().unwrap();
        let output = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let output = registry.output("alice", id, "stdout", 0, 4096).unwrap();
                if output["state"] == "exited" {
                    break output;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(output["exit_code"], 0);
        let root = root.display();
        assert_eq!(
            output["output"]["text"],
            format!(
                "{root}/home\n{root}/cargo\n{root}/nvm\n{root}/venv\n{root}/venv/bin:/usr/local/bin:/usr/bin:/bin\n"
            )
        );
    }

    #[tokio::test]
    async fn finite_timeout_and_fast_exit_are_observed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let registry = ProcessRegistry::default();
        let sleep = Path::new("/bin/sleep").canonicalize().unwrap();
        let run = registry
            .run("alice", &sleep, &["30".into()], &root, 1)
            .await
            .unwrap();
        let _cleanup = TestProcessCleanup::new(run["identity"].as_str().unwrap()).unwrap();
        let id = run["run_id"].as_str().unwrap();
        assert!(inspect(run["identity"].as_str().unwrap()).is_ok());
        tokio::time::sleep(Duration::from_millis(1300)).await;
        assert_eq!(
            registry.output("alice", id, "stdout", 0, 100).unwrap()["state"],
            "lifetime_expired"
        );
        let echo = Path::new("/bin/echo").canonicalize().unwrap();
        let run = registry
            .run("alice", &echo, &["done".into()], &root, 10)
            .await
            .unwrap();
        let _echo_cleanup = TestProcessCleanup::new(run["identity"].as_str().unwrap()).unwrap();
        let id = run["run_id"].as_str().unwrap();
        for _ in 0..100 {
            if registry.output("alice", id, "stdout", 0, 100).unwrap()["state"] == "exited" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let output = registry.output("alice", id, "stdout", 0, 100).unwrap();
        assert_eq!(output["exit_code"], 0);
        assert_eq!(output["output"]["text"], "done\n");
        assert!(
            registry
                .run("alice", &echo, &[], &root, 86401,)
                .await
                .is_err()
        );
    }
}
