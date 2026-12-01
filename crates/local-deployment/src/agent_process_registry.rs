use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use uuid::Uuid;

const REGISTRY_VERSION: u32 = 1;
const REGISTRY_FILE_NAME: &str = "agent-process-registry.json";
const TERMINATION_GRACE_PERIOD: Duration = Duration::from_secs(2);
#[cfg(windows)]
const OS_PROCESS_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct RegisteredAgentProcess {
    /// Identity of the supervised runtime attempt. This is an AgentRun
    /// attempt ID for canonical agents and a standalone process ID for
    /// script execution; the registry never translates between the two.
    pub runtime_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_group_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_preview: Option<String>,
    pub registered_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub devserver_start: Option<String>,
}

impl RegisteredAgentProcess {
    pub(crate) fn new(
        runtime_id: Uuid,
        session_id: Option<Uuid>,
        workspace_id: Option<Uuid>,
        provider: Option<String>,
        pid: u32,
        process_group_id: Option<u32>,
        command_preview: Option<String>,
    ) -> Self {
        Self {
            runtime_id,
            session_id,
            workspace_id,
            provider,
            pid,
            process_group_id,
            command_preview,
            registered_at_ms: unix_time_ms_now(),
            devserver_start: None,
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn independent_preview(&self, owner: &Path) -> io::Result<bool> {
        use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};

        if self.devserver_start.is_none() || self.process_group_id != Some(self.pid) {
            return Ok(false);
        }
        if !self.devserver_identity_matches()? {
            return Ok(false);
        }
        let env = match std::fs::read(format!("/proc/{}/environ", self.pid)) {
            Ok(env) => env,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        let mut entries = env.split(|byte| *byte == 0);
        let marker = entries
            .clone()
            .find_map(|entry| entry.strip_prefix(b"LVK_SWITCH_PREVIEW_OWNER="));
        let instance = entries.find_map(|entry| entry.strip_prefix(b"LVK_INSTANCE_DIR="));
        if marker != Some(owner.as_os_str().as_bytes()) {
            return Ok(false);
        }
        let Some(instance) = instance else {
            return Ok(false);
        };
        let path = Path::new(std::ffi::OsStr::from_bytes(instance));
        let data = path.join("data");
        let owner_data = owner.join("data");
        let pid = i32::try_from(self.pid)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "pid is too large"))?;
        let group = match nix::unistd::getpgid(Some(nix::unistd::Pid::from_raw(pid))) {
            Ok(group) => group.as_raw(),
            Err(nix::errno::Errno::ESRCH) => return Ok(false),
            Err(error) => return Err(io::Error::from_raw_os_error(error as i32)),
        };
        Ok(group == pid
            && path.is_absolute()
            && !owner.starts_with(path)
            && !path.starts_with(&owner_data)
            && path.canonicalize()? == path
            && data.canonicalize()? == data
            && data.is_dir()
            && path.metadata()?.uid() == owner.metadata()?.uid()
            && data.metadata()?.uid() == owner.metadata()?.uid()
            && self.devserver_identity_matches()?)
    }

    #[cfg(target_os = "linux")]
    fn devserver_identity_matches(&self) -> io::Result<bool> {
        match process_start_identity(self.pid) {
            Ok(start) => Ok(start == self.devserver_start),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn is_valid(&self) -> bool {
        self.pid > 0
            && self.registered_at_ms > 0
            && self
                .process_group_id
                .is_none_or(|process_group_id| process_group_id > 0)
    }
}

#[derive(Debug, Clone, Serialize)]
struct AgentProcessRegistryFile {
    version: u32,
    processes: Vec<RegisteredAgentProcess>,
}

#[derive(Debug, Default)]
struct LoadedRegistry {
    processes: Vec<RegisteredAgentProcess>,
    needs_rewrite: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AgentProcessCleanupReport {
    pub attempted: usize,
    pub removed: usize,
    pub survivors: usize,
}

/// The observation returned by restart reconciliation.  Reconciliation is
/// deliberately read-only: an entry is never killed or removed merely because
/// the supervisor that created it is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RegisteredProcessPresence {
    Alive,
    Exited,
    Unreachable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RegisteredProcessObservation {
    pub process: RegisteredAgentProcess,
    pub presence: RegisteredProcessPresence,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct AgentProcessReconciliationReport {
    pub observations: Vec<RegisteredProcessObservation>,
}

impl AgentProcessReconciliationReport {
    pub(crate) fn alive(&self) -> impl Iterator<Item = &RegisteredProcessObservation> {
        self.observations
            .iter()
            .filter(|observation| observation.presence == RegisteredProcessPresence::Alive)
    }

    pub(crate) fn exited(&self) -> impl Iterator<Item = &RegisteredProcessObservation> {
        self.observations
            .iter()
            .filter(|observation| observation.presence == RegisteredProcessPresence::Exited)
    }
}

impl AgentProcessCleanupReport {
    pub(crate) fn is_empty(self) -> bool {
        self.attempted == 0 && self.removed == 0 && self.survivors == 0
    }

    pub(crate) fn confirms_runtime_absent(self) -> bool {
        self.attempted > 0 && self.removed == self.attempted && self.survivors == 0
    }
}

#[derive(Debug, Clone)]
pub(crate) struct AgentProcessRegistry {
    path: Arc<PathBuf>,
    lock: Arc<Mutex<()>>,
}

impl AgentProcessRegistry {
    pub(crate) async fn observe_provider(
        &self,
        pid: u32,
        process_group_id: Option<u32>,
    ) -> io::Result<RegisteredProcessPresence> {
        observe_os_process(&RegisteredAgentProcess::new(
            Uuid::nil(),
            None,
            None,
            None,
            pid,
            process_group_id,
            None,
        ))
        .await
    }

    /// Observation only, never signals or removes a process. Where supported,
    /// a different boot/start identity proves the original host has exited,
    /// without treating its reused PID as permission to kill the new process.
    pub(crate) async fn observe_host(
        &self,
        pid: u32,
        expected_start: Option<&str>,
    ) -> io::Result<RegisteredProcessPresence> {
        if let Some(expected) = expected_start {
            match process_start_identity(pid) {
                Ok(Some(current)) if current != expected => {
                    return Ok(RegisteredProcessPresence::Exited);
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Ok(RegisteredProcessPresence::Exited);
                }
                Err(error) => return Err(error),
                _ => {}
            }
        }
        let process = RegisteredAgentProcess::new(Uuid::nil(), None, None, None, pid, None, None);
        observe_os_process(&process).await
    }

    pub(crate) fn default() -> Self {
        Self::new(default_registry_path())
    }

    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path: Arc::new(path),
            lock: Arc::new(Mutex::new(())),
        }
    }

    pub(crate) async fn register(&self, process: RegisteredAgentProcess) -> io::Result<()> {
        if !process.is_valid() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "agent process registry entry is missing required process metadata",
            ));
        }

