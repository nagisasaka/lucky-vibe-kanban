use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{Arc, Mutex as SyncMutex, Weak},
    time::Duration,
};

use async_trait::async_trait;
use chrono::Utc;
use client_info::ClientInfo;
use command_group::AsyncGroupChild;
use db::{
    DBService,
    models::{
        agent_runtime::{AgentEventRecord, AgentRunRecord, NativeAuditStreamRecord, ProcessExit},
        session::Session,
        workspace::Workspace,
        workspace_repo::WorkspaceRepo,
    },
};
use executors::{
    actions::SelectedSkill,
    env::{ExecutionEnv, RepoContext},
    executors::provider_adapter::{
        DirectControl, DirectIntent, DirectProvider, encode_control, require_capability,
    },
    profile::ExecutorConfig,
    runtime::{
        AGENT_EVENT_PAYLOAD_VERSION, AGENT_EVENT_SCHEMA_VERSION, AgentCapability,
        AgentEventEnvelope, AgentEventPayload, AgentEventStream, AgentLiveEvent, AgentRunIntent,
        AgentRunPort, AgentRunPortCommand, AgentRunPortCommandEnvelope, AgentRunPortError,
        AgentRunPortSnapshot, AgentRunRequestEnvelope, AgentRunStatus, AgentRuntimeError,
        AgentRuntimeErrorKind, AgentRuntimeMessageRole, CanonicalMessage, NativeAuditMetadata,
        NativeAuditReference, ProjectionStatus, ProviderSessionReference, RunAttemptMode,
        RunAttemptRequest,
    },
};
use futures::{StreamExt, stream};
use rand::{RngCore, rngs::OsRng};
use serde::Serialize;
use sqlx::types::Json;
use tokio::{
    process::Command,
    sync::{Mutex, RwLock, broadcast},
};
use uuid::Uuid;

use crate::{
    agent_process_registry::{
        AgentProcessRegistry, RegisteredAgentProcess, RegisteredProcessPresence,
    },
    process_host::{
        HOST_PROTOCOL_VERSION, HostBootstrap, HostCommand, HostEventPayload, HostExecutionEnv,
        HostLaunchRequest, HostReady, journal::HostJournalReplay, read_host_subscription,
        send_host_command, subscribe_host_events,
    },
    transport::{read_json_frame, write_json_frame},
};

type SharedChild = Arc<RwLock<AsyncGroupChild>>;
const TERMINAL_EVENT_CHANNEL_CAPACITY: usize = 256;
const STARTING_WRITE_LIMIT: i64 = 3;
const CANCEL_HOST_REPLAY_DEADLINE: Duration = Duration::from_secs(5);
const CANCEL_HOST_REPLAY_INTERVAL: Duration = Duration::from_millis(250);
const HOST_OBSERVER_FAILURE_THRESHOLD: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CancellationCleanupPreparation {
    OwnedProcessRegistered,
    ProcessAlreadyExited,
    ProcessAbsenceUnconfirmed,
}

type PersistedCancellationProcess = (String, Option<i64>, Option<i64>, Option<String>);

#[derive(sqlx::FromRow)]
struct HostObservation {
    host_endpoint: Option<String>,
    host_token: Option<String>,
    host_instance_id: Option<String>,
    last_host_event_sequence: i64,
    attempt_status: AgentRunStatus,
    host_pid: Option<i64>,
    pid: Option<i64>,
    process_group_id: Option<i64>,
    host_protocol_version: Option<i64>,
    host_start_identity: Option<String>,
}

fn require_host_protocol(protocol: Option<i64>) -> Result<(), AgentRunPortError> {
    if protocol != Some(i64::from(HOST_PROTOCOL_VERSION)) {
        return Err(AgentRunPortError::Rejected(
            "unsupported process host protocol".into(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AgentRunTerminalEvent {
    pub agent_run_id: Uuid,
    pub session_id: Uuid,
    pub status: AgentRunStatus,
}

struct RunEventChannels<T> {
    capacity: usize,
    senders: SyncMutex<HashMap<Uuid, broadcast::Sender<T>>>,
}

impl<T: Clone> RunEventChannels<T> {
    fn new(capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            capacity,
            senders: SyncMutex::new(HashMap::new()),
        })
    }

    fn subscribe(self: &Arc<Self>, run_id: Uuid) -> RunEventReceiver<T> {
        let mut senders = self.senders.lock().unwrap();
        let receiver = senders
            .entry(run_id)
            .or_insert_with(|| broadcast::Sender::new(self.capacity))
            .subscribe();
        RunEventReceiver {
            channels: Arc::downgrade(self),
            run_id,
            receiver: Some(receiver),
        }
    }

    fn send(&self, run_id: Uuid, event: T) {
        if let Some(sender) = self.senders.lock().unwrap().get(&run_id) {
            let _ = sender.send(event);
        }
    }
}

pub struct RunEventReceiver<T> {
    channels: Weak<RunEventChannels<T>>,
    run_id: Uuid,
    receiver: Option<broadcast::Receiver<T>>,
}

impl<T: Clone> RunEventReceiver<T> {
    pub async fn recv(&mut self) -> Result<T, broadcast::error::RecvError> {
        self.receiver.as_mut().unwrap().recv().await
    }
}

impl<T> Drop for RunEventReceiver<T> {
    fn drop(&mut self) {
        // Serialize the final disconnect with subscribe and send so all
        // overlapping subscriptions (including across retries) share one ring.
        let Some(channels) = self.channels.upgrade() else {
            return;
        };
        let mut senders = channels.senders.lock().unwrap();
        drop(self.receiver.take());
        if let Entry::Occupied(entry) = senders.entry(self.run_id)
            && entry.get().receiver_count() == 0
        {
            entry.remove();
        }
    }
}

#[derive(Clone)]
pub struct LocalAgentRunPort {
    db: DBService,
    config: Arc<RwLock<services::services::config::Config>>,
    client_info: Arc<ClientInfo>,
    process_registry: AgentProcessRegistry,
    children: Arc<RwLock<HashMap<Uuid, SharedChild>>>,
    launching_attempts: Arc<Mutex<HashSet<Uuid>>>,
    observing_attempts: Arc<Mutex<HashSet<Uuid>>>,
    event_senders: Arc<RunEventChannels<AgentEventEnvelope>>,
    live_event_senders: Arc<RunEventChannels<AgentLiveEvent>>,
    terminal_event_sender: broadcast::Sender<AgentRunTerminalEvent>,
    event_write_lock: Arc<Mutex<()>>,
    command_locks: RunLocks,
    cancellation_reconciliation_locks: RunLocks,
}

struct FrozenDirectProviderLaunchSpec {
    provider: DirectProvider,
    executor_config: ExecutorConfig,
    intent: DirectIntent,
    prompt: String,
    provider_session: Option<ProviderSessionReference>,
    reset_to_message_id: Option<String>,
    selected_skills: Vec<SelectedSkill>,
    current_dir: PathBuf,
    env: ExecutionEnv,
}

#[derive(Serialize)]
struct AuditedDirectProviderLaunchSpec<'a> {
    schema_version: u16,
    provider: DirectProvider,
    executor_config: &'a ExecutorConfig,
    intent: DirectIntent,
    prompt: &'a str,
    provider_session: Option<&'a ProviderSessionReference>,
    reset_to_message_id: Option<&'a str>,
    selected_skills: &'a [SelectedSkill],
    approval_behavior: &'static str,
    current_dir: &'a Path,
    env: AuditedExecutionEnv<'a>,
}

#[derive(Serialize)]
struct AuditedExecutionEnv<'a> {
    vars: &'a HashMap<String, String>,
    workspace_root: &'a Path,
    repo_names: &'a [String],
}

// Only the Help route's isolated directory gets this contract. Never promote
// arbitrary text from a saved user message to developer instructions.
fn help_input(input: &str) -> Option<(String, &str)> {
    let (header, question) = input.split_once("\n\nUser question:\n")?;
    let (commit, revision) = header
        .strip_prefix("LVK_HELP_SOURCE_COMMIT: ")?
        .split_once("\nLVK_HELP_BUILD_REVISION: ")?;
    if commit != revision || commit.len() != 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let source = std::env::var_os("LVK_SOURCE_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/opt/lvk/source"));
    Some((
        include_str!("../../../assets/instructions/workspace/help.md")
            .replace("{commit}", commit)
            .replace("{build_revision}", revision)
            .replace("{source_path}", &source.to_string_lossy()),
        question,
    ))
}

impl FrozenDirectProviderLaunchSpec {
    fn new(
        intent: AgentRunIntent,
        prompt: &str,
        attempt: &RunAttemptRequest,
        provider: DirectProvider,
        env: ExecutionEnv,
    ) -> Result<Self, AgentRunPortError> {
        Ok(Self {
            provider,
            executor_config: attempt.executor_config.clone(),
            intent: direct_intent(intent, attempt.mode)?,
            prompt: prompt.to_owned(),
            provider_session: attempt.provider_session.clone(),
            reset_to_message_id: attempt.reset_to_message_id.clone(),
            selected_skills: attempt.selected_skills.clone().unwrap_or_default(),
            current_dir: PathBuf::from(&attempt.workspace.path),
            env,
        })
    }

    #[cfg(test)]
    fn launch_request(
        &self,
    ) -> executors::executors::provider_adapter::DirectProviderLaunchRequest<'_> {
        executors::executors::provider_adapter::DirectProviderLaunchRequest {
            provider: self.provider,
            executor_config: &self.executor_config,
            intent: self.intent,
            prompt: &self.prompt,
            provider_session: self.provider_session.as_ref(),
            reset_to_message_id: self.reset_to_message_id.as_deref(),
            selected_skills: &self.selected_skills,
            approvals: Arc::new(executors::approvals::NoopExecutorApprovalService),
            current_dir: &self.current_dir,
            env: &self.env,
        }
    }

    fn audit_payload(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(&AuditedDirectProviderLaunchSpec {
            schema_version: 1,
            provider: self.provider,
            executor_config: &self.executor_config,
            intent: self.intent,
            prompt: &self.prompt,
            provider_session: self.provider_session.as_ref(),
            reset_to_message_id: self.reset_to_message_id.as_deref(),
            selected_skills: &self.selected_skills,
            approval_behavior: "host_tool_waiter",
            current_dir: &self.current_dir,
            env: AuditedExecutionEnv {
                vars: &self.env.vars,
                workspace_root: &self.env.repo_context.workspace_root,
                repo_names: &self.env.repo_context.repo_names,
            },
        })
    }
}

fn direct_intent(
    intent: AgentRunIntent,
    mode: RunAttemptMode,
) -> Result<DirectIntent, AgentRunPortError> {
    Ok(match (intent, mode) {
        (AgentRunIntent::Review, _) => {
            return Err(AgentRunPortError::Rejected(
                "Dedicated review runs are read-only. Start a new chat in REVIEW mode.".into(),
            ));
        }
        (_, RunAttemptMode::Resume) => DirectIntent::Resume,
        (AgentRunIntent::FollowUp, RunAttemptMode::Launch) => DirectIntent::FollowUp,
        (AgentRunIntent::Initial, RunAttemptMode::Launch) | (_, RunAttemptMode::Restart) => {
            DirectIntent::Initial
        }
    })
}

fn loopback_listener(address: SocketAddr) -> Option<SocketAddr> {
    let ip = match address.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip if ip.is_loopback() => ip,
        _ => return None,
    };
    Some(SocketAddr::new(ip, address.port()))
}

impl LocalAgentRunPort {
    #[cfg(test)]
    fn new(db: DBService) -> Self {
        Self::with_config(
            db,
            Arc::new(RwLock::new(services::services::config::Config::default())),
            Arc::new(ClientInfo::new()),
        )
    }

    pub(crate) fn with_config(
        db: DBService,
        config: Arc<RwLock<services::services::config::Config>>,
        client_info: Arc<ClientInfo>,
    ) -> Self {
        let (terminal_event_sender, _) = broadcast::channel(TERMINAL_EVENT_CHANNEL_CAPACITY);
        Self {
            db,
            config,
            client_info,
            process_registry: AgentProcessRegistry::default(),
            children: Arc::new(RwLock::new(HashMap::new())),
            launching_attempts: Arc::new(Mutex::new(HashSet::new())),
            observing_attempts: Arc::new(Mutex::new(HashSet::new())),
            event_senders: RunEventChannels::new(256),
            live_event_senders: RunEventChannels::new(512),
            terminal_event_sender,
            event_write_lock: Arc::new(Mutex::new(())),
            command_locks: RunLocks::default(),
            cancellation_reconciliation_locks: RunLocks::default(),
        }
    }

    pub(crate) fn subscribe_terminal_events(&self) -> broadcast::Receiver<AgentRunTerminalEvent> {
        self.terminal_event_sender.subscribe()
    }

    pub fn subscribe_live_events(&self, agent_run_id: Uuid) -> RunEventReceiver<AgentLiveEvent> {
        self.live_event_senders.subscribe(agent_run_id)
    }

