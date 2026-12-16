//! Independent owner for one provider process and its Native Audit stream.
//!
//! The application may disconnect or restart without transferring child
//! handles. It reconnects through the authenticated loopback endpoint and
//! replays observations after its persisted host-event cursor.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use chrono::{DateTime, Utc};
use executors::{
    actions::SelectedSkill,
    env::{ExecutionEnv, RepoContext},
    executors::{
        CancellationToken, ExecutorControl, ExecutorExitResult, SpawnedChild,
        provider_adapter::{
            DirectControl, DirectIntent, DirectProvider, DirectProviderLaunchRequest,
            ProviderFrameClassification, launch_direct_provider,
        },
    },
    profile::ExecutorConfig,
    runtime::{
        AgentEventEnvelope, AgentLiveEvent, AgentRunStatus, AgentRuntimeError, CanonicalMessage,
        NativeAuditChannel, NativeAuditDirection, NativeAuditFrame, NativeAuditIntegrityStatus,
        NativeAuditManifest, NativeAuditMetadata, NativeAuditReference, NativeAuditWriter,
        ProviderSessionReference,
    },
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{Mutex, Notify, RwLock, Semaphore, mpsc, oneshot, watch},
};
use uuid::Uuid;

use crate::transport::{TransportError, read_json_frame, write_json_frame};

mod approvals;
#[cfg(test)]
pub(crate) use approvals::tests::native_round_trip;
pub(crate) mod journal;
use journal::HostJournal;

pub(crate) const HOST_PROTOCOL_VERSION: u16 = 3;
const HOST_FLUSH_INTERVAL: Duration = Duration::from_millis(50);
const HOST_STREAM_HEARTBEAT: Duration = Duration::from_secs(10);

pub(crate) fn host_journal_path(attempt: Uuid, host: Uuid) -> PathBuf {
    utils::assets::asset_dir()
        .join("runtime")
        .join("host-events")
        .join(format!("{attempt}-{host}.v1.jsonl"))
}