        let _guard = self.lock.lock().await;
        let mut registry = self.load_registry_locked().await?;
        registry
            .processes
            .retain(|entry| entry.runtime_id != process.runtime_id);
        registry.processes.push(process);
        self.write_registry_locked(&registry.processes).await
    }

    pub(crate) async fn remove_runtime(&self, runtime_id: Uuid) -> io::Result<bool> {
        let _guard = self.lock.lock().await;
        let mut registry = self.load_registry_locked().await?;
        let before = registry.processes.len();
        registry
            .processes
            .retain(|entry| entry.runtime_id != runtime_id);
        let removed = before != registry.processes.len();

        if removed || registry.needs_rewrite {
            self.write_registry_locked(&registry.processes).await?;
        }

        Ok(removed)
    }

    /// Return the entries currently persisted in the registry. Invalid and
    /// duplicate entries are dropped when the next mutation occurs, while a
    /// read remains best-effort and never terminates a process.
    pub(crate) async fn entries(&self) -> io::Result<Vec<RegisteredAgentProcess>> {
        let _guard = self.lock.lock().await;
        let registry = self.load_registry_locked().await?;
        if registry.needs_rewrite {
            self.write_registry_locked(&registry.processes).await?;
        }
        Ok(registry.processes)
    }

    pub(crate) async fn query_runtime(
        &self,
        runtime_id: Uuid,
    ) -> io::Result<Option<RegisteredAgentProcess>> {
        Ok(self
            .entries()
            .await?
            .into_iter()
            .find(|entry| entry.runtime_id == runtime_id))
    }

    /// Strict read-only lookup for status and cleanup verification. Damaged or
    /// ambiguous evidence is not proof that a process is absent.
    pub(crate) async fn peek_runtime(
        &self,
        runtime: Uuid,
    ) -> io::Result<Option<RegisteredAgentProcess>> {
        let _guard = self.lock.lock().await;
        let registry = self.load_registry_locked().await?;
        if registry.needs_rewrite {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Process registry observation is unconfirmed",
            ));
        }
        Ok(registry
            .processes
            .into_iter()
            .find(|entry| entry.runtime_id == runtime))
    }

    /// Observe only this runtime's registered OS identity without cleanup.
    pub(crate) async fn observe_runtime(
        &self,
        runtime: Uuid,
    ) -> io::Result<Option<RegisteredProcessPresence>> {
        match self.peek_runtime(runtime).await? {
            Some(process) => observe_os_process(&process).await.map(Some),
            None => Ok(None),
        }
    }

    /// Observe all persisted processes after a service restart. This operation
    /// intentionally has no cleanup side effects. Callers may attach a live
    /// process to a watcher, observe an exited process, or leave an
    /// temporarily unreachable process for a later reconciliation pass.
    pub(crate) async fn reconcile(&self) -> io::Result<AgentProcessReconciliationReport> {
        let entries = self.entries().await?;
        let mut observations = Vec::with_capacity(entries.len());
        for process in entries {
            let presence = match observe_os_process(&process).await {
                Ok(presence) => presence,
                Err(error) => {
                    tracing::warn!(
                        runtime_id = %process.runtime_id,
                        pid = process.pid,
                        error = %error,
                        "unable to observe registered agent process; preserving registry entry"
                    );
                    RegisteredProcessPresence::Unreachable
                }
            };
            observations.push(RegisteredProcessObservation { process, presence });
        }
        Ok(AgentProcessReconciliationReport { observations })
    }

    pub(crate) async fn cleanup_runtime(
        &self,
        runtime_id: Uuid,
    ) -> io::Result<AgentProcessCleanupReport> {
        self.cleanup_matching(|entry| entry.runtime_id == runtime_id, &OsProcessTerminator)
            .await
    }

    async fn cleanup_matching<T, F>(
        &self,
        predicate: F,
        terminator: &T,
    ) -> io::Result<AgentProcessCleanupReport>
    where
        T: ProcessTerminator + Sync,
        F: Fn(&RegisteredAgentProcess) -> bool,
    {
        let _guard = self.lock.lock().await;
        let registry = self.load_registry_locked().await?;
        let mut survivors = Vec::with_capacity(registry.processes.len());
        let mut report = AgentProcessCleanupReport::default();

        for process in registry.processes {
            if !predicate(&process) {
                survivors.push(process);
                continue;
            }

            report.attempted += 1;
            match terminator.terminate(&process).await {
                Ok(ProcessTermination::Terminated) => {
                    report.removed += 1;
                    tracing::info!(
                        runtime_id = %process.runtime_id,
                        session_id = ?process.session_id,
                        workspace_id = ?process.workspace_id,
                        provider = ?process.provider,
                        pid = process.pid,
                        process_group_id = ?process.process_group_id,
                        "cleaned registered agent process tree"
                    );
                }
                Ok(ProcessTermination::Missing) => {
                    report.removed += 1;
                    tracing::debug!(
                        runtime_id = %process.runtime_id,
                        pid = process.pid,
                        process_group_id = ?process.process_group_id,
                        "registered agent process was already gone"
                    );
                }
                Err(error) => {
                    report.survivors += 1;
                    tracing::warn!(
                        runtime_id = %process.runtime_id,
                        session_id = ?process.session_id,
                        workspace_id = ?process.workspace_id,
                        provider = ?process.provider,
                        pid = process.pid,
                        process_group_id = ?process.process_group_id,
                        error = %error,
                        "failed to clean registered agent process tree"
                    );
                    survivors.push(process);
                }
            }
        }

        if report.attempted > 0 || registry.needs_rewrite {
            self.write_registry_locked(&survivors).await?;
        }

        Ok(report)
    }

    async fn load_registry_locked(&self) -> io::Result<LoadedRegistry> {
        let bytes = match tokio::fs::read(self.path.as_ref()).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(LoadedRegistry::default());
            }
            Err(error) => return Err(error),
        };

        if bytes.iter().all(u8::is_ascii_whitespace) {
            tracing::warn!(
                path = %self.path.display(),
                "agent process registry file is empty; treating as empty"
            );
            return Ok(LoadedRegistry {
                processes: Vec::new(),
                needs_rewrite: true,
            });
        }

        let value = match serde_json::from_slice::<serde_json::Value>(&bytes) {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!(
                    path = %self.path.display(),
                    error = %error,
                    "agent process registry file is corrupt; treating as empty"
                );
                return Ok(LoadedRegistry {
                    processes: Vec::new(),
                    needs_rewrite: true,
                });
            }
        };

        let version = value.get("version").and_then(serde_json::Value::as_u64);
        let process_values = match value.get("processes").and_then(serde_json::Value::as_array) {
            Some(process_values) => process_values,
            None => {
                tracing::warn!(
                    path = %self.path.display(),
                    "agent process registry file has no process array; treating as empty"
                );
                return Ok(LoadedRegistry {
                    processes: Vec::new(),
                    needs_rewrite: true,
                });
            }
        };

        let mut needs_rewrite = version != Some(u64::from(REGISTRY_VERSION));
        let mut by_execution_id = HashMap::new();

        for process_value in process_values {
            match serde_json::from_value::<RegisteredAgentProcess>(process_value.clone()) {
                Ok(process) if process.is_valid() => {
                    if by_execution_id
                        .insert(process.runtime_id, process)
                        .is_some()
                    {
                        needs_rewrite = true;
                    }
                }
                Ok(process) => {
                    needs_rewrite = true;
                    tracing::warn!(
                        runtime_id = %process.runtime_id,
                        pid = process.pid,
                        process_group_id = ?process.process_group_id,
                        registered_at_ms = process.registered_at_ms,
                        "dropping invalid agent process registry entry"
                    );
                }
                Err(error) => {
                    needs_rewrite = true;
                    tracing::warn!(
                        path = %self.path.display(),
                        error = %error,
                        "dropping unreadable agent process registry entry"
                    );
                }
            }
        }

        let mut processes: Vec<_> = by_execution_id.into_values().collect();
        sort_processes(&mut processes);

        Ok(LoadedRegistry {
            processes,
            needs_rewrite,
        })
    }

    async fn write_registry_locked(&self, processes: &[RegisteredAgentProcess]) -> io::Result<()> {
        let parent = self.path.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "agent process registry path has no parent directory",
            )
        })?;

        tokio::fs::create_dir_all(parent).await?;

        let mut processes = processes.to_vec();
        sort_processes(&mut processes);

        let file = AgentProcessRegistryFile {
            version: REGISTRY_VERSION,
            processes,
        };
        let bytes = serde_json::to_vec_pretty(&file)
            .map_err(|error| io::Error::other(format!("serialize registry: {error}")))?;
        let temp_path = temp_registry_path(self.path.as_ref());

        tokio::fs::write(&temp_path, bytes).await?;
        replace_file(&temp_path, self.path.as_ref()).await
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProcessTermination {
    Terminated,
    Missing,
}