    /// Reconnect to every persisted durable process host during application startup.
    ///
    /// This is intentionally public so server startup can invoke reconciliation
    /// before accepting AgentRun traffic. Reconciliation only attaches to the
    /// endpoint/token persisted for each RunAttempt; it never replacement-spawns
    /// a provider when the host is unreachable.
    pub async fn reconcile_process_hosts(&self) {
        let run_attempts: Vec<(Uuid, Uuid)> = match sqlx::query_as(
            r#"
            SELECT apr.run_attempt_id, ara.agent_run_id
            FROM agent_process_registry apr
            JOIN agent_run_attempts ara ON ara.id = apr.run_attempt_id
            WHERE ara.status NOT IN ('succeeded','failed','cancelled','crashed','audit_failed')
              AND NOT EXISTS (SELECT 1 FROM agent_run_attempts later
                  WHERE later.agent_run_id=ara.agent_run_id AND later.attempt_number>ara.attempt_number)
              AND apr.host_endpoint IS NOT NULL AND apr.host_token IS NOT NULL
            "#,
        )
        .fetch_all(&self.db.pool)
        .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::error!(%error, "failed to load process-host attachments for reconciliation");
                return;
            }
        };
        for (run_attempt_id, agent_run_id) in run_attempts {
            if let Err(error) = self.attach_process_host(run_attempt_id).await {
                if let Err(mark_error) =
                    AgentRunRecord::mark_process_host_unreachable(&self.db.pool, run_attempt_id)
                        .await
                {
                    tracing::error!(run_attempt_id = %run_attempt_id, %mark_error, "failed to preserve unreachable process host");
                }
                tracing::warn!(run_attempt_id = %run_attempt_id, %error, "process host unavailable during startup reconciliation");
                if let Ok((request, attempt)) = self.load_request(agent_run_id).await
                    && attempt.run_attempt_id == run_attempt_id
                {
                    let port = self.clone();
                    tokio::spawn(async move {
                        port.observe_process_host(request, attempt).await;
                    });
                }
            }
        }
    }

    /// Persist a complete AgentRun identity without launching its provider.
    ///
    /// Product-level launch gates use this when an independent setup script
    /// must finish before the Agent process is allowed to start.
    pub async fn reserve(
        &self,
        request: AgentRunRequestEnvelope,
        attempt: RunAttemptRequest,
    ) -> Result<Uuid, AgentRunPortError> {
        self.reserve_with_launch(request, attempt, false).await
    }

    async fn reserve_with_launch(
        &self,
        request: AgentRunRequestEnvelope,
        attempt: RunAttemptRequest,
        launch_requested: bool,
    ) -> Result<Uuid, AgentRunPortError> {
        let _lifecycle =
            services::services::workspace_lifecycle::lock(request.workspace.workspace_id).await;
        attempt
            .validate_for_run(&request)
            .map_err(|error| AgentRunPortError::Rejected(error.to_string()))?;
        self.validate_workspace(&request).await?;
        AgentRunRecord::persist_identity_with_launch(
            &self.db.pool,
            &request,
            &attempt,
            launch_requested,
        )
        .await
        .map(|identity| identity.agent_run_id)
        .map_err(|error| AgentRunPortError::Rejected(error.to_string()))
    }

    /// Launch a previously reserved AgentRun exactly once per local runtime.
    /// Repeated calls after launch acceptance return the current snapshot.
    pub async fn launch_reserved(
        &self,
        agent_run_id: Uuid,
    ) -> Result<AgentRunPortSnapshot, AgentRunPortError> {
        let _command_guard = self
            .command_locks
            .get(agent_run_id)
            .await
            .lock_owned()
            .await;
        let snapshot = self.query(agent_run_id).await?;
        if snapshot.state.status != AgentRunStatus::Pending {
            return Ok(snapshot);
        }

        let (request, attempt) = self.load_request(agent_run_id).await?;
        // Setup gates redeliver this call until persisted; ordinary create records
        // eligibility atomically with identity acceptance instead.
        sqlx::query("UPDATE agent_process_registry SET launch_requested=1 WHERE run_attempt_id=?")
            .bind(attempt.run_attempt_id)
            .execute(&self.db.pool)
            .await
            .map_err(port_database)?;
        let workspace = self.validate_workspace(&request).await?;
        self.start_attempt(request, attempt, workspace).await;
        self.query(agent_run_id).await
    }

    /// Terminalize a setup-gated AgentRun that was reserved but never launched.
    pub async fn fail_reserved(
        &self,
        agent_run_id: Uuid,
        message: String,
    ) -> Result<AgentRunPortSnapshot, AgentRunPortError> {
        let _command_guard = self
            .command_locks
            .get(agent_run_id)
            .await
            .lock_owned()
            .await;
        let snapshot = self.query(agent_run_id).await?;
        if snapshot.state.status.is_terminal() {
            return Ok(snapshot);
        }
        let (request, attempt) = self.load_request(agent_run_id).await?;
        if !matches!(
            snapshot.state.status,
            AgentRunStatus::Pending | AgentRunStatus::Starting
        ) || !self.confirmed_prelaunch(&attempt).await?
        {
            return Err(AgentRunPortError::Rejected(format!(
                "cannot fail setup gate for active AgentRun {agent_run_id}"
            )));
        }

        self.terminalize_failure(
            &request,
            &attempt,
            AgentRunStatus::Failed,
            AgentRuntimeError::new(AgentRuntimeErrorKind::StartupFailed, message),
        )
        .await;
        self.query(agent_run_id).await
    }

    /// Attach to one persisted process host and replay observations after the
    /// durable cursor. This is useful to startup orchestration and tests that
    /// need deterministic single-attempt reconstruction.
    pub async fn attach_process_host(&self, run_attempt_id: Uuid) -> Result<(), AgentRunPortError> {
        type HostAttachmentRow = (
            Json<AgentRunRequestEnvelope>,
            Json<RunAttemptRequest>,
            String,
            String,
            Option<String>,
            i64,
            Option<i64>,
        );
        let row: Option<HostAttachmentRow> = sqlx::query_as(
            r#"
            SELECT ar.request_envelope, ara.request_envelope,
                   apr.host_endpoint, apr.host_token, apr.host_instance_id,
                   apr.last_host_event_sequence, apr.host_protocol_version
            FROM agent_process_registry apr
            JOIN agent_run_attempts ara ON ara.id = apr.run_attempt_id
            JOIN agent_runs ar ON ar.id = ara.agent_run_id
            WHERE apr.run_attempt_id = ?
              AND apr.host_endpoint IS NOT NULL AND apr.host_token IS NOT NULL
            "#,
        )
        .bind(run_attempt_id)
        .fetch_optional(&self.db.pool)
        .await
        .map_err(port_database)?;
        let Some((request, attempt, endpoint, token, host_instance_id, cursor, protocol)) = row
        else {
            return Err(AgentRunPortError::NotFound(run_attempt_id));
        };
        require_host_protocol(protocol)?;
        let after_sequence = u64::try_from(cursor).unwrap_or_default();
        let response = match send_host_command(
            &endpoint,
            &token,
            HostCommand::Attach { after_sequence },
        )
        .await
        {
            Ok(response) => response,
            Err(error) => {
                AgentRunRecord::mark_process_host_unreachable(&self.db.pool, run_attempt_id)
                    .await
                    .map_err(|mark_error| AgentRunPortError::Unavailable(mark_error.to_string()))?;
                return Err(AgentRunPortError::Unavailable(format!(
                    "process host unavailable for RunAttempt {run_attempt_id}: {error}"
                )));
            }
        };
        if let Some(error) = response.error {
            AgentRunRecord::mark_process_host_unreachable(&self.db.pool, run_attempt_id)
                .await
                .map_err(|mark_error| AgentRunPortError::Unavailable(mark_error.to_string()))?;
            return Err(AgentRunPortError::Unavailable(error));
        }
        if let Some(expected) = host_instance_id
            && response.host_instance_id.to_string() != expected
        {
            return Err(AgentRunPortError::Unavailable(
                "process host identity did not match persisted reservation".to_string(),
            ));
        }
        self.apply_host_events(&request.0, &attempt.0, response.events)
            .await?;
        let port = self.clone();
        tokio::spawn(async move {
            port.observe_process_host(request.0, attempt.0).await;
        });
        Ok(())
    }

    async fn cleanup_failed_process_host_launch(
        &self,
        run_attempt_id: Uuid,
        child: Option<&mut tokio::process::Child>,
    ) {
        if let Some(child) = child {
            let _ = child.kill().await;
            if let Err(error) = child.wait().await {
                tracing::warn!(run_attempt_id = %run_attempt_id, %error, "startup cleanup could not confirm host exit; retaining reservation");
                return;
            }
        }
        if let Err(error) =
            AgentRunRecord::clear_process_host_reservation(&self.db.pool, run_attempt_id).await
        {
            tracing::warn!(run_attempt_id = %run_attempt_id, %error, "failed to clear process-host reservation after launch failure");
        }
    }

    async fn append_lifecycle(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        status: AgentRunStatus,
    ) -> Result<(), AgentRunPortError> {
        self.append_event(
            request,
            attempt,
            AgentEventPayload::LifecycleChanged { status },
            Vec::new(),
            Utc::now(),
            None,
        )
        .await
    }

    async fn append_event(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        payload: AgentEventPayload,
        native_refs: Vec<NativeAuditReference>,
        timestamp: chrono::DateTime<Utc>,
        event_id: Option<Uuid>,
    ) -> Result<(), AgentRunPortError> {
        let _guard = self.event_write_lock.lock().await;
        let event_id = event_id.unwrap_or_else(Uuid::new_v4);
        let existing: Option<Json<AgentEventEnvelope>> =
            sqlx::query_scalar("SELECT event_envelope FROM agent_events WHERE event_id = ?")
                .bind(event_id)
                .fetch_optional(&self.db.pool)
                .await
                .map_err(port_database)?;
        if let Some(existing) = existing {
            let event = AgentEventEnvelope {
                schema_version: AGENT_EVENT_SCHEMA_VERSION,
                payload_version: AGENT_EVENT_PAYLOAD_VERSION,
                event_id,
                session_id: request.session_id,
                agent_run_id: request.agent_run_id,
                turn_id: request.turn_id,
                run_attempt_id: attempt.run_attempt_id,
                run_attempt_number: attempt.attempt_number,
                sequence: existing.0.sequence,
                correlation_id: request.correlation_id,
                timestamp,
                native_refs,
                payload,
            };
            return if event == existing.0 {
                Ok(())
            } else {
                Err(AgentRunPortError::Rejected(format!(
                    "canonical event id {event_id} was reused with different content"
                )))
            };
        }
        let sequence: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(sequence), 0) + 1 FROM agent_events WHERE run_attempt_id = ?",
        )
        .bind(attempt.run_attempt_id)
        .fetch_one(&self.db.pool)
        .await
        .map_err(port_database)?;
        let sequence = u64::try_from(sequence)
            .map_err(|_| AgentRunPortError::Rejected("invalid event sequence".to_string()))?;
        let event = AgentEventEnvelope {
            schema_version: AGENT_EVENT_SCHEMA_VERSION,
            payload_version: AGENT_EVENT_PAYLOAD_VERSION,
            event_id,
            session_id: request.session_id,
            agent_run_id: request.agent_run_id,
            turn_id: request.turn_id,
            run_attempt_id: attempt.run_attempt_id,
            run_attempt_number: attempt.attempt_number,
            sequence,
            correlation_id: request.correlation_id,
            timestamp,
            native_refs,
            payload,
        };
        let committed = AgentEventRecord::append_and_project(&self.db.pool, &event)
            .await
            .map_err(|error| AgentRunPortError::Unavailable(error.to_string()))?;
        if matches!(
            committed.value,
            executors::runtime::ReducerApply::Duplicate
                | executors::runtime::ReducerApply::IgnoredTerminalRegression
        ) {
            return Ok(());
        }
        let terminal_event = match &event.payload {
            AgentEventPayload::LifecycleChanged { status } if status.is_terminal() => {
                Some(AgentRunTerminalEvent {
                    agent_run_id: request.agent_run_id,
                    session_id: request.session_id,
                    status: *status,
                })
            }
            _ => None,
        };
        drop(_guard);
        self.event_senders.send(request.agent_run_id, event);
        if let Some(terminal_event) = terminal_event {
            let _ = self.terminal_event_sender.send(terminal_event);
        }
        committed.publish(&self.db.pool);
        Ok(())
    }

    fn startup_input_event_id(
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
    ) -> Uuid {
        // The initial launch uses the original message ID. Retry inputs
        // share a message ID, but their event/attempt/native identities do not.
        if attempt.attempt_number == 1 {
            return request.input.message_id;
        }
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(b"lvk:startup-input:v1");
        hash.update(attempt.run_attempt_id.as_bytes());
        hash.update(request.input.message_id.as_bytes());
        let bytes: [u8; 32] = hash.finalize().into();
        Uuid::from_bytes(bytes[..16].try_into().expect("UUID digest"))
    }

    fn staged_event(
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        payload: AgentEventPayload,
        native_refs: Vec<NativeAuditReference>,
        timestamp: chrono::DateTime<Utc>,
        event_id: Option<Uuid>,
    ) -> AgentEventEnvelope {
        AgentEventEnvelope {
            schema_version: AGENT_EVENT_SCHEMA_VERSION,
            payload_version: AGENT_EVENT_PAYLOAD_VERSION,
            event_id: event_id.unwrap_or_else(Uuid::new_v4),
            session_id: request.session_id,
            agent_run_id: request.agent_run_id,
            turn_id: request.turn_id,
            run_attempt_id: attempt.run_attempt_id,
            run_attempt_number: attempt.attempt_number,
            // Replaced atomically with a dense canonical sequence by the
            // host-batch persistence method.
            sequence: 0,
            correlation_id: request.correlation_id,
            timestamp,
            native_refs,
            payload,
        }
    }

    async fn append_recoverable(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        payload: AgentEventPayload,
        native_refs: Vec<NativeAuditReference>,
        timestamp: chrono::DateTime<Utc>,
        event_id: Option<Uuid>,
    ) {
        if let Err(error) = self
            .append_event(request, attempt, payload, native_refs, timestamp, event_id)
            .await
        {
            tracing::error!(
                agent_run_id = %request.agent_run_id,
                run_attempt_id = %attempt.run_attempt_id,
                %error,
                "canonical AgentRun projection failed; preserving Native Audit for replay"
            );
            if let Err(mark_error) =
                AgentRunRecord::mark_projection_degraded(&self.db.pool, request.agent_run_id).await
            {
                tracing::error!(
                    agent_run_id = %request.agent_run_id,
                    error = %mark_error,
                    "failed to mark AgentRun projection degraded"
                );
            }
        }
    }

    async fn load_request(
        &self,
        agent_run_id: Uuid,
    ) -> Result<(AgentRunRequestEnvelope, RunAttemptRequest), AgentRunPortError> {
        let row: Option<(Json<AgentRunRequestEnvelope>, Json<RunAttemptRequest>)> = sqlx::query_as(
            r#"
                SELECT ar.request_envelope, ara.request_envelope
                FROM agent_runs ar
                JOIN agent_run_attempts ara ON ara.agent_run_id = ar.id
                WHERE ar.id = ?
                ORDER BY ara.attempt_number DESC
                LIMIT 1
                "#,
        )
        .bind(agent_run_id)
        .fetch_optional(&self.db.pool)
        .await
        .map_err(port_database)?;
        row.map(|(request, attempt)| (request.0, attempt.0))
            .ok_or(AgentRunPortError::NotFound(agent_run_id))
    }

    fn provider(&self, provider_id: &str) -> Result<DirectProvider, AgentRunPortError> {
        match provider_id.replace('-', "_").to_ascii_lowercase().as_str() {
            "codex" => Ok(DirectProvider::Codex),
            "claude_code" | "claude" => Ok(DirectProvider::ClaudeCode),
            _ => Err(AgentRunPortError::Rejected(format!(
                "unsupported provider {provider_id}"
            ))),
        }
    }

    async fn validate_workspace(
        &self,
        request: &AgentRunRequestEnvelope,
    ) -> Result<Workspace, AgentRunPortError> {
        let session = Session::find_by_id(&self.db.pool, request.session_id)
            .await
            .map_err(port_database)?
            .ok_or(AgentRunPortError::NotFound(request.session_id))?;
        if session.workspace_id != request.workspace.workspace_id {
            return Err(AgentRunPortError::Rejected(
                "session and AgentRun workspace do not match".to_string(),
            ));
        }
        db::models::integration::guard_agent_dispatch(
            &self.db.pool,
            request.workspace.workspace_id,
            request.session_id,
            request.correlation_id,
        )
        .await
        .map_err(port_database)?;
        let workspace = Workspace::find_by_id(&self.db.pool, request.workspace.workspace_id)
            .await
            .map_err(port_database)?
            .ok_or(AgentRunPortError::NotFound(request.workspace.workspace_id))?;
        if workspace.archived || workspace.worktree_deleted {
            return Err(AgentRunPortError::Rejected(
                "Workspace was archived; resume it explicitly before starting execution".into(),
            ));
        }
        let current_dir = Path::new(&request.workspace.path);
        services::services::workspace_usage::validate_agent_owner(
            &self.db.pool,
            &workspace,
            request,
            false,
        )
        .await
        .map_err(|error| AgentRunPortError::Rejected(format!("{error:#}")))?;
        if !current_dir.is_dir() {
            return Err(AgentRunPortError::Rejected(format!(
                "AgentRun workspace does not exist: {}",
                current_dir.display()
            )));
        }
        let persisted_dir = workspace.container_ref.as_deref().ok_or_else(|| {
            AgentRunPortError::Rejected(
                "AgentRun workspace has no persisted local path".to_string(),
            )
        })?;
        let requested_path = tokio::fs::canonicalize(current_dir)
            .await
            .map_err(|error| AgentRunPortError::Rejected(error.to_string()))?;
        let persisted_path = tokio::fs::canonicalize(persisted_dir)
            .await
            .map_err(|error| AgentRunPortError::Rejected(error.to_string()))?;
        if requested_path != persisted_path {
            return Err(AgentRunPortError::Rejected(format!(
                "AgentRun workspace path {} does not match persisted workspace path {}",
                current_dir.display(),
                Path::new(persisted_dir).display()
            )));
        }
        Ok(workspace)
    }

    async fn prepare_launch(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        workspace: &Workspace,
        provider: DirectProvider,
    ) -> Result<FrozenDirectProviderLaunchSpec, AgentRunPortError> {
        services::services::workspace_usage::validate_agent_owner(
            &self.db.pool,
            workspace,
            request,
            true,
        )
        .await
        .map_err(|error| AgentRunPortError::Rejected(format!("{error:#}")))?;
        let repos = WorkspaceRepo::find_repos_for_workspace(&self.db.pool, workspace.id)
            .await
            .map_err(port_database)?;
        // Direct folders never acquire repository ownership or Git completion,
        // including old direct-Git workspaces that still have attached repo rows.
        let repos = if workspace.is_direct_folder() {
            Vec::new()
        } else {
            repos
        };
        let managed_root = workspace.is_managed_container() && !workspace.is_direct_folder();
        let project = if managed_root {
            workspace
                .shared_project_id(&self.db.pool)
                .await
                .map_err(port_database)?
        } else {
            None
        };
        let shared_roots: Vec<_> = project
            .into_iter()
            .flat_map(workspace_manager::shared_resources::writable_roots)
            .chain(repos.iter().flat_map(|repo| {
                utils::repository_memory::RepositoryMemoryStore::writable_artifact_roots(repo.id)
            }))
            .collect();
        let mut memory_instructions = Vec::new();
        let mut coding_runs = Vec::new();
        let mut openwiki_maintenance = false;
        // Use this process's bound listener, including during startup recovery.
        // A retained port file can still refer to an earlier server process.
        let local_api = self
            .client_info
            .get_server_addr()
            .and_then(loopback_listener);
        let integration: Option<db::models::integration::IntegrationRun> =
            sqlx::query_as("SELECT * FROM integration_runs WHERE workspace_id=?")
                .bind(workspace.id)
                .fetch_optional(&self.db.pool)
                .await
                .map_err(port_database)?;
        if let Some(product) = &integration {
            let repository = repos
                .iter()
                .find(|repo| repo.id == product.repository_id)
                .ok_or_else(|| {
                    AgentRunPortError::Unavailable(
                        "Auto-merge repository missing from Workspace".into(),
                    )
                })?;
            let root = repository.worktree_dir(Path::new(&request.workspace.path));
            let wiki_skill = if product.payload.wiki_enabled {
                openwiki_maintenance = true;
                Some(
                    services::services::openwiki::OpenWikiAdapter::packaged_skill_path()
                        .map_err(|error| AgentRunPortError::Unavailable(error.to_string()))?,
                )
            } else {
                None
            };
            memory_instructions.push(services::services::integration_admission::worker_context(
                product,
                &workspace.branch,
                &root,
                wiki_skill.as_deref(),
            ));
        }
        let help_question = if workspace.is_direct_folder()
            && workspace.name.as_deref() == Some("LVK Help")
            && utils::assets::asset_dir()
                .join("help-conversations")
                .join(workspace.id.to_string())
                == Path::new(&request.workspace.path)
            && let Some((help, question)) = help_input(&request.input.content)
        {
            memory_instructions.push(help);
            Some(question)
        } else {
            None
        };
        let literal_input = executors::env::is_literal_input(
            request.literal_goal,
            request.graph_snapshot_id.as_deref(),
            help_question,
        );
        let source_completion_allowed = !workspace.is_execution_only()
            && integration.is_none()
            && executors::executors::provider_adapter::memory_source_completion_allowed(
                provider,
                &attempt.executor_config,
                (!literal_input).then_some(request.input.content.as_str()),
            );
        for repo in &repos {
            let root = PathBuf::from(&request.workspace.path).join(repo.worktree_name());
            let identity_instructions = git::GitService::new()
                .commit_identity_instructions(&root)
                .map_err(|error| AgentRunPortError::Rejected(error.to_string()))?;
            if let Some(warning) = identity_instructions {
                memory_instructions.push(warning);
            }
            // The worker already has its admission snapshot. Even a later invalid
            // setting must not change dispatch, continuation or recovery.
            if integration.is_some() {
                continue;
            }
            if !workspace.is_execution_only() {
                workspace_manager::shared_resources::ensure_repository_memory(&self.db.pool, repo)
                    .await
                    .map_err(|error| AgentRunPortError::Rejected(error.to_string()))?;
            }
            if let Some(store) =
                db::models::repository_state::RepositoryMemoryStore::existing_for_repository(
                    &self.db.pool,
                    &repo.name,
                    repo.id,
                )
                .await
                .map_err(|error| AgentRunPortError::Rejected(error.to_string()))?
            {
                let state = store
                    .state()
                    .await
                    .map_err(|error| AgentRunPortError::Rejected(error.to_string()))?;
                if !workspace.is_execution_only() {
                    use utils::repository_memory::DocumentationMode;
                    let policy = match state.documentation_mode {
                        DocumentationMode::Disabled => {
                            include_str!("../../../assets/instructions/workspace/disabled.md")
                        }
                        DocumentationMode::OpenWiki => {
                            include_str!("../../../assets/instructions/workspace/openwiki.md")
                        }
                        DocumentationMode::General => {
                            include_str!("../../../assets/instructions/workspace/general.md")
                        }
                    };
                    memory_instructions.push(format!("{}\n{}", root.display(), policy.trim_end()));
                }
                if workspace.is_execution_only() {
                    if state.maintenance_workspace_id == Some(workspace.id) {
                        if state.maintenance_session_id != Some(request.session_id)
                            || state
                                .active_run_id
                                .is_some_and(|id| id != request.agent_run_id)
                            || state.error.is_some()
                        {
                            return Err(AgentRunPortError::Rejected("This workspace belongs to repository maintenance. Use Sync Wiki to start a fenced maintenance run.".into()));
                        }
                        memory_instructions.push(services::services::openwiki::OpenWikiAdapter::maintenance_instructions(
                            &root, &store, repo.id, &state,
                        ).map_err(|error| AgentRunPortError::Rejected(format!("Invalid OpenWiki input: {error:#}")))?);
                        openwiki_maintenance = true;
                    }
                } else if source_completion_allowed
                    && !crate::container::should_disable_default_commit_for_workspace(
                        &self.db.pool,
                        workspace.id,
                    )
                    .await
                    .map_err(port_database)?
                {
                    services::services::repository_memory::complete_successful_coding_runs(
                        &self.db.pool,
                        &store,
                        workspace.id,
                        Some(request.agent_run_id),
                        self.config.read().await.manifest_in_commit_body,
                    )
                    .await
                    .map_err(|error| {
                        AgentRunPortError::Rejected(format!("Repository memory: {error:#}"))
                    })?;
                }
            }
            let membership =
                WorkspaceRepo::find_by_workspace_and_repo_id(&self.db.pool, workspace.id, repo.id)
                    .await
                    .map_err(port_database)?;
            if let Some(membership) = membership {
                let context = services::services::repository_memory::begin_coding_run(
                    &self.db.pool,
                    repo,
                    workspace,
                    request.agent_run_id,
                    &root,
                    &membership.target_branch,
                    source_completion_allowed,
                )
                .await
                .map_err(|error| {
                    AgentRunPortError::Rejected(format!("Repository memory: {error:#}"))
                })?;
                if let Some(context) = context {
                    coding_runs.push(context);
                }
            }
        }
        let native_mcp = integration.is_none() && !openwiki_maintenance && local_api.is_some();
        if native_mcp && !workspace.is_execution_only() {
            let linked: Option<(Uuid, Uuid, Uuid, i64, bool)> = sqlx::query_as(
                "SELECT i.project_id, i.id, v.id, v.revision, \
                 EXISTS(SELECT 1 FROM attachments a WHERE a.issue_id=i.id AND a.deleted_at IS NULL) \
                 FROM local_workspace_links l JOIN local_issues i ON i.id=l.issue_id \
                 JOIN issue_versions v ON v.id=i.current_version_id AND v.issue_id=i.id WHERE l.workspace_id=?"
            ).bind(workspace.id).fetch_optional(&self.db.pool).await.map_err(port_database)?;
            if let Some((project_id, issue_id, version_id, revision, attachments)) = linked {
                let identity = serde_json::json!({ "project_id":project_id,"issue_id":issue_id,
                    "version_id":version_id,"version_revision":revision });
                memory_instructions.push(format!(
                    "{}\n{identity}",
                    include_str!("../../../assets/instructions/workspace/issue.md")
                ));
                if attachments {
                    memory_instructions.push(
                        include_str!("../../../assets/instructions/workspace/attachments.md")
                            .into(),
                    );
                }
            }
        }
        if let Some(instructions) = utils::repository_memory::coding_run_instructions(&coding_runs)
        {
            memory_instructions.push(instructions);
        }
        let repo_names = repos
            .into_iter()
            .map(|repo| repo.worktree_name().to_owned())
            .collect();
        let mut env = ExecutionEnv::new(RepoContext::new(
            PathBuf::from(&request.workspace.path),
            repo_names,
        ));
        if managed_root {
            env.insert("LVK_WORKSPACE_LOCAL", "1");
        }
        if project.is_some() {
            env.insert("LVK_PROJECT_SHARED", "1");
        }
        if managed_root
            && std::fs::read_to_string(Path::new(&request.workspace.path).join("AGENTS.md"))
                .is_ok_and(|s| s.starts_with("<!-- LVK WORKSPACE INSTRUCTIONS v2 -->"))
        {
            env.insert("LVK_PARENT_AGENTS", "1");
        }
        if let Some(id) = &request.graph_snapshot_id {
            let snapshot = services::services::graph_consultation::snapshot_path(
                &self.db.pool,
                workspace.id,
                &attempt.executor_config,
                id,
            )
            .await
            .map_err(|e| AgentRunPortError::Rejected(e.to_string()))?;
            memory_instructions.push(
                include_str!("../../../assets/instructions/workspace/graph-consultation.md")
                    .trim_end()
                    .replace("{snapshot}", &snapshot),
            );
        }
        if literal_input {
            env.mark_literal_input();
        }
        env.insert("VK_WORKSPACE_ID", workspace.id.to_string());
        env.insert("VK_WORKSPACE_BRANCH", &workspace.branch);
        env.insert("VK_AGENT_RUN_ID", request.agent_run_id.to_string());
        env.insert("VK_RUN_ATTEMPT_ID", attempt.run_attempt_id.to_string());
        env.insert("OPENWIKI_TELEMETRY_DISABLED", "1");
        if native_mcp {
            let command = paired_mcp_executable(&resolve_process_host_executable()?, "lvk-mcp")?;
            env.insert("LVK_NATIVE_MCP_COMMAND", command.to_string_lossy());
        }
        if let Some(address) = local_api {
            use utils::mcp_connection::{BACKEND_URL_ENV, INTERNAL_TOKEN_FILE, TOKEN_FILE_ENV};
            let data = utils::assets::asset_dir_path().map_err(|error| {
                AgentRunPortError::Unavailable(format!("MCP instance path: {error}"))
            })?;
            env.insert(BACKEND_URL_ENV, format!("http://{address}"));
            env.insert(
                TOKEN_FILE_ENV,
                data.join(INTERNAL_TOKEN_FILE).to_string_lossy(),
            );
        }
        if integration.is_some() {
            if local_api.is_none() {
                return Err(AgentRunPortError::Unavailable(
                    "Integration MCP backend port unavailable".into(),
                ));
            }
            let mcp =
                paired_mcp_executable(&resolve_process_host_executable()?, "lvk-auto-merge-mcp")?;
            env.insert("LVK_INTEGRATION_WORKER", "1");
            env.insert("LVK_INTEGRATION_MCP_COMMAND", mcp.to_string_lossy());
        }
        if openwiki_maintenance {
            env.insert("LVK_OPENWIKI_MAINTENANCE", "1");
        }
        if !memory_instructions.is_empty() {
            env.insert(
                "LVK_REPOSITORY_MEMORY_INSTRUCTIONS",
                memory_instructions.join("\n\n"),
            );
        }
        env.insert(
            "LVK_SHARED_RESOURCE_ROOTS",
            serde_json::to_string(&shared_roots)
                .map_err(|error| AgentRunPortError::Rejected(error.to_string()))?,
        );
        FrozenDirectProviderLaunchSpec::new(
            request.intent,
            help_question.unwrap_or(&request.input.content),
            attempt,
            provider,
            env,
        )
    }

    async fn terminalize_failure(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        status: AgentRunStatus,
        error: AgentRuntimeError,
    ) {
        self.append_recoverable(
            request,
            attempt,
            AgentEventPayload::Error { error },
            Vec::new(),
            Utc::now(),
            None,
        )
        .await;
        self.append_recoverable(
            request,
            attempt,
            AgentEventPayload::LifecycleChanged { status },
            Vec::new(),
            Utc::now(),
            None,
        )
        .await;
    }

    async fn launch_process_host(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        provider: DirectProvider,
        launch: &FrozenDirectProviderLaunchSpec,
    ) -> Result<(), AgentRunPortError> {
        // A create/outbox acknowledgement can be lost after the durable host
        // reservation has been written.  Before spawning another host, always
        // try to reuse a still-reserved endpoint.  The reservation is the
        // idempotency fence: even when host_pid has not been persisted yet,
        // the existing host may already be alive and accepting its launch.
        let existing: Option<(String, String, Option<String>, Option<i64>)> = sqlx::query_as(
            r#"
            SELECT host_endpoint, host_token, host_instance_id, host_protocol_version
            FROM agent_process_registry
            WHERE run_attempt_id = ? AND registry_status = 'reserved'
              AND host_endpoint IS NOT NULL AND host_token IS NOT NULL
            "#,
        )
        .bind(attempt.run_attempt_id)
        .fetch_optional(&self.db.pool)
        .await
        .map_err(port_database)?;
        if let Some((endpoint, token, host_instance_id, protocol)) = existing {
            require_host_protocol(protocol)?;
            let versions = provider.versions();
            let audited_launch_payload = launch
                .audit_payload()
                .map_err(|error| AgentRunPortError::Unavailable(error.to_string()))?;
            let launch_request = HostLaunchRequest {
                run_attempt_id: attempt.run_attempt_id,
                provider,
                executor_config: launch.executor_config.clone(),
                intent: launch.intent,
                prompt: launch.prompt.clone(),
                provider_session: launch.provider_session.clone(),
                reset_to_message_id: launch.reset_to_message_id.clone(),
                selected_skills: launch.selected_skills.clone(),
                current_dir: launch.current_dir.clone(),
                env: HostExecutionEnv::from(&launch.env),
                audit_metadata: NativeAuditMetadata {
                    session_id: request.session_id,
                    agent_run_id: request.agent_run_id,
                    turn_id: request.turn_id,
                    run_attempt_id: attempt.run_attempt_id,
                    run_attempt_number: attempt.attempt_number,
                    provider_id: provider.id().to_string(),
                    runtime_profile_id: request.runtime_profile_id.clone(),
                    workspace_path: request.workspace.path.clone(),
                    runtime_version: versions.runtime.map(str::to_owned),
                    protocol_version: versions.protocol.map(str::to_owned),
                    adapter_version: versions.adapter.to_string(),
                    mapper_version: versions.mapper.to_string(),
                    created_at: Utc::now(),
                },
                canonical_input: request.input.clone(),
                correlation_id: request.correlation_id,
                audited_launch_payload,
            };
            match send_host_command(
                &endpoint,
                &token,
                HostCommand::Launch(Box::new(launch_request)),
            )
            .await
            {
                Ok(response) => {
                    if let Some(expected) = host_instance_id
                        && response.host_instance_id.to_string() != expected
                    {
                        return Err(AgentRunPortError::Unavailable(
                            "process host identity did not match persisted reservation".to_string(),
                        ));
                    }
                    if let Some(error) = response.error {
                        return Err(AgentRunPortError::Unavailable(error));
                    }
                    self.apply_host_events(request, attempt, response.events)
                        .await?;
                }
                Err(error) => {
                    // The launch may have reached the host even when its ACK
                    // was lost.  Preserve the reservation and let the durable
                    // observer/reconciliation loop attach later; never spawn a
                    // replacement process from an uncertain acknowledgement.
                    let port = self.clone();
                    let request = request.clone();
                    let run_attempt_id = attempt.run_attempt_id;
                    let attempt = attempt.clone();
                    tokio::spawn(async move {
                        port.observe_process_host(request, attempt).await;
                    });
                    tracing::debug!(
                        run_attempt_id = %run_attempt_id,
                        %error,
                        "existing process-host launch response unavailable; preserving reservation"
                    );
                    return Ok(());
                }
            }
            let port = self.clone();
            let request = request.clone();
            let attempt = attempt.clone();
            tokio::spawn(async move {
                port.observe_process_host(request, attempt).await;
            });
            return Ok(());
        }

        let host_instance_id = Uuid::new_v4();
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
        AgentRunRecord::reserve_process_host(
            &self.db.pool,
            attempt.run_attempt_id,
            &requested_endpoint,
            &auth_token,
            host_instance_id,
            HOST_PROTOCOL_VERSION,
        )
        .await
        .map_err(|error| AgentRunPortError::Rejected(error.to_string()))?;
        let host_executable = match resolve_process_host_executable() {
            Ok(path) => path,
            Err(error) => {
                self.cleanup_failed_process_host_launch(attempt.run_attempt_id, None)
                    .await;
                return Err(error);
            }
        };
        let mut child = match Command::new(host_executable)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .spawn()
        {
            Ok(child) => child,
            Err(error) => {
                self.cleanup_failed_process_host_launch(attempt.run_attempt_id, None)
                    .await;
                return Err(AgentRunPortError::Unavailable(error.to_string()));
            }
        };
        let host_pid = match child.id() {
            Some(pid) => pid,
            None => {
                self.cleanup_failed_process_host_launch(attempt.run_attempt_id, Some(&mut child))
                    .await;
                return Err(AgentRunPortError::Unavailable(
                    "process host has no OS pid".to_string(),
                ));
            }
        };
        let mut child_stdin = match child.stdin.take() {
            Some(stdin) => stdin,
            None => {
                self.cleanup_failed_process_host_launch(attempt.run_attempt_id, Some(&mut child))
                    .await;
                return Err(AgentRunPortError::Unavailable(
                    "process host stdin is unavailable".to_string(),
                ));
            }
        };
        if let Err(error) = write_json_frame(
            &mut child_stdin,
            &HostBootstrap {
                protocol_version: HOST_PROTOCOL_VERSION,
                run_attempt_id: attempt.run_attempt_id,
                host_instance_id,
                auth_token: auth_token.clone(),
                requested_endpoint: requested_endpoint.clone(),
            },
        )
        .await
        {
            self.cleanup_failed_process_host_launch(attempt.run_attempt_id, Some(&mut child))
                .await;
            return Err(AgentRunPortError::Unavailable(error.to_string()));
        }
        drop(child_stdin);
        let mut child_stdout = match child.stdout.take() {
            Some(stdout) => stdout,
            None => {
                self.cleanup_failed_process_host_launch(attempt.run_attempt_id, Some(&mut child))
                    .await;
                return Err(AgentRunPortError::Unavailable(
                    "process host stdout is unavailable".to_string(),
                ));
            }
        };
        let ready: HostReady = match read_json_frame(&mut child_stdout).await {
            Ok(ready) => ready,
            Err(error) => {
                self.cleanup_failed_process_host_launch(attempt.run_attempt_id, Some(&mut child))
                    .await;
                return Err(AgentRunPortError::Unavailable(error.to_string()));
            }
        };
        if ready.protocol_version != HOST_PROTOCOL_VERSION
            || ready.host_instance_id != host_instance_id
            || ready.host_pid != host_pid
        {
            self.cleanup_failed_process_host_launch(attempt.run_attempt_id, Some(&mut child))
                .await;
            return Err(AgentRunPortError::Unavailable(
                "process host handshake did not match the reservation".to_string(),
            ));
        }

        if ready.endpoint != requested_endpoint {
            self.cleanup_failed_process_host_launch(attempt.run_attempt_id, Some(&mut child))
                .await;
            return Err(AgentRunPortError::Unavailable(
                "process host bound a different endpoint than reserved".to_string(),
            ));
        }
        if let Err(error) = AgentRunRecord::mark_process_host_attached(
            &self.db.pool,
            attempt.run_attempt_id,
            host_pid,
            ready.protocol_version,
            ready.start_identity.as_deref(),
        )
        .await
        {
            self.cleanup_failed_process_host_launch(attempt.run_attempt_id, Some(&mut child))
                .await;
            return Err(AgentRunPortError::Unavailable(error.to_string()));
        }

        let versions = provider.versions();
        let launch_request = HostLaunchRequest {
            run_attempt_id: attempt.run_attempt_id,
            provider,
            executor_config: launch.executor_config.clone(),
            intent: launch.intent,
            prompt: launch.prompt.clone(),
            provider_session: launch.provider_session.clone(),
            reset_to_message_id: launch.reset_to_message_id.clone(),
            selected_skills: launch.selected_skills.clone(),
            current_dir: launch.current_dir.clone(),
            env: HostExecutionEnv::from(&launch.env),
            audit_metadata: NativeAuditMetadata {
                session_id: request.session_id,
                agent_run_id: request.agent_run_id,
                turn_id: request.turn_id,
                run_attempt_id: attempt.run_attempt_id,
                run_attempt_number: attempt.attempt_number,
                provider_id: provider.id().to_string(),
                runtime_profile_id: request.runtime_profile_id.clone(),
                workspace_path: request.workspace.path.clone(),
                runtime_version: versions.runtime.map(str::to_owned),
                protocol_version: versions.protocol.map(str::to_owned),
                adapter_version: versions.adapter.to_string(),
                mapper_version: versions.mapper.to_string(),
                created_at: Utc::now(),
            },
            canonical_input: request.input.clone(),
            correlation_id: request.correlation_id,
            audited_launch_payload: match launch.audit_payload() {
                Ok(payload) => payload,
                Err(error) => {
                    self.cleanup_failed_process_host_launch(
                        attempt.run_attempt_id,
                        Some(&mut child),
                    )
                    .await;
                    return Err(AgentRunPortError::Unavailable(error.to_string()));
                }
            },
        };
        // Host bootstrapping can take time. Recheck just before sending the first
        // launch command to this fresh host. Reattachment never rechecks a Run
        // that may already be executing.
        let admission = async {
            let mut connection = self.db.pool.acquire().await?;
            AgentRunRecord::check_pending_launch_issue(&mut connection, attempt.run_attempt_id)
                .await
        }
        .await;
        if let Err(error) = admission {
            self.cleanup_failed_process_host_launch(attempt.run_attempt_id, Some(&mut child))
                .await;
            return Err(AgentRunPortError::Rejected(error.to_string()));
        }
        let response = send_host_command(
            &ready.endpoint,
            &auth_token,
            HostCommand::Launch(Box::new(launch_request)),
        )
        .await;
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                // The command may have reached the durable host even when its
                // response was lost. Preserve the reservation and reconnect
                // through the host event cursor instead of killing a provider
                // that may already be running.
                let run_attempt_id = attempt.run_attempt_id;
                let port = self.clone();
                let request = request.clone();
                let attempt = attempt.clone();
                tokio::spawn(async move {
                    port.observe_process_host(request, attempt).await;
                });
                tokio::spawn(async move {
                    if let Err(wait_error) = child.wait().await {
                        tracing::debug!(%wait_error, "process host reaper lost its child handle");
                    }
                });
                tracing::debug!(run_attempt_id = %run_attempt_id, %error, "process host launch response unavailable; preserving durable host attachment");
                return Ok(());
            }
        };
        if let Some(error) = response.error {
            self.cleanup_failed_process_host_launch(attempt.run_attempt_id, Some(&mut child))
                .await;
            return Err(AgentRunPortError::Unavailable(error));
        }
        self.apply_host_events(request, attempt, response.events)
            .await?;
        let port = self.clone();
        let request = request.clone();
        let attempt = attempt.clone();
        tokio::spawn(async move {
            port.observe_process_host(request, attempt).await;
        });
        tokio::spawn(async move {
            if let Err(error) = child.wait().await {
                tracing::debug!(%error, "process host reaper lost its child handle");
            }
        });
        Ok(())
    }

    async fn observe_process_host(
        &self,
        request: AgentRunRequestEnvelope,
        attempt: RunAttemptRequest,
    ) {
        if !self
            .observing_attempts
            .lock()
            .await
            .insert(attempt.run_attempt_id)
        {
            return;
        }
        self.observe_process_host_inner(&request, &attempt).await;
        self.observing_attempts
            .lock()
            .await
            .remove(&attempt.run_attempt_id);
    }

    async fn host_observation(
        &self,
        attempt: &RunAttemptRequest,
    ) -> Result<Option<HostObservation>, AgentRunPortError> {
        sqlx::query_as(
            "SELECT host_endpoint, host_token, host_instance_id, last_host_event_sequence,
                    a.status AS attempt_status, host_pid, pid, process_group_id, host_protocol_version,
                    host_start_identity FROM agent_process_registry p JOIN agent_run_attempts a ON a.id=p.run_attempt_id
                    WHERE p.run_attempt_id = ?
                      AND NOT EXISTS (SELECT 1 FROM agent_run_attempts later
                        WHERE later.agent_run_id=a.agent_run_id AND later.attempt_number>a.attempt_number)",
        )
        .bind(attempt.run_attempt_id)
        .fetch_optional(&self.db.pool)
        .await
        .map_err(port_database)
    }

    async fn observe_process_host_inner(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
    ) {
        let mut consecutive_failures = 0usize;
        let mut subscription = None;
        loop {
            let attachment = match self.host_observation(attempt).await {
                Ok(Some(row)) => row,
                Ok(None) => return,
                Err(error) => {
                    subscription = None;
                    tracing::warn!(%error, "cannot read process host cursor; retrying");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };
            if attachment.attempt_status.is_terminal() {
                return;
            }
            let (Some(endpoint), Some(token), Some(instance)) = (
                &attachment.host_endpoint,
                &attachment.host_token,
                &attachment.host_instance_id,
            ) else {
                return;
            };
            let after_sequence = match u64::try_from(attachment.last_host_event_sequence) {
                Ok(cursor) => cursor,
                Err(_) => {
                    tracing::error!("invalid persisted host cursor");
                    return;
                }
            };
            if let Err(error) = require_host_protocol(attachment.host_protocol_version) {
                tracing::error!(run_attempt_id = %attempt.run_attempt_id, %error, "cannot observe process host");
                return;
            }
            let response = async {
                if subscription.is_none() {
                    subscription =
                        Some(subscribe_host_events(endpoint, token, after_sequence).await?);
                }
                let response =
                    read_host_subscription(subscription.as_mut().expect("subscription created"))
                        .await?;
                if response.host_instance_id.to_string() != *instance {
                    return Err(crate::transport::TransportError::Protocol(
                        "host identity mismatch".into(),
                    ));
                }
                if let Some(error) = &response.error {
                    return Err(crate::transport::TransportError::Protocol(error.clone()));
                }
                Ok(response)
            }
            .await;
            match response {
                Ok(response) => {
                    consecutive_failures = 0;
                    let terminal = response.terminal;
                    if let Err(error) = self
                        .apply_host_events(request, attempt, response.events)
                        .await
                    {
                        // A failed DB transaction must replay from the durable
                        // cursor, never continue the stream past that batch.
                        subscription = None;
                        tracing::warn!(%error, "host batch projection failed; replaying");
                    } else if terminal {
                        subscription = None;
                        continue;
                    } else {
                        tokio::task::yield_now().await;
                        continue;
                    }
                }
                Err(error) => {
                    subscription = None;
                    consecutive_failures = consecutive_failures.saturating_add(1);
                    let _ = AgentRunRecord::mark_process_host_unreachable(
                        &self.db.pool,
                        attempt.run_attempt_id,
                    )
                    .await;
                    if consecutive_failures >= HOST_OBSERVER_FAILURE_THRESHOLD {
                        let recovered = if attachment.attempt_status == AgentRunStatus::Cancelling {
                            self.reconcile_cancel_after_host_failure(
                                request,
                                attempt,
                                &error.to_string(),
                            )
                            .await
                            .map(|()| true)
                        } else {
                            self.recover_dead_process_host(request, attempt).await
                        };
                        match recovered {
                            Ok(true) => return,
                            Ok(false) => {}
                            Err(error) => {
                                tracing::warn!(run_attempt_id = %attempt.run_attempt_id, %error, "host recovery pending")
                            }
                        }
                    }
                }
            }
            let delay = 1u64 << consecutive_failures.min(3);
            tokio::time::sleep(Duration::from_secs(delay)).await;
        }
    }

    async fn host_is_confirmed_absent(&self, host: &HostObservation) -> bool {
        let Some(pid) = host.host_pid.and_then(|value| u32::try_from(value).ok()) else {
            return false;
        };
        self.process_registry
            .observe_host(pid, host.host_start_identity.as_deref())
            .await
            .is_ok_and(|presence| presence == RegisteredProcessPresence::Exited)
    }

    async fn recover_dead_process_host(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
    ) -> Result<bool, AgentRunPortError> {
        let lock = self
            .cancellation_reconciliation_lock(attempt.run_attempt_id)
            .await;
        let _guard = lock.lock().await;
        self.recover_dead_process_host_locked(request, attempt)
            .await
    }

    // The observer and Cancel share the attempt lock. Re-read identity after
    // acquiring it, then replay only from the committed cursor.
    async fn recover_dead_process_host_locked(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
    ) -> Result<bool, AgentRunPortError> {
        let Some(host) = self.host_observation(attempt).await? else {
            return Ok(false);
        };
        match self
            .recover_dead_process_host_in(request, attempt, &host, &utils::assets::asset_dir())
            .await
        {
            Err(error @ AgentRunPortError::Rejected(_)) => {
                // Corrupt evidence cannot prove a stop. Only a separately known
                // process identity and confirmed absence permit finalization.
                if let Some(pid) = host.pid.and_then(|v| u32::try_from(v).ok())
                    && self
                        .provider_is_confirmed_absent(
                            pid,
                            host.process_group_id.and_then(|v| u32::try_from(v).ok()),
                        )
                        .await
                {
                    self.finish_stopped_attempt(
                        request,
                        attempt,
                        AgentRunStatus::AuditFailed,
                        format!("Host recovery failed; terminal evidence unavailable: {error}"),
                    )
                    .await?;
                    Ok(true)
                } else {
                    self.record_host_recovery_failure(request, attempt, &error.to_string())
                        .await?;
                    Ok(false)
                }
            }
            outcome => outcome,
        }
    }

    async fn recover_dead_process_host_in(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        host: &HostObservation,
        asset_root: &Path,
    ) -> Result<bool, AgentRunPortError> {
        if !self.host_is_confirmed_absent(host).await {
            return Ok(false);
        }
        let mut provider_pid = host.pid.and_then(|pid| u32::try_from(pid).ok());
        let mut provider_group = host
            .process_group_id
            .and_then(|pid| u32::try_from(pid).ok());
        require_host_protocol(host.host_protocol_version)?;
        let instance = host
            .host_instance_id
            .as_deref()
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or_else(|| AgentRunPortError::Unavailable("missing host replay identity".into()))?;
        let evidence_error = |error: crate::process_host::ProcessHostError| {
            if matches!(&error, crate::process_host::ProcessHostError::Io(e) if e.kind() != std::io::ErrorKind::NotFound)
            {
                AgentRunPortError::Unavailable(error.to_string())
            } else {
                AgentRunPortError::Rejected(format!("Host journal recovery: {error}"))
            }
        };
        let mut replay = HostJournalReplay::open(
            &asset_root
                .join("runtime/host-events")
                .join(format!("{}-{instance}.v1.jsonl", attempt.run_attempt_id)),
            attempt.run_attempt_id,
            instance,
            self.load_host_cursor(attempt).await?,
        )
        .await
        .map_err(evidence_error)?;
        let directory = asset_root.join(utils::native_audit::attempt_relative_dir(
            request.session_id,
            request.agent_run_id,
            attempt.run_attempt_id,
        ));
        if replay.last_sequence > 0 {
            replay
                .verify_audit(&directory, request.session_id, request.agent_run_id)
                .await
                .map_err(evidence_error)?;
        }
        let verified_terminal = replay.terminal.is_some();
        if let Some(started) = &replay.started {
            let HostEventPayload::Started {
                provider_pid: recorded,
                process_group_id: recorded_group,
                ..
            } = started.payload
            else {
                unreachable!()
            };
            if provider_pid.is_some_and(|persisted| persisted != recorded)
                || provider_group.is_some_and(|persisted| Some(persisted) != recorded_group)
            {
                return Err(AgentRunPortError::Unavailable(
                    "journal provider identity differs from registry".into(),
                ));
            }
            provider_pid = Some(recorded);
            provider_group = recorded_group;
        }
        // Death can occur between spawning a child and committing Started.
        // A journal without either a PID or a formal terminal proves no stop.
        let stopped = match provider_pid {
            Some(pid) => self.provider_is_confirmed_absent(pid, provider_group).await,
            None => verified_terminal,
        };
        if !stopped {
            // Make a started child observable/cancellable if server died
            // before receiving Started. Never publish a recovered terminal
            // fact while that child may still be running.
            if let Some(started) = &replay.started
                && self.load_host_cursor(attempt).await? == 0
            {
                self.apply_host_events(request, attempt, vec![started.clone()])
                    .await?;
            }
            return Err(AgentRunPortError::Unavailable(
                "provider exit is unconfirmed".into(),
            ));
        }
        if replay.incomplete_tail {
            tracing::warn!(run_attempt_id = %attempt.run_attempt_id, "discarding uncommitted final journal append; not claiming complete recovery");
        }
        loop {
            let page = replay
                .next_page()
                .await
                .map_err(|error| AgentRunPortError::Unavailable(error.to_string()))?;
            if page.is_empty() {
                break;
            }
            self.apply_host_events(request, attempt, page).await?;
        }
        if !verified_terminal {
            self.finish_stopped_attempt(request, attempt, AgentRunStatus::Crashed,
                "Host and provider stopped without a verified terminal record; exit code and exact exit time unavailable".into()).await?;
        }
        Ok(true)
    }

    /// A verified stop without a usable terminal frame has no new Host cursor.
    /// Commit its diagnostic, exit observation and lifecycle together. The same
    /// writer as a normal Host terminal applies any accepted cancellation.
    async fn finish_stopped_attempt(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        status: AgentRunStatus,
        reason: String,
    ) -> Result<(), AgentRunPortError> {
        let guard = self.event_write_lock.lock().await;
        let Some(host) = self.host_observation(attempt).await? else {
            return Ok(());
        };
        if host.attempt_status.is_terminal() {
            return Ok(());
        }
        let at = Utc::now();
        let kind = if status == AgentRunStatus::Crashed {
            AgentRuntimeErrorKind::ProcessCrashed
        } else {
            AgentRuntimeErrorKind::Unknown
        };
        let error =
            AgentRuntimeError::new(kind, reason).with_provider(Some(request.provider_id.as_str()));
        let events = [
            Self::staged_event(
                request,
                attempt,
                AgentEventPayload::Error { error },
                vec![],
                at,
                None,
            ),
            Self::staged_event(
                request,
                attempt,
                AgentEventPayload::LifecycleChanged { status },
                vec![],
                at,
                None,
            ),
        ];
        let committed = AgentEventRecord::append_and_project_host_batch(
            &self.db.pool,
            &events,
            &[],
            &[],
            attempt.run_attempt_id,
            host.last_host_event_sequence as u64,
            Some(&ProcessExit {
                code: None,
                observed_at: at,
                manifest: None,
            }),
        )
        .await
        .map_err(|error| AgentRunPortError::Unavailable(error.to_string()))?;
        drop(guard);
        for event in committed.publish(&self.db.pool) {
            self.event_senders.send(request.agent_run_id, event);
        }
        self.finish_host_projection(attempt, None).await
    }

    async fn record_host_recovery_failure(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        reason: &str,
    ) -> Result<(), AgentRunPortError> {
        // No host cursor advancement. A single durable diagnostic remains
        // visible; transient DB contention is not a permanent replay failure.
        let snapshot = self.query(request.agent_run_id).await?;
        if snapshot.state.projection_status == ProjectionStatus::ProjectionDegraded {
            return Ok(());
        }
        self.append_event(
            request,
            attempt,
            AgentEventPayload::ProjectionDegraded {
                reason: reason.into(),
            },
            Vec::new(),
            Utc::now(),
            None,
        )
        .await?;
        Ok(())
    }

    async fn provider_is_confirmed_absent(&self, pid: u32, process_group_id: Option<u32>) -> bool {
        self.process_registry
            .observe_provider(pid, process_group_id)
            .await
            .is_ok_and(|presence| presence == RegisteredProcessPresence::Exited)
    }

    async fn apply_host_events(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        events: Vec<crate::process_host::HostEvent>,
    ) -> Result<(), AgentRunPortError> {
        // Started and the successful pieces of a split replay are separate
        // commits. Release their facts even if a later write fails.
        let mut notices = Vec::new();
        let result = self
            .project_host_events(request, attempt, events, &mut notices)
            .await;
        db::domain_events::publish(&self.db.pool, notices);
        result
    }

    async fn project_host_events(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        events: Vec<crate::process_host::HostEvent>,
        notices: &mut Vec<db::domain_events::Event>,
    ) -> Result<(), AgentRunPortError> {
        let _guard = self.event_write_lock.lock().await;
        let cursor = self.load_host_cursor(attempt).await?;
        if events
            .iter()
            .any(|event| !crate::process_host::journal::identity(event, attempt.run_attempt_id))
        {
            return Err(AgentRunPortError::Rejected(
                "foreign attempt in host observations".into(),
            ));
        }
        let replayed_terminal = events.iter().find_map(|event| match &event.payload {
            HostEventPayload::Terminal { .. } if event.sequence <= cursor => Some(event.sequence),
            _ => None,
        });
        let events: Vec<_> = events
            .into_iter()
            .filter(|event| event.sequence > cursor)
            .collect();
        let Some(through_host_sequence) = events.last().map(|event| event.sequence) else {
            // The exit and cursor committed together. Repeat only local cleanup and ACK.
            drop(_guard);
            if let Some(sequence) = replayed_terminal {
                self.finish_host_projection(attempt, Some(sequence)).await?;
            }
            return Ok(());
        };
        if events
            .first()
            .is_some_and(|event| event.sequence != cursor + 1)
            || events
                .windows(2)
                .any(|pair| pair[0].sequence + 1 != pair[1].sequence)
        {
            return Err(AgentRunPortError::Rejected(
                "process host observations must be contiguous with the durable cursor".to_string(),
            ));
        }
        if self
            .host_observation(attempt)
            .await?
            .is_none_or(|host| host.attempt_status.is_terminal())
        {
            return Ok(());
        }
        let mut durable_events = Vec::new();
        let mut live_events = Vec::new();
        let mut host_groups = Vec::new();
        let mut observed_sessions = Vec::new();
        let mut terminal_ack = None;
        let mut exited_process = None;
        for event in events {
            let host_sequence = event.sequence;
            let durable_start = durable_events.len();
            let live_start = live_events.len();
            match event.payload {
                HostEventPayload::Started {
                    provider_pid,
                    process_group_id,
                    executable,
                    canonical_input_ref,
                    audit_manifest,
                } => {
                    NativeAuditStreamRecord::save(&self.db.pool, &audit_manifest)
                        .await
                        .map_err(port_database)?;
                    let started = AgentRunRecord::mark_process_started(
                        &self.db.pool,
                        attempt.run_attempt_id,
                        provider_pid,
                        process_group_id,
                        Some(&executable),
                        event.timestamp,
                    )
                    .await
                    .map_err(|error| AgentRunPortError::Unavailable(error.to_string()))?;
                    notices.extend(started.events);
                    let registered = RegisteredAgentProcess::new(
                        attempt.run_attempt_id,
                        Some(request.session_id),
                        Some(request.workspace.workspace_id),
                        Some(request.provider_id.clone()),
                        provider_pid,
                        process_group_id,
                        Some(executable),
                    );
                    self.process_registry
                        .register(registered)
                        .await
                        .map_err(|error| AgentRunPortError::Unavailable(error.to_string()))?;
                    durable_events.push(Self::staged_event(
                        request,
                        attempt,
                        AgentEventPayload::Message {
                            message: request.input.clone(),
                            final_output: false,
                        },
                        vec![canonical_input_ref],
                        request.created_at,
                        Some(Self::startup_input_event_id(request, attempt)),
                    ));
                    durable_events.push(Self::staged_event(
                        request,
                        attempt,
                        AgentEventPayload::LifecycleChanged {
                            status: AgentRunStatus::Running,
                        },
                        Vec::new(),
                        event.timestamp,
                        Some(event.event_id),
                    ));
                }
                HostEventPayload::Projected {
                    durable_events: projected,
                    live_events: live,
                    native_ref,
                } => {
                    live_events.extend(live);
                    for mut mapped in projected {
                        mapped.native_refs = vec![native_ref.clone()];
                        if let AgentEventPayload::SessionObserved { provider_session } =
                            &mapped.payload
                        {
                            observed_sessions.push(provider_session.clone());
                        }
                        // A provider turn result cannot establish process exit.
                        if !matches!(mapped.payload, AgentEventPayload::LifecycleChanged {status} if status.is_terminal())
                        {
                            durable_events.push(mapped);
                        }
                    }
                }
                HostEventPayload::Terminal {
                    mut status,
                    error,
                    error_event_id,
                    exit_code,
                    audit_manifest,
                } => {
                    use executors::runtime::NativeAuditIntegrityStatus;
                    // A failed wait or cleanup is reported as Crashed without
                    // an exit code. That alone does not establish process exit.
                    if status == AgentRunStatus::Crashed
                        && exit_code.is_none()
                        && let Some(host) = self.host_observation(attempt).await?
                        && let Some(pid) = host.pid.and_then(|v| u32::try_from(v).ok())
                        && !self
                            .provider_is_confirmed_absent(
                                pid,
                                host.process_group_id.and_then(|v| u32::try_from(v).ok()),
                            )
                            .await
                    {
                        return Err(AgentRunPortError::Unavailable(
                            "provider exit is unconfirmed".into(),
                        ));
                    }
                    let audit_failed = matches!(
                        audit_manifest.integrity_status,
                        NativeAuditIntegrityStatus::Corrupt
                            | NativeAuditIntegrityStatus::AuditFailed
                    );
                    if audit_failed {
                        status = AgentRunStatus::AuditFailed;
                    }
                    let error = error.or_else(|| {
                        (status == AgentRunStatus::AuditFailed).then(|| {
                            AgentRuntimeError::new(
                                AgentRuntimeErrorKind::Unknown,
                                "Host reported Native Audit failure",
                            )
                        })
                    });
                    if let Some(error) = error {
                        durable_events.push(Self::staged_event(
                            request,
                            attempt,
                            AgentEventPayload::Error { error },
                            vec![],
                            event.timestamp,
                            error_event_id,
                        ));
                    }
                    durable_events.push(Self::staged_event(
                        request,
                        attempt,
                        AgentEventPayload::LifecycleChanged { status },
                        vec![],
                        event.timestamp,
                        Some(event.event_id),
                    ));
                    exited_process = Some(ProcessExit {
                        code: exit_code,
                        observed_at: event.timestamp,
                        manifest: Some(audit_manifest),
                    });
                    terminal_ack = Some(event.sequence);
                }
            }
            host_groups.push((
                host_sequence,
                durable_events[durable_start..].to_vec(),
                live_events[live_start..].to_vec(),
            ));
        }

        let mut retry = 0u8;
        let inserted = loop {
            match AgentEventRecord::append_and_project_host_batch(
                &self.db.pool,
                &durable_events,
                &live_events,
                &observed_sessions,
                attempt.run_attempt_id,
                through_host_sequence,
                exited_process.as_ref(),
            )
            .await
            {
                Ok(committed) => {
                    notices.extend(committed.events);
                    break committed.value;
                }
                Err(error) if is_transient_sqlite_contention(&error) && retry < 1 => {
                    retry += 1;
                    tokio::time::sleep(Duration::from_millis(50 * u64::from(retry))).await;
                }
                Err(error) if is_transient_sqlite_contention(&error) => {
                    return Err(AgentRunPortError::Unavailable(format!(
                        "temporary SQLite contention while projecting host batch: {error}"
                    )));
                }
                Err(error) if is_non_retryable_projection_error(&error) => {
                    tracing::warn!(agent_run_id = %request.agent_run_id, %error, "host batch failed permanently; isolating the offending host observation");
                    let mut recovered = Vec::new();
                    let mut recovered_live = Vec::new();
                    for (host_sequence, group_events, group_live) in &host_groups {
                        match AgentEventRecord::append_and_project_host_batch(
                            &self.db.pool,
                            group_events,
                            group_live,
                            &group_events
                                .iter()
                                .filter_map(|event| match &event.payload {
                                    AgentEventPayload::SessionObserved { provider_session } => {
                                        Some(provider_session.clone())
                                    }
                                    _ => None,
                                })
                                .collect::<Vec<_>>(),
                            attempt.run_attempt_id,
                            *host_sequence,
                            exited_process
                                .as_ref()
                                .filter(|_| terminal_ack == Some(*host_sequence)),
                        )
                        .await
                        {
                            Ok(committed) => {
                                notices.extend(committed.events);
                                recovered.extend(committed.value);
                                recovered_live.extend(group_live.clone());
                            }
                            Err(group_error) if is_transient_sqlite_contention(&group_error) => {
                                return Err(AgentRunPortError::Unavailable(format!(
                                    "temporary SQLite contention while isolating host batch: {group_error}"
                                )));
                            }
                            Err(group_error)
                                if terminal_ack != Some(*host_sequence)
                                    && is_non_retryable_projection_error(&group_error) =>
                            {
                                AgentRunRecord::record_projection_failure_and_advance_cursor(
                                    &self.db.pool,
                                    request.agent_run_id,
                                    attempt.run_attempt_id,
                                    *host_sequence,
                                    "non_retryable_projection",
                                    &group_error.to_string(),
                                )
                                .await
                                .map_err(|record_error| {
                                    AgentRunPortError::Unavailable(format!(
                                        "failed to record isolated projection failure: {record_error}"
                                    ))
                                })?;
                                tracing::error!(
                                    agent_run_id = %request.agent_run_id,
                                    run_attempt_id = %attempt.run_attempt_id,
                                    host_event_sequence = *host_sequence,
                                    error = %group_error,
                                    "quarantined non-retryable host observation; Native Audit remains authoritative"
                                );
                            }
                            Err(group_error) => {
                                return Err(AgentRunPortError::Unavailable(format!(
                                    "database failure while isolating host batch; cursor was not advanced: {group_error}"
                                )));
                            }
                        }
                    }
                    live_events = recovered_live;
                    break recovered;
                }
                Err(error) => {
                    return Err(AgentRunPortError::Unavailable(format!(
                        "database failure while projecting host batch; cursor was not advanced: {error}"
                    )));
                }
            }
        };
        drop(_guard);

        let mut inserted_by_id: HashMap<Uuid, AgentEventEnvelope> = inserted
            .into_iter()
            .map(|event| (event.event_id, event))
            .collect();
        let mut live_by_id: HashMap<Uuid, AgentLiveEvent> = live_events
            .into_iter()
            .map(|event| (event.event_id, event))
            .collect();
        // Deliver only after the batch commit, but retain host/native ordering
        // between transient progress and durable semantic events.
        for (_, group_events, group_live) in &host_groups {
            for staged in group_events {
                let Some(event) = inserted_by_id.remove(&staged.event_id) else {
                    continue;
                };
                self.event_senders.send(request.agent_run_id, event);
            }
            for staged in group_live {
                if let Some(event) = live_by_id.remove(&staged.event_id) {
                    self.live_event_senders.send(request.agent_run_id, event);
                }
            }
        }
        debug_assert!(inserted_by_id.is_empty());
        debug_assert!(live_by_id.is_empty());

        if let Some(sequence) = terminal_ack {
            self.finish_host_projection(attempt, Some(sequence)).await?;
        }
        Ok(())
    }

    async fn finish_host_projection(
        &self,
        attempt: &RunAttemptRequest,
        terminal_ack: Option<u64>,
    ) -> Result<(), AgentRunPortError> {
        if let Err(error) = self
            .process_registry
            .remove_runtime(attempt.run_attempt_id)
            .await
        {
            tracing::warn!(run_attempt_id = %attempt.run_attempt_id, %error, "failed to remove exited process registry entry");
        }
        if let Some(sequence) = terminal_ack
            && let Some((endpoint, token)) = self.load_host_attachment(attempt).await?
        {
            let _ = send_host_command(
                &endpoint,
                &token,
                HostCommand::AckTerminal {
                    through_sequence: sequence,
                },
            )
            .await;
        }
        // This also runs on terminal journal replay after the canonical batch
        // already committed. Subscribers never race a still-running registry.
        {
            let settled: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_process_registry p JOIN agent_run_attempts a ON a.id=p.run_attempt_id JOIN agent_run_state s ON s.agent_run_id=a.agent_run_id WHERE p.run_attempt_id=? AND s.last_run_attempt_id=a.id AND s.projection_status='current' AND a.projection_status='current' AND NOT EXISTS(SELECT 1 FROM agent_run_attempts later WHERE later.agent_run_id=a.agent_run_id AND later.attempt_number>a.attempt_number) AND ((p.registry_status='exited' AND p.observed_exited_at IS NOT NULL) OR (p.registry_status='reserved' AND p.pid IS NULL)))")
                .bind(attempt.run_attempt_id).fetch_one(&self.db.pool).await.map_err(port_database)?;
            if settled
                && let Some(run) = AgentRunRecord::find(&self.db.pool, attempt.agent_run_id)
                    .await
                    .map_err(port_database)?
                && run.status.is_terminal()
                && run.projection_status == ProjectionStatus::Current
            {
                let _ = self.terminal_event_sender.send(AgentRunTerminalEvent {
                    agent_run_id: run.id,
                    session_id: run.session_id,
                    status: run.status,
                });
            }
        }
        Ok(())
    }

    async fn load_host_attachment(
        &self,
        attempt: &RunAttemptRequest,
    ) -> Result<Option<(String, String)>, AgentRunPortError> {
        let row: Option<(String,String,Option<i64>)> = sqlx::query_as(
            "SELECT host_endpoint, host_token, host_protocol_version FROM agent_process_registry WHERE run_attempt_id = ? AND host_endpoint IS NOT NULL AND host_token IS NOT NULL",
        )
        .bind(attempt.run_attempt_id)
        .fetch_optional(&self.db.pool)
        .await
        .map_err(port_database)?;
        let Some((endpoint, token, protocol)) = row else {
            return Ok(None);
        };
        require_host_protocol(protocol)?;
        Ok(Some((endpoint, token)))
    }

    async fn load_host_cursor(
        &self,
        attempt: &RunAttemptRequest,
    ) -> Result<u64, AgentRunPortError> {
        let cursor: Option<i64> = sqlx::query_scalar(
            "SELECT last_host_event_sequence FROM agent_process_registry WHERE run_attempt_id = ?",
        )
        .bind(attempt.run_attempt_id)
        .fetch_optional(&self.db.pool)
        .await
        .map_err(port_database)?;
        Ok(cursor
            .and_then(|value| u64::try_from(value).ok())
            .unwrap_or_default())
    }

    async fn start_attempt(
        &self,
        request: AgentRunRequestEnvelope,
        attempt: RunAttemptRequest,
        workspace: Workspace,
    ) {
        {
            let mut launching = self.launching_attempts.lock().await;
            if !launching.insert(attempt.run_attempt_id) {
                return;
            }
        }
        let run_attempt_id = attempt.run_attempt_id;
        self.start_attempt_reserved(request, attempt, workspace)
            .await;
        self.launching_attempts.lock().await.remove(&run_attempt_id);
    }

    async fn start_attempt_reserved(
        &self,
        request: AgentRunRequestEnvelope,
        attempt: RunAttemptRequest,
        workspace: Workspace,
    ) {
        if self
            .children
            .read()
            .await
            .contains_key(&attempt.run_attempt_id)
        {
            return;
        }
        match self.prepare_starting(&request, &attempt).await {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                tracing::error!(agent_run_id=%request.agent_run_id, run_attempt_id=%attempt.run_attempt_id,
                    %error, "accepted attempt awaits durable reconciliation; no new provider launch attempted");
                return;
            }
        }

        let provider = match self.provider(&request.provider_id) {
            Ok(provider) => provider,
            Err(error) => {
                self.terminalize_failure(
                    &request,
                    &attempt,
                    AgentRunStatus::Failed,
                    AgentRuntimeError::new(AgentRuntimeErrorKind::StartupFailed, error.to_string()),
                )
                .await;
                return;
            }
        };
        let launch = async {
            let launch_attempt = launch_attempt_with_admitted_mode(&self.db.pool, &attempt).await?;
            let launch = self
                .prepare_launch(&request, &launch_attempt, &workspace, provider)
                .await?;
            services::services::file::FileService::new(self.db.pool.clone())
                .copy_workspace_files(&launch.env.repo_context.workspace_root, workspace.id)
                .await
                .map_err(|error| {
                    AgentRunPortError::Rejected(format!("Attachment placement failed: {error}"))
                })?;
            Ok::<_, AgentRunPortError>(launch)
        }
        .await;
        let launch = match launch {
            Ok(launch) => launch,
            Err(error) => {
                self.terminalize_failure(
                    &request,
                    &attempt,
                    AgentRunStatus::Failed,
                    AgentRuntimeError::new(AgentRuntimeErrorKind::StartupFailed, error.to_string())
                        .with_provider(Some(provider.id())),
                )
                .await;
                return;
            }
        };

        if let Err(error) = self
            .launch_process_host(&request, &attempt, provider, &launch)
            .await
        {
            // Another delivery/host may have acquired the durable fence while
            // this launch was preparing. Its provider outcome is uncertain.
            match self.load_host_attachment(&attempt).await {
                Ok(Some(_)) => {
                    let port = self.clone();
                    tokio::spawn(async move {
                        port.observe_process_host(request, attempt).await;
                    });
                    return;
                }
                Err(read_error) => {
                    tracing::error!(run_attempt_id=%attempt.run_attempt_id, %read_error,
                        "launch outcome unavailable; preserving reservation for reconciliation");
                    return;
                }
                Ok(None) => {}
            }
            self.terminalize_failure(
                &request,
                &attempt,
                if matches!(error, AgentRunPortError::Unavailable(_)) {
                    AgentRunStatus::AuditFailed
                } else {
                    AgentRunStatus::Failed
                },
                AgentRuntimeError::new(AgentRuntimeErrorKind::StartupFailed, error.to_string())
                    .with_provider(Some(provider.id())),
            )
            .await;
        }
    }

    /// Only the complete absence of a host reservation proves no provider could
    /// have launched. In particular NULL pid alone is never launch evidence.
    async fn confirmed_prelaunch(
        &self,
        attempt: &RunAttemptRequest,
    ) -> Result<bool, AgentRunPortError> {
        let absent: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agent_process_registry p WHERE p.run_attempt_id=? \
             AND p.registry_status='reserved' AND p.host_endpoint IS NULL AND p.host_token IS NULL \
             AND p.host_instance_id IS NULL AND p.host_pid IS NULL AND p.pid IS NULL \
             AND p.process_group_id IS NULL AND p.process_started_at IS NULL AND p.last_host_event_sequence=0 \
             AND NOT EXISTS(SELECT 1 FROM native_audit_streams n WHERE n.run_attempt_id=p.run_attempt_id))")
            .bind(attempt.run_attempt_id).fetch_one(&self.db.pool).await.map_err(port_database)?;
        Ok(absent
            && !self
                .children
                .read()
                .await
                .contains_key(&attempt.run_attempt_id))
    }

    /// Called under the Run command lock. Each consumed write is durable before Starting;
    /// a restart cannot reset the budget, and a failed terminal write is retried
    /// from that same receipt until DB recovery. No provider is launched here.
    async fn prepare_starting(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
    ) -> Result<bool, AgentRunPortError> {
        let state = self.query(request.agent_run_id).await?.state;
        let (failure_pending, not_started): (bool, bool) = sqlx::query_as(
            "SELECT starting_failure_pending,registry_status='not_started' FROM agent_process_registry WHERE run_attempt_id=?",
        )
        .bind(attempt.run_attempt_id)
        .fetch_one(&self.db.pool)
        .await
        .map_err(port_database)?;
        if state.last_run_attempt_number >= attempt.attempt_number
            && !matches!(
                state.status,
                AgentRunStatus::Pending | AgentRunStatus::Starting
            )
            && !(state.status == AgentRunStatus::Failed && failure_pending)
        {
            return Ok(false);
        }
        // Terminal projection releases an unstarted reservation atomically.
        // Its bounded-failure diagnostic may still need replay after a crash.
        if not_started && failure_pending {
            return self.finish_starting_failure(request, attempt).await;
        }
        if !self.confirmed_prelaunch(attempt).await? {
            // A host reservation may have accepted Launch with its ACK lost.
            // Startup/host observation owns recovery; never replacement-spawn.
            if self.load_host_attachment(attempt).await?.is_some() {
                self.attach_process_host(attempt.run_attempt_id).await?;
            }
            return Ok(false);
        }
        let starting_id = starting_event_id(attempt.run_attempt_id);
        let saved: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_events WHERE event_id=?)")
                .bind(starting_id)
                .fetch_one(&self.db.pool)
                .await
                .map_err(port_database)?;
        if saved {
            // Validate the complete stored event, not just the deterministic ID.
            self.record_starting(request, attempt).await?;
            return Ok(true);
        }
        let consumed: Option<i64> = sqlx::query_scalar(
            "UPDATE agent_process_registry SET starting_write_attempts=starting_write_attempts+1 \
             WHERE run_attempt_id=? AND launch_requested=1 AND starting_failure_pending=0 AND starting_write_attempts<? \
             RETURNING starting_write_attempts",
        )
        .bind(attempt.run_attempt_id)
        .bind(STARTING_WRITE_LIMIT)
        .fetch_optional(&self.db.pool)
        .await
        .map_err(port_database)?;
        let count = match consumed {
            Some(count) => count,
            None => {
                let count: i64 = sqlx::query_scalar("SELECT starting_write_attempts FROM agent_process_registry WHERE run_attempt_id=?")
                    .bind(attempt.run_attempt_id).fetch_one(&self.db.pool).await.map_err(port_database)?;
                if count < STARTING_WRITE_LIMIT {
                    return Ok(false);
                } // setup-only reservation
                count
            }
        };
        if consumed.is_some() {
            match self.record_starting(request, attempt).await {
                Ok(()) => return Ok(true),
                Err(error) => {
                    tracing::error!(agent_run_id=%request.agent_run_id, run_attempt_id=%attempt.run_attempt_id,
                        count, %error, "Starting write failed; provider was not launched");
                    if count < STARTING_WRITE_LIMIT {
                        return Ok(false);
                    }
                }
            }
        }
        // Atomically fence a late concurrent Starting/host reservation before
        // writing terminal facts. A third consumed ticket alone cannot prove
        // another supervisor has finished its in-flight Starting transaction.
        let fenced = sqlx::query(
            "UPDATE agent_process_registry SET starting_failure_pending=1 \
             WHERE run_attempt_id=? AND registry_status='reserved' \
             AND host_endpoint IS NULL AND host_token IS NULL AND host_instance_id IS NULL \
             AND host_pid IS NULL AND pid IS NULL AND process_group_id IS NULL \
             AND process_started_at IS NULL AND last_host_event_sequence=0 \
             AND NOT EXISTS(SELECT 1 FROM native_audit_streams WHERE run_attempt_id=agent_process_registry.run_attempt_id) \
             AND NOT EXISTS(SELECT 1 FROM agent_events WHERE event_id=?)")
            .bind(attempt.run_attempt_id).bind(starting_id)
            .execute(&self.db.pool).await.map_err(port_database)?;
        if fenced.rows_affected() == 0 {
            return Ok(false);
        }
        self.finish_starting_failure(request, attempt).await
    }

    async fn finish_starting_failure(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
    ) -> Result<bool, AgentRunPortError> {
        // Persist the terminal lifecycle first: a new retry attempt must not
        // inherit its predecessor's terminal status through an Error event.
        // Keep the receipt until the diagnostic event is also durable.
        let terminal_id =
            Uuid::from_u128(attempt.run_attempt_id.as_u128() ^ 0xa2c14fdca86b4564a4892cc851df03b1);
        let saved: Option<Json<AgentEventEnvelope>> =
            sqlx::query_scalar("SELECT event_envelope FROM agent_events WHERE event_id=?")
                .bind(terminal_id)
                .fetch_optional(&self.db.pool)
                .await
                .map_err(port_database)?;
        let timestamp = saved.map(|event| event.timestamp).unwrap_or_else(Utc::now);
        self.append_event(
            request,
            attempt,
            AgentEventPayload::LifecycleChanged {
                status: AgentRunStatus::Failed,
            },
            vec![],
            timestamp,
            Some(terminal_id),
        )
        .await?;
        let failure_id =
            Uuid::from_u128(attempt.run_attempt_id.as_u128() ^ 0xa1c14fdca86b4564a4892cc851df03b1);
        self.append_event(request, attempt, AgentEventPayload::Error {
            error: AgentRuntimeError::new(AgentRuntimeErrorKind::StartupFailed,
                "Starting could not be durably saved within the bounded launch budget; provider was not launched")
        }, vec![], timestamp, Some(failure_id)).await?;
        sqlx::query("UPDATE agent_process_registry SET launch_requested=0, starting_failure_pending=0 WHERE run_attempt_id=? AND registry_status='not_started'")
            .bind(attempt.run_attempt_id)
            .execute(&self.db.pool)
            .await
            .map_err(port_database)?;
        Ok(false)
    }

    /// Small repair loop for explicit launch receipts only, not a scheduler.
    /// Gated reservations and uncertain host launches are deliberately excluded.
    pub(crate) fn spawn_prelaunch_reconciliation(
        &self,
        shutdown: tokio_util::sync::CancellationToken,
    ) {
        let port = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = interval.tick() => {}
                }
                if let Err(error) = port.reconcile_prelaunch().await {
                    tracing::error!(%error, "prelaunch reconciliation unavailable; accepted identities retained");
                }
            }
        });
    }

    async fn reconcile_prelaunch(&self) -> Result<(), AgentRunPortError> {
        let runs: Vec<Uuid> = sqlx::query_scalar(
            "SELECT a.agent_run_id FROM agent_process_registry p \
             JOIN agent_run_attempts a ON a.id=p.run_attempt_id \
             JOIN agent_runs r ON r.id=a.agent_run_id \
             JOIN workspaces w ON w.id=r.workspace_id \
             WHERE (COALESCE(json_extract(w.execution_owner,'$.kind'),'')!='openwiki_sync' OR p.starting_failure_pending=1) \
             AND ((p.launch_requested=1 AND p.registry_status='reserved') \
             OR (p.registry_status='not_started' AND p.starting_failure_pending=1)) AND p.host_endpoint IS NULL \
             AND NOT EXISTS(SELECT 1 FROM agent_run_attempts newer WHERE newer.agent_run_id=a.agent_run_id AND newer.attempt_number>a.attempt_number) \
             AND (a.status IN ('pending','starting') OR (a.status='failed' AND p.starting_failure_pending=1))")
            .fetch_all(&self.db.pool).await.map_err(port_database)?;
        for run in runs {
            let result: Result<(), AgentRunPortError> = async {
                let _guard = self.command_locks.get(run).await.lock_owned().await;
                let (request, attempt) = self.load_request(run).await?;
                // Repair failure persistence before environment setup: exhaustion
                // must converge even if that workspace was subsequently removed.
                if !self.prepare_starting(&request, &attempt).await? {
                    return Ok(());
                }
                let workspace = self.validate_workspace(&request).await?;
                self.start_attempt(request, attempt, workspace).await;
                Ok(())
            }
            .await;
            if let Err(error) = result {
                tracing::error!(agent_run_id=%run, %error, "accepted prelaunch receipt awaits recovery");
                // Keep other accepted receipts making progress. The failed one
                // remains durable and is revisited by the next observation pass.
            }
        }
        Ok(())
    }

    async fn record_starting(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
    ) -> Result<(), AgentRunPortError> {
        let id = starting_event_id(attempt.run_attempt_id);
        // Preserve the original observation time on same-attempt redelivery.
        // The control/launch lock serialises this read with another launch.
        let saved: Option<Json<AgentEventEnvelope>> =
            sqlx::query_scalar("SELECT event_envelope FROM agent_events WHERE event_id=?")
                .bind(id)
                .fetch_optional(&self.db.pool)
                .await
                .map_err(port_database)?;
        let timestamp = saved.map(|e| e.timestamp).unwrap_or_else(Utc::now);
        self.append_event(
            request,
            attempt,
            AgentEventPayload::LifecycleChanged {
                status: AgentRunStatus::Starting,
            },
            Vec::new(),
            timestamp,
            Some(id),
        )
        .await
    }

    async fn validate_durable_command(
        &self,
        command: &AgentRunPortCommandEnvelope,
    ) -> Result<(), AgentRunPortError> {
        let stored: Option<Json<AgentRunPortCommandEnvelope>> = sqlx::query_scalar(
            r#"
            SELECT command_envelope FROM agent_run_commands
            WHERE command_id = ? AND idempotency_key = ?
            "#,
        )
        .bind(command.command_id)
        .bind(&command.idempotency_key)
        .fetch_optional(&self.db.pool)
        .await
        .map_err(port_database)?;
        match stored {
            Some(stored) if stored.0 == *command => Ok(()),
            Some(_) => Err(AgentRunPortError::Rejected(
                "durable AgentRun command payload does not match delivery".to_string(),
            )),
            None => Err(AgentRunPortError::Rejected(
                "control command is not present in a durable command store".to_string(),
            )),
        }
    }

    async fn record_user_message(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        command: &AgentRunPortCommandEnvelope,
        content: &str,
    ) -> Result<(), AgentRunPortError> {
        self.append_event(
            request,
            attempt,
            AgentEventPayload::Message {
                message: CanonicalMessage {
                    message_id: command.command_id,
                    role: AgentRuntimeMessageRole::User,
                    content: content.to_owned(),
                },
                final_output: false,
            },
            Vec::new(),
            command.created_at,
            Some(command.command_id),
        )
        .await
    }

    async fn write_attached_control(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        command: &AgentRunPortCommandEnvelope,
        control: DirectControl,
    ) -> Result<(), AgentRunPortError> {
        let bytes = encode_control(
            self.provider(&request.provider_id)?,
            &attempt.capability_snapshot,
            control.clone(),
        )
        .map_err(|error| AgentRunPortError::Rejected(error.to_string()))?;
        if let AgentRunPortCommand::SubmitInput { content, .. } = &command.command {
            self.record_user_message(request, attempt, command, content)
                .await?;
        }
        let (endpoint, token) = self.load_host_attachment(attempt).await?.ok_or_else(|| {
            AgentRunPortError::Unavailable(
                "AgentRun process host attachment is not persisted".into(),
            )
        })?;
        let response = send_host_command(
            &endpoint,
            &token,
            HostCommand::Control {
                bytes,
                control: Some(control),
                cancel: false,
                after_sequence: self.load_host_cursor(attempt).await?,
            },
        )
        .await
        .map_err(|error| AgentRunPortError::Unavailable(error.to_string()))?;

        // SubmitInput only hands the answer to the host waiter. The journal
        // reports the native write outcome, including after reconnect. Steer
        // still needs its successful message recorded ahead of the terminal.
        let result = match (response.error, &command.command) {
            (Some(error), _) => Err(AgentRunPortError::Unavailable(error)),
            (None, AgentRunPortCommand::Steer { content }) => {
                self.record_user_message(request, attempt, command, content)
                    .await
            }
            _ => Ok(()),
        };
        let projected = self
            .apply_host_events(request, attempt, response.events)
            .await;
        result?;
        projected
    }

    async fn cancel_attached_attempt(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
    ) -> Result<(), AgentRunPortError> {
        let provider = self.provider(&request.provider_id)?;
        let control = encode_control(
            provider,
            &attempt.capability_snapshot,
            DirectControl::Cancel,
        )
        .map_err(|error| AgentRunPortError::Rejected(error.to_string()))?;
        if let Some((endpoint, token)) = self.load_host_attachment(attempt).await? {
            let after_sequence = self.load_host_cursor(attempt).await?;
            let response = send_host_command(
                &endpoint,
                &token,
                HostCommand::Control {
                    bytes: control,
                    control: Some(DirectControl::Cancel),
                    cancel: true,
                    after_sequence,
                },
            )
            .await;
            let reason = match response {
                Ok(reply) => {
                    self.apply_host_events(request, attempt, reply.events)
                        .await?;
                    if let Some(status) = self.terminal_status(attempt).await? {
                        return cancellation_terminal_result(status);
                    }
                    reply.error.unwrap_or_else(|| {
                        "Host acknowledged cancellation without a terminal event".into()
                    })
                }
                Err(error) => error.to_string(),
            };
            return self
                .reconcile_cancel_after_host_failure(request, attempt, &reason)
                .await;
        }
        // No usable attachment is not proof that the process stopped.
        Err(AgentRunPortError::Unavailable(
            "Cannot confirm cancellation without a process host attachment".into(),
        ))
    }

    async fn terminal_status(
        &self,
        attempt: &RunAttemptRequest,
    ) -> Result<Option<AgentRunStatus>, AgentRunPortError> {
        let status = self
            .host_observation(attempt)
            .await?
            .ok_or(AgentRunPortError::NotFound(attempt.run_attempt_id))?
            .attempt_status;
        Ok(status.is_terminal().then_some(status))
    }

    // A live Host can still flush its final page after process cleanup.
    // Transport loss allows fallback, but projection errors must be retried
    // from the durable cursor, never converted into substitute terminals.
    async fn drain_stopped_host(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
    ) -> Result<Option<AgentRunStatus>, AgentRunPortError> {
        let Some((endpoint, token)) = self.load_host_attachment(attempt).await? else {
            return Ok(None);
        };
        let deadline = tokio::time::Instant::now() + CANCEL_HOST_REPLAY_DEADLINE;
        loop {
            let after_sequence = self.load_host_cursor(attempt).await?;
            if let Ok(reply) =
                send_host_command(&endpoint, &token, HostCommand::Attach { after_sequence }).await
            {
                let progress = !reply.events.is_empty();
                self.apply_host_events(request, attempt, reply.events)
                    .await?;
                if let Some(status) = self.terminal_status(attempt).await? {
                    return Ok(Some(status));
                }
                if progress {
                    continue;
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return self.terminal_status(attempt).await;
            }
            tokio::time::sleep(CANCEL_HOST_REPLAY_INTERVAL).await;
        }
    }

    async fn prepare_cancellation_cleanup(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
    ) -> Result<CancellationCleanupPreparation, AgentRunPortError> {
        let persisted: Option<PersistedCancellationProcess> = sqlx::query_as(
            r#"
                SELECT registry_status, pid, process_group_id, executable
                FROM agent_process_registry
                WHERE run_attempt_id = ?
                "#,
        )
        .bind(attempt.run_attempt_id)
        .fetch_optional(&self.db.pool)
        .await
        .map_err(port_database)?;
        let Some((status, pid, process_group_id, executable)) = persisted else {
            return Ok(CancellationCleanupPreparation::ProcessAbsenceUnconfirmed);
        };
        if status == "exited" {
            let _ = self
                .process_registry
                .remove_runtime(attempt.run_attempt_id)
                .await;
            return Ok(CancellationCleanupPreparation::ProcessAlreadyExited);
        }
        if self
            .process_registry
            .query_runtime(attempt.run_attempt_id)
            .await
            .map_err(|error| AgentRunPortError::Unavailable(error.to_string()))?
            .is_some()
        {
            return Ok(CancellationCleanupPreparation::OwnedProcessRegistered);
        }
        let Some(pid) = pid else {
            return Ok(CancellationCleanupPreparation::ProcessAbsenceUnconfirmed);
        };
        let pid = u32::try_from(pid).map_err(|error| {
            AgentRunPortError::Unavailable(format!("persisted provider pid is invalid: {error}"))
        })?;
        let process_group_id =
            process_group_id
                .map(u32::try_from)
                .transpose()
                .map_err(|error| {
                    AgentRunPortError::Unavailable(format!(
                        "persisted provider process group is invalid: {error}"
                    ))
                })?;
        self.process_registry
            .register(RegisteredAgentProcess::new(
                attempt.run_attempt_id,
                Some(request.session_id),
                Some(request.workspace.workspace_id),
                Some(request.provider_id.clone()),
                pid,
                process_group_id,
                executable,
            ))
            .await
            .map_err(|error| AgentRunPortError::Unavailable(error.to_string()))?;
        Ok(CancellationCleanupPreparation::OwnedProcessRegistered)
    }

    // Process cleanup determines the fallback, never the result of a
    // question. A missing registry entry can still have a valid Started
    // record and later committed observations on disk.
    async fn cleanup_cancelled_process(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
    ) -> Result<(), String> {
        let preparation = self
            .prepare_cancellation_cleanup(request, attempt)
            .await
            .map_err(|error| format!("cleanup preparation failed: {error}"))?;
        let report = match preparation {
            CancellationCleanupPreparation::ProcessAlreadyExited => return Ok(()),
            CancellationCleanupPreparation::OwnedProcessRegistered => {
                let report = self
                    .process_registry
                    .cleanup_runtime(attempt.run_attempt_id)
                    .await
                    .map_err(|error| format!("registry cleanup failed: {error}"))?;
                if report.confirms_runtime_absent() {
                    return Ok(());
                }
                Some(report)
            }
            CancellationCleanupPreparation::ProcessAbsenceUnconfirmed => None,
        };
        Err(format!(
            "owned process cleanup did not confirm exit ({preparation:?}, report={report:?})"
        ))
    }

    async fn reconcile_cancel_after_host_failure(
        &self,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        host_error: &str,
    ) -> Result<(), AgentRunPortError> {
        let lock = self
            .cancellation_reconciliation_lock(attempt.run_attempt_id)
            .await;
        let _guard = lock.lock().await;
        if let Some(status) = self.terminal_status(attempt).await? {
            return cancellation_terminal_result(status);
        }
        let cleanup = self.cleanup_cancelled_process(request, attempt).await;
        let host = self
            .host_observation(attempt)
            .await?
            .ok_or(AgentRunPortError::NotFound(attempt.run_attempt_id))?;
        if cleanup.is_ok()
            && !self.host_is_confirmed_absent(&host).await
            && let Some(status) = self.drain_stopped_host(request, attempt).await?
        {
            return cancellation_terminal_result(status);
        }
        // The Host may have stopped during cleanup. Recover durable question
        // results before closing the attempt, even on a lost control reply.
        if !self
            .recover_dead_process_host_locked(request, attempt)
            .await?
        {
            cleanup.map_err(AgentRunPortError::Unavailable)?;
            self.finish_stopped_attempt(request, attempt, AgentRunStatus::AuditFailed,
                format!("Provider stopped after Host failure ({host_error}); terminal audit, exit code and exact exit time unavailable")).await?;
        }
        cancellation_terminal_result(
            self.terminal_status(attempt)
                .await?
                .ok_or_else(|| AgentRunPortError::Unavailable("Cancellation pending".into()))?,
        )
    }

    async fn cancellation_reconciliation_lock(&self, run_attempt_id: Uuid) -> Arc<Mutex<()>> {
        self.cancellation_reconciliation_locks
            .get(run_attempt_id)
            .await
    }
}

