//! Linux runtime processes. No AgentRun is created; receipts are owned by the MCP layer.
//! Stop and timeout target exactly one PID through a pidfd, never a process group.
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    ffi::OsString,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::{Child, Command},
    time::Instant,
};
use uuid::Uuid;

const OUTPUT_CAP: usize = 1024 * 1024;
const MAX_EXIT_RESULTS: usize = 128;
#[derive(Default)]
pub struct ProcessRegistry {
    records: Arc<Mutex<Records>>,
}
#[derive(Default)]
struct Records {
    by_id: HashMap<String, Arc<Mutex<Record>>>,
    by_identity: HashMap<String, String>,
    next_exit_order: u64,
    exited: BTreeMap<u64, (String, String)>,
}
impl Records {
    fn remember_exit(
        &mut self,
        order: u64,
        id: String,
        identity: String,
    ) -> Option<Arc<Mutex<Record>>> {
        self.exited.insert(order, (id, identity));
        if self.exited.len() <= MAX_EXIT_RESULTS {
            return None;
        }
        let (_, (id, identity)) = self.exited.pop_first().unwrap();
        self.by_identity.remove(&identity);
        self.by_id.remove(&id)
    }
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
        let data = &data[data.len().saturating_sub(OUTPUT_CAP)..];
        let discard = (self.bytes.len() + data.len()).saturating_sub(OUTPUT_CAP);
        self.bytes.drain(..discard);
        let required = self.bytes.len() + data.len();
        if required > self.bytes.capacity() {
            // Grow with output while keeping allocations within the stream cap,
            // including when the read size does not divide the cap evenly.
            self.bytes
                .reserve_exact(required.next_power_of_two() - self.bytes.len());
        }
        self.bytes.extend(data);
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
fn lifetime_deadline(seconds: u64) -> Result<Instant> {
    let invalid = || {
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Validation,
            "Runtime lifetime cannot be represented by the timer",
        )
    };
    let duration = Duration::from_secs(seconds);
    let now = Instant::now();
    let deadline = now.checked_add(duration).ok_or_else(invalid)?;
    // Tokio rounds up and internally uses u64 milliseconds since its runtime
    // started, reserving the last two values. The Linux monotonic clock bounds
    // that elapsed time regardless of when the runtime was constructed.
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) } != 0 {
        return Err(super::environment::preflight_error(
            std::io::Error::last_os_error().into(),
        ));
    }
    let tick =
        (time.tv_sec as u128 + seconds as u128) * 1000 + (time.tv_nsec as u128).div_ceil(1_000_000);
    if seconds == 0
        || tick > (u64::MAX - 2) as u128
        || deadline.checked_add(Duration::from_millis(1)).is_none()
    {
        return Err(invalid());
    }
    Ok(deadline)
}

#[derive(Debug)]
pub(super) struct SpawnSearchPath(Option<OsString>);

impl std::fmt::Display for SpawnSearchPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Some(path) => write!(f, "PATH={path:?}"),
            None => f.write_str("PATH is unset"),
        }
    }
}

struct StartedProcess {
    child: Child,
    pid: u32,
    identity: String,
    cwd: PathBuf,
    executable: PathBuf,
    deadline: Option<Instant>,
}