#[async_trait]
trait ProcessTerminator {
    async fn terminate(&self, process: &RegisteredAgentProcess) -> io::Result<ProcessTermination>;
}

struct OsProcessTerminator;

#[async_trait]
impl ProcessTerminator for OsProcessTerminator {
    async fn terminate(&self, process: &RegisteredAgentProcess) -> io::Result<ProcessTermination> {
        terminate_os_process_tree(process).await
    }
}

#[cfg(target_os = "linux")]
async fn stop_independent_preview(
    process: &RegisteredAgentProcess,
    owner: &Path,
) -> io::Result<Option<ProcessTermination>> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    use nix::libc;

    // Open before inspecting identity; only the verified supervisor owns the
    // shutdown of its preview children after the manager has restarted.
    // SAFETY: pidfd_open takes scalar arguments and returns an owned fd.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, process.pid, 0) };
    if fd < 0 {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(libc::ESRCH) {
            Ok(Some(ProcessTermination::Missing))
        } else {
            Err(error)
        };
    }
    // SAFETY: syscall succeeded, so fd is an owned descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    if !process.devserver_identity_matches()? {
        return Ok(Some(ProcessTermination::Missing));
    }
    if !process.independent_preview(owner)? {
        return Ok(None);
    }
    let fd = tokio::io::unix::AsyncFd::new(fd)?;
    // SAFETY: the owned pidfd identifies the verified supervisor.
    let result = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            libc::SIGTERM,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    if result < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ESRCH) {
            return Err(error);
        }
    }
    let _ready = tokio::time::timeout(Duration::from_secs(20), fd.readable())
        .await
        .map_err(|_| {
            io::Error::new(io::ErrorKind::TimedOut, "preview supervisor did not exit")
        })??;
    Ok(Some(ProcessTermination::Terminated))
}