#[derive(Clone, Default)]
struct RunLocks(Arc<Mutex<HashMap<Uuid, Weak<Mutex<()>>>>>);

impl RunLocks {
    async fn get(&self, id: Uuid) -> Arc<Mutex<()>> {
        let mut locks = self.0.lock().await;
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(&id).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(Mutex::new(()));
        locks.insert(id, Arc::downgrade(&lock));
        lock
    }
}

fn cancellation_terminal_result(status: AgentRunStatus) -> Result<(), AgentRunPortError> {
    if status == AgentRunStatus::Cancelled {
        Ok(())
    } else {
        Err(AgentRunPortError::Unavailable(format!(
            "cancellation converged to terminal status {status:?}"
        )))
    }
}

fn starting_event_id(attempt_id: Uuid) -> Uuid {
    Uuid::from_u128(attempt_id.as_u128() ^ 0x54c14fdca86b4564a4892cc851df03b1)
}

#[async_trait]
impl AgentRunPort for LocalAgentRunPort {
    async fn create(
        &self,
        request: AgentRunRequestEnvelope,
        attempt: RunAttemptRequest,
    ) -> Result<Uuid, AgentRunPortError> {
        let agent_run_id = self.reserve_with_launch(request, attempt, true).await?;
        // Never turn an accepted identity into an apparent admission rejection.
        // The durable launch receipt is retried by prelaunch reconciliation.
        if let Err(error) = self.launch_reserved(agent_run_id).await {
            tracing::error!(%agent_run_id, %error, "accepted launch awaits reconciliation");
        }
        // Identity acceptance is the create acknowledgement. Launch/audit
        // failures are canonical terminal facts observed through query/subscribe.
        Ok(agent_run_id)
    }

