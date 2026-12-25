//! Shared Agent Process Host protocol and loopback client. Credentials and
//! process identifiers belong to the execution machine only.
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    time::Duration,
};

use chrono::{DateTime, Utc};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use tokio::{net::TcpStream, process::Command};
use uuid::Uuid;

use crate::{
    actions::SelectedSkill,
    env::{ExecutionEnv, RepoContext},
    executors::provider_adapter::{DirectControl, DirectIntent, DirectProvider},
    profile::ExecutorConfig,
    runtime::{
        AgentEventEnvelope, AgentLiveEvent, AgentRunPortError, AgentRuntimeError, CanonicalMessage,
        NativeAuditManifest, NativeAuditMetadata, NativeAuditReference, ProviderSessionReference,
    },
};
pub mod journal;

pub const HOST_PROTOCOL_VERSION: u16 = 3;
pub const HOST_STREAM_HEARTBEAT: Duration = Duration::from_secs(10);

pub fn host_journal_path(attempt: Uuid, host: Uuid) -> PathBuf {
    workspace_utils::assets::asset_dir()
        .join("runtime")
        .join("host-events")
        .join(format!("{attempt}-{host}.v1.jsonl"))
}

pub const HOST_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
pub const HOST_CONTROL_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
pub const HOST_LAUNCH_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostBootstrap {
    pub protocol_version: u16,
    pub run_attempt_id: Uuid,
    pub host_instance_id: Uuid,
    pub auth_token: String,
    pub requested_endpoint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostReady {
    pub protocol_version: u16,
    pub endpoint: String,
    pub host_pid: u32,
    pub host_instance_id: Uuid,
    #[serde(default)]
    pub start_identity: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostLaunchRequest {
    pub run_attempt_id: Uuid,
    pub provider: DirectProvider,
    pub executor_config: ExecutorConfig,
    pub intent: DirectIntent,
    pub prompt: String,
    pub provider_session: Option<ProviderSessionReference>,
    pub reset_to_message_id: Option<String>,
    pub selected_skills: Vec<SelectedSkill>,
    pub current_dir: PathBuf,
    pub env: HostExecutionEnv,
    pub audit_metadata: NativeAuditMetadata,
    pub canonical_input: CanonicalMessage,
    pub correlation_id: Uuid,
    pub audited_launch_payload: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostExecutionEnv {
    pub vars: HashMap<String, String>,
    pub workspace_root: PathBuf,
    pub repo_names: Vec<String>,
}

impl From<&ExecutionEnv> for HostExecutionEnv {
    fn from(env: &ExecutionEnv) -> Self {
        Self {
            vars: env.vars.clone(),
            workspace_root: env.repo_context.workspace_root.clone(),
            repo_names: env.repo_context.repo_names.clone(),
        }
    }
}

impl HostExecutionEnv {
    pub fn into_execution_env(self) -> ExecutionEnv {
        let mut env = ExecutionEnv::new(RepoContext::new(self.workspace_root, self.repo_names));
        env.vars = self.vars;
        env
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum HostCommand {
    Launch(Box<HostLaunchRequest>),
    /// Compete with Launch for this reservation, without affecting a launch in progress.
    ReleaseIfIdle,
    Subscribe {
        after_sequence: u64,
    },
    Control {
        bytes: Vec<u8>,
        control: Option<DirectControl>,
        cancel: bool,
        after_sequence: u64,
    },
    AckTerminal {
        through_sequence: u64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthenticatedHostCommand {
    pub auth_token: String,
    pub command: HostCommand,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostResponse {
    pub host_instance_id: Uuid,
    pub events: Vec<HostEvent>,
    pub terminal: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostEvent {
    pub sequence: u64,
    pub event_id: Uuid,
    pub timestamp: DateTime<Utc>,
    pub payload: HostEventPayload,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum HostEventPayload {
    Started {
        provider_pid: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_start_identity: Option<String>,
        process_group_id: Option<u32>,
        executable: String,
        canonical_input_ref: NativeAuditReference,
        audit_manifest: NativeAuditManifest,
    },
    /// Provider-neutral projection of one already-audited native frame. Empty
    /// vectors are meaningful: the frame was intentionally audit-only.
    Projected {
        durable_events: Vec<AgentEventEnvelope>,
        live_events: Vec<AgentLiveEvent>,
        native_ref: NativeAuditReference,
    },
    Terminal {
        observations: Box<HostObservations>,
        audit_manifest: NativeAuditManifest,
    },
}

/// Independent facts about this process. A provider result can precede OS
/// exit, and a later audit failure must not erase failed cleanup evidence.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct HostObservations {
    pub process_exited: bool,
    /// Exit was observed before the Host initiated cleanup.
    pub natural_exit: bool,
    pub exit_code: Option<i64>,
    pub group_stopped: bool,
    pub descendants_stopped: bool,
    pub provider_success: Option<bool>,
    pub provider_error: Option<AgentRuntimeError>,
    pub launch_error: Option<AgentRuntimeError>,
    pub protocol_error: Option<String>,
    pub stop_error: Option<String>,
    pub audit_error: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ProcessHostError {
    #[error("host protocol error: {0}")]
    Protocol(String),
    #[error("host transport error: {0}")]
    Transport(#[from] TransportError),
    #[error("host I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("provider launch failed: {0}")]
    Launch(String),
    #[error("Native Audit failed: {0}")]
    Audit(#[from] crate::runtime::NativeAuditError),
}

pub async fn send_host_command(
    endpoint: &str,
    auth_token: &str,
    command: HostCommand,
) -> Result<HostResponse, TransportError> {
    let timeout = match &command {
        HostCommand::Launch(_) => HOST_LAUNCH_COMMAND_TIMEOUT,

        HostCommand::Control { cancel: false, .. } => HOST_CONTROL_COMMAND_TIMEOUT,
        HostCommand::Control { cancel: true, .. }
        | HostCommand::ReleaseIfIdle
        | HostCommand::Subscribe { .. }
        | HostCommand::AckTerminal { .. } => HOST_HANDSHAKE_TIMEOUT,
    };
    send_host_command_with_timeout(endpoint, auth_token, command, timeout).await
}

pub async fn subscribe_host_events(
    endpoint: &str,
    token: &str,
    after_sequence: u64,
) -> Result<TcpStream, TransportError> {
    tokio::time::timeout(HOST_HANDSHAKE_TIMEOUT, async {
        let mut stream = TcpStream::connect(endpoint)
            .await
            .map_err(|error| TransportError::TemporarilyUnavailable(error.to_string()))?;
        write_json_frame(
            &mut stream,
            &AuthenticatedHostCommand {
                auth_token: token.into(),
                command: HostCommand::Subscribe { after_sequence },
            },
        )
        .await?;
        Ok(stream)
    })
    .await
    .map_err(|_| TransportError::TemporarilyUnavailable("host subscription timed out".into()))?
}

pub async fn read_host_subscription(
    stream: &mut TcpStream,
) -> Result<HostResponse, TransportError> {
    tokio::time::timeout(HOST_STREAM_HEARTBEAT * 3, read_json_frame(stream))
        .await
        .map_err(|_| TransportError::TemporarilyUnavailable("host heartbeat timed out".into()))?
}

pub async fn send_host_command_with_timeout(
    endpoint: &str,
    auth_token: &str,
    command: HostCommand,
    timeout: Duration,
) -> Result<HostResponse, TransportError> {
    tokio::time::timeout(timeout, async {
        let mut stream = TcpStream::connect(endpoint)
            .await
            .map_err(|error| TransportError::TemporarilyUnavailable(error.to_string()))?;
        write_json_frame(
            &mut stream,
            &AuthenticatedHostCommand {
                auth_token: auth_token.to_string(),
                command,
            },
        )
        .await?;
        read_json_frame(&mut stream).await
    })
    .await
    .map_err(|_| {
        TransportError::TemporarilyUnavailable(format!(
            "process-host command timed out after {} ms",
            timeout.as_millis()
        ))
    })?
}

const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

pub async fn write_json_frame<W, T>(writer: &mut W, value: &T) -> Result<(), TransportError>
where
    W: tokio::io::AsyncWrite + Unpin,
    T: serde::Serialize,
{
    use tokio::io::AsyncWriteExt;

    let payload =
        serde_json::to_vec(value).map_err(|error| TransportError::Protocol(error.to_string()))?;
    let length = u32::try_from(payload.len()).map_err(|_| {
        TransportError::Protocol(format!("frame exceeds {MAX_FRAME_BYTES} byte limit"))
    })?;
    if payload.len() > MAX_FRAME_BYTES {
        return Err(TransportError::Protocol(format!(
            "frame exceeds {MAX_FRAME_BYTES} byte limit"
        )));
    }
    writer
        .write_u32(length)
        .await
        .map_err(|error| TransportError::Io(error.to_string()))?;
    writer
        .write_all(&payload)
        .await
        .map_err(|error| TransportError::Io(error.to_string()))?;
    writer
        .flush()
        .await
        .map_err(|error| TransportError::Io(error.to_string()))
}

pub async fn read_json_frame<R, T>(reader: &mut R) -> Result<T, TransportError>
where
    R: tokio::io::AsyncRead + Unpin,
    T: serde::de::DeserializeOwned,
{
    use tokio::io::AsyncReadExt;

    let length = reader
        .read_u32()
        .await
        .map_err(|error| TransportError::Io(error.to_string()))?;
    let length =
        usize::try_from(length).map_err(|error| TransportError::Protocol(error.to_string()))?;
    if length > MAX_FRAME_BYTES {
        return Err(TransportError::Protocol(format!(
            "frame exceeds {MAX_FRAME_BYTES} byte limit"
        )));
    }
    let mut payload = vec![0; length];
    reader
        .read_exact(&mut payload)
        .await
        .map_err(|error| TransportError::Io(error.to_string()))?;
    serde_json::from_slice(&payload).map_err(|error| TransportError::Protocol(error.to_string()))
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransportError {
    #[error("transport is temporarily unavailable: {0}")]
    TemporarilyUnavailable(String),
    #[error("transport is closed")]
    Closed,
    #[error("transport I/O failed: {0}")]
    Io(String),
    #[error("transport protocol error: {0}")]
    Protocol(String),
}

#[cfg(target_os = "linux")]
pub fn process_start_identity(pid: u32) -> io::Result<Option<String>> {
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
pub fn process_start_identity(_pid: u32) -> io::Result<Option<String>> {
    Ok(None)
}

// Pin before comparing the boot/start identity. A recycled PID can never
// redirect a signal sent via the descriptor. No process-group signals here.
#[cfg(target_os = "linux")]
pub struct ForceTarget(std::os::fd::OwnedFd);
#[cfg(target_os = "linux")]
impl ForceTarget {
    pub fn open(pid: i64, identity: &str) -> Option<Self> {
        use rustix::process::{Pid, PidfdFlags, pidfd_open};
        let pid = Pid::from_raw(i32::try_from(pid).ok()?)?;
        let fd = pidfd_open(pid, PidfdFlags::empty()).ok()?;
        let start = process_start_identity(pid.as_raw_pid() as u32).ok()??;
        (start == identity).then_some(Self(fd))
    }

    pub fn kill(self) -> Result<(), AgentRunPortError> {
        use rustix::process::{Signal, pidfd_send_signal};
        pidfd_send_signal(&self.0, Signal::KILL)
            .map_err(|e| AgentRunPortError::Unavailable(e.to_string()))
    }
}

#[cfg(not(target_os = "linux"))]
pub enum ForceTarget {}
#[cfg(not(target_os = "linux"))]
impl ForceTarget {
    pub fn open(_: i64, _: &str) -> Option<Self> {
        None
    }
    pub fn kill(self) -> Result<(), AgentRunPortError> {
        match self {}
    }
}

pub fn resolve_process_host_executable() -> Result<PathBuf, AgentRunPortError> {
    if let Some(path) = std::env::var_os("VIBE_KANBAN_AGENT_PROCESS_HOST") {
        let path = PathBuf::from(path);
        if path.is_absolute() && path.is_file() {
            return Ok(path);
        }
        return Err(AgentRunPortError::Unavailable(format!(
            "configured process host does not exist: {}",
            path.display()
        )));
    }
    if let Some(path) = option_env!("CARGO_BIN_EXE_agent-process-host") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Ok(path);
        }
    }
    let current_exe = std::env::current_exe()
        .map_err(|error| AgentRunPortError::Unavailable(error.to_string()))?;
    let file_name = if cfg!(windows) {
        "agent-process-host.exe"
    } else {
        "agent-process-host"
    };
    let sibling = current_exe.with_file_name(file_name);
    if sibling.is_file() {
        return Ok(sibling);
    }
    if current_exe
        .parent()
        .is_some_and(|directory| directory.ends_with("deps"))
        && let Some(target_directory) = current_exe.parent().and_then(Path::parent)
    {
        let target_sibling = target_directory.join(file_name);
        if target_sibling.is_file() {
            return Ok(target_sibling);
        }
    }
    Err(AgentRunPortError::Unavailable(format!(
        "agent process host executable was not found next to {}",
        current_exe.display()
    )))
}

impl HostBootstrap {
    pub async fn reserve(
        run_attempt_id: Uuid,
        host_instance_id: Uuid,
    ) -> Result<Self, AgentRunPortError> {
        let mut token_bytes = [0_u8; 32];
        OsRng.fill_bytes(&mut token_bytes);
        let auth_token = token_bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let endpoint_reservation = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|error| AgentRunPortError::Unavailable(error.to_string()))?;
        let requested_endpoint = endpoint_reservation
            .local_addr()
            .map_err(|error| AgentRunPortError::Unavailable(error.to_string()))?
            .to_string();
        drop(endpoint_reservation);

        Ok(Self {
            protocol_version: HOST_PROTOCOL_VERSION,
            run_attempt_id,
            host_instance_id,
            auth_token,
            requested_endpoint,
        })
    }
    pub async fn spawn(&self) -> Result<HostReady, AgentRunPortError> {
        self.spawn_with_command(Command::new(resolve_process_host_executable()?))
            .await
    }

    pub async fn spawn_with_command(
        &self,
        mut command: Command,
    ) -> Result<HostReady, AgentRunPortError> {
        let host_instance_id = self.host_instance_id;
        let mut child = command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .map_err(|error| AgentRunPortError::Unavailable(error.to_string()))?;
        let pid = child.id();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        tokio::spawn(async move {
            if let Err(error) = child.wait().await {
                tracing::warn!(%error, "process host wait failed");
            }
        });
        let (Some(host_pid), Some(mut stdin), Some(mut stdout)) = (pid, stdin, stdout) else {
            return Err(AgentRunPortError::Unavailable(
                "missing Host PID or bootstrap pipes".into(),
            ));
        };
        write_json_frame(&mut stdin, self)
            .await
            .map_err(|error| AgentRunPortError::Unavailable(error.to_string()))?;
        drop(stdin);
        let ready: HostReady =
            tokio::time::timeout(Duration::from_secs(10), read_json_frame(&mut stdout))
                .await
                .map_err(|_| AgentRunPortError::Unavailable("Host bootstrap timed out".into()))?
                .map_err(|error| AgentRunPortError::Unavailable(error.to_string()))?;
        if ready.protocol_version != HOST_PROTOCOL_VERSION
            || ready.host_instance_id != host_instance_id
            || ready.host_pid != host_pid
            || ready.endpoint != self.requested_endpoint
        {
            return Err(AgentRunPortError::Unavailable(
                "process host handshake did not match reservation".into(),
            ));
        }

        Ok(ready)
    }
}

/// Only logical attempt identity crosses the Worker link. Loopback endpoints,
/// authentication and signal authority stay with the local execution manager.
#[derive(Serialize, Deserialize)]
pub struct AgentCommand {
    pub instance: Uuid,
    pub session: Uuid,
    pub operation: AgentOperation,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentOperation {
    Launch {
        launch: Box<HostLaunchRequest>,
        repository_git: HashMap<Uuid, (git::GitIdentity, String)>,
        source_completion: bool,
        issue: Option<Uuid>,
    },
    Observe {
        after: u64,
        cancel: bool,
    },
    Control {
        bytes: Vec<u8>,
        control: DirectControl,
        after: u64,
    },
    ForceStop,
    Ack {
        discard_draft: bool,
        through: u64,
    },
}

#[derive(Serialize, Deserialize)]
pub struct AgentResponse {
    pub instance: Uuid,
    pub event: Option<HostEvent>,
    /// Independent Worker stop evidence, never inferred from a lost response.
    pub stopped: Option<AgentStop>,
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStop {
    Unconfirmed(String),
    Unsent(String),
    RecoveredExit,
    MissingTerminal,
    AuditFailed(String),
}