#[cfg(unix)]
async fn terminate_os_process_tree(
    process: &RegisteredAgentProcess,
) -> io::Result<ProcessTermination> {
    use nix::sys::signal::Signal;

    #[cfg(target_os = "linux")]
    if process.devserver_start.is_some() {
        if !process.devserver_identity_matches()? {
            return Ok(ProcessTermination::Missing);
        }
        if let Some(owner) = utils::instance::explicit_instance_dir_read_only()?
            && let Some(result) = stop_independent_preview(process, &owner).await?
        {
            return Ok(result);
        }
    }

    if matches!(
        send_unix_signal(process, Some(Signal::SIGTERM)).await?,
        SignalDelivery::Missing
    ) {
        return Ok(ProcessTermination::Missing);
    }

    tokio::time::sleep(TERMINATION_GRACE_PERIOD).await;

    if matches!(
        send_unix_signal(process, None).await?,
        SignalDelivery::Missing
    ) {
        return Ok(ProcessTermination::Terminated);
    }

    if matches!(
        send_unix_signal(process, Some(Signal::SIGKILL)).await?,
        SignalDelivery::Missing
    ) {
        return Ok(ProcessTermination::Terminated);
    }

    tokio::time::sleep(Duration::from_millis(250)).await;

    match send_unix_signal(process, None).await? {
        SignalDelivery::Missing => Ok(ProcessTermination::Terminated),
        SignalDelivery::Sent => Err(io::Error::other(
            "process tree survived SIGTERM and SIGKILL",
        )),
    }
}

#[cfg(windows)]
async fn terminate_os_process_tree(
    process: &RegisteredAgentProcess,
) -> io::Result<ProcessTermination> {
    if matches!(
        run_taskkill(process.pid, false).await?,
        SignalDelivery::Missing
    ) {
        return Ok(ProcessTermination::Missing);
    }

    tokio::time::sleep(TERMINATION_GRACE_PERIOD).await;

    match run_taskkill(process.pid, true).await? {
        SignalDelivery::Missing => Ok(ProcessTermination::Terminated),
        SignalDelivery::Sent => wait_for_windows_pid_exit(process.pid).await,
    }
}