    async fn query(&self, agent_run_id: Uuid) -> Result<AgentRunPortSnapshot, AgentRunPortError> {
        let state: Option<Json<executors::runtime::RunState>> =
            sqlx::query_scalar("SELECT state_json FROM agent_run_state WHERE agent_run_id = ?")
                .bind(agent_run_id)
                .fetch_optional(&self.db.pool)
                .await
                .map_err(port_database)?;
        state
            .map(|state| AgentRunPortSnapshot {
                agent_run_id,
                state: state.0,
            })
            .ok_or(AgentRunPortError::NotFound(agent_run_id))
    }

    async fn control(
        &self,
        command: AgentRunPortCommandEnvelope,
        admitted_attempt: Option<Uuid>,
    ) -> Result<(), AgentRunPortError> {
        command
            .validate_current()
            .map_err(|error| AgentRunPortError::Rejected(error.to_string()))?;
        self.validate_durable_command(&command).await?;
        if !matches!(&command.command, AgentRunPortCommand::Cancel { .. }) {
            let (request, _) = self.load_request(command.agent_run_id).await?;
            let workspace = Workspace::find_by_id(&self.db.pool, request.workspace.workspace_id)
                .await
                .map_err(port_database)?
                .ok_or(AgentRunPortError::NotFound(request.workspace.workspace_id))?;
            let integration_instruction =
                matches!(&command.command, AgentRunPortCommand::Steer { .. })
                    && db::models::integration::IntegrationRun::allows_instruction(
                        &self.db.pool,
                        workspace.id,
                        request.session_id,
                        command.agent_run_id,
                    )
                    .await
                    .map_err(port_database)?;
            if workspace.is_execution_only() {
                let wiki_control = services::services::workspace_usage::allows_wiki_control(
                    &self.db.pool,
                    &workspace,
                    &request,
                    &command.command,
                )
                .await
                .map_err(|error| AgentRunPortError::Rejected(error.to_string()))?;
                if !wiki_control
                    && !matches!(
                        &command.command,
                        AgentRunPortCommand::Create { .. }
                            | AgentRunPortCommand::SubmitInput { .. }
                            | AgentRunPortCommand::ResolveApproval { .. }
                    )
                {
                    return Err(AgentRunPortError::Rejected("Workspace is reserved for an execution; use its supported instructions, responses or Stop controls".into()));
                }
                services::services::workspace_usage::validate_agent_owner(
                    &self.db.pool,
                    &workspace,
                    &request,
                    true,
                )
                .await
                .map_err(|error| AgentRunPortError::Rejected(error.to_string()))?;
            }
            if let Some(owner) = db::models::integration::workspace_owner(
                &self.db.pool,
                request.workspace.workspace_id,
            )
            .await
            .map_err(port_database)?
                && !integration_instruction
                && !(request.correlation_id == owner
                    && matches!(
                        command.command,
                        AgentRunPortCommand::SubmitInput { .. }
                            | AgentRunPortCommand::ResolveApproval { .. }
                    ))
            {
                return Err(AgentRunPortError::Rejected(format!(
                    "Workspace reserved by Integration {owner}"
                )));
            }
        }
        // Serialize controls for this Run only. Durable command identity
        // still protects retries across supervisor instances, while this lock
        // prevents cancel/retry/input races between local tasks.
        let agent_run_id = command.agent_run_id;
        let _command_guard = self
            .command_locks
            .get(agent_run_id)
            .await
            .lock_owned()
            .await;
        // The reservation for a newer Attempt can precede its Starting event.
        // Check the same row we will use to address the Host, under the Run lock.
        let (request, attempt) = self.load_request(agent_run_id).await?;
        if admitted_attempt.is_some_and(|id| id != attempt.run_attempt_id) {
            return Err(AgentRunPortError::Rejected(
                "command attempt was replaced".into(),
            ));
        }
        if !matches!(&command.command, AgentRunPortCommand::Cancel { .. })
            && self.query(agent_run_id).await?.state.projection_status != ProjectionStatus::Current
        {
            return Err(AgentRunPortError::Rejected(
                "canonical projection is degraded; only cancellation is allowed".into(),
            ));
        }
        match &command.command {
            AgentRunPortCommand::Cancel { .. } => {
                let status = self
                    .host_observation(&attempt)
                    .await?
                    .ok_or(AgentRunPortError::NotFound(attempt.run_attempt_id))?
                    .attempt_status;
                if status.is_terminal() {
                    return Ok(());
                }
                // Under the launch fence a proven unstarted reservation can be
                // accepted and closed in one write. There is no Host to observe.
                if self.confirmed_prelaunch(&attempt).await? {
                    return self
                        .append_lifecycle(&request, &attempt, AgentRunStatus::Cancelled)
                        .await;
                }
                if status != AgentRunStatus::Cancelling {
                    self.append_lifecycle(&request, &attempt, AgentRunStatus::Cancelling)
                        .await?;
                }
                self.cancel_attached_attempt(&request, &attempt).await
            }
            AgentRunPortCommand::InterruptTurn => {
                if self.query(agent_run_id).await?.state.status.is_terminal() {
                    return Err(AgentRunPortError::Rejected(
                        "cannot interrupt a terminal AgentRun".to_string(),
                    ));
                }
                self.write_attached_control(&request, &attempt, &command, DirectControl::Cancel)
                    .await
            }
            AgentRunPortCommand::SubmitInput { input_id, content } => {
                if self.query(agent_run_id).await?.state.status.is_terminal() {
                    return Err(AgentRunPortError::Rejected(
                        "cannot submit input to a terminal AgentRun".to_string(),
                    ));
                }
                self.write_attached_control(
                    &request,
                    &attempt,
                    &command,
                    DirectControl::Input {
                        request_id: input_id.clone(),
                        text: content.clone(),
                    },
                )
                .await
            }
            AgentRunPortCommand::ResolveApproval {
                approval_id,
                approved,
                reason,
            } => {
                if self.query(agent_run_id).await?.state.status.is_terminal() {
                    return Err(AgentRunPortError::Rejected(
                        "cannot resolve approval for a terminal AgentRun".to_string(),
                    ));
                }
                self.write_attached_control(
                    &request,
                    &attempt,
                    &command,
                    DirectControl::Approve {
                        request_id: approval_id.clone(),
                        approved: *approved,
                        reason: reason.clone(),
                    },
                )
                .await?;
                // Each provider handler emits resolution only after its Run-bound
                // waiter completes, including timeout/cancel outcomes.
                Ok(())
            }
            AgentRunPortCommand::Steer { content } => {
                if self.query(agent_run_id).await?.state.status.is_terminal() {
                    return Err(AgentRunPortError::Rejected(
                        "cannot steer a terminal AgentRun".to_string(),
                    ));
                }
                if content.trim().is_empty() {
                    return Err(AgentRunPortError::Rejected(
                        "steering content must not be empty".to_string(),
                    ));
                }
                // Question IDs start with the emitting attempt UUID. Pin the
                // actual attached host after loading it, so a retry or new
                // attempt between admission and dispatch cannot receive an
                // answer intended for an older attempt.
                validate_question_attempt(
                    &self.db.pool,
                    &command.idempotency_key,
                    agent_run_id,
                    attempt.run_attempt_id,
                )
                .await?;
                self.write_attached_control(
                    &request,
                    &attempt,
                    &command,
                    DirectControl::Steer {
                        text: content.clone(),
                    },
                )
                .await
            }
            AgentRunPortCommand::GoalUpdate {
                objective,
                status,
                token_budget,
            } => {
                if self.query(agent_run_id).await?.state.status.is_terminal() {
                    return Err(AgentRunPortError::Rejected(
                        "cannot update the goal of a terminal AgentRun".to_string(),
                    ));
                }
                if objective
                    .as_ref()
                    .is_some_and(|value| value.trim().is_empty())
                {
                    return Err(AgentRunPortError::Rejected(
                        "goal objective must not be empty".to_string(),
                    ));
                }
                if token_budget.flatten().is_some_and(|budget| budget <= 0) {
                    return Err(AgentRunPortError::Rejected(
                        "goal token budget must be positive".to_string(),
                    ));
                }
                self.write_attached_control(
                    &request,
                    &attempt,
                    &command,
                    DirectControl::GoalUpdate {
                        objective: objective.clone(),
                        status: *status,
                        token_budget: *token_budget,
                    },
                )
                .await
            }
            AgentRunPortCommand::GoalClear => {
                if self.query(agent_run_id).await?.state.status.is_terminal() {
                    return Err(AgentRunPortError::Rejected(
                        "cannot clear the goal of a terminal AgentRun".to_string(),
                    ));
                }
                self.write_attached_control(&request, &attempt, &command, DirectControl::GoalClear)
                    .await
            }
            AgentRunPortCommand::Retry {
                mode,
                run_attempt_id,
            } => {
                if *mode == RunAttemptMode::Launch {
                    return Err(AgentRunPortError::Rejected(
                        "retry mode must be resume or restart".to_string(),
                    ));
                }
                direct_intent(request.intent, *mode)?;
                let previous = attempt;
                let state = self.query(agent_run_id).await?;
                // A retry may have been accepted before its command receipt
                // was saved. Reconcile that exact attempt before allocating an
                // attempt number or considering the current terminal status.
                let accepted: Option<(Json<RunAttemptRequest>, String)> = sqlx::query_as(
                    "SELECT a.request_envelope,p.registry_status FROM agent_run_attempts a JOIN agent_process_registry p ON p.run_attempt_id=a.id WHERE a.id=?"
                ).bind(run_attempt_id).fetch_optional(&self.db.pool).await.map_err(port_database)?;
                if let Some((accepted, registry_status)) = accepted {
                    if accepted.agent_run_id != agent_run_id
                        || accepted.request_id != command.command_id
                        || accepted.idempotency_key != command.idempotency_key
                        || accepted.mode != *mode
                    {
                        return Err(AgentRunPortError::Rejected(
                            "Retry identity conflicts with the accepted attempt".into(),
                        ));
                    }
                    accepted
                        .validate_for_run(&request)
                        .map_err(|e| AgentRunPortError::Rejected(e.to_string()))?;
                    if registry_status == "reserved"
                        && state.state.last_run_attempt_number < accepted.attempt_number
                    {
                        let workspace = self.validate_workspace(&request).await?;
                        // start_attempt reuses a reserved host endpoint; it
                        // never replaces an unreachable or accepted process.
                        self.start_attempt(request, accepted.0, workspace).await;
                    }
                    return Ok(());
                }
                if !state.state.status.is_terminal() {
                    return Err(AgentRunPortError::Rejected(
                        "cannot retry an active AgentRun".to_string(),
                    ));
                }
                let provider = self.provider(&request.provider_id)?;
                let provider_session = if *mode == RunAttemptMode::Resume {
                    require_capability(
                        provider,
                        &previous.capability_snapshot,
                        AgentCapability::SessionResume,
                        false,
                    )
                    .map_err(|error| AgentRunPortError::Rejected(error.to_string()))?;
                    Some(state.state.provider_session.clone().ok_or_else(|| {
                        AgentRunPortError::Rejected(
                            "resume retry requires an observed provider session".to_string(),
                        )
                    })?)
                } else {
                    None
                };
                let attempt = RunAttemptRequest {
                    schema_version: previous.schema_version,
                    payload_version: previous.payload_version,
                    request_id: command.command_id,
                    idempotency_key: command.idempotency_key.clone(),
                    session_id: previous.session_id,
                    agent_run_id: previous.agent_run_id,
                    turn_id: previous.turn_id,
                    run_attempt_id: *run_attempt_id,
                    attempt_number: previous.attempt_number + 1,
                    correlation_id: previous.correlation_id,
                    mode: *mode,
                    transport: previous.transport,
                    runtime_profile_id: previous.runtime_profile_id.clone(),
                    provider_id: previous.provider_id.clone(),
                    workspace: previous.workspace.clone(),
                    capability_snapshot: previous.capability_snapshot.clone(),
                    executor_config: previous.executor_config.clone(),
                    selected_skills: previous.selected_skills.clone(),
                    reset_to_message_id: previous.reset_to_message_id.clone(),
                    provider_session,
                    created_at: command.created_at,
                };
                let lifecycle =
                    services::services::workspace_lifecycle::lock(request.workspace.workspace_id)
                        .await;
                let workspace = self.validate_workspace(&request).await?;
                AgentRunRecord::persist_retry_attempt_before_launch(
                    &self.db.pool,
                    &request,
                    &attempt,
                )
                .await
                .map_err(|error| AgentRunPortError::Rejected(error.to_string()))?;
                drop(lifecycle);
                self.start_attempt(request, attempt, workspace).await;
                Ok(())
            }
            AgentRunPortCommand::Create { .. } => Err(AgentRunPortError::Rejected(
                "create commands must use AgentRunPort::create".to_string(),
            )),
        }
    }

    async fn subscribe(&self, agent_run_id: Uuid) -> Result<AgentEventStream, AgentRunPortError> {
        self.query(agent_run_id).await?;
        let receiver = self.event_senders.subscribe(agent_run_id);
        let history: Vec<Json<AgentEventEnvelope>> = sqlx::query_scalar(
            "SELECT event_envelope FROM agent_events WHERE agent_run_id = ? ORDER BY run_attempt_number, sequence",
        )
        .bind(agent_run_id)
        .fetch_all(&self.db.pool)
        .await
        .map_err(port_database)?;
        let history_event_ids: HashSet<Uuid> =
            history.iter().map(|event| event.0.event_id).collect();
        let live = stream::unfold(
            (receiver, history_event_ids),
            |(mut receiver, mut seen)| async move {
                loop {
                    match receiver.recv().await {
                        Ok(event) if seen.insert(event.event_id) => {
                            return Some((event, (receiver, seen)));
                        }
                        Ok(_) => continue,
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => return None,
                    }
                }
            },
        );
        Ok(stream::iter(history.into_iter().map(|event| event.0))
            .chain(live)
            .boxed())
    }
}

// Both MCP executables belong to the selected process-host distribution.
fn paired_mcp_executable(host: &Path, binary: &str) -> Result<PathBuf, AgentRunPortError> {
    let mcp = host.with_file_name(format!("{binary}{}", std::env::consts::EXE_SUFFIX));
    if mcp.is_absolute() && mcp.is_file() {
        Ok(mcp)
    } else {
        Err(AgentRunPortError::Unavailable(format!(
            "MCP executable missing next to process host: {}",
            mcp.display()
        )))
    }
}

#[cfg(test)]
mod integration_mcp_tests {
    use super::*;

    #[test]
    fn uses_paired_runtime_binary_and_refuses_missing_binary() {
        let root = tempfile::tempdir().unwrap();
        let host = root.path().join("agent-process-host");
        for binary in ["lvk-mcp", "lvk-auto-merge-mcp"] {
            let mcp = host.with_file_name(format!("{binary}{}", std::env::consts::EXE_SUFFIX));
            let error = paired_mcp_executable(&host, binary).unwrap_err();
            assert!(error.to_string().contains(&*mcp.to_string_lossy()));
            std::fs::write(&mcp, b"fixture").unwrap();
            assert_eq!(paired_mcp_executable(&host, binary).unwrap(), mcp);
            assert!(
                paired_mcp_executable(Path::new("relative/agent-process-host"), binary).is_err()
            );
        }
    }
}

fn resolve_process_host_executable() -> Result<PathBuf, AgentRunPortError> {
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

// Always send the admitted mode explicitly. The process host resolves its own
// provider preset and may see settings different from those at admission.
async fn launch_attempt_with_admitted_mode(
    pool: &sqlx::SqlitePool,
    attempt: &RunAttemptRequest,
) -> Result<RunAttemptRequest, AgentRunPortError> {
    let mode =
        sqlx::query_scalar::<_, Option<String>>("SELECT execution_mode FROM agent_runs WHERE id=?")
            .bind(attempt.agent_run_id)
            .fetch_one(pool)
            .await
            .map_err(port_database)?
            .ok_or_else(|| {
                AgentRunPortError::Rejected(
                    db::models::agent_runtime::AgentRuntimePersistenceError::UnknownLaunchMode
                        .to_string(),
                )
            })?;
    let mut launch_attempt = attempt.clone();
    launch_attempt.executor_config.execution_mode = Some(
        serde_json::from_value(serde_json::Value::String(mode))
            .map_err(|error| AgentRunPortError::Unavailable(error.to_string()))?,
    );
    Ok(launch_attempt)
}

fn port_database(error: sqlx::Error) -> AgentRunPortError {
    AgentRunPortError::Unavailable(error.to_string())
}

async fn validate_question_attempt(
    pool: &sqlx::SqlitePool,
    key: &str,
    run: Uuid,
    attempt: Uuid,
) -> Result<(), AgentRunPortError> {
    let Some(question) = key.strip_prefix("question:") else {
        return Ok(());
    };
    let expected = question
        .split(':')
        .next()
        .and_then(|id| Uuid::parse_str(id).ok());
    if expected != Some(attempt) {
        return Err(AgentRunPortError::Rejected(
            "question attempt has expired".into(),
        ));
    }
    let active: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_run_attempts WHERE id=? AND agent_run_id=? AND status IN ('pending','starting','running','awaiting_input','awaiting_approval'))")
        .bind(attempt).bind(run).fetch_one(pool).await.map_err(port_database)?;
    if !active {
        return Err(AgentRunPortError::Rejected(
            "question attempt has expired".into(),
        ));
    }
    Ok(())
}

fn is_transient_sqlite_contention(
    error: &db::models::agent_runtime::AgentRuntimePersistenceError,
) -> bool {
    let db::models::agent_runtime::AgentRuntimePersistenceError::Database(sqlx::Error::Database(
        database,
    )) = error
    else {
        return false;
    };
    database
        .code()
        .and_then(|code| code.parse::<i32>().ok())
        .is_some_and(|code| code & 0xff == 5 || code & 0xff == 6)
}

/// Only deterministic contract/reducer failures may be quarantined. Database
/// infrastructure failures are never converted into a skipped host cursor:
/// the next attach must replay them after the storage problem is repaired.
fn is_non_retryable_projection_error(
    error: &db::models::agent_runtime::AgentRuntimePersistenceError,
) -> bool {
    use db::models::agent_runtime::AgentRuntimePersistenceError;

    matches!(
        error,
        AgentRuntimePersistenceError::InvalidAttempt(_)
            | AgentRuntimePersistenceError::InvalidCommand(_)
            | AgentRuntimePersistenceError::InvalidVersion(_)
            | AgentRuntimePersistenceError::InvalidFirstAttempt
            | AgentRuntimePersistenceError::IdempotencyConflict { .. }
            | AgentRuntimePersistenceError::IdentityConflict { .. }
            | AgentRuntimePersistenceError::InvalidEnumEncoding(_)
            | AgentRuntimePersistenceError::Serialization(_)
            | AgentRuntimePersistenceError::Reducer(_)
            | AgentRuntimePersistenceError::MissingState(_)
            | AgentRuntimePersistenceError::MissingLaunchGate(_)
            | AgentRuntimePersistenceError::InvalidDirectCommand
    )
}