fn spawn_process(
    executable: PathBuf,
    args: Vec<String>,
    cwd: PathBuf,
    lifetime_seconds: Option<u64>,
    workspaces: Vec<PathBuf>,
) -> Result<StartedProcess> {
    lifetime_seconds.map(lifetime_deadline).transpose()?;
    let executable = if executable.is_absolute() {
        let executable = executable
            .canonicalize()
            .map_err(|error| super::environment::preflight_error(error.into()))?;
        super::environment::preflight!(
            utils::mcp_error::Category::Validation,
            executable.is_file(),
            "Executable must be an absolute existing file"
        );
        executable
    } else {
        executable
    };
    let cwd = cwd
        .canonicalize()
        .map_err(|error| super::environment::preflight_error(error.into()))?;
    super::environment::protect_workspace(&cwd, &workspaces, false)?;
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
    super::environment::protect_workspace(&pinned_cwd, &workspaces, false)?;
    let path = std::env::var_os("PATH");
    let mut command = Command::new(&executable);
    command
        .args(args)
        .current_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))
        .env_clear()
        .env("LANG", "C.UTF-8")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if let Some(path) = &path {
        command.env("PATH", path);
    }
    if let Some(home) = std::env::var_os("HOME") {
        command.env("HOME", home);
    }
    let mut child = command.spawn().map_err(|error| {
        let category = match error.kind() {
            std::io::ErrorKind::PermissionDenied => utils::mcp_error::Category::Permission,
            std::io::ErrorKind::NotFound => utils::mcp_error::Category::NotFound,
            _ => utils::mcp_error::Category::Internal,
        };
        let error = super::errors::rejection_with_message(category, "Process could not be started");
        if executable.is_absolute() {
            error
        } else {
            error.context(SpawnSearchPath(path))
        }
    })?;
    let pid = child
        .id()
        .ok_or_else(|| anyhow!("process_pid_unavailable"))?;
    let startup = (|| {
        let deadline = lifetime_seconds.map(lifetime_deadline).transpose()?;
        let (_, ticks, _) = stat(pid)?;
        let boot_id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
        Ok((deadline, format!("{}:{pid}:{ticks}", boot_id.trim())))
    })();
    match startup {
        Ok((deadline, identity)) => Ok(StartedProcess {
            child,
            pid,
            identity,
            cwd,
            executable,
            deadline,
        }),
        Err(error) => {
            let _ = child.start_kill();
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
            Err(error)
        }
    }
}