#[cfg(not(any(unix, windows)))]
async fn terminate_os_process_tree(
    _process: &RegisteredAgentProcess,
) -> io::Result<ProcessTermination> {
    Err(io::Error::other(
        "registered process cleanup is unsupported on this platform",
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignalDelivery {
    Sent,
    Missing,
}

#[cfg(unix)]
async fn send_unix_signal(
    process: &RegisteredAgentProcess,
    signal: Option<nix::sys::signal::Signal>,
) -> io::Result<SignalDelivery> {
    use nix::{errno::Errno, sys::signal, unistd::Pid};

    let raw_target = process
        .process_group_id
        .filter(|process_group_id| *process_group_id > 1)
        .unwrap_or(process.pid);
    let raw_target = i32::try_from(raw_target)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "pid is too large"))?;
    let target = if process
        .process_group_id
        .is_some_and(|process_group_id| process_group_id > 1)
    {
        Pid::from_raw(-raw_target)
    } else {
        Pid::from_raw(raw_target)
    };

    tokio::task::spawn_blocking(move || match signal::kill(target, signal) {
        Ok(()) => Ok(SignalDelivery::Sent),
        Err(Errno::ESRCH) => Ok(SignalDelivery::Missing),
        Err(error) => Err(io::Error::from_raw_os_error(error as i32)),
    })
    .await
    .map_err(|error| io::Error::other(format!("signal task failed: {error}")))?
}

#[cfg(windows)]
async fn run_taskkill(pid: u32, force: bool) -> io::Result<SignalDelivery> {
    let mut command = tokio::process::Command::new("taskkill");
    command.arg("/PID").arg(pid.to_string()).arg("/T");
    if force {
        command.arg("/F");
    }

    let output = tokio::time::timeout(OS_PROCESS_COMMAND_TIMEOUT, command.output())
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                format!("taskkill timed out for pid {pid}"),
            )
        })??;
    if output.status.success() {
        return Ok(SignalDelivery::Sent);
    }

    if observe_windows_pid(pid).await? == RegisteredProcessPresence::Exited {
        return Ok(SignalDelivery::Missing);
    }

    Err(io::Error::other(format!(
        "taskkill failed for pid {pid}: status={:?}, stdout={}, stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )))
}

async fn replace_file(temp_path: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        if destination.exists() {
            tokio::fs::remove_file(destination).await?;
        }
        tokio::fs::rename(temp_path, destination).await
    }

    #[cfg(not(windows))]
    {
        tokio::fs::rename(temp_path, destination).await
    }
}

#[cfg(unix)]
async fn observe_os_process(
    process: &RegisteredAgentProcess,
) -> io::Result<RegisteredProcessPresence> {
    use nix::{errno::Errno, sys::signal, unistd::Pid};

    #[cfg(target_os = "linux")]
    if process.devserver_start.is_some() && !process.devserver_identity_matches()? {
        return Ok(RegisteredProcessPresence::Exited);
    }

    let raw_target = process
        .process_group_id
        .filter(|group| *group > 1)
        .unwrap_or(process.pid);
    let raw_target = i32::try_from(raw_target)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "pid is too large"))?;
    let grouped = process.process_group_id.is_some_and(|group| group > 1);
    let target = if grouped {
        Pid::from_raw(-raw_target)
    } else {
        Pid::from_raw(raw_target)
    };

    let pid = i32::try_from(process.pid)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "pid is too large"))?;
    tokio::task::spawn_blocking(move || match signal::kill(target, None) {
        Ok(()) => Ok(RegisteredProcessPresence::Alive),
        Err(Errno::ESRCH) if grouped => match signal::kill(Pid::from_raw(pid), None) {
            Ok(()) => Ok(RegisteredProcessPresence::Alive),
            Err(Errno::ESRCH) => Ok(RegisteredProcessPresence::Exited),
            Err(Errno::EPERM) => Ok(RegisteredProcessPresence::Unreachable),
            Err(error) => Err(io::Error::from_raw_os_error(error as i32)),
        },
        Err(Errno::ESRCH) => Ok(RegisteredProcessPresence::Exited),
        Err(Errno::EPERM) => Ok(RegisteredProcessPresence::Unreachable),
        Err(error) => Err(io::Error::from_raw_os_error(error as i32)),
    })
    .await
    .map_err(|error| io::Error::other(format!("process observation task failed: {error}")))?
}

#[cfg(windows)]
async fn observe_os_process(
    process: &RegisteredAgentProcess,
) -> io::Result<RegisteredProcessPresence> {
    observe_windows_pid(process.pid).await
}

#[cfg(windows)]
async fn observe_windows_pid(pid: u32) -> io::Result<RegisteredProcessPresence> {
    let output = tokio::time::timeout(
        OS_PROCESS_COMMAND_TIMEOUT,
        tokio::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output(),
    )
    .await
    .map_err(|_| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            format!("tasklist timed out for pid {pid}"),
        )
    })??;
    if output.status.success() {
        if tasklist_reports_pid(&output.stdout, pid) {
            Ok(RegisteredProcessPresence::Alive)
        } else {
            Ok(RegisteredProcessPresence::Exited)
        }
    } else {
        Ok(RegisteredProcessPresence::Unreachable)
    }
}

#[cfg(windows)]
async fn wait_for_windows_pid_exit(pid: u32) -> io::Result<ProcessTermination> {
    tokio::time::timeout(TERMINATION_GRACE_PERIOD, async {
        loop {
            match observe_windows_pid(pid).await? {
                RegisteredProcessPresence::Exited => return Ok(ProcessTermination::Terminated),
                RegisteredProcessPresence::Alive => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                RegisteredProcessPresence::Unreachable => {
                    return Err(io::Error::other(
                        "process tree could not be observed after forced taskkill",
                    ));
                }
            }
        }
    })
    .await
    .map_err(|_| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "process tree survived graceful and forced taskkill",
        )
    })?
}

#[cfg(windows)]
fn tasklist_reports_pid(output: &[u8], pid: u32) -> bool {
    let expected = pid.to_string();
    String::from_utf8_lossy(output).lines().any(|line| {
        line.strip_prefix('"')
            .and_then(|line| line.split("\",\"").nth(1))
            .is_some_and(|value| value == expected)
    })
}

#[cfg(not(any(unix, windows)))]
async fn observe_os_process(
    _process: &RegisteredAgentProcess,
) -> io::Result<RegisteredProcessPresence> {
    Ok(RegisteredProcessPresence::Unreachable)
}

fn default_registry_path() -> PathBuf {
    utils::assets::asset_dir()
        .join("runtime")
        .join(REGISTRY_FILE_NAME)
}