#[cfg(test)]
mod tests {
    use executors::{
        executors::BaseCodingAgent::{ClaudeCode, Codex},
        runtime::{
            AGENT_REQUEST_PAYLOAD_VERSION, AGENT_REQUEST_SCHEMA_VERSION, AgentRuntimeMessageRole,
            AgentTransportKind, CanonicalMessage, NativeAuditWriter, WorkspaceMode,
            WorkspaceReference,
        },
    };
    use sqlx::sqlite::SqlitePoolOptions;
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn run_event_channels_release_rings_after_history_subscriptions() {
        let channels = RunEventChannels::new(512);
        let runs: Vec<_> = (0..92).map(|_| Uuid::new_v4()).collect();
        for range in [0..4, 0..4, 4..28] {
            let subscriptions: Vec<_> = runs[range]
                .iter()
                .map(|&run| channels.subscribe(run))
                .collect();
            assert_eq!(channels.senders.lock().unwrap().len(), subscriptions.len());
            drop(subscriptions);
            assert!(channels.senders.lock().unwrap().is_empty());
        }
        for &run in &runs[28..] {
            drop(channels.subscribe(run));
            channels.send(run, 0);
            assert!(channels.senders.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn run_event_channels_share_one_ring_during_concurrent_send_and_disconnect() {
        let channels = RunEventChannels::new(512);
        let run = Uuid::new_v4();
        let mut existing = channels.subscribe(run);
        let barrier = std::sync::Barrier::new(2);
        let mut replacement = std::thread::scope(|scope| {
            let joining = scope.spawn(|| {
                barrier.wait();
                for _ in 0..92 {
                    drop(channels.subscribe(run));
                }
                barrier.wait();
                channels.subscribe(run)
            });
            barrier.wait();
            for value in 0..92 {
                channels.send(run, value);
            }
            barrier.wait();
            joining.join().unwrap()
        });
        channels.send(Uuid::new_v4(), 100);
        channels.send(run, 92);
        tokio::time::timeout(Duration::from_secs(2), async {
            assert_eq!(replacement.recv().await.unwrap(), 92);
            for value in 0..=92 {
                assert_eq!(existing.recv().await.unwrap(), value);
            }
        })
        .await
        .unwrap();
        std::thread::scope(|scope| {
            scope.spawn(move || drop(existing));
            scope.spawn(move || drop(replacement));
        });
        assert!(channels.senders.lock().unwrap().is_empty());

        let mut receiver = channels.subscribe(run);
        drop(channels);
        assert!(matches!(
            receiver.recv().await,
            Err(broadcast::error::RecvError::Closed)
        ));
    }

    async fn setup_runtime_db() -> DBService {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("connect sqlite");
        setup_runtime_pool(pool).await
    }

    async fn setup_runtime_pool(pool: sqlx::SqlitePool) -> DBService {
        sqlx::query("PRAGMA foreign_keys = ON")
            .execute(&pool)
            .await
            .expect("enable foreign keys");
        sqlx::raw_sql(
            r#"
            CREATE TABLE workspaces (id BLOB PRIMARY KEY, execution_owner TEXT);
            CREATE TABLE sessions (
                id BLOB PRIMARY KEY,
                workspace_id BLOB NOT NULL,
                FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE
            );
            "#,
        )
        .execute(&pool)
        .await
        .expect("create anchor schema");
        sqlx::raw_sql(include_str!(
            "../../db/migrations/20260811000000_agent_runtime_v1.sql"
        ))
        .execute(&pool)
        .await
        .expect("create runtime schema");
        sqlx::raw_sql(include_str!(
            "../../db/migrations/20261026180000_agent_starting_recovery.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(include_str!(
            "../../db/migrations/20260909000000_agent_projection_failures.sql"
        ))
        .execute(&pool)
        .await
        .expect("create projection failure schema");
        sqlx::raw_sql(include_str!(
            "../../db/migrations/20260922010000_host_replay_identity.sql"
        ))
        .execute(&pool)
        .await
        .expect("host replay identity migration");
        sqlx::raw_sql(include_str!(
            "../../db/migrations/20261027010000_unstarted_reservation_terminal.sql"
        ))
        .execute(&pool)
        .await
        .expect("unstarted reservation terminal migration");
        sqlx::raw_sql(r#"
            CREATE TABLE local_project_statuses (id BLOB PRIMARY KEY, project_id BLOB, name TEXT, color TEXT, sort_order INTEGER, hidden INTEGER, kind TEXT);
            CREATE TABLE scratch (id BLOB, scratch_type TEXT, payload TEXT);
            CREATE TABLE local_issues (id BLOB PRIMARY KEY, project_id BLOB, status_id BLOB,
                                       updated_at TEXT NOT NULL DEFAULT (datetime('now','subsec')),
                                       sort_order REAL NOT NULL DEFAULT 0);
            CREATE TABLE local_workspace_links (workspace_id BLOB, issue_id BLOB);
            ALTER TABLE agent_runs ADD COLUMN execution_mode TEXT NOT NULL DEFAULT 'code';
            CREATE TABLE generated_issue_workspaces (workspace_id BLOB PRIMARY KEY, issue_id BLOB);
            CREATE TABLE generated_issue_status (workspace_id BLOB PRIMARY KEY);
        "#).execute(&pool).await.unwrap();
        sqlx::raw_sql(include_str!(
            "../../db/migrations/20261020190000_kanban_lifecycle.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(include_str!(
            "../../db/migrations/20261202020000_kanban_run_lifecycle.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(include_str!(
            "../../db/migrations/20261203000002_monotonic_issue_revision.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(
            "ALTER TABLE agent_turns DROP COLUMN input_message;
             ALTER TABLE agent_run_usage_snapshots DROP COLUMN input_tokens;
             ALTER TABLE agent_run_usage_snapshots DROP COLUMN output_tokens;
             ALTER TABLE agent_run_usage_snapshots DROP COLUMN cached_input_tokens;",
        )
        .execute(&pool)
        .await
        .unwrap();
        DBService { pool }
    }

    async fn persisted_codex_run(db: &DBService) -> (AgentRunRequestEnvelope, RunAttemptRequest) {
        persisted_codex_run_for_issue(db, None).await
    }

    async fn persisted_codex_run_for_issue(
        db: &DBService,
        todo_workspace: Option<&Path>,
    ) -> (AgentRunRequestEnvelope, RunAttemptRequest) {
        let workspace_id = Uuid::new_v4();
        let session_id = Uuid::new_v4();
        sqlx::query("INSERT INTO workspaces (id) VALUES (?)")
            .bind(workspace_id)
            .execute(&db.pool)
            .await
            .expect("insert workspace");
        sqlx::query("INSERT INTO sessions (id, workspace_id) VALUES (?, ?)")
            .bind(session_id)
            .bind(workspace_id)
            .execute(&db.pool)
            .await
            .expect("insert session");

        if todo_workspace.is_some() {
            let project = Uuid::new_v4();
            let status = Uuid::new_v4();
            let issue = Uuid::new_v4();
            sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,kind) VALUES(?,?,'TODO','todo')")
                .bind(status).bind(project).execute(&db.pool).await.unwrap();
            sqlx::query("INSERT INTO local_issues(id,project_id,status_id) VALUES(?,?,?)")
                .bind(issue)
                .bind(project)
                .bind(status)
                .execute(&db.pool)
                .await
                .unwrap();
            sqlx::query("INSERT INTO local_workspace_links(workspace_id,issue_id) VALUES(?,?)")
                .bind(workspace_id)
                .bind(issue)
                .execute(&db.pool)
                .await
                .unwrap();
        }

        let variant = if todo_workspace.is_some() {
            "DEFAULT"
        } else {
            "default"
        };
        let now = Utc::now();
        let workspace = WorkspaceReference {
            workspace_id,
            mode: WorkspaceMode::SharedWorkspace,
            path: todo_workspace
                .map_or_else(|| "C:/workspace".into(), |path| path.display().to_string()),
        };
        let request = AgentRunRequestEnvelope {
            schema_version: AGENT_REQUEST_SCHEMA_VERSION,
            literal_goal: false,
            graph_snapshot_id: None,
            payload_version: AGENT_REQUEST_PAYLOAD_VERSION,
            request_id: Uuid::new_v4(),
            idempotency_key: format!("fixture-run:{session_id}"),
            session_id,
            agent_run_id: Uuid::new_v4(),
            turn_id: Uuid::new_v4(),
            correlation_id: Uuid::new_v4(),
            intent: AgentRunIntent::Initial,
            runtime_profile_id: format!("CODEX:{variant}"),
            provider_id: "codex".to_string(),
            workspace: workspace.clone(),
            input: CanonicalMessage {
                message_id: Uuid::new_v4(),
                role: AgentRuntimeMessageRole::User,
                content: if todo_workspace.is_some() {
                    "User feedback: fixture for inherited REVIEW".into()
                } else {
                    "cancel me".into()
                },
            },
            created_at: now,
        };
        let attempt = RunAttemptRequest {
            schema_version: AGENT_REQUEST_SCHEMA_VERSION,
            payload_version: AGENT_REQUEST_PAYLOAD_VERSION,
            request_id: Uuid::new_v4(),
            idempotency_key: format!("fixture-run:{session_id}:attempt:1"),
            session_id,
            agent_run_id: request.agent_run_id,
            turn_id: request.turn_id,
            run_attempt_id: Uuid::new_v4(),
            attempt_number: 1,
            correlation_id: request.correlation_id,
            mode: RunAttemptMode::Launch,
            transport: AgentTransportKind::AppServerJsonrpc,
            runtime_profile_id: request.runtime_profile_id.clone(),
            provider_id: request.provider_id.clone(),
            workspace,
            capability_snapshot: DirectProvider::Codex.capabilities(&request.runtime_profile_id),
            executor_config: executors::profile::ExecutorConfig {
                executor: executors::executors::BaseCodingAgent::Codex,
                variant: Some(variant.into()),
                model_id: None,
                agent_id: None,
                reasoning_id: None,
                permission_policy: None,
                execution_mode: None,
                goal_token_budget: None,
                goal_max_concurrent_agents: None,
            },
            selected_skills: None,
            reset_to_message_id: None,
            provider_session: None,
            created_at: now,
        };
        AgentRunRecord::persist_identity_before_launch(&db.pool, &request, &attempt)
            .await
            .expect("persist AgentRun identity");
        (request, attempt)
    }

    fn test_execution_env(workspace_path: &str) -> ExecutionEnv {
        let mut env = ExecutionEnv::new(RepoContext::new(
            PathBuf::from(workspace_path),
            vec!["repository".to_string()],
        ));
        env.insert("VK_AGENT_RUN_ID", "frozen-run");
        env
    }

    #[test]
    fn workspace_loopback_listener_preserves_bound_address_family() {
        for (bound, expected) in [
            ("0.0.0.0:4021", "127.0.0.1:4021"),
            ("127.0.0.1:4021", "127.0.0.1:4021"),
            ("[::]:4021", "[::1]:4021"),
            ("[::1]:4021", "[::1]:4021"),
        ] {
            assert_eq!(
                super::loopback_listener(bound.parse().unwrap()),
                Some(expected.parse().unwrap())
            );
        }
        assert!(super::loopback_listener("192.0.2.1:4021".parse().unwrap()).is_none());
    }

    #[tokio::test]
    async fn question_delivery_is_pinned_to_the_live_emitting_attempt() {
        let db = setup_runtime_db().await;
        let (run, attempt) = persisted_codex_run(&db).await;
        let key = format!(
            "question:{}:message:0:{}",
            attempt.run_attempt_id,
            Uuid::new_v4()
        );
        validate_question_attempt(&db.pool, &key, run.agent_run_id, attempt.run_attempt_id)
            .await
            .unwrap();
        assert!(
            validate_question_attempt(&db.pool, &key, run.agent_run_id, Uuid::new_v4())
                .await
                .is_err()
        );
        assert!(
            validate_question_attempt(&db.pool, &key, Uuid::new_v4(), attempt.run_attempt_id)
                .await
                .is_err()
        );
        sqlx::query("UPDATE agent_run_attempts SET status='succeeded' WHERE id=?")
            .bind(attempt.run_attempt_id)
            .execute(&db.pool)
            .await
            .unwrap();
        assert!(
            validate_question_attempt(&db.pool, &key, run.agent_run_id, attempt.run_attempt_id)
                .await
                .is_err()
        );
    }

    async fn notification_host() -> (
        TempDir,
        LocalAgentRunPort,
        AgentRunRequestEnvelope,
        RunAttemptRequest,
    ) {
        let (root, port, request, attempt) = full_prelaunch_fixture().await;
        let pool = &port.db.pool;
        AgentRunRecord::persist_identity_before_launch(pool, &request, &attempt)
            .await
            .unwrap();
        sqlx::raw_sql(
            "INSERT INTO projects(id,name,key) VALUES(randomblob(16),'test','AB');
             INSERT INTO local_project_statuses(id,project_id,name,color,sort_order,kind)
               SELECT randomblob(16),id,'Ready','blue',0,'ready' FROM projects;
             INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order)
               SELECT randomblob(16),project_id,1,'AB-1',id,'test',0 FROM local_project_statuses WHERE kind='ready';
             INSERT INTO local_workspace_links(workspace_id,issue_id,project_id)
               SELECT w.id,i.id,i.project_id FROM workspaces w, local_issues i;"
        ).execute(pool).await.unwrap();
        (root, port, request, attempt)
    }

    #[tokio::test]
    async fn split_host_page_publishes_only_committed_groups_after_unlock() {
        let (root, port, request, attempt) = notification_host().await;
        let (_, _, mut page) = replay_fixture(root.path(), &request, &attempt, 123, 0, true).await;
        let HostEventPayload::Projected { durable_events, .. } = &mut page[1].payload else {
            unreachable!()
        };
        // Conflict with the preceding Started group's canonical user message.
        durable_events[0].event_id = request.input.message_id;
        let write = port.event_write_lock.clone();
        let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
        let _registration = db::domain_events::register(
            &port.db.pool,
            Arc::new(move |events| {
                assert!(write.try_lock().is_ok());
                for event in events {
                    sent.send(event.name()).unwrap();
                }
            }),
        );
        for _ in 0..2 {
            port.apply_host_events(&request, &attempt, page.clone())
                .await
                .unwrap();
        }
        let mut facts = Vec::new();
        while let Ok(name) = received.try_recv() {
            if name.starts_with("run.") {
                facts.push(name);
            }
        }
        assert_eq!(facts, ["run.started", "run.succeeded"]);
        assert_eq!(port.load_host_cursor(&attempt).await.unwrap(), 3);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM agent_projection_failures")
                .fetch_one(&port.db.pool)
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn question_command_crosses_the_real_local_port_to_its_attached_host() {
        use services::services::agent_runtime::AgentRunCommandService;

        use crate::process_host::{AuthenticatedHostCommand, HostResponse};

        for (observer_first, failed) in [(false, false), (true, false), (false, true), (true, true)]
        {
            let (root, port, request, attempt) = notification_host().await;
            let pool = port.db.pool.clone();
            let write = port.event_write_lock.clone();
            let (sent, mut notifications) = tokio::sync::mpsc::unbounded_channel();
            let _guard = db::domain_events::register(
                &pool,
                Arc::new(move |batch| {
                    assert!(write.try_lock().is_ok());
                    for event in batch {
                        sent.send(event.name()).unwrap();
                    }
                }),
            );
            let (_, _, mut page) =
                replay_fixture(root.path(), &request, &attempt, 123, 0, true).await;
            let terminal = page.pop().unwrap();
            port.apply_host_events(&request, &attempt, page)
                .await
                .unwrap();
            let question_event = AgentEventPayload::ProviderExtension {
                provider_namespace: "codex".into(),
                provider_event: "async_questions".into(),
                payload: serde_json::json!({
                    "schema_version":1,"message_id":"message","questions":[{"title":"Colour?"}]
                }),
            };
            port.append_event(
                &request,
                &attempt,
                question_event,
                Vec::new(),
                Utc::now(),
                None,
            )
            .await
            .unwrap();
            let command_id = Uuid::new_v4();
            let question = format!("{}:message:0", attempt.run_attempt_id);
            sqlx::query("INSERT INTO agent_question_answers(question_id,session_id,request_id,actor,answer) VALUES(?,?,?,'fixture','Blue')")
            .bind(&question).bind(request.session_id).bind(command_id).execute(&pool).await.unwrap();
            let content = format!(
                "Question: Colour?\nAnswer: Blue\n\nLVK question: {question}\nLVK question answer: {command_id}"
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = listener.local_addr().unwrap().to_string();
            sqlx::query(
            "UPDATE agent_process_registry SET host_endpoint=?,host_token=?,host_protocol_version=? WHERE run_attempt_id=?",
        )
        .bind(endpoint)
        .bind("fixture-token")
        .bind(i64::from(HOST_PROTOCOL_VERSION))
        .bind(attempt.run_attempt_id)
        .execute(&pool)
        .await
        .unwrap();
            let host = async {
                let (mut stream, _) = listener.accept().await.unwrap();
                drop(listener);
                let frame: AuthenticatedHostCommand = read_json_frame(&mut stream).await.unwrap();
                assert_eq!(frame.auth_token, "fixture-token");
                assert!(
                    matches!(frame.command, HostCommand::Control { control: Some(DirectControl::Steer { ref text }), cancel: false, .. } if text == &content)
                );
                assert!(port.event_write_lock.try_lock().is_ok());
                assert!(
                    port.command_locks
                        .get(request.agent_run_id)
                        .await
                        .try_lock()
                        .is_err()
                );
                assert!(
                    port.command_locks
                        .get(Uuid::new_v4())
                        .await
                        .try_lock()
                        .is_ok()
                );
                if observer_first {
                    port.apply_host_events(&request, &attempt, vec![terminal.clone()])
                        .await
                        .unwrap();
                }
                write_json_frame(
                    &mut stream,
                    &HostResponse {
                        host_instance_id: Uuid::new_v4(),
                        events: vec![terminal.clone()],
                        terminal: true,
                        error: failed.then(|| "rejected".to_owned()),
                    },
                )
                .await
                .unwrap();
            };
            let command = AgentRunPortCommandEnvelope {
                schema_version: executors::runtime::AGENT_RUN_COMMAND_SCHEMA_VERSION,
                command_id,
                idempotency_key: format!(
                    "question:{}:message:0:{command_id}",
                    attempt.run_attempt_id
                ),
                agent_run_id: request.agent_run_id,
                correlation_id: command_id,
                created_at: Utc::now(),
                command: AgentRunPortCommand::Steer {
                    content: content.clone(),
                },
            };
            let service = AgentRunCommandService::new(&pool, &port);
            let ((), result) = tokio::time::timeout(Duration::from_secs(8), async {
                tokio::join!(host, service.dispatch(command))
            })
            .await
            .unwrap();
            assert_eq!(result.is_err(), failed, "{result:?}");
            let state: String = sqlx::query_scalar(
                "SELECT delivery_status FROM agent_run_commands WHERE command_id=?",
            )
            .bind(command_id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(state, if failed { "failed" } else { "delivered" });
            let ids: Vec<Uuid> = sqlx::query_scalar(
                "SELECT event_id FROM agent_events WHERE event_id IN (?,?) ORDER BY sequence",
            )
            .bind(command_id)
            .bind(terminal.event_id)
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(
                ids,
                if failed {
                    vec![terminal.event_id]
                } else if observer_first {
                    vec![terminal.event_id, command_id]
                } else {
                    vec![command_id, terminal.event_id]
                }
            );
            let mut facts = Vec::new();
            while let Ok(name) = notifications.try_recv() {
                if name.starts_with("run.") || name.starts_with("question.") {
                    facts.push(name);
                }
            }
            let mut expected = vec!["run.started", "question.requested"];
            if !failed && !observer_first {
                expected.push("question.answered");
            }
            expected.push("run.succeeded");
            if !failed && observer_first {
                expected.push("question.answered");
            }
            assert_eq!(facts, expected);
        }
    }

    #[tokio::test]
    async fn legacy_review_remains_readable_but_cannot_launch_or_retry() {
        let (_root, port, mut request, mut attempt) = full_prelaunch_fixture().await;
        request.intent = AgentRunIntent::Review;
        attempt.executor_config.execution_mode = Some(executors::profile::ExecutionMode::Review);
        let pool = &port.db.pool;
        AgentRunRecord::persist_identity_before_launch(pool, &request, &attempt)
            .await
            .unwrap();
        let (saved, _) = port.load_request(request.agent_run_id).await.unwrap();
        assert_eq!(saved, request);
        assert!(direct_intent(saved.intent, RunAttemptMode::Launch).is_err());
        for mode in [RunAttemptMode::Restart, RunAttemptMode::Resume] {
            let command_id = Uuid::new_v4();
            let command = AgentRunPortCommandEnvelope {
                schema_version: executors::runtime::AGENT_RUN_COMMAND_SCHEMA_VERSION,
                command_id,
                idempotency_key: command_id.to_string(),
                agent_run_id: saved.agent_run_id,
                correlation_id: saved.correlation_id,
                created_at: Utc::now(),
                command: AgentRunPortCommand::Retry {
                    mode,
                    run_attempt_id: Uuid::new_v4(),
                },
            };
            db::models::agent_runtime::AgentRunCommandRecord::enqueue(pool, &command)
                .await
                .unwrap();
            assert!(matches!(
                port.control(command, Some(attempt.run_attempt_id)).await,
                Err(AgentRunPortError::Rejected(message)) if message.contains("Dedicated review")
            ));
        }
        assert_eq!(
            port.load_request(saved.agent_run_id).await.unwrap(),
            (request, attempt)
        );
        assert!(port.children.read().await.is_empty());
    }

    #[tokio::test]
    async fn accepted_retry_is_reconciled_after_lost_command_ack_without_another_launch() {
        let template = setup_runtime_db().await;
        let (request, initial) = persisted_codex_run(&template).await;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
        db::models::workspace::Workspace::create(
            &pool,
            &db::models::workspace::CreateWorkspace {
                branch: "test".into(),
                name: None,
            },
            request.workspace.workspace_id,
        )
        .await
        .unwrap();
        db::models::session::Session::create(
            &pool,
            &db::models::session::CreateSession {
                executor: None,
                name: None,
            },
            request.session_id,
            request.workspace.workspace_id,
        )
        .await
        .unwrap();
        AgentRunRecord::persist_identity_before_launch(&pool, &request, &initial)
            .await
            .unwrap();
        let command_id = Uuid::new_v4();
        let retry = RunAttemptRequest {
            request_id: command_id,
            idempotency_key: "retry-with-lost-receipt".into(),
            run_attempt_id: Uuid::new_v4(),
            attempt_number: 2,
            mode: RunAttemptMode::Restart,
            ..initial.clone()
        };
        AgentRunRecord::persist_retry_attempt_before_launch(&pool, &request, &retry)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE agent_process_registry SET registry_status='exited',pid=9999999,process_started_at=datetime('now'),observed_exited_at=datetime('now'),exit_code=0 WHERE run_attempt_id=?",
        )
        .bind(retry.run_attempt_id)
        .execute(&pool)
        .await
        .unwrap();
        let command = AgentRunPortCommandEnvelope {
            schema_version: executors::runtime::AGENT_RUN_COMMAND_SCHEMA_VERSION,
            command_id,
            idempotency_key: retry.idempotency_key.clone(),
            agent_run_id: request.agent_run_id,
            correlation_id: request.correlation_id,
            created_at: retry.created_at,
            command: AgentRunPortCommand::Retry {
                mode: RunAttemptMode::Restart,
                run_attempt_id: retry.run_attempt_id,
            },
        };
        db::models::agent_runtime::AgentRunCommandRecord::enqueue(&pool, &command)
            .await
            .unwrap();
        let port = LocalAgentRunPort::new(DBService { pool: pool.clone() });
        port.control(command.clone(), Some(retry.run_attempt_id))
            .await
            .unwrap();
        port.control(command.clone(), Some(retry.run_attempt_id))
            .await
            .unwrap();
        assert!(port.children.read().await.is_empty());
        let attempts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agent_run_attempts")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(attempts, 2);
        let mut conflicting = command;
        conflicting.command_id = Uuid::new_v4();
        conflicting.idempotency_key = "another-action".into();
        db::models::agent_runtime::AgentRunCommandRecord::enqueue(&pool, &conflicting)
            .await
            .unwrap();
        assert!(
            port.control(conflicting.clone(), Some(retry.run_attempt_id))
                .await
                .is_err()
        );
        assert!(port.children.read().await.is_empty());
        AgentRunRecord::mark_projection_degraded(&pool, request.agent_run_id)
            .await
            .unwrap();
        assert!(matches!(
            port.control(conflicting.clone(), Some(retry.run_attempt_id)).await,
            Err(AgentRunPortError::Rejected(reason)) if reason.contains("projection is degraded")
        ));
        conflicting.command_id = Uuid::new_v4();
        conflicting.idempotency_key = "not-authorised-in-command-store".into();
        let error = port
            .control(conflicting, Some(retry.run_attempt_id))
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("not present in a durable command store")
        );
        assert_eq!(
            port.query(request.agent_run_id)
                .await
                .unwrap()
                .state
                .projection_status,
            ProjectionStatus::ProjectionDegraded
        );
        assert!(port.children.read().await.is_empty());
    }

    #[tokio::test]
    async fn native_acceptance_never_settles_before_the_replayable_host_result() {
        use services::services::agent_runtime::AgentRunCommandService;

        use crate::process_host::{AuthenticatedHostCommand, HostResponse, native_round_trip};

        // Use real Codex client frames from a child process, including the
        // accepted answer lost to cancellation and a broken provider pipe.
        for case in ["duplicate", "accepted-cancel", "write-error"] {
            let frames = native_round_trip(case).await;
            let id = frames[0]["input_id"].as_str().unwrap();
            for order in ["control", "observer", "disconnect"] {
                let (root, port, request, attempt) = notification_host().await;
                let pool = &port.db.pool;
                let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
                let _guard = db::domain_events::register(
                    pool,
                    Arc::new(move |events| {
                        for event in events {
                            if event.name().starts_with("question.") {
                                sent.send(event).unwrap();
                            }
                        }
                    }),
                );
                let (host, path, page) = replay_frames(
                    root.path(),
                    &request,
                    &attempt,
                    123,
                    frames.clone().into_iter(),
                    true,
                )
                .await;
                port.apply_host_events(&request, &attempt, page[..2].to_vec())
                    .await
                    .unwrap();
                assert_eq!(received.try_recv().unwrap().name(), "question.requested");
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                sqlx::query("UPDATE agent_process_registry SET host_endpoint=?,host_token='fixture',host_protocol_version=? WHERE run_attempt_id=?")
                    .bind(listener.local_addr().unwrap().to_string())
                    .bind(i64::from(HOST_PROTOCOL_VERSION)).bind(attempt.run_attempt_id)
                    .execute(pool).await.unwrap();
                let command_id = Uuid::new_v4();
                let command = AgentRunPortCommandEnvelope {
                    schema_version: executors::runtime::AGENT_RUN_COMMAND_SCHEMA_VERSION,
                    command_id,
                    idempotency_key: command_id.to_string(),
                    agent_run_id: request.agent_run_id,
                    correlation_id: command_id,
                    created_at: Utc::now(),
                    command: AgentRunPortCommand::SubmitInput {
                        input_id: id.into(),
                        content: "Blue".into(),
                    },
                };
                let instance = Uuid::parse_str(host.host_instance_id.as_ref().unwrap()).unwrap();
                let control = async {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    drop(listener);
                    let frame: AuthenticatedHostCommand =
                        read_json_frame(&mut stream).await.unwrap();
                    assert!(matches!(frame.command, HostCommand::Control {
                        control: Some(DirectControl::Input { request_id, text }), after_sequence: 2, ..
                    } if request_id == id && text == "Blue"));
                    // The audit message must already exist, but proves no delivery.
                    let text: String = sqlx::query_scalar("SELECT json_extract(event_envelope,'$.payload.data.message.content') FROM agent_events WHERE event_id=?")
                        .bind(command_id).fetch_one(pool).await.unwrap();
                    assert_eq!(text, "Blue");
                    if order == "disconnect" {
                        return;
                    }
                    if order == "observer" {
                        port.apply_host_events(&request, &attempt, page[2..].to_vec())
                            .await
                            .unwrap();
                    }
                    write_json_frame(
                        &mut stream,
                        &HostResponse {
                            host_instance_id: instance,
                            events: if order == "observer" {
                                page[2..].to_vec()
                            } else {
                                vec![]
                            },
                            terminal: order == "observer",
                            error: None,
                        },
                    )
                    .await
                    .unwrap();
                };
                let service = AgentRunCommandService::new(pool, &port);
                let ((), result) = tokio::time::timeout(Duration::from_secs(8), async {
                    tokio::join!(control, service.dispatch(command))
                })
                .await
                .unwrap();
                assert_eq!(result.is_err(), order == "disconnect", "{result:?}");
                if order != "observer" {
                    port.append_lifecycle(&request, &attempt, AgentRunStatus::Cancelling)
                        .await
                        .unwrap();
                    assert!(received.try_recv().is_err());
                }
                let mut replay =
                    HostJournalReplay::open(&path, attempt.run_attempt_id, instance, 2)
                        .await
                        .unwrap();
                replay
                    .verify_audit(
                        &root.path().join(utils::native_audit::attempt_relative_dir(
                            request.session_id,
                            request.agent_run_id,
                            attempt.run_attempt_id,
                        )),
                        request.session_id,
                        request.agent_run_id,
                    )
                    .await
                    .unwrap();
                let batch = replay.next_page().await.unwrap();
                assert_eq!(batch.len(), 2);
                for _ in 0..2 {
                    port.apply_host_events(&request, &attempt, batch.clone())
                        .await
                        .unwrap();
                }
                if case == "write-error" {
                    assert!(received.try_recv().is_err());
                    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_events WHERE json_extract(event_envelope,'$.payload.type')='input_resolved'")
                        .fetch_one(pool).await.unwrap();
                    assert_eq!(count, 0);
                    continue;
                }
                let event = received.try_recv().unwrap();
                let name = if case == "duplicate" {
                    "question.answered"
                } else {
                    "question.expired"
                };
                assert_eq!(event.name(), name);
                assert_eq!(
                    serde_json::to_value(event).unwrap()["question_ids"],
                    serde_json::json!([id])
                );
                assert!(received.try_recv().is_err());
                let count: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_events WHERE json_extract(event_envelope,'$.payload.type')='input_resolved'")
                    .fetch_one(pool).await.unwrap();
                assert_eq!(count, 1);
                eprintln!("native {case} {order} {name} once");
            }
        }
    }

    fn recovery_history(
        port: &LocalAgentRunPort,
        id: &str,
    ) -> impl FnOnce() -> Vec<&'static str> + use<> {
        let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
        let ids = serde_json::json!([id]);
        let guard = db::domain_events::register(
            &port.db.pool,
            Arc::new(move |batch| {
                for event in batch {
                    if event.name().starts_with("question.") {
                        assert_eq!(serde_json::to_value(&event).unwrap()["question_ids"], ids);
                    }
                    if event.name().starts_with("question.") || event.name().starts_with("run.") {
                        sent.send(event.name()).unwrap();
                    }
                }
            }),
        );
        move || {
            drop(guard);
            std::iter::from_fn(|| received.try_recv().ok()).collect()
        }
    }

    #[tokio::test]
    async fn native_recovery_during_cancellation_is_page_independent() {
        for case in ["end", "duplicate", "missing"] {
            let frames = crate::process_host::native_round_trip(if case == "end" {
                "end"
            } else {
                "duplicate"
            })
            .await;
            for (before, split) in [(0, true), (0, false), (1, true), (1, false)] {
                let (root, mut port, request, attempt) = notification_host().await;
                port.process_registry =
                    AgentProcessRegistry::new(root.path().join("registry.json"));
                let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
                let _guard = db::domain_events::register(
                    &port.db.pool,
                    Arc::new(move |batch| {
                        for event in batch {
                            if event.name() != "issue.status_changed" {
                                sent.send((
                                    event.name(),
                                    serde_json::to_value(&event).unwrap()["run_status"].clone(),
                                ))
                                .unwrap();
                            }
                        }
                    }),
                );
                let (_, _, mut page) = replay_frames(
                    root.path(),
                    &request,
                    &attempt,
                    i32::MAX as u32,
                    frames
                        .clone()
                        .into_iter()
                        .take(if case == "missing" { 1 } else { 2 }),
                    true,
                )
                .await;
                if split
                    && let HostEventPayload::Terminal { status, .. } =
                        &mut page.last_mut().unwrap().payload
                {
                    *status = AgentRunStatus::Crashed;
                }
                port.apply_host_events(&request, &attempt, page[..before].to_vec())
                    .await
                    .unwrap();
                port.append_lifecycle(&request, &attempt, AgentRunStatus::Cancelling)
                    .await
                    .unwrap();
                let size = if split { 1 } else { page.len() };
                for part in page[before..].chunks(size).chain([&page[..]]) {
                    port.apply_host_events(&request, &attempt, part.to_vec())
                        .await
                        .unwrap();
                }
                let mut expected = vec!["run.started", "question.requested"];
                match case {
                    "duplicate" => expected.push("question.answered"),
                    "end" => expected.push("question.expired"),
                    _ => {}
                }
                expected.push("run.cancelled");
                let facts: Vec<_> = std::iter::from_fn(|| received.try_recv().ok()).collect();
                assert_eq!(
                    facts.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
                    expected,
                    "{case} {before} {split}"
                );
                assert_eq!(
                    facts[0].1,
                    if before == 0 { "cancelling" } else { "running" }
                );
                assert_eq!(facts[1].1, "cancelling");
                assert_eq!(
                    port.query(request.agent_run_id).await.unwrap().state.status,
                    AgentRunStatus::Cancelled
                );
            }
        }
    }

    #[cfg(target_os = "linux")]
    async fn native_cancel_case(
        case: &'static str,
        frames: [serde_json::Value; 2],
        terminal: bool,
        observer_first: bool,
    ) {
        use services::services::agent_runtime::AgentRunCommandService;

        use crate::process_host::{AuthenticatedHostCommand, HostResponse};
        let (root, mut port, request, attempt) = notification_host().await;
        port.process_registry = AgentProcessRegistry::new(root.path().join("registry.json"));
        let id = frames[0]["input_id"].as_str().unwrap();
        let history = recovery_history(&port, id);
        let (mut host, path, page) = replay_frames(
            &utils::assets::asset_dir(),
            &request,
            &attempt,
            i32::MAX as u32,
            frames
                .clone()
                .into_iter()
                .take(if case == "missing" { 1 } else { 2 }),
            terminal,
        )
        .await;
        port.apply_host_events(&request, &attempt, page[..2].to_vec())
            .await
            .unwrap();
        match case {
            "live-host" => {
                host.host_start_identity =
                    crate::agent_process_registry::process_start_identity(std::process::id())
                        .unwrap()
            }
            "foreign-attempt" => {
                let journal = std::fs::read_to_string(&path).unwrap();
                std::fs::write(
                    &path,
                    journal.replacen(
                        &attempt.run_attempt_id.to_string(),
                        &Uuid::new_v4().to_string(),
                        1,
                    ),
                )
                .unwrap();
            }
            "corrupt" => std::fs::write(&path, b"!\n").unwrap(),
            "missing-audit" => {
                let audit =
                    utils::assets::asset_dir().join(utils::native_audit::attempt_relative_dir(
                        request.session_id,
                        request.agent_run_id,
                        attempt.run_attempt_id,
                    ));
                std::fs::rename(&audit, audit.with_extension("hidden")).unwrap();
            }
            "retry-stop" => {
                sqlx::raw_sql("CREATE TRIGGER block_cursor BEFORE UPDATE OF status ON agent_run_attempts WHEN NEW.status='cancelled' BEGIN SELECT RAISE(ABORT,'fixture unavailable'); END;")
                    .execute(&port.db.pool).await.unwrap();
            }
            "retry" => {
                sqlx::raw_sql("CREATE TRIGGER block_cursor BEFORE UPDATE OF last_host_event_sequence ON agent_process_registry WHEN NEW.last_host_event_sequence>2 BEGIN SELECT RAISE(ABORT,'fixture unavailable'); END;")
                .execute(&port.db.pool).await.unwrap();
            }
            _ => {}
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let instance = Uuid::parse_str(host.host_instance_id.as_ref().unwrap()).unwrap();
        sqlx::query("UPDATE agent_process_registry SET host_endpoint=?,host_token='fixture',host_instance_id=?,host_pid=?,host_start_identity=?,host_protocol_version=? WHERE run_attempt_id=?")
            .bind(listener.local_addr().unwrap().to_string()).bind(instance.to_string()).bind(host.host_pid)
            .bind(host.host_start_identity).bind(host.host_protocol_version).bind(attempt.run_attempt_id)
            .execute(&port.db.pool).await.unwrap();
        let service = AgentRunCommandService::new(&port.db.pool, &port);
        let dispatch = |command| {
            let command_id = Uuid::new_v4();
            service.dispatch(AgentRunPortCommandEnvelope {
                schema_version: executors::runtime::AGENT_RUN_COMMAND_SCHEMA_VERSION,
                command_id,
                idempotency_key: command_id.to_string(),
                agent_run_id: request.agent_run_id,
                correlation_id: command_id,
                created_at: Utc::now(),
                command,
            })
        };
        let controls = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let frame: AuthenticatedHostCommand = read_json_frame(&mut stream).await.unwrap();
            assert!(matches!(
                frame.command,
                HostCommand::Control {
                    control: Some(DirectControl::Input { .. }),
                    ..
                }
            ));
            write_json_frame(
                &mut stream,
                &HostResponse {
                    host_instance_id: instance,
                    events: vec![],
                    terminal: false,
                    error: None,
                },
            )
            .await
            .unwrap();
            let (mut stop, _) = listener.accept().await.unwrap();
            drop(listener);
            let frame: AuthenticatedHostCommand = read_json_frame(&mut stop).await.unwrap();
            assert!(matches!(
                frame.command,
                HostCommand::Control {
                    cancel: true,
                    after_sequence: 2,
                    ..
                }
            ));
            // Lose the Cancel reply before or after the observer's
            // connection failures. Neither path is fed a replay page.
            if observer_first {
                port.observe_process_host_inner(&request, &attempt).await;
            }
            drop(stop);
        };
        let commands = async {
            dispatch(AgentRunPortCommand::SubmitInput {
                input_id: id.into(),
                content: "Blue".into(),
            })
            .await
            .unwrap();
            dispatch(AgentRunPortCommand::Cancel {
                reason: "stop".into(),
            })
            .await
        };
        let ((), result) = tokio::join!(controls, commands);

        if case.starts_with("retry") {
            assert!(result.is_err());
            assert_eq!(
                port.load_host_cursor(&attempt).await.unwrap(),
                if terminal { 2 } else { page.len() as u64 }
            );
            let registry: String = sqlx::query_scalar(
                "SELECT registry_status FROM agent_process_registry WHERE run_attempt_id=?",
            )
            .bind(attempt.run_attempt_id)
            .fetch_one(&port.db.pool)
            .await
            .unwrap();
            assert_ne!(registry, "exited");
            assert_eq!(
                port.query(request.agent_run_id).await.unwrap().state.status,
                AgentRunStatus::Cancelling
            );
            sqlx::query("DROP TRIGGER block_cursor")
                .execute(&port.db.pool)
                .await
                .unwrap();
        }
        if case == "retry-stop" {
            // Rebuild the supervisor over only the durable DB and registry.
            // No startup command delivery is involved in resuming the stop.
            let mut restarted = LocalAgentRunPort::new(port.db.clone());
            restarted.process_registry =
                AgentProcessRegistry::new(root.path().join("registry.json"));
            let mut settled = restarted.subscribe_terminal_events();
            restarted.reconcile_process_hosts().await;
            assert_eq!(
                settled.recv().await.unwrap().status,
                AgentRunStatus::Cancelled
            );
            restarted.reconcile_process_hosts().await;
            assert!(settled.try_recv().is_err());
        }
        // A late or restarted observer must not produce a second resolution.
        port.observe_process_host_inner(&request, &attempt).await;
        let cursor = port.load_host_cursor(&attempt).await.unwrap();
        let state = port.query(request.agent_run_id).await.unwrap().state;
        let names = history();
        let status = state.status;
        eprintln!(
            "recovery {case} terminal={terminal} observer_first={observer_first} {status:?} cursor={cursor} {names:?}"
        );
        let invalid = matches!(case, "corrupt" | "foreign-attempt" | "missing-audit");
        let replayable = !invalid && case != "live-host";
        let mut expected = vec!["run.started", "question.requested"];
        if replayable && matches!(case, "duplicate" | "retry" | "retry-stop") {
            expected.push("question.answered");
        }
        expected.push("run.cancelled");
        assert_eq!(names, expected, "{case}");
        assert_eq!(cursor, if replayable { page.len() as u64 } else { 2 });
        assert_eq!(result.is_ok(), !case.starts_with("retry"));
        assert_eq!(status, AgentRunStatus::Cancelled);
        if invalid || !terminal || case == "live-host" {
            assert!(
                state.last_error.is_some(),
                "missing stop diagnostic for {case}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn native_recovery_uses_the_same_proof_for_cancel_and_observer() {
        let mut cases = Vec::new();
        let success = crate::process_host::native_round_trip("duplicate").await;
        let failure = crate::process_host::native_round_trip("write-error").await;
        for (case, frames) in [
            ("duplicate", &success),
            ("write-error", &failure),
            ("missing", &success),
        ] {
            for terminal in [false, true] {
                for observer_first in [false, true] {
                    cases.push(native_cancel_case(
                        case,
                        frames.clone(),
                        terminal,
                        observer_first,
                    ));
                }
            }
        }
        cases.push(native_cancel_case(
            "retry-stop",
            success.clone(),
            false,
            false,
        ));
        for case in [
            "corrupt",
            "foreign-attempt",
            "missing-audit",
            "live-host",
            "retry",
        ] {
            cases.push(native_cancel_case(case, success.clone(), true, false));
        }
        tokio::time::timeout(Duration::from_secs(60), futures::future::join_all(cases))
            .await
            .unwrap();
    }

    async fn replay_fixture(
        root: &Path,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        provider_pid: u32,
        deltas: usize,
        terminal: bool,
    ) -> (
        HostObservation,
        PathBuf,
        Vec<crate::process_host::HostEvent>,
    ) {
        let frames = (0..=deltas).map(|index| {
            if index == deltas {
                serde_json::json!({"method":"item/completed", "params":{"threadId":"fixture-root", "turnId":"fixture-turn", "item":{"id":"answer", "type":"agentMessage", "text":"completed semantic answer"}}})
            } else {
                serde_json::json!({"method":"item/agentMessage/delta", "params":{"threadId":"fixture-root", "turnId":"fixture-turn", "itemId":"answer", "delta":"streaming fragment"}})
            }
        });
        replay_frames(root, request, attempt, provider_pid, frames, terminal).await
    }

    async fn replay_frames(
        root: &Path,
        request: &AgentRunRequestEnvelope,
        attempt: &RunAttemptRequest,
        provider_pid: u32,
        frames: impl Iterator<Item = serde_json::Value>,
        terminal: bool,
    ) -> (
        HostObservation,
        PathBuf,
        Vec<crate::process_host::HostEvent>,
    ) {
        use executors::runtime::{NativeAuditChannel, NativeAuditDirection, NativeAuditFrame};

        use crate::process_host::{HostEvent, journal::HostJournal};
        let instance = Uuid::new_v4();
        let path = root
            .join("runtime/host-events")
            .join(format!("{}-{instance}.v1.jsonl", attempt.run_attempt_id));
        let mut journal = HostJournal::create(&path, attempt.run_attempt_id, instance)
            .await
            .unwrap();
        let mut writer = NativeAuditWriter::create_in(
            root,
            NativeAuditMetadata {
                session_id: request.session_id,
                agent_run_id: request.agent_run_id,
                turn_id: request.turn_id,
                run_attempt_id: attempt.run_attempt_id,
                run_attempt_number: attempt.attempt_number,
                provider_id: "codex".into(),
                runtime_profile_id: request.runtime_profile_id.clone(),
                workspace_path: attempt.workspace.path.clone(),
                runtime_version: None,
                protocol_version: None,
                adapter_version: "1".into(),
                mapper_version: "1".into(),
                created_at: Utc::now(),
            },
        )
        .unwrap();
        let reference = writer
            .append_canonical_input(&request.input, request.correlation_id)
            .unwrap();
        let mut events = vec![HostEvent {
            sequence: 1,
            event_id: Uuid::new_v4(),
            timestamp: Utc::now(),
            payload: HostEventPayload::Started {
                provider_pid,
                process_group_id: None,
                executable: "fixture".into(),
                canonical_input_ref: reference,
                audit_manifest: writer.manifest().clone(),
            },
        }];
        journal.append(events[0].clone()).await.unwrap();
        for (index, value) in frames.enumerate() {
            let frame = NativeAuditFrame::from_bytes(
                index as u64 + 2,
                Utc::now(),
                NativeAuditDirection::Output,
                NativeAuditChannel::Stdout,
                "application/json",
                request.correlation_id,
                &serde_json::to_vec(&value).unwrap(),
            );
            let native_ref = writer.append(frame.clone()).unwrap();
            let executors::executors::provider_adapter::ProviderFrameClassification::Event {
                event,
                ..
            } = DirectProvider::Codex.classify_native_frame(&frame)
            else {
                panic!("fixture must classify")
            };
            let projection = DirectProvider::Codex
                .project_provider_event(&event, writer.manifest())
                .unwrap();
            let host_event = HostEvent {
                sequence: index as u64 + 2,
                event_id: Uuid::new_v4(),
                timestamp: Utc::now(),
                payload: HostEventPayload::Projected {
                    durable_events: projection.durable_events,
                    live_events: projection.live_events,
                    native_ref,
                },
            };
            journal.append(host_event.clone()).await.unwrap();
            if value["type"] == "input_resolved" {
                assert_eq!(journal.committed_sequence(), host_event.sequence);
            }
            events.push(host_event);
        }
        if terminal {
            let event = HostEvent {
                sequence: journal.next_sequence(),
                event_id: Uuid::new_v4(),
                timestamp: Utc::now(),
                payload: HostEventPayload::Terminal {
                    status: AgentRunStatus::Succeeded,
                    error: None,
                    error_event_id: None,
                    exit_code: Some(0),
                    audit_manifest: writer.close().unwrap(),
                },
            };
            journal.append(event.clone()).await.unwrap();
            events.push(event);
        }
        journal.flush().await.unwrap();
        let host = HostObservation {
            host_endpoint: Some("127.0.0.1:1".into()),
            host_token: Some("fixture".into()),
            host_instance_id: Some(instance.to_string()),
            last_host_event_sequence: 0,
            attempt_status: AgentRunStatus::Starting,
            // A distinct start identity proves the original host exited without
            // touching the process which now occupies this PID.
            host_pid: Some(i64::from(std::process::id())),
            host_start_identity: Some("different-boot-and-start".into()),
            pid: None,
            process_group_id: None,
            host_protocol_version: Some(i64::from(HOST_PROTOCOL_VERSION)),
        };
        (host, path, events)
    }

    async fn full_prelaunch_fixture() -> (
        TempDir,
        LocalAgentRunPort,
        AgentRunRequestEnvelope,
        RunAttemptRequest,
    ) {
        let template = setup_runtime_db().await;
        let (mut request, mut attempt) = persisted_codex_run(&template).await;
        let root = TempDir::new().unwrap();
        request.workspace.path = root.path().to_str().unwrap().into();
        attempt.workspace = request.workspace.clone();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
        Workspace::create(
            &pool,
            &db::models::workspace::CreateWorkspace {
                branch: "prelaunch-fixture".into(),
                name: None,
            },
            request.workspace.workspace_id,
        )
        .await
        .unwrap();
        Session::create(
            &pool,
            &db::models::session::CreateSession {
                executor: None,
                name: None,
            },
            request.session_id,
            request.workspace.workspace_id,
        )
        .await
        .unwrap();
        sqlx::query("UPDATE workspaces SET container_ref=? WHERE id=?")
            .bind(&request.workspace.path)
            .bind(request.workspace.workspace_id)
            .execute(&pool)
            .await
            .unwrap();
        (
            root,
            LocalAgentRunPort::new(DBService { pool }),
            request,
            attempt,
        )
    }

    #[tokio::test]
    async fn attachment_setup_gate_uses_current_issue_and_stops_before_host_on_failure() {
        let (root, port, request, attempt) = full_prelaunch_fixture().await;
        let pool = &port.db.pool;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'Attachments','ATT')")
            .bind(project)
            .execute(pool)
            .await
            .unwrap();
        let status = Uuid::new_v4();
        sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order,kind) VALUES(?,?,'Ready','blue',0,'ready')")
            .bind(status).bind(project).execute(pool).await.unwrap();
        let old = Uuid::new_v4();
        let current = Uuid::new_v4();
        for (issue, number) in [(old, 1), (current, 2)] {
            sqlx::query("INSERT INTO local_issues(id,project_id,status_id,issue_number,simple_id,title,sort_order) VALUES(?,?,?,?,?,'Fixture',0)")
                .bind(issue).bind(project).bind(status).bind(number).bind(format!("ATT-{number}"))
                .execute(pool).await.unwrap();
        }
        let workspace = request.workspace.workspace_id;
        sqlx::query(
            "INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)",
        )
        .bind(workspace)
        .bind(project)
        .bind(old)
        .execute(pool)
        .await
        .unwrap();
        port.reserve(request.clone(), attempt.clone())
            .await
            .unwrap();

        let files = services::services::file::FileService::new(pool.clone());
        let old_material = files
            .store_issue_file(b"old", "old.txt", project, old)
            .await
            .unwrap();
        sqlx::query("DELETE FROM local_workspace_links WHERE workspace_id=?")
            .bind(workspace)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)",
        )
        .bind(workspace)
        .bind(project)
        .bind(current)
        .execute(pool)
        .await
        .unwrap();
        let material = files
            .store_issue_file(b"current", "current.txt", project, current)
            .await
            .unwrap();
        let missing = files
            .store_issue_file(b"unavailable", "missing.txt", project, current)
            .await
            .unwrap();
        let original = utils::assets::asset_dir()
            .join("attachments")
            .join(current.to_string())
            .join(&missing.file_path);
        std::fs::remove_file(original).unwrap();
        let copies = root.path().join(utils::path::LVK_ATTACHMENTS_DIR);
        assert!(!copies.exists(), "reservation must not place attachments");

        let state = port.launch_reserved(request.agent_run_id).await.unwrap();
        assert_eq!(state.state.status, AgentRunStatus::Failed);
        assert_eq!(
            std::fs::read(copies.join(&material.file_path)).unwrap(),
            b"current"
        );
        assert!(!copies.join(&old_material.file_path).exists());
        assert!(port.load_host_attachment(&attempt).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn prelaunch_create_ack_and_duplicate_launch_stop_share_the_control_fence() {
        let (_root, port, request, attempt) = full_prelaunch_fixture().await;
        sqlx::raw_sql("CREATE TRIGGER reject_start BEFORE INSERT ON agent_events WHEN json_extract(NEW.event_envelope,'$.payload.data.status')='starting' BEGIN SELECT RAISE(ABORT,'injected Starting failure'); END;")
            .execute(&port.db.pool).await.unwrap();
        assert_eq!(
            port.create(request.clone(), attempt.clone()).await.unwrap(),
            request.agent_run_id
        );
        let cancel = AgentRunPortCommandEnvelope {
            schema_version: executors::runtime::AGENT_RUN_COMMAND_SCHEMA_VERSION,
            command_id: Uuid::new_v4(),
            idempotency_key: "prelaunch-stop".into(),
            agent_run_id: request.agent_run_id,
            correlation_id: request.correlation_id,
            created_at: Utc::now(),
            command: AgentRunPortCommand::Cancel {
                reason: "fixture Stop".into(),
            },
        };
        db::models::agent_runtime::AgentRunCommandRecord::enqueue(&port.db.pool, &cancel)
            .await
            .unwrap();
        let (stop, launch, duplicate) = tokio::join!(
            port.control(cancel, Some(attempt.run_attempt_id)),
            port.launch_reserved(request.agent_run_id),
            port.create(request.clone(), attempt.clone())
        );
        stop.unwrap();
        launch.unwrap();
        assert_eq!(duplicate.unwrap(), request.agent_run_id);
        assert_eq!(
            port.query(request.agent_run_id).await.unwrap().state.status,
            AgentRunStatus::Cancelled
        );
        assert!(!port.prepare_starting(&request, &attempt).await.unwrap());
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agent_run_attempts")
            .fetch_one(&port.db.pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
        sqlx::raw_sql("DROP TRIGGER reject_start")
            .execute(&port.db.pool)
            .await
            .unwrap();
        assert!(
            port.record_starting(&request, &attempt).await.is_err(),
            "a late Starting write must not reopen a cancelled attempt"
        );
        assert_unstarted_reservation_released(&port, &attempt).await;
        assert!(port.children.read().await.is_empty());
    }

    async fn assert_unstarted_reservation_released(
        port: &LocalAgentRunPort,
        attempt: &RunAttemptRequest,
    ) {
        let row: (String, Option<i64>, Option<String>, Option<String>, bool) = sqlx::query_as(
            "SELECT registry_status,pid,process_started_at,observed_exited_at,launch_requested FROM agent_process_registry WHERE run_attempt_id=?")
            .bind(attempt.run_attempt_id).fetch_one(&port.db.pool).await.unwrap();
        assert_eq!(row, ("not_started".into(), None, None, None, false));
        let busy: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agent_process_registry p JOIN agent_run_attempts a ON a.id=p.run_attempt_id WHERE a.agent_run_id=? AND p.registry_status IN ('reserved','spawned','running','unreachable'))")
            .bind(attempt.agent_run_id).fetch_one(&port.db.pool).await.unwrap();
        assert!(!busy);
    }

    async fn request_fixture_launch(port: &LocalAgentRunPort, attempt: &RunAttemptRequest) {
        sqlx::query("UPDATE agent_process_registry SET launch_requested=1 WHERE run_attempt_id=?")
            .bind(attempt.run_attempt_id)
            .execute(&port.db.pool)
            .await
            .unwrap();
    }

    async fn notification_runs() -> (DBService, [(AgentRunRequestEnvelope, RunAttemptRequest); 2]) {
        let db = setup_runtime_db().await;
        let a = persisted_codex_run(&db).await;
        let b = persisted_codex_run(&db).await;
        sqlx::raw_sql("ALTER TABLE local_workspace_links ADD COLUMN project_id BLOB;
          INSERT INTO local_project_statuses(id,project_id,name,kind) VALUES(randomblob(16),randomblob(16),'Ready','ready');
          INSERT INTO local_issues(id,project_id,status_id) SELECT randomblob(16),project_id,id FROM local_project_statuses;
          INSERT INTO local_workspace_links(workspace_id,issue_id,project_id) SELECT w.id,i.id,i.project_id FROM workspaces w,local_issues i;
          ALTER TABLE local_issues ADD COLUMN archived INTEGER DEFAULT 0;
          ALTER TABLE local_issues ADD COLUMN title TEXT DEFAULT 'title';
          ALTER TABLE local_issues ADD COLUMN simple_id TEXT DEFAULT 'T-1';
          CREATE TABLE integration_runs(workspace_id BLOB,project_id BLOB);")
            .execute(&db.pool).await.unwrap();
        (db, [a, b])
    }

    #[tokio::test]
    async fn another_run_during_outbound_admission() {
        for busy in [false, true] {
            let (db, [(a, aa), (b, ba)]) = notification_runs().await;
            let port = LocalAgentRunPort::new(db);
            let (sender, mut started) = tokio::sync::mpsc::unbounded_channel();
            let file = tempfile::NamedTempFile::new().unwrap();
            let jobs = SqlitePoolOptions::new()
                .max_connections(2)
                .connect_with(
                    sqlx::sqlite::SqliteConnectOptions::new()
                        .filename(file.path())
                        .busy_timeout(Duration::from_secs(2)),
                )
                .await
                .unwrap();
            sqlx::query("CREATE TABLE jobs(id INTEGER)")
                .execute(&jobs)
                .await
                .unwrap();
            let lock = if busy {
                Some(jobs.begin_with("BEGIN IMMEDIATE").await.unwrap())
            } else {
                None
            };
            let write = port.event_write_lock.clone();
            let sink = jobs.clone();
            let _registration = db::domain_events::register(
                &port.db.pool,
                Arc::new(move |events| {
                    assert!(write.try_lock().is_ok(), "admission held the shared writer");
                    if events.iter().any(|e| e.name() == "run.failed") {
                        let sink = sink.clone();
                        let handle = tokio::spawn(async move {
                            sqlx::query("INSERT INTO jobs VALUES(1)")
                                .execute(&sink)
                                .await
                                .unwrap();
                        });
                        sender.send(handle).unwrap();
                    }
                }),
            );
            let mut terminal = port.terminal_event_sender.subscribe();
            let start = std::time::Instant::now();
            let (first, second, signal, admission) =
                tokio::time::timeout(Duration::from_secs(1), async {
                    port.append_lifecycle(&a, &aa, AgentRunStatus::Failed)
                        .await
                        .unwrap();
                    let first = start.elapsed();
                    let admission = started.recv().await.unwrap();
                    assert_eq!(terminal.recv().await.unwrap().agent_run_id, a.agent_run_id);
                    let signal = start.elapsed();
                    port.append_lifecycle(&b, &ba, AgentRunStatus::Cancelled)
                        .await
                        .unwrap();
                    assert_eq!(
                        port.query(b.agent_run_id).await.unwrap().state.status,
                        AgentRunStatus::Cancelled
                    );
                    (first, start.elapsed(), signal, admission)
                })
                .await
                .unwrap();
            eprintln!(
                "busy={busy} first_us={} second_us={} terminal_us={}",
                first.as_micros(),
                second.as_micros(),
                signal.as_micros()
            );
            if let Some(lock) = lock {
                assert!(!admission.is_finished());
                lock.rollback().await.unwrap();
            }
            admission.await.unwrap();
        }
    }

    #[tokio::test]
    async fn domain_events_are_published_only_after_a_new_commit() {
        let (db, [(request, attempt), _]) = notification_runs().await;
        let event_id = Uuid::new_v4();
        let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
        let _guard = db::domain_events::register(
            &db.pool,
            Arc::new(move |events| {
                sent.send(events).unwrap();
            }),
        );
        let port = LocalAgentRunPort::new(db);
        let timestamp = Utc::now();
        let append = || {
            port.append_event(
                &request,
                &attempt,
                AgentEventPayload::LifecycleChanged {
                    status: AgentRunStatus::Failed,
                },
                Vec::new(),
                timestamp,
                Some(event_id),
            )
        };
        sqlx::raw_sql("CREATE TRIGGER reject_notification_event BEFORE INSERT ON agent_events BEGIN SELECT RAISE(ABORT,'fixture rollback'); END;")
            .execute(&port.db.pool).await.unwrap();
        assert!(append().await.is_err());
        assert!(received.try_recv().is_err());
        sqlx::query("DROP TRIGGER reject_notification_event")
            .execute(&port.db.pool)
            .await
            .unwrap();
        AgentRunRecord::mark_projection_degraded(&port.db.pool, request.agent_run_id)
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), append())
            .await
            .unwrap()
            .unwrap();
        let events = received.try_recv().unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| e.name() == "run.failed" && e.event_id == event_id)
                .count(),
            1
        );
        let persisted: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_events WHERE event_id=?)")
                .bind(event_id)
                .fetch_one(&port.db.pool)
                .await
                .unwrap();
        assert!(persisted);
        append().await.unwrap();
        assert!(received.try_recv().is_err());
    }

    #[tokio::test]
    async fn prelaunch_recovers_starting_once_and_cancel_never_needs_an_audit_writer() {
        let port = LocalAgentRunPort::new(setup_runtime_db().await);
        let (request, attempt) = persisted_codex_run(&port.db).await;
        request_fixture_launch(&port, &attempt).await;
        sqlx::raw_sql("CREATE TRIGGER reject_start BEFORE INSERT ON agent_events BEGIN SELECT RAISE(ABORT,'injected Starting failure'); END;")
            .execute(&port.db.pool).await.unwrap();
        assert!(!port.prepare_starting(&request, &attempt).await.unwrap());
        assert_eq!(
            port.query(request.agent_run_id).await.unwrap().state.status,
            AgentRunStatus::Pending
        );
        sqlx::raw_sql("DROP TRIGGER reject_start")
            .execute(&port.db.pool)
            .await
            .unwrap();
        assert!(port.prepare_starting(&request, &attempt).await.unwrap());
        assert!(port.prepare_starting(&request, &attempt).await.unwrap());
        assert_eq!(
            port.query(request.agent_run_id)
                .await
                .unwrap()
                .state
                .last_event_sequence,
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT starting_write_attempts FROM agent_process_registry"
            )
            .fetch_one(&port.db.pool)
            .await
            .unwrap(),
            2
        );
        // An unstarted reservation has no Host that can finish a second write.
        assert!(port.confirmed_prelaunch(&attempt).await.unwrap());
        port.append_lifecycle(&request, &attempt, AgentRunStatus::Cancelled)
            .await
            .unwrap();
        assert_eq!(
            port.query(request.agent_run_id).await.unwrap().state.status,
            AgentRunStatus::Cancelled
        );
        assert!(!port.prepare_starting(&request, &attempt).await.unwrap());
        assert!(
            AgentRunRecord::reserve_process_host(
                &port.db.pool,
                attempt.run_attempt_id,
                "127.0.0.1:1",
                "fixture",
                Uuid::new_v4(),
                HOST_PROTOCOL_VERSION,
            )
            .await
            .is_err()
        );
        assert!(port.children.read().await.is_empty());
    }

    #[tokio::test]
    async fn prelaunch_budget_survives_restart_and_terminal_write_failure() {
        let db = setup_runtime_db().await;
        let port = LocalAgentRunPort::new(db.clone());
        let (request, attempt) = persisted_codex_run(&port.db).await;
        request_fixture_launch(&port, &attempt).await;
        sqlx::raw_sql("CREATE TRIGGER reject_events BEFORE INSERT ON agent_events BEGIN SELECT RAISE(ABORT,'injected storage failure'); END;")
            .execute(&port.db.pool).await.unwrap();
        for _ in 0..STARTING_WRITE_LIMIT - 1 {
            assert!(!port.prepare_starting(&request, &attempt).await.unwrap());
        }
        assert!(port.prepare_starting(&request, &attempt).await.is_err());
        // Simulate supervisor restart while DB still rejects terminal writes.
        let recovered = LocalAgentRunPort::new(db);
        recovered.reconcile_prelaunch().await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT starting_write_attempts FROM agent_process_registry"
            )
            .fetch_one(&recovered.db.pool)
            .await
            .unwrap(),
            STARTING_WRITE_LIMIT
        );
        sqlx::raw_sql("DROP TRIGGER reject_events")
            .execute(&recovered.db.pool)
            .await
            .unwrap();
        assert!(
            recovered.record_starting(&request, &attempt).await.is_err(),
            "durable failure intent must fence a late Starting write"
        );
        recovered.reconcile_prelaunch().await.unwrap();
        recovered.reconcile_prelaunch().await.unwrap();
        let state = recovered.query(request.agent_run_id).await.unwrap().state;
        assert_eq!(state.status, AgentRunStatus::Failed);
        assert_eq!(state.last_event_sequence, 2);
        assert!(
            state
                .last_error
                .unwrap()
                .message
                .contains("provider was not launched")
        );
        assert_unstarted_reservation_released(&recovered, &attempt).await;
        assert!(recovered.children.read().await.is_empty());
    }

    #[tokio::test]
    async fn prelaunch_released_failure_diagnostic_survives_database_reopen() {
        let root = tempfile::tempdir().unwrap();
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(root.path().join("fixture.sqlite"))
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await
            .unwrap();
        let port = LocalAgentRunPort::new(setup_runtime_pool(pool).await);
        let (request, attempt) = persisted_codex_run(&port.db).await;
        request_fixture_launch(&port, &attempt).await;
        sqlx::query("UPDATE agent_process_registry SET starting_write_attempts=?")
            .bind(STARTING_WRITE_LIMIT)
            .execute(&port.db.pool)
            .await
            .unwrap();
        sqlx::raw_sql("CREATE TRIGGER reject_diagnostic BEFORE INSERT ON agent_events WHEN json_extract(NEW.event_envelope,'$.payload.type')='error' BEGIN SELECT RAISE(ABORT,'fixture diagnostic failure'); END;")
            .execute(&port.db.pool).await.unwrap();
        port.reconcile_prelaunch().await.unwrap();
        assert_unstarted_reservation_released(&port, &attempt).await;
        assert_eq!(
            port.query(request.agent_run_id)
                .await
                .unwrap()
                .state
                .last_event_sequence,
            1
        );
        sqlx::raw_sql("DROP TRIGGER reject_diagnostic")
            .execute(&port.db.pool)
            .await
            .unwrap();
        port.db.pool.close().await;
        drop(port);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        let recovered = LocalAgentRunPort::new(DBService { pool });
        recovered.reconcile_prelaunch().await.unwrap();
        recovered.reconcile_prelaunch().await.unwrap();
        assert_unstarted_reservation_released(&recovered, &attempt).await;
        let state = recovered.query(request.agent_run_id).await.unwrap().state;
        assert_eq!(state.status, AgentRunStatus::Failed);
        assert_eq!(state.last_event_sequence, 2);
        let pending: bool =
            sqlx::query_scalar("SELECT starting_failure_pending FROM agent_process_registry")
                .fetch_one(&recovered.db.pool)
                .await
                .unwrap();
        assert!(!pending);
        recovered.db.pool.close().await;
    }

    #[tokio::test]
    async fn prelaunch_retry_failure_does_not_inherit_previous_terminal_status() {
        let port = LocalAgentRunPort::new(setup_runtime_db().await);
        let (request, first) = persisted_codex_run(&port.db).await;
        let mut existing = port.subscribe(request.agent_run_id).await.unwrap();
        port.append_lifecycle(&request, &first, AgentRunStatus::Cancelled)
            .await
            .unwrap();
        let mut reconnect = port.subscribe(request.agent_run_id).await.unwrap();
        let replay = reconnect.next().await.unwrap();
        assert!(matches!(
            replay.payload,
            AgentEventPayload::LifecycleChanged {
                status: AgentRunStatus::Cancelled
            }
        ));
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), existing.next())
                .await
                .unwrap()
                .unwrap(),
            replay
        );
        let retry = RunAttemptRequest {
            run_attempt_id: Uuid::new_v4(),
            request_id: Uuid::new_v4(),
            idempotency_key: "prelaunch-retry".into(),
            attempt_number: 2,
            mode: RunAttemptMode::Restart,
            ..first
        };
        AgentRunRecord::persist_retry_attempt_before_launch(&port.db.pool, &request, &retry)
            .await
            .unwrap();
        sqlx::raw_sql("CREATE TRIGGER reject_start BEFORE INSERT ON agent_events WHEN json_extract(NEW.event_envelope,'$.payload.data.status')='starting' BEGIN SELECT RAISE(ABORT,'Starting unavailable'); END;")
            .execute(&port.db.pool).await.unwrap();
        for _ in 0..STARTING_WRITE_LIMIT {
            assert!(!port.prepare_starting(&request, &retry).await.unwrap());
        }
        let state = port.query(request.agent_run_id).await.unwrap().state;
        assert_eq!(state.status, AgentRunStatus::Failed);
        assert_eq!(state.last_run_attempt_id, Some(retry.run_attempt_id));
        assert_eq!(state.last_event_sequence, 2);
        assert!(state.last_error.is_some());

        for sequence in 1..=2 {
            let event = tokio::time::timeout(Duration::from_secs(2), existing.next())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(event.run_attempt_id, retry.run_attempt_id);
            assert_eq!(event.sequence, sequence);
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(2), reconnect.next())
                    .await
                    .unwrap()
                    .unwrap(),
                event
            );
        }
        drop(existing);
        drop(reconnect);
        assert!(port.event_senders.senders.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn prelaunch_partial_failure_event_redelivery_is_idempotent() {
        let port = LocalAgentRunPort::new(setup_runtime_db().await);
        let (request, attempt) = persisted_codex_run(&port.db).await;
        request_fixture_launch(&port, &attempt).await;
        sqlx::query("UPDATE agent_process_registry SET starting_write_attempts=?")
            .bind(STARTING_WRITE_LIMIT)
            .execute(&port.db.pool)
            .await
            .unwrap();
        sqlx::raw_sql("CREATE TRIGGER reject_terminal BEFORE INSERT ON agent_events WHEN json_extract(NEW.event_envelope,'$.payload.type')='error' BEGIN SELECT RAISE(ABORT,'terminal write rejected'); END;")
            .execute(&port.db.pool).await.unwrap();
        port.reconcile_prelaunch().await.unwrap();
        assert_eq!(
            port.query(request.agent_run_id)
                .await
                .unwrap()
                .state
                .last_event_sequence,
            1
        );
        sqlx::raw_sql("DROP TRIGGER reject_terminal")
            .execute(&port.db.pool)
            .await
            .unwrap();
        port.reconcile_prelaunch().await.unwrap();
        assert_eq!(
            port.query(request.agent_run_id)
                .await
                .unwrap()
                .state
                .last_event_sequence,
            2
        );
    }

    #[tokio::test]
    async fn prelaunch_setup_wait_and_host_reservation_are_not_failed_or_replaced() {
        let port = LocalAgentRunPort::new(setup_runtime_db().await);
        let (request, attempt) = persisted_codex_run(&port.db).await;
        // No launch receipt: a legitimate setup reservation is untouched.
        port.reconcile_prelaunch().await.unwrap();
        assert!(!port.prepare_starting(&request, &attempt).await.unwrap());
        assert_eq!(
            port.query(request.agent_run_id)
                .await
                .unwrap()
                .state
                .last_event_sequence,
            0
        );
        request_fixture_launch(&port, &attempt).await;
        // ACK loss: a host fence without pid is NOT proof of no launch.
        assert!(port.prepare_starting(&request, &attempt).await.unwrap());
        AgentRunRecord::reserve_process_host(
            &port.db.pool,
            attempt.run_attempt_id,
            "127.0.0.1:1",
            "fixture",
            Uuid::new_v4(),
            HOST_PROTOCOL_VERSION,
        )
        .await
        .unwrap();
        assert!(port.load_host_attachment(&attempt).await.unwrap().is_some());
        assert!(!port.confirmed_prelaunch(&attempt).await.unwrap());
        assert!(port.prepare_starting(&request, &attempt).await.is_err());
        port.reconcile_prelaunch().await.unwrap();
        assert_eq!(
            port.query(request.agent_run_id).await.unwrap().state.status,
            AgentRunStatus::Starting
        );
        assert!(port.children.read().await.is_empty());
        let launch = FrozenDirectProviderLaunchSpec::new(
            request.intent,
            &request.input.content,
            &attempt,
            DirectProvider::Codex,
            test_execution_env(&attempt.workspace.path),
        )
        .unwrap();
        for protocol in [None, Some(1_i64), Some(999)] {
            sqlx::query(
                "UPDATE agent_process_registry SET host_protocol_version=? WHERE run_attempt_id=?",
            )
            .bind(protocol)
            .bind(attempt.run_attempt_id)
            .execute(&port.db.pool)
            .await
            .unwrap();
            assert!(matches!(
                port.launch_process_host(&request, &attempt, DirectProvider::Codex, &launch).await,
                Err(AgentRunPortError::Rejected(reason)) if reason.contains("unsupported process host protocol")
            ));
            assert!(matches!(
                port.load_host_attachment(&attempt).await,
                Err(AgentRunPortError::Rejected(_))
            ));
            assert!(matches!(
                port.attach_process_host(attempt.run_attempt_id).await,
                Err(AgentRunPortError::Rejected(_))
            ));
            assert!(!port.confirmed_prelaunch(&attempt).await.unwrap());
            assert_eq!(port.load_host_cursor(&attempt).await.unwrap(), 0);
        }
    }

    #[tokio::test]
    async fn prelaunch_real_sqlite_busy_does_not_consume_budget_or_lose_identity() {
        let root = TempDir::new().unwrap();
        let path = root.path().join("busy.sqlite");
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .busy_timeout(Duration::ZERO);
        let pool = SqlitePoolOptions::new()
            .max_connections(3)
            .connect_with(options)
            .await
            .unwrap();
        let port = LocalAgentRunPort::new(setup_runtime_pool(pool).await);
        let (request, attempt) = persisted_codex_run(&port.db).await;
        request_fixture_launch(&port, &attempt).await;
        let mut blocker = port.db.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let error = port.prepare_starting(&request, &attempt).await.unwrap_err();
        assert!(error.to_string().contains("locked"), "{error}");
        assert_eq!(
            port.query(request.agent_run_id).await.unwrap().state.status,
            AgentRunStatus::Pending
        );
        sqlx::query("SELECT 1")
            .execute(&mut *blocker)
            .await
            .unwrap();
        blocker.rollback().await.unwrap();
        // Hold the event boundary until the budget is durably consumed, then
        // contend with the actual Starting transaction rather than its receipt.
        let event_guard = port.event_write_lock.lock().await;
        let retry_port = port.clone();
        let retry_request = request.clone();
        let retry_attempt = attempt.clone();
        let writer = tokio::spawn(async move {
            retry_port
                .prepare_starting(&retry_request, &retry_attempt)
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                // busy_timeout=0 deliberately exposes contention to the writer
                // under test. Its independent observer may race the receipt's
                // commit too; keep observing within the existing bounded wait.
                let count = match sqlx::query_scalar::<_, i64>(
                    "SELECT starting_write_attempts FROM agent_process_registry",
                )
                .fetch_one(&port.db.pool)
                .await
                {
                    Ok(count) => count,
                    Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("5") => {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                        continue;
                    }
                    Err(error) => panic!("budget observation failed: {error}"),
                };
                if count == 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let blocker = port.db.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        drop(event_guard);
        assert!(!writer.await.unwrap().unwrap());
        assert_eq!(
            port.query(request.agent_run_id)
                .await
                .unwrap()
                .state
                .last_event_sequence,
            0
        );
        blocker.rollback().await.unwrap();
        assert!(port.prepare_starting(&request, &attempt).await.unwrap());
        assert!(port.prepare_starting(&request, &attempt).await.unwrap());
        assert_eq!(
            port.query(request.agent_run_id)
                .await
                .unwrap()
                .state
                .last_event_sequence,
            1
        );
        port.db.pool.close().await;
    }

    #[tokio::test]
    async fn starting_write_failure_is_not_an_observation_and_retry_is_idempotent() {
        let port = LocalAgentRunPort::new(setup_runtime_db().await);
        let (request, attempt) = persisted_codex_run(&port.db).await;
        sqlx::raw_sql("CREATE TRIGGER reject_start BEFORE INSERT ON agent_events BEGIN SELECT RAISE(ABORT,'injected write failure'); END;")
            .execute(&port.db.pool).await.unwrap();
        assert!(port.record_starting(&request, &attempt).await.is_err());
        let state = port.query(request.agent_run_id).await.unwrap().state;
        assert_eq!(state.status, AgentRunStatus::Pending);
        assert_eq!(
            state.projection_status,
            executors::runtime::ProjectionStatus::Current
        );
        assert_eq!(state.last_event_sequence, 0);
        assert!(port.children.read().await.is_empty());
        sqlx::raw_sql("DROP TRIGGER reject_start")
            .execute(&port.db.pool)
            .await
            .unwrap();
        port.record_starting(&request, &attempt).await.unwrap();
        port.record_starting(&request, &attempt).await.unwrap();
        let state = port.query(request.agent_run_id).await.unwrap().state;
        assert_eq!(state.status, AgentRunStatus::Starting);
        assert_eq!(state.last_event_sequence, 1);
        assert_eq!(
            state.projection_status,
            executors::runtime::ProjectionStatus::Current
        );
    }

    #[tokio::test]
    async fn admitted_cancel_cannot_follow_a_retry_while_waiting_for_the_run_lock() {
        use services::services::agent_runtime::AgentRunCommandService;
        let (root, mut port, request, first) = notification_host().await;
        port.process_registry = AgentProcessRegistry::new(root.path().join("registry.json"));
        let (_, _, page) =
            replay_fixture(root.path(), &request, &first, i32::MAX as u32, 0, true).await;
        let guard = port
            .command_locks
            .get(request.agent_run_id)
            .await
            .lock_owned()
            .await;
        let command_id = Uuid::new_v4();
        let service = AgentRunCommandService::new(&port.db.pool, &port);
        let delivery = service.dispatch(AgentRunPortCommandEnvelope {
            schema_version: executors::runtime::AGENT_RUN_COMMAND_SCHEMA_VERSION,
            command_id,
            idempotency_key: command_id.to_string(),
            agent_run_id: request.agent_run_id,
            correlation_id: command_id,
            created_at: Utc::now(),
            command: AgentRunPortCommand::Cancel {
                reason: "cancel first".into(),
            },
        });
        let retry = RunAttemptRequest {
            run_attempt_id: Uuid::new_v4(),
            request_id: Uuid::new_v4(),
            idempotency_key: "retry-start".into(),
            attempt_number: 2,
            mode: RunAttemptMode::Restart,
            ..first.clone()
        };
        let switch = async {
            while !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM agent_run_commands WHERE command_id=? AND delivery_status='delivering')")
                .bind(command_id).fetch_one(&port.db.pool).await.unwrap() {
                tokio::task::yield_now().await;
            }
            port.append_lifecycle(&request, &first, AgentRunStatus::Failed)
                .await
                .unwrap();
            AgentRunRecord::persist_retry_attempt_before_launch(&port.db.pool, &request, &retry)
                .await
                .unwrap();
            port.apply_host_events(&request, &first, page.clone())
                .await
                .unwrap();
            port.record_starting(&request, &retry).await.unwrap();
            drop(guard);
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(delivery, switch)
        })
        .await
        .unwrap();
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("command attempt was replaced")
        );
        port.apply_host_events(&request, &first, page)
            .await
            .unwrap();
        let state = port.query(request.agent_run_id).await.unwrap().state;
        assert_eq!(state.last_run_attempt_id, Some(retry.run_attempt_id));
        assert_eq!(state.status, AgentRunStatus::Starting);
        assert_eq!(port.load_host_cursor(&first).await.unwrap(), 0);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn retry_start_uses_attempt_identity_and_is_idempotent() {
        let root = TempDir::new().unwrap();
        let mut port = LocalAgentRunPort::new(setup_runtime_db().await);
        port.process_registry = AgentProcessRegistry::new(root.path().join("registry.json"));
        let (request, initial) = persisted_codex_run(&port.db).await;
        let (_, _, first) =
            replay_fixture(root.path(), &request, &initial, i32::MAX as u32, 0, true).await;
        port.apply_host_events(&request, &initial, vec![first[0].clone()])
            .await
            .unwrap();
        let cancelled = LocalAgentRunPort::staged_event(
            &request,
            &initial,
            AgentEventPayload::LifecycleChanged {
                status: AgentRunStatus::Cancelled,
            },
            vec![],
            Utc::now(),
            None,
        );
        AgentEventRecord::append_and_project_host_batch(
            &port.db.pool,
            &[cancelled],
            &[],
            &[],
            initial.run_attempt_id,
            1,
            None,
        )
        .await
        .unwrap();
        let retry = RunAttemptRequest {
            run_attempt_id: Uuid::new_v4(),
            request_id: Uuid::new_v4(),
            idempotency_key: "retry-start".into(),
            attempt_number: 2,
            mode: RunAttemptMode::Restart,
            ..initial.clone()
        };
        AgentRunRecord::persist_retry_attempt_before_launch(&port.db.pool, &request, &retry)
            .await
            .unwrap();
        let mut starting = LocalAgentRunPort::staged_event(
            &request,
            &retry,
            AgentEventPayload::LifecycleChanged {
                status: AgentRunStatus::Starting,
            },
            vec![],
            Utc::now(),
            None,
        );
        starting.sequence = 1;
        AgentEventRecord::append_and_project(&port.db.pool, &starting)
            .await
            .unwrap();
        let (_, _, events) =
            replay_fixture(root.path(), &request, &retry, i32::MAX as u32, 0, true).await;
        assert_eq!(
            LocalAgentRunPort::startup_input_event_id(&request, &initial),
            request.input.message_id
        );
        assert_ne!(
            LocalAgentRunPort::startup_input_event_id(&request, &retry),
            request.input.message_id
        );
        port.apply_host_events(&request, &retry, events)
            .await
            .unwrap();
        let terminal = port.query(request.agent_run_id).await.unwrap().state;
        assert_eq!(terminal.status, AgentRunStatus::Succeeded);
        assert_eq!(terminal.projection_status, ProjectionStatus::Current);
        // The next Retry projects Running. Same-attempt redelivery is idempotent.
        let next = RunAttemptRequest {
            run_attempt_id: Uuid::new_v4(),
            request_id: Uuid::new_v4(),
            idempotency_key: "retry-next".into(),
            attempt_number: 3,
            ..retry.clone()
        };
        AgentRunRecord::persist_retry_attempt_before_launch(&port.db.pool, &request, &next)
            .await
            .unwrap();
        let mut starting = LocalAgentRunPort::staged_event(
            &request,
            &next,
            AgentEventPayload::LifecycleChanged {
                status: AgentRunStatus::Starting,
            },
            vec![],
            Utc::now(),
            None,
        );
        starting.sequence = 1;
        AgentEventRecord::append_and_project(&port.db.pool, &starting)
            .await
            .unwrap();
        let (_, _, fresh) =
            replay_fixture(root.path(), &request, &next, i32::MAX as u32, 0, true).await;
        assert_ne!(
            LocalAgentRunPort::startup_input_event_id(&request, &retry),
            LocalAgentRunPort::startup_input_event_id(&request, &next)
        );
        for _ in 0..2 {
            port.apply_host_events(&request, &next, vec![fresh[0].clone()])
                .await
                .unwrap();
        }
        let running = port.query(request.agent_run_id).await.unwrap().state;
        assert_eq!(running.status, AgentRunStatus::Running);
        assert_eq!(running.projection_status, ProjectionStatus::Current);
        assert!(
            running.terminal_output.is_none(),
            "past candidate is not new completion"
        );
        port.apply_host_events(&request, &next, fresh[1..].to_vec())
            .await
            .unwrap();
        assert_eq!(
            port.query(request.agent_run_id).await.unwrap().state.status,
            AgentRunStatus::Succeeded
        );
        assert!(
            port.children.read().await.is_empty(),
            "fixture never launches a provider"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn dead_host_replay_preserves_audit_compacts_deltas_and_is_idempotent() {
        use executors::runtime::AuditBundle;
        let root = TempDir::new().unwrap();
        let mut port = LocalAgentRunPort::new(setup_runtime_db().await);
        port.process_registry = AgentProcessRegistry::new(root.path().join("registry.json"));
        let (request, attempt) = persisted_codex_run(&port.db).await;
        let (host, _, events) =
            replay_fixture(root.path(), &request, &attempt, i32::MAX as u32, 1000, true).await;
        let host_started_at = events[0].timestamp;
        let started = std::time::Instant::now();
        assert!(
            port.recover_dead_process_host_in(&request, &attempt, &host, root.path())
                .await
                .unwrap()
        );
        assert_eq!(
            port.query(request.agent_run_id).await.unwrap().state.status,
            AgentRunStatus::Succeeded
        );
        assert_eq!(port.load_host_cursor(&attempt).await.unwrap(), 1003);
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM agent_events WHERE agent_run_id = ?")
                .bind(request.agent_run_id)
                .fetch_one(&port.db.pool)
                .await
                .unwrap();
        assert_eq!(
            count, 4,
            "initial user, running, completed assistant, terminal only"
        );
        let directory = root.path().join(utils::native_audit::attempt_relative_dir(
            request.session_id,
            request.agent_run_id,
            attempt.run_attempt_id,
        ));
        let audit = AuditBundle::read(&directory).unwrap();
        assert_eq!(audit.manifest().frame_count, 1002);
        // A server restart creates new in-memory observers but retains cursor.
        let mut restarted = LocalAgentRunPort::new(port.db.clone());
        restarted.process_registry = port.process_registry.clone();
        assert!(
            restarted
                .recover_dead_process_host_in(&request, &attempt, &host, root.path())
                .await
                .unwrap()
        );
        restarted
            .apply_host_events(&request, &attempt, events)
            .await
            .unwrap();
        let after: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM agent_events WHERE agent_run_id = ?")
                .bind(request.agent_run_id)
                .fetch_one(&port.db.pool)
                .await
                .unwrap();
        assert_eq!(after, count);
        let saved_started_at: chrono::DateTime<Utc> = sqlx::query_scalar(
            "SELECT process_started_at FROM agent_process_registry WHERE run_attempt_id=?",
        )
        .bind(attempt.run_attempt_id)
        .fetch_one(&port.db.pool)
        .await
        .unwrap();
        assert_eq!(
            saved_started_at, host_started_at,
            "recovery/replay must retain the host start timestamp, not receipt time"
        );
        let canonical: Vec<sqlx::types::Json<AgentEventEnvelope>> =
            sqlx::query_scalar("SELECT event_envelope FROM agent_events WHERE agent_run_id=?")
                .bind(request.agent_run_id)
                .fetch_all(&port.db.pool)
                .await
                .unwrap();
        let running = canonical
            .iter()
            .find(|event| {
                matches!(
                    event.payload,
                    AgentEventPayload::LifecycleChanged {
                        status: AgentRunStatus::Running
                    }
                )
            })
            .unwrap();
        assert_eq!(running.timestamp, host_started_at);
        eprintln!(
            "host recovery fixture: raw=1002 canonical=4 replay_ms={}",
            started.elapsed().as_millis()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn dead_host_does_not_complete_with_a_live_provider_and_recovers_partial_tail_as_crashed()
    {
        let (root, mut port, request, attempt) = notification_host().await;
        port.process_registry = AgentProcessRegistry::new(root.path().join("registry.json"));
        let frames = crate::process_host::native_round_trip("duplicate").await;
        let history = recovery_history(&port, frames[0]["input_id"].as_str().unwrap());
        let (mut host, _, _) = replay_frames(
            root.path(),
            &request,
            &attempt,
            std::process::id(),
            frames.into_iter(),
            true,
        )
        .await;
        assert!(matches!(
            port.recover_dead_process_host_in(&request, &attempt, &host, root.path())
                .await,
            Err(AgentRunPortError::Unavailable(_))
        ));
        assert_eq!(port.load_host_cursor(&attempt).await.unwrap(), 1);
        assert_eq!(
            port.query(request.agent_run_id).await.unwrap().state.status,
            AgentRunStatus::Running
        );
        assert_eq!(history(), ["run.started"]);
        host.host_pid = None;
        assert!(!port.host_is_confirmed_absent(&host).await);
        host.host_pid = Some(i64::from(std::process::id()));
        host.host_start_identity =
            crate::agent_process_registry::process_start_identity(std::process::id()).unwrap();
        assert!(!port.host_is_confirmed_absent(&host).await);

        let mut port = LocalAgentRunPort::new(setup_runtime_db().await);
        port.process_registry = AgentProcessRegistry::new(root.path().join("tail-registry.json"));
        let (request, attempt) = persisted_codex_run(&port.db).await;
        let (host, path, _) =
            replay_fixture(root.path(), &request, &attempt, i32::MAX as u32, 0, false).await;
        use tokio::io::AsyncWriteExt;
        tokio::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .await
            .unwrap()
            .write_all(b"{unfinished")
            .await
            .unwrap();
        assert!(
            port.recover_dead_process_host_in(&request, &attempt, &host, root.path())
                .await
                .unwrap()
        );
        assert_eq!(
            port.query(request.agent_run_id).await.unwrap().state.status,
            AgentRunStatus::Crashed
        );
        assert_eq!(port.load_host_cursor(&attempt).await.unwrap(), 2);
    }

    #[tokio::test]
    async fn host_gaps_and_foreign_attempts_have_no_persistence_side_effects() {
        let root = TempDir::new().unwrap();
        let mut port = LocalAgentRunPort::new(setup_runtime_db().await);
        port.process_registry = AgentProcessRegistry::new(root.path().join("registry.json"));
        let (request, attempt) = persisted_codex_run(&port.db).await;
        let (_, _, events) =
            replay_fixture(root.path(), &request, &attempt, i32::MAX as u32, 0, true).await;
        assert!(
            port.apply_host_events(&request, &attempt, events[1..].to_vec())
                .await
                .is_err()
        );
        let mut foreign = events.clone();
        if let HostEventPayload::Started { audit_manifest, .. } = &mut foreign[0].payload {
            audit_manifest.run_attempt_id = Uuid::new_v4();
        }
        assert!(
            port.apply_host_events(&request, &attempt, foreign)
                .await
                .is_err()
        );
        assert_eq!(port.load_host_cursor(&attempt).await.unwrap(), 0);
        assert!(port.process_registry.entries().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn no_change_terminal_notification_observes_exit_and_replays_without_new_events() {
        let root = TempDir::new().unwrap();
        let mut port = LocalAgentRunPort::new(setup_runtime_db().await);
        port.process_registry = AgentProcessRegistry::new(root.path().join("registry.json"));
        let (request, attempt) = persisted_codex_run(&port.db).await;
        let mut terminal = port.terminal_event_sender.subscribe();
        let (_, _, events) =
            replay_fixture(root.path(), &request, &attempt, i32::MAX as u32, 1, true).await;
        port.apply_host_events(&request, &attempt, vec![events[0].clone()])
            .await
            .unwrap();
        assert!(terminal.try_recv().is_err());
        let mut live = port.subscribe_live_events(request.agent_run_id);
        port.apply_host_events(&request, &attempt, events[1..].to_vec())
            .await
            .unwrap();
        let delta = tokio::time::timeout(Duration::from_secs(2), live.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(delta.run_attempt_id, attempt.run_attempt_id);
        assert!(matches!(
            delta.payload,
            executors::runtime::AgentLiveEventPayload::MessageDelta { .. }
        ));
        drop(live);
        assert!(port.live_event_senders.senders.lock().unwrap().is_empty());
        assert!(port.event_senders.senders.lock().unwrap().is_empty());
        let notification = terminal.try_recv().unwrap();
        assert_eq!(notification.status, AgentRunStatus::Succeeded);
        let status: String = sqlx::query_scalar(
            "SELECT registry_status FROM agent_process_registry WHERE run_attempt_id=?",
        )
        .bind(attempt.run_attempt_id)
        .fetch_one(&port.db.pool)
        .await
        .unwrap();
        assert_eq!(status, "exited");
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM agent_events WHERE agent_run_id=?")
                .bind(request.agent_run_id)
                .fetch_one(&port.db.pool)
                .await
                .unwrap();
        port.apply_host_events(&request, &attempt, events[1..].to_vec())
            .await
            .unwrap();
        assert_eq!(
            terminal.try_recv().unwrap().agent_run_id,
            request.agent_run_id
        );
        let after: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM agent_events WHERE agent_run_id=?")
                .bind(request.agent_run_id)
                .fetch_one(&port.db.pool)
                .await
                .unwrap();
        assert_eq!(count, after);
        // A late ACK for this attempt cannot borrow a newer attempt's success
        // while the newer process still has no durable exit observation.
        let newer = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,attempt_number,mode,transport,schema_version,payload_version,capability_snapshot,request_envelope,status,projection_status) SELECT ?,agent_run_id,turn_id,?,?,2,mode,transport,schema_version,payload_version,capability_snapshot,request_envelope,'succeeded',projection_status FROM agent_run_attempts WHERE id=?")
            .bind(newer).bind(Uuid::new_v4()).bind(newer.to_string()).bind(attempt.run_attempt_id).execute(&port.db.pool).await.unwrap();
        sqlx::query("UPDATE agent_run_state SET last_run_attempt_id=? WHERE agent_run_id=?")
            .bind(newer)
            .bind(request.agent_run_id)
            .execute(&port.db.pool)
            .await
            .unwrap();
        port.apply_host_events(&request, &attempt, events[1..].to_vec())
            .await
            .unwrap();
        assert!(terminal.try_recv().is_err());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn replay_corruption_and_unknown_protocol_fail_closed_without_advancing_cursor() {
        let root = TempDir::new().unwrap();
        let mut port = LocalAgentRunPort::new(setup_runtime_db().await);
        port.process_registry = AgentProcessRegistry::new(root.path().join("registry.json"));
        let (request, attempt) = persisted_codex_run(&port.db).await;
        let (mut host, path, _) =
            replay_fixture(root.path(), &request, &attempt, i32::MAX as u32, 0, true).await;
        for protocol in [None, Some(1_i64), Some(999)] {
            host.host_protocol_version = protocol;
            assert!(matches!(
                port.recover_dead_process_host_in(&request, &attempt, &host, root.path())
                    .await,
                Err(AgentRunPortError::Rejected(_))
            ));
            assert_eq!(port.load_host_cursor(&attempt).await.unwrap(), 0);
        }
        host.host_protocol_version = Some(i64::from(HOST_PROTOCOL_VERSION));
        let mut bytes = tokio::fs::read(&path).await.unwrap();
        tokio::fs::write(&path, b"").await.unwrap();
        port.append_lifecycle(&request, &attempt, AgentRunStatus::Cancelling)
            .await
            .unwrap();
        assert!(matches!(
            port.recover_dead_process_host_in(&request, &attempt, &host, root.path())
                .await,
            Err(AgentRunPortError::Unavailable(_))
        ));
        assert_eq!(
            port.query(request.agent_run_id).await.unwrap().state.status,
            AgentRunStatus::Cancelling
        );
        bytes[0] = b'!';
        tokio::fs::write(&path, bytes).await.unwrap();
        let error = port
            .recover_dead_process_host_in(&request, &attempt, &host, root.path())
            .await
            .unwrap_err();
        assert!(matches!(error, AgentRunPortError::Rejected(_)));
        port.record_host_recovery_failure(&request, &attempt, &error.to_string())
            .await
            .unwrap();
        port.record_host_recovery_failure(&request, &attempt, &error.to_string())
            .await
            .unwrap();
        assert_eq!(port.load_host_cursor(&attempt).await.unwrap(), 0);
        let state = port.query(request.agent_run_id).await.unwrap().state;
        assert_eq!(
            state.projection_status,
            ProjectionStatus::ProjectionDegraded
        );
        assert!(!state.status.is_terminal());
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM agent_events WHERE agent_run_id = ?")
                .bind(request.agent_run_id)
                .fetch_one(&port.db.pool)
                .await
                .unwrap();
        assert_eq!(count, 2, "one cancellation and one durable diagnostic");
        assert!(port.process_registry.entries().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn host_projection_failure_retries_the_identical_page_without_cursor_loss() {
        let root = TempDir::new().unwrap();
        let mut port = LocalAgentRunPort::new(setup_runtime_db().await);
        port.process_registry = AgentProcessRegistry::new(root.path().join("registry.json"));
        let (request, attempt) = persisted_codex_run(&port.db).await;
        let (_, _, events) =
            replay_fixture(root.path(), &request, &attempt, i32::MAX as u32, 0, true).await;
        sqlx::raw_sql("CREATE TRIGGER reject_event BEFORE INSERT ON agent_events BEGIN SELECT RAISE(ABORT, 'fixture write failure'); END;")
            .execute(&port.db.pool).await.unwrap();
        assert!(
            port.apply_host_events(&request, &attempt, events.clone())
                .await
                .is_err()
        );
        assert_eq!(port.load_host_cursor(&attempt).await.unwrap(), 0);
        assert_eq!(
            port.query(request.agent_run_id)
                .await
                .unwrap()
                .state
                .projection_status,
            ProjectionStatus::Current
        );
        sqlx::raw_sql("DROP TRIGGER reject_event")
            .execute(&port.db.pool)
            .await
            .unwrap();
        port.apply_host_events(&request, &attempt, events.clone())
            .await
            .unwrap();
        port.apply_host_events(&request, &attempt, events)
            .await
            .unwrap();
        assert_eq!(port.load_host_cursor(&attempt).await.unwrap(), 3);
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM agent_events WHERE agent_run_id = ?")
                .bind(request.agent_run_id)
                .fetch_one(&port.db.pool)
                .await
                .unwrap();
        assert_eq!(count, 4);
        assert!(port.process_registry.entries().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn exit_failure_rolls_back_terminal_and_cursor_before_replay() {
        let root = TempDir::new().unwrap();
        let mut port = LocalAgentRunPort::new(setup_runtime_db().await);
        port.process_registry = AgentProcessRegistry::new(root.path().join("registry.json"));
        let (request, attempt) = persisted_codex_run(&port.db).await;
        let (_, _, events) =
            replay_fixture(root.path(), &request, &attempt, i32::MAX as u32, 0, true).await;
        sqlx::raw_sql("CREATE TRIGGER reject_exit BEFORE UPDATE ON agent_process_registry WHEN NEW.registry_status = 'exited' BEGIN SELECT RAISE(ABORT, 'fixture exit write failure'); END;")
            .execute(&port.db.pool).await.unwrap();
        assert!(
            port.apply_host_events(&request, &attempt, events.clone())
                .await
                .is_err()
        );
        assert_eq!(port.load_host_cursor(&attempt).await.unwrap(), 0);
        assert!(
            !port
                .query(request.agent_run_id)
                .await
                .unwrap()
                .state
                .status
                .is_terminal()
        );
        sqlx::raw_sql("DROP TRIGGER reject_exit")
            .execute(&port.db.pool)
            .await
            .unwrap();
        port.apply_host_events(&request, &attempt, events)
            .await
            .unwrap();
        let (status, exit_code): (String, Option<i64>) = sqlx::query_as("SELECT registry_status, exit_code FROM agent_process_registry WHERE run_attempt_id = ?")
            .bind(attempt.run_attempt_id).fetch_one(&port.db.pool).await.unwrap();
        assert_eq!(status, "exited");
        assert_eq!(exit_code, Some(0));
        assert!(port.process_registry.entries().await.unwrap().is_empty());
    }

    #[test]
    fn help_separates_reference_and_user_question() {
        let sha = "a".repeat(40);
        let input = format!(
            "LVK_HELP_SOURCE_COMMIT: {sha}\nLVK_HELP_BUILD_REVISION: {sha}\n\nUser question:\n/fast とは何ですか？"
        );
        let (developer, question) = help_input(&input).unwrap();
        assert!(developer.contains(&sha));
        for required in [
            "do not implement",
            "private settings or secrets",
            "never invent PR rules",
            "explicit commit diffs",
            "normal provider permissions",
        ] {
            assert!(developer.contains(required));
        }
        assert!(!developer.contains("/fast とは何ですか？"));
        assert!(help_input(&input.replace(&sha, "arbitrary text")).is_none());
        assert_eq!(question, "/fast とは何ですか？");
    }

    #[test]
    fn inherited_review_survives_host_preset_reload() {
        let instance = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "agent_run_port::tests::inherited_review_host_worker",
                "--ignored",
                "--nocapture",
            ])
            .env("LVK_INSTANCE_DIR", instance.path())
            .env("LVK_REVIEW_HOST_TEST", "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test]
    #[ignore = "invoked with an isolated instance by inherited_review_survives_host_preset_reload"]
    async fn inherited_review_host_worker() {
        use executors::{
            executors::provider_adapter::{launch_direct_provider, resolve_execution_mode},
            profile::{ExecutionMode, ExecutorConfigs},
        };

        assert_eq!(std::env::var("LVK_REVIEW_HOST_TEST").as_deref(), Ok("1"));
        let instance = PathBuf::from(std::env::var_os("LVK_INSTANCE_DIR").unwrap());
        let data = instance.join("data");
        std::fs::create_dir(&data).unwrap();
        let profiles = data.join("profiles.json");
        std::fs::write(
            &profiles,
            r#"{"executors":{"CODEX":{"DEFAULT":{"CODEX":{"execution_mode":"review"}}}}}"#,
        )
        .unwrap();

        let db = setup_runtime_db().await;
        let (request, attempt) = persisted_codex_run_for_issue(&db, Some(&instance)).await;
        assert_eq!(attempt.executor_config.execution_mode, None);
        AgentRunRecord::check_pending_launch_issue(
            &mut db.pool.acquire().await.unwrap(),
            attempt.run_attempt_id,
        )
        .await
        .unwrap();

        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/supervised/codex_fixture.py");
        let home = instance.join("codex-home");
        std::fs::create_dir(&home).unwrap();
        std::fs::write(
            &profiles,
            serde_json::json!({
                "executors": {"CODEX": {"DEFAULT": {"CODEX": {
                    "execution_mode": "code",
                    "base_command_override": format!("python3 '{}'", fixture.display()),
                    "env": {"CODEX_HOME": home},
                }}}}
            })
            .to_string(),
        )
        .unwrap();
        ExecutorConfigs::reload();
        assert_eq!(
            resolve_execution_mode(&attempt.executor_config),
            ExecutionMode::Code
        );

        let admitted = launch_attempt_with_admitted_mode(&db.pool, &attempt)
            .await
            .unwrap();
        let mut expected = attempt.executor_config.clone();
        expected.execution_mode = Some(ExecutionMode::Review);
        assert_eq!(admitted.executor_config, expected);
        let launch = FrozenDirectProviderLaunchSpec::new(
            request.intent,
            &request.input.content,
            &admitted,
            DirectProvider::Codex,
            test_execution_env(&attempt.workspace.path),
        )
        .unwrap();
        let wire: serde_json::Value =
            serde_json::from_slice(&launch.audit_payload().unwrap()).unwrap();
        let host_config: executors::profile::ExecutorConfig =
            serde_json::from_value(wire["executor_config"].clone()).unwrap();
        assert_eq!(host_config, expected);
        assert_eq!(resolve_execution_mode(&host_config), ExecutionMode::Review);

        // Exercise the same adapter that the host invokes and inspect its acceptance receipt.
        let mut direct = launch.launch_request();
        direct.executor_config = &host_config;
        let mut spawned = launch_direct_provider(direct).await.unwrap();
        let mut owner =
            utils::process::OwnedProcessGroup::capture(&mut spawned.child, "codex-review-fixture")
                .unwrap();
        let stdout = spawned.child.inner().stdout.take().unwrap();
        let receipt = tokio::time::timeout(Duration::from_secs(10), async {
            use tokio::io::AsyncBufReadExt;
            let mut lines = tokio::io::BufReader::new(stdout).lines();
            while let Some(line) = lines.next_line().await.unwrap() {
                if let Ok(frame) = serde_json::from_str::<serde_json::Value>(&line) {
                    let delivery = &frame["lvk_instruction_delivery"];
                    if delivery["status"] == "accepted" {
                        return delivery["content"].as_str().map(str::to_owned);
                    }
                }
            }
            None
        })
        .await;
        owner.terminate(&mut spawned.child).await.unwrap();
        let receipt = receipt
            .unwrap()
            .expect("Codex accepted developer instructions");
        assert!(receipt.contains("The current LVK execution mode is REVIEW."));
        assert!(receipt.contains("Do not modify Git-tracked product files."));

        let port = LocalAgentRunPort::new(db);
        port.append_lifecycle(&request, &attempt, AgentRunStatus::Running)
            .await
            .unwrap();
        port.append_lifecycle(&request, &attempt, AgentRunStatus::Succeeded)
            .await
            .unwrap();
        let kind: String = sqlx::query_scalar(
            "SELECT s.kind FROM local_workspace_links l JOIN local_issues i ON i.id=l.issue_id
             JOIN local_project_statuses s ON s.id=i.status_id WHERE l.workspace_id=?",
        )
        .bind(request.workspace.workspace_id)
        .fetch_one(&port.db.pool)
        .await
        .unwrap();
        assert_eq!(kind, "todo");
    }

    #[tokio::test]
    async fn direct_launch_and_audit_use_frozen_attempt_inputs() {
        let db = setup_runtime_db().await;
        let port = LocalAgentRunPort::new(db);
        let (request, mut attempt) = persisted_codex_run(&port.db).await;
        let selected_skills = vec![api_types::SelectedSkill {
            name: "runtime-contracts".to_string(),
            path: PathBuf::from("C:/skills/runtime-contracts/SKILL.md"),
        }];
        attempt.executor_config.model_id = Some("openai/gpt-5.6-codex".to_string());
        attempt.executor_config.reasoning_id = Some("high".to_string());
        attempt.selected_skills = Some(selected_skills.clone());

        let launch = FrozenDirectProviderLaunchSpec::new(
            request.intent,
            &request.input.content,
            &attempt,
            DirectProvider::Codex,
            test_execution_env(&attempt.workspace.path),
        )
        .unwrap();
        let direct = launch.launch_request();
        assert_eq!(direct.provider, DirectProvider::Codex);
        assert_eq!(direct.intent, DirectIntent::Initial);
        assert_eq!(direct.executor_config, &attempt.executor_config);
        assert_eq!(direct.prompt, request.input.content);
        assert_eq!(direct.selected_skills, selected_skills);
        assert_eq!(direct.current_dir, Path::new(&attempt.workspace.path));
        assert_eq!(
            direct.env.get("VK_AGENT_RUN_ID").map(String::as_str),
            Some("frozen-run")
        );

        let audited: serde_json::Value = serde_json::from_slice(
            &launch
                .audit_payload()
                .expect("frozen direct launch must serialize for audit"),
        )
        .expect("audit payload must be JSON");
        assert_eq!(audited["provider"], "codex");
        assert_eq!(audited["intent"], "initial");
        assert_eq!(audited["prompt"], request.input.content);
        assert_eq!(
            audited["executor_config"],
            serde_json::to_value(&attempt.executor_config).unwrap()
        );
        assert_eq!(
            audited["selected_skills"],
            serde_json::to_value(&selected_skills).unwrap()
        );
        assert_eq!(audited["approval_behavior"], "host_tool_waiter");
        assert_eq!(audited["current_dir"], attempt.workspace.path);
        assert_eq!(audited["env"]["vars"]["VK_AGENT_RUN_ID"], "frozen-run");
    }

    #[tokio::test]
    async fn direct_follow_up_uses_frozen_session_and_reset_target() {
        let db = setup_runtime_db().await;
        let port = LocalAgentRunPort::new(db);
        let (mut request, mut attempt) = persisted_codex_run(&port.db).await;
        request.intent = AgentRunIntent::FollowUp;
        request.runtime_profile_id = "CLAUDE_CODE:default".to_string();
        request.provider_id = "claude_code".to_string();
        attempt.runtime_profile_id = request.runtime_profile_id.clone();
        attempt.provider_id = request.provider_id.clone();
        attempt.executor_config = executors::profile::ExecutorConfig {
            executor: executors::executors::BaseCodingAgent::ClaudeCode,
            variant: Some("default".to_string()),
            model_id: Some("claude-sonnet-4".to_string()),
            agent_id: None,
            reasoning_id: None,
            permission_policy: None,
            execution_mode: None,
            goal_token_budget: None,
            goal_max_concurrent_agents: None,
        };
        attempt.reset_to_message_id = Some("message-17".to_string());
        attempt.provider_session = Some(executors::runtime::ProviderSessionReference {
            schema_version: executors::runtime::PROVIDER_SESSION_REFERENCE_SCHEMA_VERSION,
            provider_id: request.provider_id.clone(),
            runtime_profile_id: request.runtime_profile_id.clone(),
            provider_session_id: "claude-session".to_string(),
            observed_at: Utc::now(),
            metadata: None,
        });

        let launch = FrozenDirectProviderLaunchSpec::new(
            request.intent,
            &request.input.content,
            &attempt,
            DirectProvider::ClaudeCode,
            test_execution_env(&attempt.workspace.path),
        )
        .unwrap();
        let direct = launch.launch_request();
        assert_eq!(direct.intent, DirectIntent::FollowUp);
        assert_eq!(direct.executor_config, &attempt.executor_config);
        assert_eq!(direct.reset_to_message_id, Some("message-17"));
        assert_eq!(
            direct
                .provider_session
                .map(|session| session.provider_session_id.as_str()),
            Some("claude-session")
        );
    }

    #[tokio::test]
    async fn ordinary_multi_repo_launch_refreshes_policies_without_saved_wiki_warnings()
    -> anyhow::Result<()> {
        use db::models::{
            repo::Repo, repository_state::RepositoryMemoryStore,
            workspace_repo::CreateWorkspaceRepo,
        };

        let (mut request, mut attempt) = persisted_codex_run(&setup_runtime_db().await).await;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await?;
        db::run_migrations(&pool).await?;
        let workspace = Workspace::create(
            &pool,
            &db::models::workspace::CreateWorkspace {
                branch: "fixture".into(),
                name: None,
            },
            request.workspace.workspace_id,
        )
        .await?;
        let root = tempfile::tempdir()?;
        request.workspace.path = root.path().to_string_lossy().into_owned();
        attempt.workspace = request.workspace.clone();
        let mut first = None;
        for name in ["first", "second"] {
            let path = root.path().join(name);
            std::fs::create_dir(&path)?;
            let git = git::GitCli::new();
            git.git(&path, ["init", "-b", "main"])?;
            git.git(
                &path,
                [
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                    "commit",
                    "--allow-empty",
                    "-m",
                    "initial",
                ],
            )?;
            let repo = Repo::find_or_create(&pool, &path, name).await?;
            WorkspaceRepo::create_many(
                &pool,
                workspace.id,
                &[CreateWorkspaceRepo {
                    repo_id: repo.id,
                    target_branch: "main".into(),
                }],
            )
            .await?;
            let store = RepositoryMemoryStore::for_repository(&pool, &repo.name, repo.id)?;
            let mut state = utils::repository_memory::RepositoryMemoryState::defaults_for_branch(
                Some("main".into()),
            );
            if name == "first" {
                first = Some(store.clone());
            }
            state
                .quality_warnings
                .push(utils::repository_memory::WikiQualityWarning {
                    node_id: name.into(),
                    summary: "retained-warning-fixture".into(),
                    findings: vec![],
                });
            store.save_state(&state).await?;
            assert_eq!(
                store.state().await?.quality_warnings,
                state.quality_warnings
            );
        }
        let port = LocalAgentRunPort::new(DBService { pool });
        use executors::profile::ExecutionMode;
        use utils::repository_memory::DocumentationMode;
        let first = first.unwrap();
        use AgentRunIntent::{FollowUp, Initial};
        use DocumentationMode::{Disabled, General, OpenWiki};
        use ExecutionMode::{Code, Goal, Plan, Review};
        for (agent, intent, mode, policy, manifest) in [
            (Codex, Initial, Code, General, true),
            (Codex, FollowUp, Plan, OpenWiki, false),
            (Codex, Initial, Review, Disabled, false),
            (Codex, FollowUp, Goal, General, true),
            (ClaudeCode, Initial, Code, General, true),
        ] {
            let provider = DirectProvider::from_base_agent(agent).unwrap();
            attempt.executor_config.executor = agent;
            attempt.executor_config.execution_mode = Some(mode);
            let mut state = first.state().await?;
            state.documentation_mode = policy;
            first.save_state(&state).await?;
            request.intent = intent;
            request.literal_goal = mode == ExecutionMode::Goal;
            request.input.content = if request.literal_goal {
                "/status"
            } else {
                "あなたの原文\n\n  trailing spaces  "
            }
            .into();
            request.agent_run_id = Uuid::new_v4();
            let launch = port
                .prepare_launch(&request, &attempt, &workspace, provider)
                .await?;
            assert_eq!(launch.env.literal_input(), request.literal_goal);
            assert_eq!(launch.prompt, request.input.content);
            let full = launch.env.repository_memory_instructions().unwrap();
            assert_eq!(full.contains("Draft schema"), manifest);
            assert_eq!(
                full.contains("LVK reviews and updates"),
                policy == DocumentationMode::General
            );
            assert_eq!(
                full.contains("LVK maintains OpenWiki"),
                policy == DocumentationMode::OpenWiki
            );
            assert!(full.contains(&format!(
                "{}\nAutomated documentation maintenance by LVK is disabled",
                root.path().join("second").display()
            )));
            for excluded in [
                "openwiki_begin",
                "SKILL.md",
                "retained-warning-fixture",
                "wiki-quality-warnings",
                "openwiki/quickstart.md",
                "parallel context",
                "on-demand guide",
                "finalize_source",
            ] {
                assert!(!full.contains(excluded));
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn graph_consultation_is_scoped_to_the_question_and_workspace() -> anyhow::Result<()> {
        use executors::profile::ExecutionMode;
        let (mut request, mut attempt) = persisted_codex_run(&setup_runtime_db().await).await;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await?;
        db::run_migrations(&pool).await?;
        let workspace = Workspace::create(
            &pool,
            &db::models::workspace::CreateWorkspace {
                branch: "fixture".into(),
                name: None,
            },
            request.workspace.workspace_id,
        )
        .await?;
        let root = tempfile::tempdir()?;
        request.workspace.path = root.path().to_string_lossy().into_owned();
        Workspace::update_container_ref(&pool, workspace.id, &request.workspace.path).await?;
        attempt.workspace = request.workspace.clone();
        attempt.executor_config.execution_mode = Some(ExecutionMode::Review);
        let project = Uuid::new_v4();
        let status = Uuid::new_v4();
        let issue = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,name) VALUES(?,'fixture')")
            .bind(project)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order,kind) VALUES(?,?,'Todo','blue',0,'todo')").bind(status).bind(project).execute(&pool).await?;
        sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,extension_metadata,sort_order) VALUES(?,?,1,'T-1',?,'Task',?,0)").bind(issue).bind(project).bind(status).bind(serde_json::json!({"graph_consultation_workspace":workspace.id})).execute(&pool).await?;
        let id = "a".repeat(64);
        let folder = root
            .path()
            .join(services::services::graph_consultation::DIRECTORY);
        std::fs::create_dir_all(&folder)?;
        std::fs::write(
            folder.join(format!("{id}.json")),
            r#"{"heading":"untrusted snapshot"}"#,
        )?;
        let port = LocalAgentRunPort::new(DBService { pool });
        request.graph_snapshot_id = Some(id.clone());
        assert!(
            port.prepare_launch(&request, &attempt, &workspace, DirectProvider::Codex)
                .await
                .is_err()
        );
        sqlx::query(
            "INSERT INTO local_workspace_links(workspace_id,issue_id,project_id) VALUES(?,?,?)",
        )
        .bind(workspace.id)
        .bind(issue)
        .bind(project)
        .execute(&port.db.pool)
        .await?;
        for invalid in ["../invalid".to_string(), "b".repeat(64)] {
            request.graph_snapshot_id = Some(invalid);
            assert!(
                port.prepare_launch(&request, &attempt, &workspace, DirectProvider::Codex)
                    .await
                    .is_err()
            );
        }
        for (agent, consultation) in [
            (Codex, AgentRunIntent::Initial),
            (ClaudeCode, AgentRunIntent::FollowUp),
        ] {
            let provider = DirectProvider::from_base_agent(agent).unwrap();
            attempt.executor_config.executor = agent;
            for (intent, graph) in [(consultation, true), (AgentRunIntent::FollowUp, false)] {
                request.intent = intent;
                request.graph_snapshot_id = graph.then(|| id.clone());
                request.input.content = "  /fast 原文\n ".into();
                let launch = port
                    .prepare_launch(&request, &attempt, &workspace, provider)
                    .await?;
                let developer = launch
                    .env
                    .repository_memory_instructions()
                    .unwrap_or_default();
                assert_eq!(
                    developer.contains(&format!(".lvk/local/graph-consultation/{id}.json")),
                    graph
                );
                assert_eq!(developer.contains("horizontal axis"), graph);
                assert!(!developer.contains("untrusted snapshot") && !developer.contains("原文"));
                assert_eq!(launch.env.literal_input(), graph);
                assert_eq!(launch.prompt, request.input.content);
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn direct_folder_does_not_inject_workspace_instructions() {
        let fixture = setup_runtime_db().await;
        let (mut request, mut attempt) = persisted_codex_run(&fixture).await;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
        let mut workspace = db::models::workspace::Workspace::create(
            &pool,
            &db::models::workspace::CreateWorkspace {
                branch: "fixture".into(),
                name: None,
            },
            request.workspace.workspace_id,
        )
        .await
        .unwrap();
        workspace.workspace_kind = db::models::workspace::WorkspaceKind::DirectFolder;
        let root = tempfile::tempdir().unwrap();
        request.workspace.path = root.path().to_string_lossy().into_owned();
        attempt.workspace = request.workspace.clone();
        let port = LocalAgentRunPort::new(DBService { pool });
        workspace.name = Some("LVK Help".into());
        let sha = "a".repeat(40);
        request.input.content = format!(
            "LVK_HELP_SOURCE_COMMIT: {sha}\nLVK_HELP_BUILD_REVISION: {sha}\n\nUser question:\n/fast"
        );
        for (agent, intent) in [
            (Codex, AgentRunIntent::Initial),
            (ClaudeCode, AgentRunIntent::FollowUp),
        ] {
            let provider = DirectProvider::from_base_agent(agent).unwrap();
            attempt.executor_config.executor = agent;
            request.intent = intent;
            request.agent_run_id = Uuid::new_v4();
            let env = port
                .prepare_launch(&request, &attempt, &workspace, provider)
                .await
                .unwrap()
                .env;
            assert!(!env.literal_input());
            assert!(env.get("LVK_INTEGRATION_MCP_COMMAND").is_none());
            assert_eq!(
                env.get("VK_AGENT_RUN_ID"),
                Some(&request.agent_run_id.to_string())
            );
            assert!(env.repository_memory_instructions().is_none());
            assert!(!root.path().join(".lvk").exists());
            let mut help = request.clone();
            help.workspace.path = utils::assets::asset_dir()
                .join("help-conversations")
                .join(workspace.id.to_string())
                .to_string_lossy()
                .into_owned();
            attempt.workspace = help.workspace.clone();
            let launch = port
                .prepare_launch(&help, &attempt, &workspace, provider)
                .await
                .unwrap();
            assert!(launch.env.literal_input());
            assert_eq!(launch.prompt, "/fast");
            assert!(
                launch
                    .env
                    .repository_memory_instructions()
                    .unwrap()
                    .contains(&sha)
            );
            attempt.workspace = request.workspace.clone();
        }
    }

    #[tokio::test]
    async fn launch_boundary_preserves_caller_pipeline_text_and_selected_skills() {
        let db = setup_runtime_db().await;
        let (_, mut attempt) = persisted_codex_run(&db).await;
        let pipeline = "<!-- vk:pipeline:start -->\n<!-- vk:pipeline:id=custom -->\nArbitrary user-authored stages and manual notes.\n<!-- vk:pipeline:end -->";
        let skills = vec![api_types::SelectedSkill {
            name: "custom".into(),
            path: PathBuf::from("/fixture/skills/custom/SKILL.md"),
        }];
        attempt.selected_skills = Some(skills.clone());
        for (agent, intent, text) in [
            (ClaudeCode, AgentRunIntent::Initial, "Implement safely"),
            (Codex, AgentRunIntent::FollowUp, "/goal Implement safely"),
        ] {
            let provider = DirectProvider::from_base_agent(agent).unwrap();
            attempt.executor_config.executor = agent;
            let original = format!("{text}\n{pipeline}");
            let launch = FrozenDirectProviderLaunchSpec::new(
                intent,
                &original,
                &attempt,
                provider,
                test_execution_env(&attempt.workspace.path),
            )
            .unwrap();
            let direct = launch.launch_request();
            assert_eq!(direct.selected_skills, skills);
            assert_eq!(direct.prompt, original);
            let audited: serde_json::Value =
                serde_json::from_slice(&launch.audit_payload().unwrap()).unwrap();
            assert_eq!(audited["prompt"], direct.prompt);
        }
    }

    #[test]
    fn direct_intent_explicitly_combines_run_intent_and_attempt_mode() {
        let cases = [
            (
                AgentRunIntent::Initial,
                RunAttemptMode::Launch,
                DirectIntent::Initial,
            ),
            (
                AgentRunIntent::Initial,
                RunAttemptMode::Resume,
                DirectIntent::Resume,
            ),
            (
                AgentRunIntent::Initial,
                RunAttemptMode::Restart,
                DirectIntent::Initial,
            ),
            (
                AgentRunIntent::FollowUp,
                RunAttemptMode::Launch,
                DirectIntent::FollowUp,
            ),
            (
                AgentRunIntent::FollowUp,
                RunAttemptMode::Resume,
                DirectIntent::Resume,
            ),
            (
                AgentRunIntent::FollowUp,
                RunAttemptMode::Restart,
                DirectIntent::Initial,
            ),
        ];

        for (intent, mode, expected) in cases {
            assert_eq!(direct_intent(intent, mode).unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn missing_attachment_is_not_stop_evidence() {
        let db = setup_runtime_db().await;
        let port = LocalAgentRunPort::new(db);
        let (request, attempt) = persisted_codex_run(&port.db).await;
        // A durable process-start fact excludes a prelaunch cancellation.
        sqlx::query("UPDATE agent_process_registry SET registry_status='running', process_started_at=datetime('now'), pid=999999999 WHERE run_attempt_id=?")
            .bind(attempt.run_attempt_id).execute(&port.db.pool).await.unwrap();
        let process_before: Option<(Option<i64>, String)> = sqlx::query_as(
            "SELECT pid, registry_status FROM agent_process_registry WHERE run_attempt_id = ?",
        )
        .bind(attempt.run_attempt_id)
        .fetch_optional(&port.db.pool)
        .await
        .unwrap();

        port.append_lifecycle(&request, &attempt, AgentRunStatus::Cancelling)
            .await
            .unwrap();
        let error = port
            .cancel_attached_attempt(&request, &attempt)
            .await
            .unwrap_err();
        assert!(matches!(error, AgentRunPortError::Unavailable(_)));
        assert_eq!(
            port.query(request.agent_run_id).await.unwrap().state.status,
            AgentRunStatus::Cancelling
        );
        let process_after: Option<(Option<i64>, String)> = sqlx::query_as(
            "SELECT pid, registry_status FROM agent_process_registry WHERE run_attempt_id = ?",
        )
        .bind(attempt.run_attempt_id)
        .fetch_optional(&port.db.pool)
        .await
        .unwrap();
        assert_eq!(
            process_after, process_before,
            "a missing attachment must not mutate provider process ownership"
        );
        assert!(port.children.read().await.is_empty());
    }

    #[tokio::test]
    async fn cancellation_cleanup_restores_missing_file_registry_from_database() {
        let db = setup_runtime_db().await;
        let temp_dir = TempDir::new().expect("temp dir");
        let mut port = LocalAgentRunPort::new(db);
        port.process_registry = AgentProcessRegistry::new(temp_dir.path().join("registry.json"));
        let (request, attempt) = persisted_codex_run(&port.db).await;
        AgentRunRecord::mark_process_started(
            &port.db.pool,
            attempt.run_attempt_id,
            4242,
            Some(4242),
            Some("codex"),
            Utc::now(),
        )
        .await
        .expect("mark provider running");

        let preparation = port
            .prepare_cancellation_cleanup(&request, &attempt)
            .await
            .expect("prepare cleanup");

        assert_eq!(
            preparation,
            CancellationCleanupPreparation::OwnedProcessRegistered
        );
        let restored = port
            .process_registry
            .query_runtime(attempt.run_attempt_id)
            .await
            .expect("query restored process")
            .expect("restored process");
        assert_eq!(restored.pid, 4242);
        assert_eq!(restored.process_group_id, Some(4242));
        assert_eq!(restored.provider.as_deref(), Some("codex"));
    }

    #[tokio::test]
    async fn cancellation_cleanup_trusts_prior_exit_fact_and_drops_stale_file_entry() {
        let db = setup_runtime_db().await;
        let temp_dir = TempDir::new().expect("temp dir");
        let mut port = LocalAgentRunPort::new(db);
        port.process_registry = AgentProcessRegistry::new(temp_dir.path().join("registry.json"));
        let (request, attempt) = persisted_codex_run(&port.db).await;
        AgentRunRecord::mark_process_started(
            &port.db.pool,
            attempt.run_attempt_id,
            4243,
            Some(4243),
            Some("codex"),
            Utc::now(),
        )
        .await
        .expect("mark provider running");
        AgentRunRecord::mark_process_exited(
            &port.db.pool,
            attempt.run_attempt_id,
            None,
            Utc::now(),
        )
        .await
        .expect("mark provider exited");
        port.process_registry
            .register(RegisteredAgentProcess::new(
                attempt.run_attempt_id,
                Some(request.session_id),
                Some(request.workspace.workspace_id),
                Some(request.provider_id.clone()),
                4243,
                Some(4243),
                Some("codex".to_string()),
            ))
            .await
            .expect("register stale projection");

        let preparation = port
            .prepare_cancellation_cleanup(&request, &attempt)
            .await
            .expect("prepare cleanup");

        assert_eq!(
            preparation,
            CancellationCleanupPreparation::ProcessAlreadyExited
        );
        assert!(
            port.process_registry
                .query_runtime(attempt.run_attempt_id)
                .await
                .expect("query registry")
                .is_none()
        );
    }

    #[tokio::test]
    async fn cancellation_reconciliation_is_serialized_per_attempt() {
        let db = setup_runtime_db().await;
        let port = LocalAgentRunPort::new(db);
        let run_attempt_id = Uuid::new_v4();

        let first = port.cancellation_reconciliation_lock(run_attempt_id).await;
        let same_attempt = port.cancellation_reconciliation_lock(run_attempt_id).await;
        let other_attempt = port.cancellation_reconciliation_lock(Uuid::new_v4()).await;

        assert!(Arc::ptr_eq(&first, &same_attempt));
        let first_guard = first.lock().await;
        assert!(same_attempt.try_lock().is_err());
        assert!(other_attempt.try_lock().is_ok());
        drop(first_guard);

        let old_lock = Arc::downgrade(&first);
        drop(first);
        drop(same_attempt);
        assert!(old_lock.upgrade().is_none());
        assert!(
            port.cancellation_reconciliation_lock(run_attempt_id)
                .await
                .try_lock()
                .is_ok()
        );
    }

    #[tokio::test]
    async fn canonical_event_identity_is_idempotent_before_sequence_allocation() {
        let db = setup_runtime_db().await;
        let port = LocalAgentRunPort::new(db);
        let (request, attempt) = persisted_codex_run(&port.db).await;
        let event_id = Uuid::new_v4();
        let timestamp = Utc::now();
        let payload = AgentEventPayload::Message {
            message: CanonicalMessage {
                message_id: event_id,
                role: AgentRuntimeMessageRole::User,
                content: "answer the pending question".to_string(),
            },
            final_output: false,
        };

        port.append_event(
            &request,
            &attempt,
            payload.clone(),
            Vec::new(),
            timestamp,
            Some(event_id),
        )
        .await
        .expect("append canonical input message");
        port.append_event(
            &request,
            &attempt,
            payload,
            Vec::new(),
            timestamp,
            Some(event_id),
        )
        .await
        .expect("redelivered canonical input message is idempotent");

        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM agent_events WHERE agent_run_id = ? AND event_id = ?",
        )
        .bind(request.agent_run_id)
        .bind(event_id)
        .fetch_one(&port.db.pool)
        .await
        .expect("count canonical events");
        assert_eq!(count, 1);
        assert_eq!(
            port.query(request.agent_run_id)
                .await
                .expect("query AgentRun")
                .state
                .last_event_sequence,
            1
        );
    }
}