impl ProcessRegistry {
    #[cfg(test)]
    async fn run(
        &self,
        owner: &str,
        executable: &Path,
        args: &[String],
        cwd: &Path,
        lifetime_seconds: u64,
    ) -> Result<Value> {
        self.run_audited(
            owner,
            executable.into(),
            args.to_vec(),
            cwd.into(),
            Some(lifetime_seconds),
            None,
            vec![],
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn run_audited(
        &self,
        owner: &str,
        executable: PathBuf,
        args: Vec<String>,
        cwd: PathBuf,
        lifetime_seconds: Option<u64>,
        audit: Option<(sqlx::SqlitePool, String, Uuid)>,
        workspaces: Vec<PathBuf>,
    ) -> Result<Value> {
        let StartedProcess {
            mut child,
            pid,
            identity,
            cwd,
            executable,
            deadline,
        } = tokio::task::spawn_blocking(move || {
            spawn_process(executable, args, cwd, lifetime_seconds, workspaces)
        })
        .await??;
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
        {
            let mut records = self.records.lock().unwrap();
            records.by_id.insert(id.clone(), record.clone());
            records.by_identity.insert(identity.clone(), id.clone());
        }
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let out = tokio::spawn(capture(stdout, record.clone(), false));
        let err = tokio::spawn(capture(stderr, record.clone(), true));
        let monitor_identity = identity.clone();
        let monitor_id = id.clone();
        let records = self.records.clone();
        tokio::spawn(async move {
            use std::os::unix::process::ExitStatusExt;
            let result = match deadline {
                Some(deadline) => tokio::time::timeout_at(deadline, child.wait()).await,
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
            let exit_order = status.is_ok().then(|| {
                let mut records = records.lock().unwrap();
                let order = records.next_exit_order;
                records.next_exit_order += 1;
                order
            });
            let outcome = {
                let mut r = record.lock().unwrap();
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
            // A detached descendant may keep pipes open. Report exit evidence
            // immediately, but keep capturing for at most 500 ms after exit.
            let abort = (out.abort_handle(), err.abort_handle());
            let mut drain = std::pin::pin!(async { tokio::join!(out, err) });
            if tokio::time::timeout(Duration::from_millis(500), &mut drain)
                .await
                .is_err()
            {
                abort.0.abort();
                abort.1.abort();
                let _ = drain.await;
            }
            {
                let mut r = record.lock().unwrap();
                r.stdout.capture_state.get_or_insert("drain_deadline");
                r.stderr.capture_state.get_or_insert("drain_deadline");
            }
            if let Some(order) = exit_order {
                let evicted =
                    records
                        .lock()
                        .unwrap()
                        .remember_exit(order, monitor_id, monitor_identity);
                drop(evicted);
            }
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
    ) -> Option<(Value, bool)> {
        let record = self.record(id)?;
        let mut finished = {
            let r = record.lock().unwrap();
            if r.owner != owner {
                return None;
            }
            r.finished.clone()
        };
        let timed_out = tokio::time::timeout_at(deadline, finished.wait_for(|done| *done))
            .await
            .is_err();
        let r = record.lock().unwrap();
        Some((
            json!({"observed_at":chrono::Utc::now(),"run_id":id,"identity":r.identity,
                "state":r.state,"exit_code":r.exit_code,"signal":r.signal,
                "stdout":r.stdout.page(0,16384),"stderr":r.stderr.page(0,16384)}),
            timed_out,
        ))
    }

    fn record(&self, id: &str) -> Option<Arc<Mutex<Record>>> {
        self.records.lock().unwrap().by_id.get(id).cloned()
    }
    pub fn output(
        &self,
        owner: &str,
        id: &str,
        stream: &str,
        offset: u64,
        limit: usize,
    ) -> Result<Value> {
        let record = self.record(id).ok_or_else(|| {
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Unavailable,
                "process_output_unavailable_after_restart_or_eviction",
            )
        })?;
        let r = record.lock().unwrap();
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
        let record = {
            let records = self.records.lock().unwrap();
            let id = records
                .by_identity
                .get(identity)
                .map_or(identity, String::as_str);
            records.by_id.get(id).cloned()
        };
        if let Some(record) = record {
            let r = record.lock().unwrap();
            prepared.identity = r.identity.clone();
            prepared.record = Some(record.clone());
            if r.owner != owner {
                return Err(super::errors::rejection_with_message(
                    utils::mcp_error::Category::Permission,
                    "process_owner_denied",
                ));
            }
            if r.state == "unknown" && r.identity != identity {
                bail!(
                    "process_termination_unknown: reobserve and supply the exact observed identity"
                );
            }
            if !matches!(r.state.as_str(), "running" | "unknown") {
                return Ok(prepared);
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
        let (output, timed_out) = registry
            .wait_output(
                "alice",
                id,
                tokio::time::Instant::now() + Duration::from_secs(5),
            )
            .await
            .unwrap();
        assert!(!timed_out);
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
        let path = std::env::var("PATH").unwrap();
        let home = std::env::var("HOME").unwrap_or_else(|_| "unset".into());
        let expected = format!("{path}|C.UTF-8|{home}|unset|unset|unset");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let text = registry.output("alice", id, "stdout", 0, 8192).unwrap();
                if text["output"]["text"] == expected {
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
                if output["state"] == "exited" && output["output"]["capture_state"] == "eof" {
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
                "{root}/home\n{root}/cargo\n{root}/nvm\n{root}/venv\n{root}/venv/bin:{}\n",
                std::env::var("PATH").unwrap()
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
            .run("alice", &echo, &["done".into()], &root, 86401)
            .await
            .unwrap();
        let _echo_cleanup = TestProcessCleanup::new(run["identity"].as_str().unwrap()).unwrap();
        let id = run["run_id"].as_str().unwrap();
        let (output, timed_out) = registry
            .wait_output("alice", id, Instant::now() + Duration::from_secs(5))
            .await
            .unwrap();
        assert!(!timed_out);
        assert_eq!(output["exit_code"], 0);
        assert_eq!(output["stdout"]["text"], "done\n");
        for seconds in [0, u64::MAX / 1000 + 1, u64::MAX] {
            assert!(lifetime_deadline(seconds).is_err());
        }
    }

    #[tokio::test]
    async fn exit_is_visible_before_descendant_pipe_drain_finishes() {
        let tmp = tempfile::tempdir().unwrap();
        let registry = ProcessRegistry::default();
        let run = registry
            .run(
                "alice",
                Path::new("/bin/sh"),
                &[
                    "-c".into(),
                    "/bin/sleep 1 & printf out; printf err >&2; exit 7".into(),
                ],
                tmp.path(),
                5,
            )
            .await
            .unwrap();
        let id = run["run_id"].as_str().unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let observed = registry.output("alice", id, "stdout", 0, 16).unwrap();
                if observed["state"] == "exited" {
                    assert_eq!(observed["exit_code"], 7);
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let (early, timed_out) = registry
            .wait_output("alice", id, Instant::now())
            .await
            .unwrap();
        assert!(timed_out);
        assert_eq!(early["exit_code"], 7);
        assert_eq!(early["stdout"]["capture_state"], "capturing");

        let (done, timed_out) = registry
            .wait_output("alice", id, Instant::now() + Duration::from_secs(2))
            .await
            .unwrap();
        assert!(!timed_out);
        assert_eq!(done["stdout"]["text"], "out");
        assert_eq!(done["stderr"]["text"], "err");
        assert_eq!(done["stdout"]["capture_state"], "drain_deadline");
        assert_eq!(done["stderr"]["capture_state"], "drain_deadline");
    }

    #[tokio::test]
    async fn exit_retention_preserves_exit_order_and_pinned_observation() {
        let registry = ProcessRegistry::default();
        let insert = |order: usize| {
            let id = order.to_string();
            let (sender, receiver) = tokio::sync::watch::channel(false);
            let mut records = registry.records.lock().unwrap();
            records.by_id.insert(
                id.clone(),
                Arc::new(Mutex::new(Record {
                    finished: receiver,
                    owner: "alice".into(),
                    identity: format!("identity-{id}"),
                    stdout: Buffer::default(),
                    stderr: Buffer::default(),
                    state: "running".into(),
                    exit_code: None,
                    signal: None,
                })),
            );
            records.by_identity.insert(format!("identity-{id}"), id);
            sender
        };
        let finish = |order: usize| {
            let mut records = registry.records.lock().unwrap();
            records.remember_exit(order as u64, order.to_string(), format!("identity-{order}"));
        };

        let exited_first = insert(0);
        let _running = insert(MAX_EXIT_RESULTS + 1);
        // Hold the same record across completion and immediate eviction. The
        // earlier exit's pipes finish draining after all the other exits.
        let observation =
            registry.wait_output("alice", "0", Instant::now() + Duration::from_secs(2));
        let mut observation = std::pin::pin!(observation);
        std::future::poll_fn(|cx| {
            assert!(std::future::Future::poll(observation.as_mut(), cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        for order in 1..=MAX_EXIT_RESULTS {
            let _completion = insert(order);
            finish(order);
        }
        let record = registry.record("0").unwrap();
        {
            let mut record = record.lock().unwrap();
            record.state = "exited".into();
            record.exit_code = Some(42);
            record.stdout.append(b"out");
            record.stderr.append(b"err");
        }
        finish(0);
        exited_first.send_replace(true);
        let (output, timed_out) = observation.await.unwrap();
        assert!(!timed_out);
        assert_eq!(output["exit_code"], 42);
        assert_eq!(output["stdout"]["text"], "out");
        assert_eq!(output["stderr"]["text"], "err");
        assert!(registry.record("0").is_none());
        let records = registry.records.lock().unwrap();
        assert!(!records.by_identity.contains_key("identity-0"));
        assert_eq!(records.by_id.len(), MAX_EXIT_RESULTS + 1);
        assert!(
            records
                .by_id
                .contains_key(&(MAX_EXIT_RESULTS + 1).to_string())
        );
        assert_eq!(records.exited.first_key_value().unwrap().0, &1);
    }

    #[test]
    fn buffer_keeps_only_the_tail_without_growing_past_capacity() {
        let mut buffer = Buffer::default();
        assert_eq!(buffer.bytes.capacity(), 0);
        buffer.append(b"small");
        assert!(buffer.bytes.capacity() < OUTPUT_CAP);
        let data = vec![b'x'; 8191];
        for _ in 0..384 {
            buffer.append(&data);
        }
        assert_eq!(buffer.bytes.len(), OUTPUT_CAP);
        assert_eq!(buffer.bytes.capacity(), OUTPUT_CAP);
        buffer.append(b"\xff-tail");
        let dropped = buffer.total - OUTPUT_CAP as u64;
        let first = buffer.page(0, 16_384);
        assert_eq!(first["dropped_before"], dropped);
        assert_eq!(first["offset"], dropped);
        assert_eq!(first["cursor_lost"], true);
        assert_eq!(first["text"].as_str().unwrap().len(), 16_384);
        let tail = buffer.page(buffer.total - 6, 16_384);
        assert_eq!(tail["text"], "�-tail");
        assert_eq!(tail["invalid_utf8"], true);
        assert_eq!(tail["next_offset"], buffer.total);
        assert_eq!(buffer.bytes.capacity(), OUTPUT_CAP);

        let mut buffer = Buffer::default();
        buffer.append(&vec![b'y'; OUTPUT_CAP + 123]);
        assert_eq!(buffer.bytes.capacity(), OUTPUT_CAP);
        assert_eq!(buffer.page(0, 2)["dropped_before"], 123);
    }
}