/// Cutover's stop audit identifies only the legacy groups the worker has
/// proved independent. Bind it to this server and to the held switch lock.
#[cfg(target_os = "linux")]
pub(crate) fn legacy_preview_shutdowns(owner: &Path) -> io::Result<HashMap<u32, String>> {
    use std::fs::{File, TryLockError};

    #[derive(Deserialize)]
    struct ServerIdentity {
        pid: u32,
        boot: String,
        start: String,
    }

    #[derive(Deserialize)]
    struct StopAudit {
        server: ServerIdentity,
        #[serde(default)]
        legacy_previews: HashMap<u32, String>,
    }

    fn read<T>(read: impl FnOnce() -> io::Result<T>) -> io::Result<Option<T>> {
        match read() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            result => result.map(Some),
        }
    }

    let Some(lock) = read(|| File::open(owner.join("start.lock")))? else {
        return Ok(HashMap::new());
    };
    match lock.try_lock() {
        Ok(()) => return Ok(HashMap::new()),
        Err(TryLockError::WouldBlock) => {}
        Err(TryLockError::Error(error)) => return Err(error),
    }
    let operations = owner.join("switch-operations");
    let Some(request) = read(|| std::fs::read_to_string(operations.join(".latest-receipt")))?
    else {
        return Ok(HashMap::new());
    };
    let Ok(request) = Uuid::parse_str(request.trim()) else {
        return Ok(HashMap::new());
    };
    let operation = operations.join(request.to_string());
    let Some(result) = read(|| std::fs::read(operation.join("result.json")))? else {
        return Ok(HashMap::new());
    };
    let result: serde_json::Value = serde_json::from_slice(&result)?;
    if result["status"] != "running" || result["stage"] != "stopping" {
        return Ok(HashMap::new());
    }
    let Some(audit) = read(|| std::fs::read(operation.join("child-stop.json")))? else {
        return Ok(HashMap::new());
    };
    let audit: StopAudit = serde_json::from_slice(&audit)?;
    let pid = std::process::id();
    if audit.server.pid != pid
        || process_start_identity(pid)?.as_deref()
            != Some(format!("{}:{}", audit.server.boot, audit.server.start).as_str())
    {
        return Ok(HashMap::new());
    }
    Ok(audit
        .legacy_previews
        .into_iter()
        .map(|(pid, start)| (pid, format!("{}:{start}", audit.server.boot)))
        .collect())
}

#[cfg(target_os = "linux")]
pub(crate) fn matches_legacy_preview(
    process: &RegisteredAgentProcess,
    starts: &HashMap<u32, String>,
) -> bool {
    use nix::unistd::{Pid, getpgid};

    let Ok(pid) = i32::try_from(process.pid) else {
        return false;
    };
    process.process_group_id == Some(process.pid)
        && starts.get(&process.pid).is_some_and(|start| {
            matches!(process_start_identity(process.pid), Ok(Some(actual)) if actual == *start)
                && matches!(getpgid(Some(Pid::from_raw(pid))), Ok(group) if group.as_raw() == pid)
        })
}