const HOST_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
const HOST_CONTROL_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const HOST_LAUNCH_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const PROCESS_OUTPUT_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
const PROVIDER_CANCEL_GRACE: Duration = Duration::from_secs(2);
const HOST_TERMINAL_ACK_GRACE_PERIOD: Duration = Duration::from_secs(35);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct HostBootstrap {
    pub protocol_version: u16,
    pub run_attempt_id: Uuid,
    pub host_instance_id: Uuid,
    pub auth_token: String,
    pub requested_endpoint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct HostReady {
    pub protocol_version: u16,
    pub endpoint: String,
    pub host_pid: u32,
    pub host_instance_id: Uuid,
    #[serde(default)]
    pub start_identity: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct HostLaunchRequest {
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
pub(crate) struct HostExecutionEnv {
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
    fn into_execution_env(self) -> ExecutionEnv {
        let mut env = ExecutionEnv::new(RepoContext::new(self.workspace_root, self.repo_names));
        env.vars = self.vars;
        env
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub(crate) enum HostCommand {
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
pub(crate) struct AuthenticatedHostCommand {
    pub auth_token: String,
    pub command: HostCommand,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct HostResponse {
    pub host_instance_id: Uuid,
    pub events: Vec<HostEvent>,
    pub terminal: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct HostEvent {
    pub sequence: u64,
    pub event_id: Uuid,
    pub timestamp: DateTime<Utc>,
    pub payload: HostEventPayload,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub(crate) enum HostEventPayload {
    Started {
        provider_pid: u32,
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
        observations: HostObservations,
        audit_manifest: NativeAuditManifest,
    },
}

/// Independent facts about this process. A provider result can precede OS
/// exit, and a later audit failure must not erase failed cleanup evidence.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub(crate) struct HostObservations {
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
    Audit(String),
}

struct SharedHost {
    run_attempt_id: Uuid,
    host_instance_id: Uuid,
    auth_token: String,
    process_commands: RwLock<Option<mpsc::Sender<ProcessCommand>>>,
    journal: Mutex<HostJournal>,
    changes: watch::Sender<u64>,
    journal_failed: Notify,
    launch_claimed: AtomicBool,
    cancel: CancellationToken,
    terminal: AtomicBool,
    shutdown: Notify,
}

struct ProcessCommand {
    bytes: Vec<u8>,
    control: Option<DirectControl>,
    result: oneshot::Sender<Result<(), String>>,
}

#[derive(Debug)]
enum OutputNotice {
    Projected {
        durable_events: Vec<AgentEventEnvelope>,
        live_events: Vec<AgentLiveEvent>,
        native_ref: NativeAuditReference,
        // Backpressure is in bytes as well as queue slots. Released only after
        // the consumer has handed this projection to its bounded journal.
        _byte_budget: tokio::sync::OwnedSemaphorePermit,
    },
    ProviderTerminal(AgentRunStatus),
    AuditFailure(String),
    ProtocolFailure(String),
}

impl SharedHost {
    async fn response_after(&self, after_sequence: u64) -> Result<HostResponse, ProcessHostError> {
        let mut journal = self.journal.lock().await;
        let events = journal.read_after(after_sequence).await?;
        let through = events.last().map_or(after_sequence, |event| event.sequence);
        Ok(HostResponse {
            host_instance_id: self.host_instance_id,
            events,
            terminal: self.terminal.load(Ordering::Acquire)
                && through >= journal.committed_sequence(),
            error: None,
        })
    }

    async fn append_event(&self, payload: HostEventPayload) -> Result<(), ProcessHostError> {
        let mut journal = self.journal.lock().await;
        let event = HostEvent {
            sequence: journal.next_sequence(),
            event_id: Uuid::new_v4(),
            timestamp: Utc::now(),
            payload,
        };
        journal.append(event).await?;
        self.changes.send_if_modified(|sequence| {
            let committed = journal.committed_sequence();
            if *sequence == committed {
                false
            } else {
                *sequence = committed;
                true
            }
        });
        Ok(())
    }

    async fn launch(self: &Arc<Self>, launch: HostLaunchRequest) -> Result<(), ProcessHostError> {
        let mut writer = NativeAuditWriter::create(launch.audit_metadata.clone())
            .map_err(|error| ProcessHostError::Audit(error.to_string()))?;
        let canonical_input_ref = writer
            .append_canonical_input(&launch.canonical_input, launch.correlation_id)
            .map_err(|error| ProcessHostError::Audit(error.to_string()))?;
        writer
            .append_native_input(
                NativeAuditChannel::NativeInput,
                "application/vnd.vibe-kanban.direct-provider-launch+json",
                launch.correlation_id,
                &launch.audited_launch_payload,
            )
            .map_err(|error| ProcessHostError::Audit(error.to_string()))?;

        let env = launch.env.clone().into_execution_env();
        let prepare = launch_direct_provider(DirectProviderLaunchRequest {
            provider: launch.provider,
            executor_config: &launch.executor_config,
            intent: launch.intent,
            prompt: &launch.prompt,
            provider_session: launch.provider_session.as_ref(),
            reset_to_message_id: launch.reset_to_message_id.as_deref(),
            selected_skills: &launch.selected_skills,
            approvals: approvals::ProcessHostApprovals::new(launch.run_attempt_id),
            current_dir: &launch.current_dir,
            env: &env,
        });
        let mut prepared = match tokio::select! {
            biased;
            _ = self.cancel.cancelled() => return Err(ProcessHostError::Launch("launch cancelled".into())),
            result = prepare => result,
        } {
            Ok(prepared) => prepared,
            Err(error) => {
                return self
                    .finish(
                        HostObservations {
                            launch_error: Some(AgentRuntimeError::from_executor_error(
                                &error,
                                Some(launch.provider.id()),
                            )),
                            ..Default::default()
                        },
                        &mut writer,
                    )
                    .await;
            }
        };

        let child = prepared.spawned.child.inner();
        let (Some(provider_pid), Some(stdout), Some(stderr)) =
            (child.id(), child.stdout.take(), child.stderr.take())
        else {
            return Err(ProcessHostError::Launch(
                "provider missing PID or output pipes".into(),
            ));
        };
        // Started is a synchronous journal commit. The prepared adapter owns an
        // unpolled startup future, so no error path here can send the prompt.
        self.append_event(HostEventPayload::Started {
            provider_pid,
            process_group_id: Some(provider_pid),
            executable: launch.provider.versions().executable.to_string(),
            canonical_input_ref,
            audit_manifest: writer.manifest().clone(),
        })
        .await?;
        let spawned = if self.cancel.is_cancelled() {
            prepared.spawned
        } else {
            prepared.start()
        };
        let writer = Arc::new(Mutex::new(writer));
        let (notices_tx, notices_rx) = mpsc::channel(64);
        spawn_stdout_reader(
            launch.provider,
            launch.correlation_id,
            stdout,
            writer.clone(),
            notices_tx.clone(),
        );
        spawn_stderr_reader(launch.correlation_id, stderr, writer.clone(), notices_tx);
        let (commands_tx, commands_rx) = mpsc::channel(16);
        *self.process_commands.write().await = Some(commands_tx);
        let host = self.clone();
        tokio::spawn(async move {
            monitor_process(
                host,
                launch.correlation_id,
                spawned,
                writer,
                notices_rx,
                commands_rx,
            )
            .await;
        });
        Ok(())
    }

    async fn finish(
        self: &Arc<Self>,
        mut observations: HostObservations,
        writer: &mut NativeAuditWriter,
    ) -> Result<(), ProcessHostError> {
        *self.process_commands.write().await = None;
        let status = if observations.audit_error.is_some() {
            NativeAuditIntegrityStatus::AuditFailed
        } else {
            NativeAuditIntegrityStatus::Complete
        };
        let audit_manifest = match writer.close_with_status(status) {
            Ok(manifest) => manifest,
            Err(error) => {
                observations.audit_error = Some(error.to_string());
                writer.fail_closed().unwrap_or_else(|error| {
                    tracing::error!(%error, "could not finalize Native Audit");
                    let mut manifest = writer.manifest().clone();
                    manifest.integrity_status = NativeAuditIntegrityStatus::AuditFailed;
                    manifest.closed_at = None;
                    manifest.final_checksum = None;
                    manifest
                })
            }
        };
        // Cleanup failures need the Server to take over after Host exit.
        // Waiting for a terminal ACK would delay that very recovery.
        let handoff = observations.stop_error.is_some() || observations.audit_error.is_some();
        self.append_event(HostEventPayload::Terminal {
            observations,
            audit_manifest,
        })
        .await?;
        self.terminal.store(true, Ordering::Release);
        self.changes.send_modify(|_| {});
        if handoff {
            self.shutdown.notify_one();
            return Ok(());
        }
        let host = Arc::clone(self);
        tokio::spawn(async move {
            tokio::time::sleep(HOST_TERMINAL_ACK_GRACE_PERIOD).await;
            host.shutdown.notify_one();
        });
        Ok(())
    }
}

pub async fn run_from_stdin() -> Result<(), ProcessHostError> {
    let mut stdin = tokio::io::stdin();
    let bootstrap: HostBootstrap = read_json_frame(&mut stdin).await?;
    if bootstrap.protocol_version != HOST_PROTOCOL_VERSION || bootstrap.auth_token.len() < 32 {
        return Err(ProcessHostError::Protocol(
            "invalid process-host bootstrap".to_string(),
        ));
    }
    let listener = TcpListener::bind(&bootstrap.requested_endpoint).await?;
    let journal = HostJournal::create(
        &host_journal_path(bootstrap.run_attempt_id, bootstrap.host_instance_id),
        bootstrap.run_attempt_id,
        bootstrap.host_instance_id,
    )
    .await?;
    let ready = HostReady {
        protocol_version: HOST_PROTOCOL_VERSION,
        endpoint: listener.local_addr()?.to_string(),
        host_pid: std::process::id(),
        host_instance_id: bootstrap.host_instance_id,
        start_identity: crate::agent_process_registry::process_start_identity(std::process::id())
            .ok()
            .flatten(),
    };
    let mut stdout = tokio::io::stdout();
    write_json_frame(&mut stdout, &ready).await?;
    drop(stdout);

    let host = Arc::new(SharedHost {
        run_attempt_id: bootstrap.run_attempt_id,
        host_instance_id: bootstrap.host_instance_id,
        auth_token: bootstrap.auth_token,
        process_commands: RwLock::new(None),
        journal: Mutex::new(journal),
        changes: watch::channel(0).0,
        journal_failed: Notify::new(),
        launch_claimed: AtomicBool::new(false),
        cancel: CancellationToken::new(),
        terminal: AtomicBool::new(false),
        shutdown: Notify::new(),
    });
    serve(listener, host).await
}

async fn serve(listener: TcpListener, host: Arc<SharedHost>) -> Result<(), ProcessHostError> {
    let connections = Arc::new(Semaphore::new(32));
    let mut flush = tokio::time::interval(HOST_FLUSH_INTERVAL);
    flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = flush.tick() => {
                let mut journal = host.journal.lock().await;
                if let Err(error) = journal.flush().await {
                    tracing::error!(%error, "process host journal failed closed");
                    host.journal_failed.notify_one();
                } else {
                    host.changes.send_if_modified(|value| {
                        let committed = journal.committed_sequence();
                        if *value == committed { false } else { *value = committed; true }
                    });
                }
            }
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                let Ok(permit) = connections.clone().try_acquire_owned() else { continue; };
                let host = host.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    if let Err(error) = handle_connection(stream, host).await {
                        tracing::warn!(%error, "process-host client connection failed");
                    }
                });
            }
            () = host.shutdown.notified() => return Ok(()),
        }
    }
}

async fn handle_connection(
    mut stream: TcpStream,
    host: Arc<SharedHost>,
) -> Result<(), ProcessHostError> {
    let request: AuthenticatedHostCommand =
        tokio::time::timeout(HOST_HANDSHAKE_TIMEOUT, read_json_frame(&mut stream))
            .await
            .map_err(|_| ProcessHostError::Protocol("host handshake timed out".into()))??;
    if request.auth_token != host.auth_token {
        return Err(ProcessHostError::Protocol(
            "process-host authentication failed".to_string(),
        ));
    }
    let mut shutdown = false;
    if let HostCommand::Subscribe { after_sequence } = request.command {
        return stream_events(&mut stream, host, after_sequence).await;
    }
    let reply = |error| HostResponse {
        host_instance_id: host.host_instance_id,
        events: Vec::new(),
        terminal: false,
        error,
    };
    let response = match request.command {
        HostCommand::Launch(launch) if launch.run_attempt_id != host.run_attempt_id => reply(Some(
            "launch RunAttempt does not match host reservation".into(),
        )),
        HostCommand::Launch(launch) => {
            // ACK only the claim. Startup and any errors are observed through
            // the same journal/subscription as the rest of the Attempt.
            if !host.launch_claimed.swap(true, Ordering::AcqRel) {
                let host = host.clone();
                tokio::spawn(async move {
                    if let Err(error) = host.launch(*launch).await {
                        tracing::error!(%error, "process host launch failed");
                        host.shutdown.notify_one();
                    }
                });
            }
            reply(None)
        }
        HostCommand::ReleaseIfIdle => {
            shutdown = !host.launch_claimed.swap(true, Ordering::AcqRel);
            reply(None)
        }
        HostCommand::Subscribe { .. } => unreachable!("handled above"),
        HostCommand::Control { cancel: true, .. } => {
            // Never queue cancellation behind a provider write, RPC or
            // ordinary command. Repeated delivery wakes the same monitor.
            host.cancel.cancel();
            reply(None)
        }
        HostCommand::Control {
            bytes,
            control,
            cancel: false,
            after_sequence,
        } => {
            let sender = host.process_commands.read().await.clone();
            let error = match sender {
                Some(sender) => {
                    let (result, rx) = oneshot::channel();
                    if sender
                        .try_send(ProcessCommand {
                            bytes,
                            control,
                            result,
                        })
                        .is_err()
                    {
                        Some("provider process command queue is full or closed".into())
                    } else {
                        match tokio::time::timeout(HOST_CONTROL_COMMAND_TIMEOUT, rx).await {
                            Ok(Ok(result)) => result.err(),
                            Ok(Err(_)) => Some("provider process command result was lost".into()),
                            Err(_) => Some("provider process command timed out".into()),
                        }
                    }
                }
                None => Some("provider process is not running".to_string()),
            };
            let mut response = host.response_after(after_sequence).await?;
            response.error = error;
            response
        }
        HostCommand::AckTerminal { through_sequence } => {
            let response = host.response_after(through_sequence).await?;
            shutdown = host.terminal.load(Ordering::Acquire)
                && through_sequence >= host.journal.lock().await.committed_sequence();
            response
        }
    };
    let sent = tokio::time::timeout(
        HOST_STREAM_HEARTBEAT,
        write_json_frame(&mut stream, &response),
    )
    .await;
    if shutdown {
        host.shutdown.notify_one();
    }
    sent.map_err(|_| ProcessHostError::Protocol("slow process-host client".into()))??;
    Ok(())
}

async fn stream_events(
    stream: &mut TcpStream,
    host: Arc<SharedHost>,
    mut cursor: u64,
) -> Result<(), ProcessHostError> {
    let mut changes = host.changes.subscribe();
    loop {
        // Wake-up is only a hint; each heartbeat repairs from journal cursor.
        changes.borrow_and_update();
        let response = host.response_after(cursor).await?;
        let had_events = !response.events.is_empty();
        cursor = response
            .events
            .last()
            .map_or(cursor, |event| event.sequence);
        let terminal = response.terminal;
        tokio::time::timeout(HOST_STREAM_HEARTBEAT, write_json_frame(stream, &response))
            .await
            .map_err(|_| ProcessHostError::Protocol("slow process-host subscriber".into()))??;
        if terminal {
            return Ok(());
        }
        if had_events {
            tokio::task::yield_now().await;
            continue;
        }
        let _ = tokio::time::timeout(HOST_STREAM_HEARTBEAT, changes.changed()).await;
    }
}

fn spawn_stdout_reader(
    provider: DirectProvider,
    correlation_id: Uuid,
    stdout: tokio::process::ChildStdout,
    writer: Arc<Mutex<NativeAuditWriter>>,
    notices: mpsc::Sender<OutputNotice>,
) {
    tokio::spawn(async move {
        let mut agent_scope =
            executors::executors::provider_adapter::ProviderStreamScope::new(provider);
        let mut reader = BufReader::new(stdout);
        const PROJECTION_QUEUE_BYTES: u32 = 8 * 1024 * 1024;
        let byte_budget = Arc::new(Semaphore::new(PROJECTION_QUEUE_BYTES as usize));
        loop {
            let mut bytes = Vec::new();
            match reader.read_until(b'\n', &mut bytes).await {
                Ok(0) => break,
                Ok(_) => {
                    let (frame, native_ref, manifest) = {
                        let mut writer = writer.lock().await;
                        let frame = NativeAuditFrame::from_bytes(
                            writer.manifest().last_sequence.unwrap_or(0) + 1,
                            Utc::now(),
                            NativeAuditDirection::Output,
                            NativeAuditChannel::Stdout,
                            "application/json",
                            correlation_id,
                            &bytes,
                        );
                        match writer.append(frame.clone()) {
                            Ok(reference) => (frame, reference, writer.manifest().clone()),
                            Err(error) => {
                                drop(writer);
                                let _ = notices
                                    .send(OutputNotice::AuditFailure(error.to_string()))
                                    .await;
                                break;
                            }
                        }
                    };
                    let mut decoded = match provider.classify_native_frame(&frame) {
                        ProviderFrameClassification::Event { event, .. } => *event,
                        ProviderFrameClassification::UnsupportedRequired { error } => {
                            let _ = notices
                                .send(OutputNotice::ProtocolFailure(error.to_string()))
                                .await;
                            break;
                        }
                    };
                    agent_scope.apply(&mut decoded);
                    let projection = match provider.project_provider_event(&decoded, &manifest) {
                        Ok(projection) => projection,
                        Err(error) => {
                            let _ = notices
                                .send(OutputNotice::ProtocolFailure(error.to_string()))
                                .await;
                            break;
                        }
                    };
                    let terminal =
                        projection
                            .durable_events
                            .iter()
                            .find_map(|event| match &event.payload {
                                executors::runtime::AgentEventPayload::LifecycleChanged {
                                    status,
                                } if status.is_terminal() => Some(*status),
                                _ => None,
                            });
                    let projected_bytes = serde_json::to_vec(&(
                        &projection.durable_events,
                        &projection.live_events,
                        &native_ref,
                    ))
                    .map(|value| value.len())
                    .unwrap_or(usize::MAX);
                    if projected_bytes > PROJECTION_QUEUE_BYTES as usize {
                        let _ = notices.send(OutputNotice::ProtocolFailure(
                            "provider projection exceeds 8 MiB; original frame retained in Native Audit".into()
                        )).await;
                        break;
                    }
                    let permit = byte_budget
                        .clone()
                        .acquire_many_owned(projected_bytes.max(1) as u32)
                        .await
                        .expect("projection budget is never closed");
                    let _ = notices
                        .send(OutputNotice::Projected {
                            durable_events: projection.durable_events,
                            live_events: projection.live_events,
                            native_ref,
                            _byte_budget: permit,
                        })
                        .await;
                    if let Some(status) = terminal {
                        let _ = notices.send(OutputNotice::ProviderTerminal(status)).await;
                    }
                }
                Err(error) => {
                    let _ = notices
                        .send(OutputNotice::ProtocolFailure(error.to_string()))
                        .await;
                    break;
                }
            }
        }
    });
}

fn spawn_stderr_reader(
    correlation_id: Uuid,
    stderr: tokio::process::ChildStderr,
    writer: Arc<Mutex<NativeAuditWriter>>,
    notices: mpsc::Sender<OutputNotice>,
) {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        loop {
            let mut bytes = Vec::new();
            match reader.read_until(b'\n', &mut bytes).await {
                Ok(0) => break,
                Ok(_) => {
                    let mut writer = writer.lock().await;
                    if let Err(error) = writer.append_native_output(
                        NativeAuditChannel::Stderr,
                        "text/plain",
                        correlation_id,
                        &bytes,
                    ) {
                        drop(writer);
                        let _ = notices
                            .send(OutputNotice::AuditFailure(error.to_string()))
                            .await;
                        break;
                    }
                }
                Err(error) => {
                    let _ = notices
                        .send(OutputNotice::ProtocolFailure(error.to_string()))
                        .await;
                    break;
                }
            }
        }
    });
}

impl HostObservations {
    fn provider_result(&mut self, success: bool) {
        // A drained success cannot erase an earlier failure.
        self.provider_success = Some(success && self.provider_success != Some(false));
    }

    fn stop_failed(&mut self, error: impl std::fmt::Display) {
        self.stop_error = Some(match self.stop_error.take() {
            Some(previous) => format!("{previous}; {error}"),
            None => error.to_string(),
        });
    }

    async fn observe_output(&mut self, host: &SharedHost, notice: OutputNotice) -> bool {
        match notice {
            OutputNotice::Projected {
                durable_events,
                live_events,
                native_ref,
                _byte_budget,
            } => {
                for event in &durable_events {
                    if let executors::runtime::AgentEventPayload::Error { error } = &event.payload {
                        self.provider_error = Some(error.clone());
                    }
                }
                if let Err(error) = host
                    .append_event(HostEventPayload::Projected {
                        durable_events,
                        live_events,
                        native_ref,
                    })
                    .await
                {
                    self.audit_error = Some(error.to_string());
                } else {
                    return false;
                }
            }
            OutputNotice::ProviderTerminal(status) => {
                self.provider_result(status == AgentRunStatus::Succeeded)
            }
            OutputNotice::AuditFailure(message) => self.audit_error = Some(message),
            OutputNotice::ProtocolFailure(message) => self.protocol_error = Some(message),
        }
        true
    }
}

async fn record_control(
    writer: &Mutex<NativeAuditWriter>,
    correlation_id: Uuid,
    bytes: &[u8],
) -> Result<(), String> {
    if !bytes.is_empty() {
        writer
            .lock()
            .await
            .append_native_input(
                NativeAuditChannel::Stdin,
                "application/x-ndjson",
                correlation_id,
                bytes,
            )
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

// Poll the whole command lane alongside the child and cancellation. Dropping
// it at cleanup interrupts even a stuck write or RPC without losing ownership
// of the process or the native peer.
async fn drive_controls(
    mut commands: mpsc::Receiver<ProcessCommand>,
    control: Option<&dyn ExecutorControl>,
    mut stdin: Option<tokio::process::ChildStdin>,
    writer: &Mutex<NativeAuditWriter>,
    correlation_id: Uuid,
) -> String {
    while let Some(command) = commands.recv().await {
        if command.result.is_closed() {
            continue;
        }
        let sent = match (control, command.control, stdin.as_mut()) {
            (Some(peer), Some(payload), _) => {
                peer.send(payload).await.map_err(|error| error.to_string())
            }
            (None, _, Some(stdin)) => async {
                stdin.write_all(&command.bytes).await?;
                stdin.flush().await?;
                Ok::<_, std::io::Error>(command.bytes)
            }
            .await
            .map_err(|error| error.to_string()),
            _ => Err("provider control unavailable".into()),
        };
        let result = match sent {
            Ok(bytes) => record_control(writer, correlation_id, &bytes).await,
            Err(message) => {
                let _ = command.result.send(Err(message));
                continue;
            }
        };
        let _ = command.result.send(result.clone());
        if let Err(message) = result {
            return message;
        }
    }
    std::future::pending().await
}

async fn monitor_process(
    host: Arc<SharedHost>,
    correlation_id: Uuid,
    spawned: SpawnedChild,
    writer: Arc<Mutex<NativeAuditWriter>>,
    mut notices: mpsc::Receiver<OutputNotice>,
    commands: mpsc::Receiver<ProcessCommand>,
) {
    let SpawnedChild {
        mut child,
        cancel,
        mut exit_signal,
        control,
    } = spawned;
    let stdin = child.inner().stdin.take();
    let mut observed = HostObservations::default();
    let mut ownership = utils::process::OwnedProcessGroup::capture(&mut child, "agent-run");
    let mut output_open = true;
    let mut descendants = Ok(utils::process::CancelledDescendants::default());
    if let Ok(owner) = ownership.as_mut() {
        let controls = drive_controls(commands, control.as_deref(), stdin, &writer, correlation_id);
        tokio::pin!(controls);
        loop {
            tokio::select! {
                _ = host.cancel.cancelled() => {
                    // Interrupting the native turn can orphan tool jobs. Pin
                    // them before attempting any writes to the provider.
                    descendants = utils::process::CancelledDescendants::capture(child.inner().id());
                    if let Some(peer) = control.as_ref() {
                        let _ = tokio::time::timeout(PROVIDER_CANCEL_GRACE, async {
                            if let Ok(bytes) = peer.send(DirectControl::Cancel).await
                                && !bytes.is_empty()
                            {
                                if let Err(error) = record_control(&writer, correlation_id, &bytes).await {
                                    observed.audit_error = Some(error);
                                }
                                if let Some(signal) = exit_signal.take()
                                    && let Ok(result) = signal.await
                                {
                                    observed.provider_result(matches!(result, ExecutorExitResult::Success));
                                }
                            }
                        }).await;
                    }
                    break;
                }
                _ = host.journal_failed.notified() => {
                    observed.audit_error = Some("Host journal flush failed".into());
                    break;
                }
                error = &mut controls => {
                    observed.audit_error = Some(error);
                    break;
                }
                status = owner.wait(&mut child) => {
                    match status {
                        Ok(status) => {
                            observed.natural_exit = true;
                            observed.process_exited = true;
                            observed.exit_code = status.code().map(i64::from);
                        }
                        Err(error) => observed.stop_failed(error),
                    }
                    break;
                }
                result = async { exit_signal.as_mut().unwrap().await }, if exit_signal.is_some() => {
                    exit_signal = None;
                    match result {
                        Ok(result) => observed.provider_result(matches!(result, ExecutorExitResult::Success)),
                        Err(_) => observed.protocol_error = Some("provider exit channel closed".into()),
                    }
                    break;
                }
                notice = notices.recv(), if output_open => {
                    match notice {
                        Some(notice) => if observed.observe_output(&host, notice).await { break; },
                        None => output_open = false,
                    }
                }
            }
        }
    }
    // Capture any simultaneous result before shutdown. The adapter
    // itself reports Failure when this token closes its transport.
    if let Some(mut signal) = exit_signal
        && let Ok(result) = signal.try_recv()
    {
        observed.provider_result(matches!(result, ExecutorExitResult::Success));
    }
    if let Some(cancellation) = cancel {
        cancellation.cancel();
    }

    // Linux wait keeps the leader unreaped for the final group scan. Never
    // signal a numeric PGID after a natural exit on other platforms.
    let ((group, descendants), pinned) = tokio::join!(
        async {
            match ownership.as_mut() {
                Ok(owner) if cfg!(target_os = "linux") || !observed.natural_exit => {
                    owner.terminate_with_descendants(&mut child).await
                }
                Ok(_) => (Ok(()), Ok(())),
                Err(error) => (
                    Err(std::io::Error::other(error.to_string())),
                    Err(std::io::Error::other("descendant identity unavailable")),
                ),
            }
        },
        async { descendants?.terminate().await }
    );
    observed.group_stopped = group.is_ok();
    observed.descendants_stopped = descendants.is_ok() && pinned.is_ok();
    if let Err(error) = group {
        observed.stop_failed(error);
    }
    for error in [descendants, pinned].into_iter().filter_map(Result::err) {
        observed.stop_failed(format!("descendant cleanup failed: {error}"));
    }
    // terminate reaps the leader. Tokio caches its measured ExitStatus,
    // including code-less signal exits. Never derive this from CLI output.
    if let Ok(Some(status)) = child.inner().try_wait() {
        observed.process_exited = true;
        observed.exit_code = status.code().map(i64::from);
    }
    // Codex's control peer owns a writer to the audited output pipe.
    drop(control);
    let deadline = tokio::time::Instant::now() + PROCESS_OUTPUT_DRAIN_TIMEOUT;
    while output_open {
        match tokio::time::timeout_at(deadline, notices.recv()).await {
            Ok(Some(notice)) => {
                observed.observe_output(&host, notice).await;
            }
            Ok(None) => break,
            Err(_) => {
                tracing::warn!(
                    "provider output streams did not close before the audit drain deadline"
                );
                break;
            }
        }
    }
    if let Err(error) = host.finish(observed, &mut *writer.lock().await).await {
        tracing::error!(%error, "terminal journal commit failed");
        host.shutdown.notify_one();
    }
}

pub(crate) async fn send_host_command(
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

pub(crate) async fn subscribe_host_events(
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

pub(crate) async fn read_host_subscription(
    stream: &mut TcpStream,
) -> Result<HostResponse, TransportError> {
    tokio::time::timeout(HOST_STREAM_HEARTBEAT * 3, read_json_frame(stream))
        .await
        .map_err(|_| TransportError::TemporarilyUnavailable("host heartbeat timed out".into()))?
}

async fn send_host_command_with_timeout(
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

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn rejects_obsolete_mapped_payload() {
        let err =
            serde_json::from_str::<HostEventPayload>(r#"{"type":"mapped","data":{}}"#).unwrap_err();
        assert!(err.to_string().contains("unknown variant"));
    }

    async fn test_host(path: &std::path::Path) -> Arc<SharedHost> {
        let attempt = Uuid::new_v4();
        let instance = Uuid::new_v4();
        Arc::new(SharedHost {
            run_attempt_id: attempt,
            host_instance_id: instance,
            auth_token: "fixture-token".into(),
            process_commands: RwLock::new(None),
            journal: Mutex::new(HostJournal::create(path, attempt, instance).await.unwrap()),
            changes: watch::channel(0).0,
            journal_failed: Notify::new(),
            launch_claimed: AtomicBool::new(false),
            cancel: CancellationToken::new(),
            terminal: AtomicBool::new(false),
            shutdown: Notify::new(),
        })
    }

    fn metadata(host: &SharedHost, root: &Path, provider: DirectProvider) -> NativeAuditMetadata {
        NativeAuditMetadata {
            session_id: Uuid::new_v4(),
            agent_run_id: Uuid::new_v4(),
            turn_id: Uuid::new_v4(),
            run_attempt_id: host.run_attempt_id,
            run_attempt_number: 1,
            provider_id: provider.id().into(),
            runtime_profile_id: "test".into(),
            workspace_path: root.display().to_string(),
            runtime_version: None,
            protocol_version: None,
            adapter_version: "1".into(),
            mapper_version: "1".into(),
            created_at: Utc::now(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn both_providers_wait_for_started_commit() {
        let root = tempfile::tempdir().unwrap();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests");
        let instance = root.path().join("instance");
        std::fs::create_dir_all(instance.join("data")).unwrap();
        std::fs::write(
            instance.join("data/profiles.json"),
            serde_json::json!({"executors": {
                "CODEX": {"DEFAULT": {"CODEX": {
                    "base_command_override": format!("python3 '{}/supervised/codex_fixture.py'", fixtures.display())
                }}},
                "CLAUDE_CODE": {"DEFAULT": {"CLAUDE_CODE": {
                    "base_command_override": format!("python3 '{}/claude-subscription/cli_fixture.py'", fixtures.display()),
                    "model":"sonnet", "effort":"medium"
                }}}
            }}).to_string(),
        ).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "process_host::tests::launch_worker",
                "--ignored",
                "--nocapture",
            ])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root.path())
            .env("LVK_INSTANCE_DIR", instance)
            .env("LVK_TEST_STARTED", "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "invoked in an isolated fixture process by both_providers_wait_for_started_commit"]
    async fn launch_worker() {
        use executors::{executors::BaseCodingAgent, runtime::AgentRuntimeMessageRole};
        assert_eq!(std::env::var("LVK_TEST_STARTED").as_deref(), Ok("1"));
        for (agent, sent) in [
            (BaseCodingAgent::Codex, "turn/start"),
            (BaseCodingAgent::ClaudeCode, "\"event\": \"user\""),
        ] {
            let provider = DirectProvider::from_base_agent(agent).unwrap();
            for fail in [false, true] {
                let root = tempfile::tempdir().unwrap();
                let trace = root.path().join("trace");
                std::fs::create_dir(&trace).unwrap();
                let host = test_host(&root.path().join("host.jsonl")).await;
                let launch = HostLaunchRequest {
                    run_attempt_id: host.run_attempt_id,
                    provider,
                    executor_config: ExecutorConfig::new(agent),
                    intent: DirectIntent::Initial,
                    prompt: "User feedback: fixture".into(),
                    provider_session: None,
                    reset_to_message_id: None,
                    selected_skills: vec![],
                    current_dir: root.path().into(),
                    env: HostExecutionEnv {
                        vars: ["LVK_APPROVAL_FIXTURE_TRACE", "LVK_CLAUDE_FIXTURE_TRACE"]
                            .into_iter()
                            .map(|key| (key.into(), trace.display().to_string()))
                            .collect(),
                        workspace_root: root.path().into(),
                        repo_names: vec![],
                    },
                    audit_metadata: metadata(&host, root.path(), provider),
                    canonical_input: CanonicalMessage {
                        message_id: Uuid::new_v4(),
                        role: AgentRuntimeMessageRole::User,
                        content: "fixture".into(),
                    },
                    correlation_id: Uuid::new_v4(),
                    audited_launch_payload: b"{}".to_vec(),
                };
                // Hold the write fence across CLI spawn. Even a fast provider
                // cannot receive the first turn while this is locked.
                let mut journal = host.journal.lock().await;
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let endpoint = listener.local_addr().unwrap().to_string();
                let send = async |command| {
                    let (handled, reply) = tokio::join!(
                        async {
                            let (stream, _) = listener.accept().await.unwrap();
                            handle_connection(stream, host.clone()).await
                        },
                        send_host_command(&endpoint, "fixture-token", command)
                    );
                    handled.unwrap();
                    assert!(reply.unwrap().error.is_none());
                };
                send(HostCommand::Launch(Box::new(launch))).await;
                send(HostCommand::ReleaseIfIdle).await;
                let traces = || {
                    std::fs::read_dir(&trace)
                        .unwrap()
                        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
                        .collect::<String>()
                };
                let wait = async |condition: &dyn Fn() -> bool| {
                    tokio::time::timeout(Duration::from_secs(10), async {
                        while !condition() {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    })
                    .await
                    .unwrap_or_else(|_| {
                        panic!("missing fixture signal {provider:?}: {}", traces())
                    });
                };
                wait(&|| match provider {
                    DirectProvider::ClaudeCode => traces().contains("\"event\": \"launch\""),
                    DirectProvider::Codex => std::fs::read_dir(&trace).unwrap().next().is_some(),
                })
                .await;
                tokio::time::sleep(Duration::from_millis(100)).await;
                assert!(!traces().contains(sent));
                if fail {
                    journal.deny_writes(&root.path().join("host.jsonl")).await;
                }
                drop(journal);
                if fail {
                    tokio::time::timeout(Duration::from_secs(3), host.shutdown.notified())
                        .await
                        .unwrap();
                    assert_eq!(host.journal.lock().await.committed_sequence(), 0);
                    assert!(!traces().contains(sent));
                } else {
                    wait(&|| host.terminal.load(Ordering::Acquire)).await;
                    assert!(traces().contains(sent));
                    let response = host.response_after(0).await.unwrap();
                    assert!(matches!(
                        response.events[0].payload,
                        HostEventPayload::Started { .. }
                    ));
                    assert_eq!(observations(&host).await.provider_success, Some(true));
                }
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancel_bypasses_stuck_control_and_unresponsive_interrupt() {
        use utils::command_ext::GroupSpawnNoWindowExt;
        #[derive(Debug, Default)]
        struct StuckPeer(Notify, AtomicBool);
        #[async_trait::async_trait]
        impl ExecutorControl for StuckPeer {
            async fn send(
                &self,
                command: DirectControl,
            ) -> Result<Vec<u8>, executors::executors::ExecutorError> {
                match command {
                    DirectControl::Cancel => self.1.store(true, Ordering::Release),
                    _ => self.0.notify_one(),
                }
                std::future::pending().await
            }
        }
        let root = tempfile::tempdir().unwrap();
        let host = test_host(&root.path().join("host")).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap().to_string();
        let server = tokio::spawn(serve(listener, host.clone()));
        let peer = Arc::new(StuckPeer::default());
        let child = tokio::process::Command::new("sleep")
            .arg("60")
            .kill_on_drop(true)
            .group_spawn_no_window()
            .unwrap();
        let writer = NativeAuditWriter::create_in(
            root.path(),
            metadata(&host, root.path(), DirectProvider::Codex),
        )
        .unwrap();
        let (commands, rx) = mpsc::channel(1);
        *host.process_commands.write().await = Some(commands);
        let monitor = tokio::spawn(monitor_process(
            host.clone(),
            Uuid::new_v4(),
            SpawnedChild {
                control: Some(peer.clone()),
                ..child.into()
            },
            Arc::new(Mutex::new(writer)),
            mpsc::channel(1).1,
            rx,
        ));
        let command = |cancel| {
            send_host_command(
                &endpoint,
                "fixture-token",
                HostCommand::Control {
                    control: Some(DirectControl::Steer {
                        text: "fixture".into(),
                    }),
                    bytes: vec![],
                    cancel,
                    after_sequence: 0,
                },
            )
        };
        let stop = async {
            peer.0.notified().await;
            let reply = tokio::time::timeout(Duration::from_secs(1), command(true))
                .await
                .unwrap()
                .unwrap();
            assert!(reply.error.is_none() && !reply.terminal);
            monitor.await.unwrap();
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            let _ = tokio::join!(command(false), stop);
        })
        .await
        .unwrap();
        assert!(peer.1.load(Ordering::Acquire));
        let result = observations(&host).await;
        assert!(result.process_exited && result.group_stopped && result.descendants_stopped);
        host.shutdown.notify_one();
        server.await.unwrap().unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn host_exits_after_monitor_even_if_closing_audit_or_journal_fails() {
        use utils::command_ext::GroupSpawnNoWindowExt;
        for journal_failure in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("host");
            let host = test_host(&path).await;
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let server = tokio::spawn(serve(listener, host.clone()));
            let writer = NativeAuditWriter::create_in(
                root.path(),
                metadata(&host, root.path(), DirectProvider::Codex),
            )
            .unwrap();
            // Force both close_with_status and fail_closed to fail.
            std::fs::rename(writer.directory(), root.path().join("unavailable")).unwrap();
            if journal_failure {
                host.journal.lock().await.deny_writes(&path).await;
            }
            let child = tokio::process::Command::new("true")
                .group_spawn_no_window()
                .unwrap();
            monitor_process(
                host.clone(),
                Uuid::new_v4(),
                child.into(),
                Arc::new(Mutex::new(writer)),
                mpsc::channel(1).1,
                mpsc::channel(1).1,
            )
            .await;
            tokio::time::timeout(Duration::from_secs(3), server)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            if !journal_failure {
                let observed = observations(&host).await;
                assert!(observed.audit_error.is_some() && observed.process_exited);
                assert_eq!(observed.exit_code, Some(0));
                assert!(
                    matches!(&host.response_after(0).await.unwrap().events[0].payload,
                        HostEventPayload::Terminal { audit_manifest, .. } if audit_manifest.closed_at.is_none() && audit_manifest.integrity_status == NativeAuditIntegrityStatus::AuditFailed
                    )
                );
            }
        }
    }

    // Codex's control peer owns AppServerClient -> LogWriter -> stdout pipe.
    // Keep a real writer in the control handle to reproduce that ownership.
    #[cfg(unix)]
    struct OutputOwningControl {
        _writer: Mutex<Box<dyn tokio::io::AsyncWrite + Send + Unpin>>,
    }

    #[cfg(unix)]
    impl std::fmt::Debug for OutputOwningControl {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("OutputOwningControl")
        }
    }

    #[cfg(unix)]
    #[async_trait::async_trait]
    impl ExecutorControl for OutputOwningControl {
        async fn send(
            &self,
            _: DirectControl,
        ) -> Result<Vec<u8>, executors::executors::ExecutorError> {
            Ok(Vec::new())
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn process_exit_before_terminal_output_preserves_provider_evidence() {
        #[cfg(target_os = "linux")]
        struct PinnedFixture(std::os::fd::OwnedFd);
        #[cfg(target_os = "linux")]
        impl Drop for PinnedFixture {
            fn drop(&mut self) {
                use std::os::fd::AsRawFd;
                // Failure cleanup can only signal this fixture's pinned child.
                unsafe {
                    nix::libc::syscall(
                        nix::libc::SYS_pidfd_send_signal,
                        self.0.as_raw_fd(),
                        nix::libc::SIGKILL,
                        std::ptr::null::<nix::libc::siginfo_t>(),
                        0,
                    );
                }
            }
        }
        for (exit_code, terminal) in [
            (0, AgentRunStatus::Succeeded),
            (0, AgentRunStatus::Failed),
            (1, AgentRunStatus::Succeeded),
            (-1, AgentRunStatus::Cancelled),
        ] {
            let root = tempfile::tempdir().unwrap();
            let host = test_host(&root.path().join("host.jsonl")).await;
            let writer = Arc::new(Mutex::new(
                NativeAuditWriter::create_in(
                    root.path(),
                    metadata(&host, root.path(), DirectProvider::ClaudeCode),
                )
                .unwrap(),
            ));
            use utils::command_ext::GroupSpawnNoWindowExt;
            let script = if cfg!(target_os = "linux") || exit_code < 0 {
                format!(
                    "sleep 60 & echo $! > child.pid; {}",
                    if exit_code < 0 {
                        "wait".to_string()
                    } else {
                        format!("exit {exit_code}")
                    }
                )
            } else {
                // Other platforms retain the original direct-exit test.
                format!("echo 0 > child.pid; exit {exit_code}")
            };
            let child = tokio::process::Command::new("/bin/sh")
                .args(["-c", &script])
                .current_dir(root.path())
                .kill_on_drop(true)
                .group_spawn_no_window()
                .unwrap();
            let mut unrelated = tokio::process::Command::new("sleep")
                .arg("60")
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let child_pid = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let Ok(text) = tokio::fs::read_to_string(root.path().join("child.pid")).await
                        && let Ok(pid) = text.trim().parse::<u32>()
                    {
                        break pid;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            #[cfg(target_os = "linux")]
            let native = {
                use std::os::fd::FromRawFd;
                let fd = unsafe { nix::libc::syscall(nix::libc::SYS_pidfd_open, child_pid, 0) };
                assert!(fd >= 0);
                PinnedFixture(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as i32) })
            };
            #[cfg(not(target_os = "linux"))]
            let _ = child_pid;
            let cancellation = CancellationToken::new();
            let after_exit = cancellation.clone();
            let (notices_tx, notices_rx) = mpsc::channel(8);
            let producer = tokio::spawn(async move {
                // The monitor cancels only after choosing the exit cause. This
                // handshake deterministically places the terminal in the drain.
                after_exit.cancelled().await;
                for status in [terminal, terminal] {
                    notices_tx
                        .send(OutputNotice::ProviderTerminal(status))
                        .await
                        .unwrap();
                }
            });
            let (_commands_tx, commands_rx) = mpsc::channel(1);
            if exit_code < 0 {
                host.cancel.cancel();
            }
            monitor_process(
                host.clone(),
                Uuid::new_v4(),
                SpawnedChild {
                    cancel: Some(cancellation),
                    ..child.into()
                },
                writer,
                notices_rx,
                commands_rx,
            )
            .await;
            producer.await.unwrap();
            let unrelated_alive = unrelated.try_wait().unwrap().is_none();
            unrelated.kill().await.unwrap();
            assert!(unrelated_alive);
            #[cfg(target_os = "linux")]
            {
                use std::os::fd::AsRawFd;
                let mut poll = nix::libc::pollfd {
                    fd: native.0.as_raw_fd(),
                    events: nix::libc::POLLIN,
                    revents: 0,
                };
                assert!(unsafe { nix::libc::poll(&mut poll, 1, 0) } >= 0);
                assert_ne!(
                    poll.revents & nix::libc::POLLIN,
                    0,
                    "owned child survived monitor cleanup"
                );
            }
            let observed = observations(&host).await;
            assert!(
                observed.process_exited && observed.group_stopped && observed.descendants_stopped
            );
            assert_eq!(observed.natural_exit, exit_code >= 0);
            if exit_code >= 0 {
                assert_eq!(observed.exit_code, Some(exit_code));
            }
            assert_eq!(
                observed.provider_success,
                Some(terminal == AgentRunStatus::Succeeded)
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn terminal_drain_releases_control_owned_output() {
        for success in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let host = test_host(&root.path().join("host.jsonl")).await;
            let writer = Arc::new(Mutex::new(
                NativeAuditWriter::create_in(
                    root.path(),
                    metadata(&host, root.path(), DirectProvider::Codex),
                )
                .unwrap(),
            ));
            use utils::command_ext::GroupSpawnNoWindowExt;
            let mut command = tokio::process::Command::new("/bin/sh");
            command
                .args(["-c", if success { "exit 0" } else { "exit 1" }])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            let mut child = command.group_spawn_no_window().unwrap();
            let mut output = executors::stdout_dup::create_stdout_pipe_writer(&mut child).unwrap();
            // A raw audit frame avoids provider decoding in this ownership test;
            // the final buffered bytes must be retained before terminal.
            output.write_all(b"final audit bytes\n").await.unwrap();
            output.flush().await.unwrap();
            let stdout = child.inner().stdout.take().unwrap();
            let (notices_tx, notices_rx) = mpsc::channel(64);
            // ChildStdout and ChildStderr are distinct types, so read this pipe
            // directly and persist it before announcing EOF to the monitor.
            let audit = writer.clone();
            let reader = tokio::spawn(async move {
                let mut reader = BufReader::new(stdout);
                let mut bytes = Vec::new();
                use tokio::io::AsyncReadExt;
                reader.read_to_end(&mut bytes).await.unwrap();
                assert_eq!(bytes, b"final audit bytes\n");
                let result = audit.lock().await.append_native_output(
                    NativeAuditChannel::Stderr,
                    "text/plain",
                    Uuid::new_v4(),
                    &bytes,
                );
                drop(notices_tx);
                result
            });
            let (_commands_tx, commands_rx) = mpsc::channel(1);
            let started_at = Utc::now();
            let started = std::time::Instant::now();
            monitor_process(
                host.clone(),
                Uuid::new_v4(),
                SpawnedChild {
                    control: Some(Arc::new(OutputOwningControl {
                        _writer: Mutex::new(Box::new(output)),
                    })),
                    ..child.into()
                },
                writer.clone(),
                notices_rx,
                commands_rx,
            )
            .await;
            let elapsed = started.elapsed();
            let tail = reader.await.unwrap();
            eprintln!(
                "terminal drain success={success} start={started_at} end={} elapsed_ms={}",
                Utc::now(),
                elapsed.as_millis()
            );
            assert!(
                elapsed < Duration::from_secs(2),
                "control-owned writer forced drain deadline: {elapsed:?}"
            );
            tail.unwrap();
            let manifest = writer.lock().await.manifest().clone();
            assert_eq!(
                manifest.integrity_status,
                NativeAuditIntegrityStatus::Complete
            );
            assert_eq!(
                manifest.frame_count, 1,
                "tail must be audited before terminal"
            );
            let observed = observations(&host).await;
            assert_eq!(observed.exit_code, Some(if success { 0 } else { 1 }));
            assert!(observed.provider_success.is_none());
        }
    }

    async fn observations(host: &SharedHost) -> HostObservations {
        let response = host.response_after(0).await.unwrap();
        assert!(response.terminal);
        let HostEventPayload::Terminal { observations, .. } =
            response.events.into_iter().last().unwrap().payload
        else {
            panic!("no terminal")
        };
        observations
    }

    fn test_payload(host: &SharedHost) -> HostEventPayload {
        HostEventPayload::Projected {
            durable_events: vec![],
            live_events: vec![],
            native_ref: NativeAuditReference {
                stream_id: host.run_attempt_id,
                sequence: 1,
                checksum: Some("fixture".into()),
            },
        }
    }

    #[tokio::test]
    async fn subscribe_reconnect_repairs_and_does_not_starve_control_or_announce_terminal_early() {
        let root = tempfile::tempdir().unwrap();
        let host = test_host(&root.path().join("events")).await;
        for _ in 0..300 {
            host.append_event(test_payload(&host)).await.unwrap();
        }
        host.journal.lock().await.flush().await.unwrap();
        host.terminal.store(true, Ordering::Release);
        let first = host.response_after(0).await.unwrap();
        assert_eq!(first.events.len(), 128);
        assert!(!first.terminal);
        assert!(host.response_after(299).await.unwrap().terminal);
        host.terminal.store(false, Ordering::Release);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap().to_string();
        let server = tokio::spawn(serve(listener, host.clone()));
        let mut stream = subscribe_host_events(&endpoint, "fixture-token", 299)
            .await
            .unwrap();
        assert_eq!(
            read_host_subscription(&mut stream).await.unwrap().events[0].sequence,
            300
        );
        assert!(
            read_host_subscription(&mut stream)
                .await
                .unwrap()
                .events
                .is_empty()
        );
        host.append_event(test_payload(&host)).await.unwrap();
        let page =
            tokio::time::timeout(Duration::from_secs(1), read_host_subscription(&mut stream))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(page.events[0].sequence, 301);
        let control = send_host_command(
            &endpoint,
            "fixture-token",
            HostCommand::Control {
                bytes: vec![],
                control: None,
                cancel: true,
                after_sequence: 300,
            },
        )
        .await
        .unwrap();
        assert!(control.error.is_none());
        assert!(host.cancel.is_cancelled());
        drop(stream);
        let mut stream = subscribe_host_events(&endpoint, "fixture-token", 300)
            .await
            .unwrap();
        assert_eq!(
            read_host_subscription(&mut stream).await.unwrap().events[0].sequence,
            301
        );
        let mut bad = subscribe_host_events(&endpoint, "wrong-token", 0)
            .await
            .unwrap();
        assert!(read_host_subscription(&mut bad).await.is_err());
        host.shutdown.notify_one();
        server.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn slow_subscriber_cannot_hold_the_control_connection_or_full_backlog() {
        let root = tempfile::tempdir().unwrap();
        let host = test_host(&root.path().join("events")).await;
        for _ in 0..20 {
            let mut payload = test_payload(&host);
            if let HostEventPayload::Projected { native_ref, .. } = &mut payload {
                native_ref.checksum = Some("x".repeat(1024 * 1024));
            }
            host.append_event(payload).await.unwrap();
        }
        host.journal.lock().await.flush().await.unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap().to_string();
        let server = tokio::spawn(serve(listener, host.clone()));
        let slow = subscribe_host_events(&endpoint, "fixture-token", 0)
            .await
            .unwrap();
        // Deliberately never read: the socket fills while Control uses its own
        // bounded connection; the journal lock is not held across send awaits.
        tokio::time::sleep(Duration::from_millis(20)).await;
        let reply = send_host_command(
            &endpoint,
            "fixture-token",
            HostCommand::Control {
                bytes: vec![],
                control: None,
                cancel: false,
                after_sequence: 20,
            },
        )
        .await
        .unwrap();
        assert!(reply.events.is_empty());
        assert_eq!(
            reply.error.as_deref(),
            Some("provider process is not running")
        );
        let page = host.response_after(0).await.unwrap();
        assert!(page.events.len() < 20);
        assert!(serde_json::to_vec(&page.events).unwrap().len() < 4 * 1024 * 1024);
        drop(slow);
        host.shutdown.notify_one();
        server.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn host_command_response_read_is_bounded() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let endpoint = listener.local_addr().expect("local address").to_string();
        let server = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.expect("accept");
            std::future::pending::<()>().await;
        });

        let error = send_host_command_with_timeout(
            &endpoint,
            "test-auth-token",
            HostCommand::ReleaseIfIdle,
            Duration::from_millis(25),
        )
        .await
        .expect_err("host that never responds must time out");

        assert!(matches!(error, TransportError::TemporarilyUnavailable(_)));
        assert!(error.to_string().contains("timed out"));
        server.abort();
    }
}