#[cfg(target_os = "linux")]
pub(crate) fn process_start_identity(pid: u32) -> io::Result<Option<String>> {
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let (_, fields) = stat
        .rsplit_once(')')
        .ok_or_else(|| io::Error::other("invalid process stat"))?;
    // fields starts at field 3 (state), starttime is field 22. comm may contain
    // spaces and parentheses, hence split after the last closing parenthesis.
    let start = fields
        .split_whitespace()
        .nth(19)
        .ok_or_else(|| io::Error::other("missing process start time"))?;
    Ok(Some(format!("{}:{start}", boot.trim())))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn process_start_identity(_pid: u32) -> io::Result<Option<String>> {
    Ok(None)
}

fn temp_registry_path(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .map(|name| format!("{}.tmp", name.to_string_lossy()))
        .unwrap_or_else(|| format!("{REGISTRY_FILE_NAME}.tmp"));
    path.with_file_name(file_name)
}

fn sort_processes(processes: &mut [RegisteredAgentProcess]) {
    processes.sort_by_key(|process| (process.registered_at_ms, process.runtime_id.to_string()));
}

fn unix_time_ms_now() -> u64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    u64::try_from(millis).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashSet,
        sync::{Arc, Mutex as StdMutex},
    };

    use tempfile::TempDir;

    use super::*;

    fn sample_process(pid: u32) -> RegisteredAgentProcess {
        RegisteredAgentProcess {
            runtime_id: Uuid::new_v4(),
            session_id: Some(Uuid::new_v4()),
            workspace_id: Some(Uuid::new_v4()),
            provider: Some("CODEX".to_string()),
            pid,
            process_group_id: Some(pid),
            command_preview: None,
            devserver_start: None,
            registered_at_ms: u64::from(pid),
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn legacy_preview_shutdown_audit_is_bound_to_live_cutover() {
        use std::fs::{self, File};

        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let request = Uuid::new_v4();
        let operations = root.join("switch-operations");
        let op = operations.join(request.to_string());
        fs::create_dir_all(&op).unwrap();
        fs::write(operations.join(".latest-receipt"), request.to_string()).unwrap();
        let result = op.join("result.json");
        fs::write(&result, r#"{"status":"running","stage":"stopping"}"#).unwrap();
        let lock = File::create(root.join("start.lock")).unwrap();
        let pid = std::process::id();
        let identity = process_start_identity(pid).unwrap().unwrap();
        let (boot, start) = identity.split_once(':').unwrap();
        let audit = op.join("child-stop.json");
        let write_audit = |server_start| {
            fs::write(
                &audit,
                serde_json::json!({
                    "server": { "pid": pid, "boot": boot, "start": server_start },
                    "legacy_previews": { "42": "123" }
                })
                .to_string(),
            )
            .unwrap();
        };

        write_audit(start);
        assert!(legacy_preview_shutdowns(root).unwrap().is_empty());
        lock.lock().unwrap();
        assert_eq!(
            legacy_preview_shutdowns(root).unwrap()[&42],
            format!("{boot}:123")
        );
        write_audit("stale");
        assert!(legacy_preview_shutdowns(root).unwrap().is_empty());
        write_audit(start);
        fs::write(result, r#"{"status":"failed","stage":"stopping"}"#).unwrap();
        assert!(legacy_preview_shutdowns(root).unwrap().is_empty());
    }

    fn registry_in_temp_dir(temp_dir: &TempDir) -> AgentProcessRegistry {
        AgentProcessRegistry::new(temp_dir.path().join("runtime").join(REGISTRY_FILE_NAME))
    }

    #[tokio::test]
    async fn dev_server_presence_does_not_repair_damaged_evidence() {
        let temp = TempDir::new().unwrap();
        let registry = registry_in_temp_dir(&temp);
        tokio::fs::create_dir_all(registry.path.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(registry.path.as_ref(), b"corrupt")
            .await
            .unwrap();
        assert!(registry.observe_runtime(Uuid::new_v4()).await.is_err());
        assert_eq!(
            tokio::fs::read(registry.path.as_ref()).await.unwrap(),
            b"corrupt"
        );
    }

    #[tokio::test]
    async fn dev_server_presence_observation_preserves_registry() {
        let temp = TempDir::new().unwrap();
        let registry = registry_in_temp_dir(&temp);
        let missing = Uuid::new_v4();
        assert_eq!(registry.observe_runtime(missing).await.unwrap(), None);
        let mut process = sample_process(std::process::id());
        process.process_group_id = None;
        registry.register(process.clone()).await.unwrap();
        assert_eq!(
            registry.observe_runtime(process.runtime_id).await.unwrap(),
            Some(RegisteredProcessPresence::Alive)
        );
        assert_eq!(
            registry.query_runtime(process.runtime_id).await.unwrap(),
            Some(process)
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn reloaded_managed_preview_only_stops_the_original_supervisor() {
        use std::os::unix::process::CommandExt;

        let temp = TempDir::new().unwrap();
        let owner = temp.path().join("dev");
        let preview = owner.join("runtime/preview");
        std::fs::create_dir_all(owner.join("data")).unwrap();
        std::fs::create_dir_all(preview.join("data")).unwrap();
        let mut command = std::process::Command::new("/bin/sleep");
        command
            .arg("60")
            .process_group(0)
            .env("LVK_INSTANCE_DIR", &preview)
            .env("LVK_SWITCH_PREVIEW_OWNER", &owner);
        let mut supervisor = tokio::process::Command::from(command);
        let mut supervisor = supervisor.kill_on_drop(true).spawn().unwrap();
        let mut registered = sample_process(supervisor.id().unwrap());
        registered.devserver_start = process_start_identity(registered.pid).unwrap();

        let registry = registry_in_temp_dir(&temp);
        registry.register(registered.clone()).await.unwrap();
        let reloaded = registry_in_temp_dir(&temp);
        let observed = reloaded
            .peek_runtime(registered.runtime_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(observed, registered);
        assert!(observed.independent_preview(&owner).unwrap());
        assert_eq!(
            reloaded
                .observe_runtime(registered.runtime_id)
                .await
                .unwrap(),
            Some(RegisteredProcessPresence::Alive)
        );

        let mut stale = observed.clone();
        stale.devserver_start = Some("different-boot:1".into());
        assert_eq!(
            stop_independent_preview(&stale, &owner).await.unwrap(),
            Some(ProcessTermination::Missing)
        );
        assert!(supervisor.try_wait().unwrap().is_none());
        assert_eq!(
            stop_independent_preview(&observed, &owner).await.unwrap(),
            Some(ProcessTermination::Terminated)
        );
        assert!(!supervisor.wait().await.unwrap().success());
    }

    #[tokio::test]
    async fn register_and_remove_preserves_unrelated_entries() {
        let temp_dir = TempDir::new().expect("temp dir");
        let registry = registry_in_temp_dir(&temp_dir);
        let first = sample_process(1001);
        let second = sample_process(1002);

        registry
            .register(first.clone())
            .await
            .expect("register first");
        registry
            .register(second.clone())
            .await
            .expect("register second");

        assert!(
            registry
                .remove_runtime(first.runtime_id)
                .await
                .expect("remove first")
        );

        let loaded = registry
            .load_registry_locked()
            .await
            .expect("load registry");
        assert_eq!(loaded.processes, vec![second]);
        assert!(
            !registry
                .remove_runtime(first.runtime_id)
                .await
                .expect("remove already removed")
        );
    }

    #[tokio::test]
    async fn reconcile_is_observational_and_preserves_unreachable_entries() {
        let temp_dir = TempDir::new().expect("temp dir");
        let registry = registry_in_temp_dir(&temp_dir);
        let process = sample_process(u32::MAX);
        registry.register(process.clone()).await.expect("register");

        let report = registry.reconcile().await.expect("reconcile");
        assert_eq!(report.observations.len(), 1);
        assert!(matches!(
            report.observations[0].presence,
            RegisteredProcessPresence::Exited | RegisteredProcessPresence::Unreachable
        ));
        assert_eq!(
            registry
                .query_runtime(process.runtime_id)
                .await
                .expect("query"),
            Some(process)
        );
    }

    #[tokio::test]
    async fn load_drops_invalid_entries_and_rewrites_on_next_mutation() {
        let temp_dir = TempDir::new().expect("temp dir");
        let registry = registry_in_temp_dir(&temp_dir);
        let valid = sample_process(2001);
        let invalid_pid = serde_json::json!({
            "runtime_id": Uuid::new_v4(),
            "pid": 0,
            "registered_at_ms": 1
        });
        let unreadable = serde_json::json!({
            "runtime_id": "not-a-uuid",
            "pid": 2002,
            "registered_at_ms": 1
        });

        let path = registry.path.as_ref();
        tokio::fs::create_dir_all(path.parent().expect("parent"))
            .await
            .expect("create parent");
        tokio::fs::write(
            path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "version": 1,
                "processes": [
                    serde_json::to_value(&valid).expect("valid json"),
                    invalid_pid,
                    unreadable
                ]
            }))
            .expect("registry json"),
        )
        .await
        .expect("write registry");

        let loaded = registry
            .load_registry_locked()
            .await
            .expect("load registry");
        assert_eq!(loaded.processes, vec![valid.clone()]);
        assert!(loaded.needs_rewrite);

        assert!(
            !registry
                .remove_runtime(Uuid::new_v4())
                .await
                .expect("rewrite registry")
        );

        let rewritten = registry
            .load_registry_locked()
            .await
            .expect("load rewritten");
        assert_eq!(rewritten.processes, vec![valid]);
        assert!(!rewritten.needs_rewrite);
    }

    #[derive(Default)]
    struct FakeTerminator {
        failures: HashSet<Uuid>,
        calls: Arc<StdMutex<Vec<Uuid>>>,
    }

    #[async_trait]
    impl ProcessTerminator for FakeTerminator {
        async fn terminate(
            &self,
            process: &RegisteredAgentProcess,
        ) -> io::Result<ProcessTermination> {
            self.calls
                .lock()
                .expect("calls lock")
                .push(process.runtime_id);

            if self.failures.contains(&process.runtime_id) {
                Err(io::Error::other("still alive"))
            } else {
                Ok(ProcessTermination::Terminated)
            }
        }
    }

    #[tokio::test]
    async fn cleanup_rewrites_registry_with_only_survivors() {
        let temp_dir = TempDir::new().expect("temp dir");
        let registry = registry_in_temp_dir(&temp_dir);
        let cleaned = sample_process(3001);
        let survivor = sample_process(3002);
        registry
            .register(cleaned.clone())
            .await
            .expect("register cleaned");
        registry
            .register(survivor.clone())
            .await
            .expect("register survivor");

        let terminator = FakeTerminator {
            failures: HashSet::from([survivor.runtime_id]),
            calls: Arc::new(StdMutex::new(Vec::new())),
        };

        let report = registry
            .cleanup_matching(|_| true, &terminator)
            .await
            .expect("cleanup");

        assert_eq!(
            report,
            AgentProcessCleanupReport {
                attempted: 2,
                removed: 1,
                survivors: 1
            }
        );
        let loaded = registry
            .load_registry_locked()
            .await
            .expect("load registry");
        assert_eq!(loaded.processes, vec![survivor]);
    }

    #[tokio::test]
    async fn cleanup_runtime_only_targets_matching_runtime_id() {
        let temp_dir = TempDir::new().expect("temp dir");
        let registry = registry_in_temp_dir(&temp_dir);
        let target = sample_process(4001);
        let untouched = sample_process(4002);
        registry
            .register(target.clone())
            .await
            .expect("register target");
        registry
            .register(untouched.clone())
            .await
            .expect("register untouched");

        let terminator = FakeTerminator::default();
        let report = registry
            .cleanup_matching(|entry| entry.runtime_id == target.runtime_id, &terminator)
            .await
            .expect("cleanup target");

        assert_eq!(report.attempted, 1);
        assert_eq!(report.removed, 1);
        let loaded = registry
            .load_registry_locked()
            .await
            .expect("load registry");
        assert_eq!(loaded.processes, vec![untouched]);
    }

    #[test]
    fn cleanup_report_only_confirms_absence_after_owned_process_removal() {
        assert!(
            AgentProcessCleanupReport {
                attempted: 1,
                removed: 1,
                survivors: 0,
            }
            .confirms_runtime_absent()
        );
        assert!(!AgentProcessCleanupReport::default().confirms_runtime_absent());
        assert!(
            !AgentProcessCleanupReport {
                attempted: 1,
                removed: 0,
                survivors: 1,
            }
            .confirms_runtime_absent()
        );
    }

    #[cfg(windows)]
    #[test]
    fn tasklist_pid_detection_does_not_depend_on_localized_missing_text() {
        let present = br#""agent.exe","4242","Console","1","10,000 K""#;
        let present_with_comma = br#""agent,worker.exe","4242","Console","1","10,000 K""#;
        assert!(tasklist_reports_pid(present, 4242));
        assert!(tasklist_reports_pid(present_with_comma, 4242));
        assert!(!tasklist_reports_pid(present, 42));
        assert!(!tasklist_reports_pid(
            "INFO: No tasks are running which match the specified criteria.".as_bytes(),
            4242
        ));
        assert!(!tasklist_reports_pid(
            &[
                0xe4, 0xbf, 0xa1, 0xe6, 0x81, 0xaf, b':', b' ', 0xe6, 0x97, 0xa0
            ],
            4242
        ));
    }
}
