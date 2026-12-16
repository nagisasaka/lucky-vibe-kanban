use std::time::Duration;

use axum::{
    Router,
    extract::{Path, Query, State, ws::Message},
    response::{IntoResponse, Json as ResponseJson},
    routing::{get, post},
};
use db::models::agent_runtime::{AgentEventRecord, subscribe_agent_event_changes};
use deployment::Deployment;
use executors::runtime::{
    AGENT_RUN_COMMAND_SCHEMA_VERSION, AgentEventEnvelope, AgentLiveEvent, AgentRunPortCommand,
    AgentRunPortCommandEnvelope, AgentRunPortError, RunAttemptMode, RunState,
};
use serde::{Deserialize, Serialize};
use services::services::agent_runtime::{
    AgentEventCursor, AgentHostStatus, AgentRunCommandError, AgentRunCommandService,
    AgentRunHistoryPage, AgentRunSummary, AgentRuntimeReadError, AgentRuntimeReadService,
};
use ts_rs::TS;
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{
    DeploymentImpl,
    error::ApiError,
    middleware::websocket::{LocalWebSocket, LocalWsUpgrade},
};

// Commit notifications drive normal delivery; this only repairs missed hints.
const LIVE_POLL_INTERVAL: Duration = Duration::from_secs(5);
const STREAM_PAGE_SIZE: u32 = 500;

#[derive(Debug, Clone, Deserialize, TS)]
pub struct AgentRunControlIdentity {
    pub command_id: Uuid,
    pub idempotency_key: String,
    pub correlation_id: Uuid,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, Deserialize, TS)]
pub struct CancelAgentRunRequest {
    #[serde(flatten)]
    #[ts(flatten)]
    pub identity: AgentRunControlIdentity,
    pub reason: String,
    #[serde(default)]
    pub force: bool,
    #[ts(optional)]
    pub run_attempt_id: Option<Uuid>,
}

#[derive(Debug, Clone, Deserialize, TS)]
pub struct SubmitAgentRunInputRequest {
    #[serde(flatten)]
    #[ts(flatten)]
    pub identity: AgentRunControlIdentity,
    pub input_id: String,
    pub content: String,
}

#[derive(Debug, Clone, Deserialize, TS)]
pub struct SteerAgentRunRequest {
    #[serde(flatten)]
    #[ts(flatten)]
    pub identity: AgentRunControlIdentity,
    pub content: String,
}

#[derive(Debug, Clone, Deserialize, TS)]
pub struct UpdateAgentRunGoalRequest {
    #[serde(flatten)]
    #[ts(flatten)]
    pub identity: AgentRunControlIdentity,
    #[serde(default)]
    #[ts(optional)]
    pub objective: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub status: Option<executors::runtime::AgentGoalStatus>,
}

#[derive(Debug, Clone, Deserialize, TS)]
pub struct ResolveAgentRunApprovalRequest {
    #[serde(flatten)]
    #[ts(flatten)]
    pub identity: AgentRunControlIdentity,
    pub approval_id: String,
    pub approved: bool,
    #[serde(default)]
    #[ts(optional)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize, TS)]
pub struct RetryAgentRunRequest {
    #[serde(flatten)]
    #[ts(flatten)]
    pub identity: AgentRunControlIdentity,
    pub mode: RunAttemptMode,
    pub run_attempt_id: Uuid,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub struct AgentEventQuery {
    #[serde(default)]
    pub after_attempt_number: Option<u32>,
    #[serde(default)]
    pub after_sequence: Option<u64>,
    #[serde(default)]
    pub limit: Option<u32>,
}

impl AgentEventQuery {
    fn cursor(self) -> Result<Option<AgentEventCursor>, ApiError> {
        match (self.after_attempt_number, self.after_sequence) {
            (Some(run_attempt_number), Some(sequence)) => Ok(Some(AgentEventCursor {
                run_attempt_number,
                sequence,
            })),
            (None, None) => Ok(None),
            _ => Err(ApiError::BadRequest(
                "after_attempt_number and after_sequence must be supplied together".to_string(),
            )),
        }
    }
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum AgentRunStreamMessage {
    Event {
        event: AgentEventEnvelope,
        replay: bool,
    },
    Live {
        event: AgentLiveEvent,
    },
    Ready {
        state: RunState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<AgentEventCursor>,
    },
    State {
        state: RunState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<AgentEventCursor>,
    },
    Error {
        message: String,
    },
}

async fn list_agent_runs_for_session(
    State(deployment): State<DeploymentImpl>,
    Path(session_id): Path<Uuid>,
) -> Result<ResponseJson<ApiResponse<Vec<AgentRunSummary>>>, ApiError> {
    let reader = AgentRuntimeReadService::new(&deployment.db().pool);
    let runs = reader
        .list_for_session(session_id)
        .await
        .map_err(read_api_error)?;
    Ok(ResponseJson(ApiResponse::success(runs)))
}

async fn get_agent_run(
    State(deployment): State<DeploymentImpl>,
    Path(agent_run_id): Path<Uuid>,
) -> Result<ResponseJson<ApiResponse<RunState>>, ApiError> {
    let reader = AgentRuntimeReadService::new(&deployment.db().pool);
    let state = reader.state(agent_run_id).await.map_err(read_api_error)?;
    Ok(ResponseJson(ApiResponse::success(state)))
}

async fn get_agent_run_events(
    State(deployment): State<DeploymentImpl>,
    Path(agent_run_id): Path<Uuid>,
    Query(query): Query<AgentEventQuery>,
) -> Result<ResponseJson<ApiResponse<AgentRunHistoryPage>>, ApiError> {
    let reader = AgentRuntimeReadService::new(&deployment.db().pool);
    let page = reader
        .history_page(agent_run_id, query.cursor()?, query.limit.unwrap_or(500))
        .await
        .map_err(read_api_error)?;
    Ok(ResponseJson(ApiResponse::success(page)))
}

async fn get_host_status(
    State(deployment): State<DeploymentImpl>,
    Path(run): Path<Uuid>,
) -> Result<ResponseJson<ApiResponse<AgentHostStatus>>, ApiError> {
    let status = deployment
        .agent_run_port()
        .host_status(run)
        .await
        .map_err(|e| command_api_error(e.into()))?;
    Ok(ResponseJson(ApiResponse::success(status)))
}

async fn cancel_agent_run(
    State(deployment): State<DeploymentImpl>,
    Path(agent_run_id): Path<Uuid>,
    axum::Json(request): axum::Json<CancelAgentRunRequest>,
) -> Result<ResponseJson<ApiResponse<RunState>>, ApiError> {
    dispatch_cancel(&deployment, agent_run_id, request).await?;
    get_agent_run(State(deployment), Path(agent_run_id)).await
}

pub(crate) async fn dispatch_cancel(
    deployment: &DeploymentImpl,
    agent_run_id: Uuid,
    request: CancelAgentRunRequest,
) -> Result<(), ApiError> {
    if request.force {
        // A force request is never queued or replayed as a normal cancellation.
        let attempt = request
            .run_attempt_id
            .ok_or_else(|| ApiError::BadRequest("Force stop requires a Run Attempt".into()))?;
        deployment
            .agent_run_port()
            .force_stop(agent_run_id, attempt)
            .await
            .map_err(|e| command_api_error(e.into()))?;
        return Ok(());
    }
    dispatch_control_inner(
        deployment,
        agent_run_id,
        request.identity,
        AgentRunPortCommand::Cancel {
            reason: request.reason,
        },
        None,
        request.run_attempt_id,
    )
    .await
}

async fn interrupt_agent_run_turn(
    State(deployment): State<DeploymentImpl>,
    Path(agent_run_id): Path<Uuid>,
    axum::Json(identity): axum::Json<AgentRunControlIdentity>,
) -> Result<ResponseJson<ApiResponse<RunState>>, ApiError> {
    dispatch_control(
        &deployment,
        agent_run_id,
        identity,
        AgentRunPortCommand::InterruptTurn,
    )
    .await
}

async fn submit_agent_run_input(
    State(deployment): State<DeploymentImpl>,
    Path(agent_run_id): Path<Uuid>,
    axum::Json(request): axum::Json<SubmitAgentRunInputRequest>,
) -> Result<ResponseJson<ApiResponse<RunState>>, ApiError> {
    dispatch_control(
        &deployment,
        agent_run_id,
        request.identity,
        AgentRunPortCommand::SubmitInput {
            input_id: request.input_id,
            content: request.content,
        },
    )
    .await
}

async fn steer_agent_run(
    State(deployment): State<DeploymentImpl>,
    Path(agent_run_id): Path<Uuid>,
    axum::Json(request): axum::Json<SteerAgentRunRequest>,
) -> Result<ResponseJson<ApiResponse<RunState>>, ApiError> {
    dispatch_control(
        &deployment,
        agent_run_id,
        request.identity,
        AgentRunPortCommand::Steer {
            content: request.content,
        },
    )
    .await
}

async fn update_agent_run_goal(
    State(deployment): State<DeploymentImpl>,
    Path(agent_run_id): Path<Uuid>,
    axum::Json(request): axum::Json<UpdateAgentRunGoalRequest>,
) -> Result<ResponseJson<ApiResponse<RunState>>, ApiError> {
    dispatch_control(
        &deployment,
        agent_run_id,
        request.identity,
        AgentRunPortCommand::GoalUpdate {
            objective: request.objective,
            status: request.status,
            token_budget: None,
        },
    )
    .await
}

async fn clear_agent_run_goal(
    State(deployment): State<DeploymentImpl>,
    Path(agent_run_id): Path<Uuid>,
    axum::Json(identity): axum::Json<AgentRunControlIdentity>,
) -> Result<ResponseJson<ApiResponse<RunState>>, ApiError> {
    dispatch_control(
        &deployment,
        agent_run_id,
        identity,
        AgentRunPortCommand::GoalClear,
    )
    .await
}

async fn resolve_agent_run_approval(
    State(deployment): State<DeploymentImpl>,
    Path(agent_run_id): Path<Uuid>,
    axum::Json(request): axum::Json<ResolveAgentRunApprovalRequest>,
) -> Result<ResponseJson<ApiResponse<RunState>>, ApiError> {
    dispatch_control(
        &deployment,
        agent_run_id,
        request.identity,
        AgentRunPortCommand::ResolveApproval {
            approval_id: request.approval_id,
            approved: request.approved,
            reason: request.reason,
        },
    )
    .await
}

async fn retry_agent_run(
    State(deployment): State<DeploymentImpl>,
    Path(agent_run_id): Path<Uuid>,
    axum::Json(request): axum::Json<RetryAgentRunRequest>,
) -> Result<ResponseJson<ApiResponse<RunState>>, ApiError> {
    dispatch_control(
        &deployment,
        agent_run_id,
        request.identity,
        AgentRunPortCommand::Retry {
            mode: request.mode,
            run_attempt_id: request.run_attempt_id,
        },
    )
    .await
}

pub(crate) async fn dispatch_control(
    deployment: &DeploymentImpl,
    agent_run_id: Uuid,
    identity: AgentRunControlIdentity,
    command: AgentRunPortCommand,
) -> Result<ResponseJson<ApiResponse<RunState>>, ApiError> {
    dispatch_control_for_input(deployment, agent_run_id, identity, command, None).await
}

/// Remote answers pin the exact question event, including its run attempt.
/// Direct UI callers retain the existing current-input semantics.
pub(crate) async fn dispatch_control_for_input(
    deployment: &DeploymentImpl,
    agent_run_id: Uuid,
    identity: AgentRunControlIdentity,
    command: AgentRunPortCommand,
    expected_input_event: Option<Uuid>,
) -> Result<ResponseJson<ApiResponse<RunState>>, ApiError> {
    dispatch_control_inner(
        deployment,
        agent_run_id,
        identity,
        command,
        expected_input_event,
        None,
    )
    .await?;
    get_agent_run(State(deployment.clone()), Path(agent_run_id)).await
}

async fn dispatch_control_inner(
    deployment: &DeploymentImpl,
    agent_run_id: Uuid,
    identity: AgentRunControlIdentity,
    command: AgentRunPortCommand,
    expected_input_event: Option<Uuid>,
    expected_attempt: Option<Uuid>,
) -> Result<(), ApiError> {
    let run = db::models::agent_runtime::AgentRunRecord::find(&deployment.db().pool, agent_run_id)
        .await?
        .ok_or_else(|| ApiError::BadRequest("AgentRun not found".into()))?;
    if matches!(&command, AgentRunPortCommand::Retry { .. })
        && run.request_envelope.intent == executors::runtime::AgentRunIntent::Review
    {
        return Err(ApiError::BadRequest(
            "Dedicated review runs are read-only. Start a new chat in REVIEW mode.".into(),
        ));
    }
    // UI and remote answers share the Session admission lock. Recheck the
    // canonical input immediately before reserving its durable command.
    let _approval_guard = if let AgentRunPortCommand::ResolveApproval { approval_id, .. } = &command
    {
        let guard = deployment
            .queued_message_service()
            .lock_session(run.session_id)
            .await;
        validate_pending_approval(
            &deployment.db().pool,
            run.workspace_id,
            agent_run_id,
            identity.command_id,
            approval_id,
            expected_input_event,
        )
        .await?;
        Some(guard)
    } else {
        None
    };
    let _input_guard = if let AgentRunPortCommand::SubmitInput { input_id, content } = &command {
        let guard = deployment
            .queued_message_service()
            .lock_session(run.session_id)
            .await;
        validate_pending_input_answer(
            &deployment.db().pool,
            run.workspace_id,
            agent_run_id,
            identity.command_id,
            (input_id, content),
            expected_input_event,
        )
        .await?;
        Some(guard)
    } else {
        None
    };
    let workspace =
        db::models::workspace::Workspace::find_by_id(&deployment.db().pool, run.workspace_id)
            .await?
            .ok_or_else(|| ApiError::BadRequest("Workspace not found".into()))?;
    if matches!(&command, AgentRunPortCommand::Retry { .. })
        && (workspace.archived || workspace.worktree_deleted)
    {
        use services::services::container::ContainerService;
        deployment
            .container()
            .ensure_container_exists(&workspace)
            .await?;
    }
    // Serialise free-form intervention against candidate freezing/publication.
    // The port independently checks the durable Integration identity and phase.
    let _integration_guard = if workspace.is_execution_only()
        && matches!(&command, AgentRunPortCommand::Steer { .. })
    {
        if let Some(owner) =
            db::models::integration::workspace_owner(&deployment.db().pool, workspace.id).await?
        {
            Some(
                super::integrations::reserve_action(owner)
                    .map_err(|e| ApiError::Conflict(e.to_string()))?,
            )
        } else {
            None
        }
    } else {
        None
    };
    if workspace.is_execution_only() {
        match &command {
            AgentRunPortCommand::Cancel { .. } => {
                return super::workspaces::usage::stop(deployment, &workspace).await;
            }
            AgentRunPortCommand::Steer { .. }
                if db::models::integration::IntegrationRun::allows_instruction(
                    &deployment.db().pool,
                    workspace.id,
                    run.session_id,
                    agent_run_id,
                )
                .await? =>
            {
                services::services::workspace_usage::validate_agent_owner(
                    &deployment.db().pool,
                    &workspace,
                    &run.request_envelope,
                    true,
                )
                .await
                .map_err(|error| ApiError::Conflict(error.to_string()))?;
            }
            AgentRunPortCommand::SubmitInput { .. }
            | AgentRunPortCommand::ResolveApproval { .. } => {
                services::services::workspace_usage::validate_agent_owner(
                    &deployment.db().pool,
                    &workspace,
                    &run.request_envelope,
                    true,
                )
                .await
                .map_err(|error| ApiError::Conflict(error.to_string()))?;
            }
            _ if services::services::workspace_usage::allows_wiki_control(
                &deployment.db().pool,
                &workspace,
                &run.request_envelope,
                &command,
            )
            .await
            .map_err(|error| ApiError::Conflict(error.to_string()))? => {}
            _ => workspace.require_interactive()?,
        }
    }
    let envelope = AgentRunPortCommandEnvelope {
        schema_version: AGENT_RUN_COMMAND_SCHEMA_VERSION,
        command_id: identity.command_id,
        idempotency_key: identity.idempotency_key,
        agent_run_id,
        correlation_id: identity.correlation_id,
        created_at: identity.created_at,
        command,
    };
    let service = AgentRunCommandService::new(&deployment.db().pool, deployment.agent_run_port());
    match expected_attempt {
        Some(attempt) => service.dispatch_for_attempt(envelope, attempt).await,
        None => service.dispatch(envelope).await,
    }
    .map_err(command_api_error)
}

/// UI and MCP decisions reserve the same exact unresolved approval under the
/// Session lock. A delivery with an unknown outcome must retain its command ID.
pub(crate) async fn validate_pending_approval(
    pool: &sqlx::SqlitePool,
    workspace: Uuid,
    run: Uuid,
    command: Uuid,
    approval: &str,
    expected_event: Option<Uuid>,
) -> Result<(), ApiError> {
    let retry: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent_run_commands WHERE command_id=? AND agent_run_id=?)",
    )
    .bind(command)
    .bind(run)
    .fetch_one(pool)
    .await?;
    if retry {
        return Ok(());
    }
    let pending = super::sessions::questions::pending_blocking(pool, workspace)
        .await
        .map_err(|_| ApiError::Conflict("Approval state unavailable".into()))?;
    let matches = pending.iter().any(|event| {
        event["agent_run_id"] == serde_json::json!(run)
            && event["payload"]["type"] == "approval_requested"
            && event["payload"]["data"]["approval_id"] == approval
            && expected_event.is_none_or(|id| event["event_id"] == serde_json::json!(id))
    });
    let reserved: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_run_commands WHERE agent_run_id=? AND json_extract(command_envelope,'$.command.type')='resolve_approval' AND json_extract(command_envelope,'$.command.data.approval_id')=?)")
        .bind(run).bind(approval).fetch_one(pool).await?;
    if !matches || reserved {
        return Err(ApiError::Conflict(
            "Approval resolved, reserved, cancelled or expired; refresh the Session".into(),
        ));
    }
    Ok(())
}

/// Validate structured answers before reserving a command in either UI or MCP.
pub(crate) async fn validate_pending_input_answer(
    pool: &sqlx::SqlitePool,
    workspace: Uuid,
    run: Uuid,
    command_id: Uuid,
    input: (&str, &str),
    expected_event: Option<Uuid>,
) -> Result<(), ApiError> {
    validate_pending_input(pool, workspace, run, command_id, input.0, expected_event).await?;
    if let Some(metadata) = super::sessions::questions::pending_blocking(pool, workspace)
        .await
        .map_err(|_| ApiError::Conflict("Input state unavailable".into()))?
        .iter()
        .find(|event| {
            event["agent_run_id"] == serde_json::json!(run)
                && event["payload"]["data"]["input_id"] == input.0
        })
        .and_then(|event| event.pointer("/payload/data/provider_metadata"))
    {
        executors::executors::codex::client::validate_question_answer_content(metadata, input.1)
            .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    }
    Ok(())
}

/// Caller holds the Session lock until dispatch has reserved the command.
/// A retry with the same command ID still goes through canonical envelope
/// equality checks; a second ID cannot answer an already reserved question.
pub(crate) async fn validate_pending_input(
    pool: &sqlx::SqlitePool,
    workspace: Uuid,
    run: Uuid,
    command_id: Uuid,
    input: &str,
    expected_event: Option<Uuid>,
) -> Result<(), ApiError> {
    let retry: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent_run_commands WHERE command_id=? AND agent_run_id=?)",
    )
    .bind(command_id)
    .bind(run)
    .fetch_one(pool)
    .await?;
    if retry {
        return Ok(());
    }
    let pending = super::sessions::questions::pending_blocking(pool, workspace)
        .await
        .map_err(|_| ApiError::Conflict("Input state unavailable".into()))?;
    if !pending.iter().any(|event| {
        event["agent_run_id"] == serde_json::json!(run)
            && event["payload"]["type"] == "input_requested"
            && event["payload"]["data"]["input_id"] == input
            && expected_event.is_none_or(|id| event["event_id"] == serde_json::json!(id))
    }) {
        return Err(ApiError::Conflict(
            "Input has been answered, reserved or expired; refresh the Session".into(),
        ));
    }
    Ok(())
}

async fn stream_agent_run_events_ws(
    ws: LocalWsUpgrade,
    State(deployment): State<DeploymentImpl>,
    Path(agent_run_id): Path<Uuid>,
    Query(query): Query<AgentEventQuery>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| async move {
        if let Err(error) =
            handle_agent_run_events_ws(socket, deployment, agent_run_id, query).await
        {
            tracing::warn!(%agent_run_id, %error, "canonical AgentRun WebSocket closed");
        }
    })
}

async fn handle_agent_run_events_ws(
    mut socket: LocalWebSocket,
    deployment: DeploymentImpl,
    agent_run_id: Uuid,
    query: AgentEventQuery,
) -> anyhow::Result<()> {
    let reader = AgentRuntimeReadService::new(&deployment.db().pool);
    // Subscribe before replaying durable history so live updates arriving in
    // the replay window are buffered. They never affect the durable cursor.
    let mut live_events = deployment
        .agent_run_port()
        .subscribe_live_events(agent_run_id);
    let mut cursor = match query.cursor() {
        Ok(cursor) => cursor,
        Err(error) => {
            send_stream_message(
                &mut socket,
                &AgentRunStreamMessage::Error {
                    message: error.to_string(),
                },
            )
            .await?;
            socket.close().await?;
            return Ok(());
        }
    };

    let mut changes = subscribe_agent_event_changes();
    let mut last_state = loop {
        let page = match reader
            .history_page(agent_run_id, cursor, STREAM_PAGE_SIZE)
            .await
        {
            Ok(page) => page,
            Err(error) => {
                send_stream_message(
                    &mut socket,
                    &AgentRunStreamMessage::Error {
                        message: error.to_string(),
                    },
                )
                .await?;
                socket.close().await?;
                return Ok(());
            }
        };
        for event in page.events {
            cursor = Some(AgentEventCursor {
                run_attempt_number: event.run_attempt_number,
                sequence: event.sequence,
            });
            send_stream_message(
                &mut socket,
                &AgentRunStreamMessage::Event {
                    event,
                    replay: true,
                },
            )
            .await?;
        }
        if !page.has_more {
            for event in
                AgentEventRecord::usage_snapshots_for_run(&deployment.db().pool, agent_run_id)
                    .await?
            {
                send_stream_message(&mut socket, &AgentRunStreamMessage::Live { event }).await?;
            }
            send_stream_message(
                &mut socket,
                &AgentRunStreamMessage::Ready {
                    state: page.state.clone(),
                    cursor,
                },
            )
            .await?;
            break page.state;
        }
        tokio::task::yield_now().await;
    };

    let mut interval = tokio::time::interval_at(
        tokio::time::Instant::now() + LIVE_POLL_INTERVAL,
        LIVE_POLL_INTERVAL,
    );
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut draining_history = false;
    let mut live_open = true;
    loop {
        tokio::select! {
            live = live_events.recv(), if live_open => {
                match live {
                    Ok(event) => {
                        send_stream_message(
                            &mut socket,
                            &AgentRunStreamMessage::Live { event },
                        )
                        .await?;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::debug!(%agent_run_id, skipped, "AgentRun live stream lagged; durable completion will repair the view");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => live_open = false,
                }
            }
            _ = async {
                if !draining_history {
                    loop {
                        tokio::select! {
                            _ = interval.tick() => break,
                            change = changes.recv() => match change {
                                Ok(id) if id != agent_run_id => continue,
                                _ => break,
                            }
                        }
                    }
                }
            } => {
                let page = reader
                    .history_page(agent_run_id, cursor, STREAM_PAGE_SIZE)
                    .await?;
                // Drain one bounded page per select iteration, allowing live
                // updates and disconnects to interleave with a large backlog.
                draining_history = page.has_more;
                let had_events = !page.events.is_empty();
                for event in page.events {
                    cursor = Some(AgentEventCursor {
                        run_attempt_number: event.run_attempt_number,
                        sequence: event.sequence,
                    });
                    send_stream_message(
                        &mut socket,
                        &AgentRunStreamMessage::Event {
                            event,
                            replay: false,
                        },
                    )
                    .await?;
                }
                // Separate State/event reads may straddle a commit. An empty
                // page must still correct State; a partial page must not put a
                // terminal state ahead of the remaining history.
                if should_send_stream_state(had_events, page.has_more, page.state != last_state) {
                    // Live delivery can race with durable terminal delivery. Replay
                    // persisted usage before consumers release a completed stream.
                    if page.state.status.is_terminal() {
                        for event in AgentEventRecord::usage_snapshots_for_run(
                            &deployment.db().pool,
                            agent_run_id,
                        ).await? {
                            send_stream_message(&mut socket, &AgentRunStreamMessage::Live { event }).await?;
                        }
                    }
                    last_state = page.state.clone();
                    send_stream_message(
                        &mut socket,
                        &AgentRunStreamMessage::State {
                            state: page.state,
                            cursor,
                        },
                    )
                    .await?;
                }
            }
            inbound = socket.recv() => {
                match inbound {
                    Ok(Some(Message::Close(_))) | Ok(None) | Err(_) => break,
                    Ok(Some(_)) => {}
                }
            }
        }
    }
    let _ = socket.close().await;
    Ok(())
}

fn should_send_stream_state(had_events: bool, has_more: bool, state_changed: bool) -> bool {
    !has_more && (had_events || state_changed)
}

async fn send_stream_message(
    socket: &mut LocalWebSocket,
    message: &AgentRunStreamMessage,
) -> anyhow::Result<()> {
    tokio::time::timeout(
        Duration::from_secs(10),
        socket.send(Message::Text(serde_json::to_string(message)?.into())),
    )
    .await??;
    Ok(())
}

fn read_api_error(error: AgentRuntimeReadError) -> ApiError {
    match error {
        AgentRuntimeReadError::Database(error) => ApiError::Database(error),
        AgentRuntimeReadError::NotFound(agent_run_id) => {
            ApiError::BadRequest(format!("AgentRun {agent_run_id} was not found"))
        }
        other => ApiError::BadRequest(other.to_string()),
    }
}

fn command_api_error(error: AgentRunCommandError) -> ApiError {
    match error {
        AgentRunCommandError::Persistence(
            db::models::agent_runtime::AgentRuntimePersistenceError::Database(error),
        ) => ApiError::Database(error),
        AgentRunCommandError::Port(AgentRunPortError::NotFound(agent_run_id)) => {
            ApiError::BadRequest(format!("AgentRun {agent_run_id} was not found"))
        }
        AgentRunCommandError::Port(AgentRunPortError::Unavailable(message)) => {
            ApiError::BadGateway(message)
        }
        AgentRunCommandError::Port(AgentRunPortError::Rejected(message)) => {
            ApiError::BadRequest(message)
        }
        AgentRunCommandError::DeliveryInProgress(command_id) => ApiError::Conflict(format!(
            "AgentRun command {command_id} is already being delivered"
        )),
        other => ApiError::BadRequest(other.to_string()),
    }
}

pub(super) fn router(_: &DeploymentImpl) -> Router<DeploymentImpl> {
    Router::new()
        .route(
            "/agent-runs/session/{session_id}",
            get(list_agent_runs_for_session),
        )
        .route("/agent-runs/{agent_run_id}", get(get_agent_run))
        .route("/agent-runs/{agent_run_id}/host", get(get_host_status))
        .route("/agent-runs/{agent_run_id}/cancel", post(cancel_agent_run))
        .route(
            "/agent-runs/{agent_run_id}/interrupt",
            post(interrupt_agent_run_turn),
        )
        .route(
            "/agent-runs/{agent_run_id}/input",
            post(submit_agent_run_input),
        )
        .route("/agent-runs/{agent_run_id}/steer", post(steer_agent_run))
        .route(
            "/agent-runs/{agent_run_id}/goal",
            post(update_agent_run_goal).delete(clear_agent_run_goal),
        )
        .route(
            "/agent-runs/{agent_run_id}/approval",
            post(resolve_agent_run_approval),
        )
        .route("/agent-runs/{agent_run_id}/retry", post(retry_agent_run))
        .route(
            "/agent-runs/{agent_run_id}/events",
            get(get_agent_run_events),
        )
        .route(
            "/agent-runs/{agent_run_id}/events/ws",
            get(stream_agent_run_events_ws),
        )
}

#[cfg(test)]
mod tests {
    use super::{AgentEventQuery, should_send_stream_state};

    #[test]
    fn empty_poll_repairs_state_without_claiming_partial_history_is_complete() {
        assert!(should_send_stream_state(false, false, true));
        assert!(should_send_stream_state(true, false, false));
        assert!(!should_send_stream_state(false, false, false));
        assert!(!should_send_stream_state(true, true, true));
        assert!(!should_send_stream_state(false, true, true));
    }

    #[test]
    fn cursor_requires_both_parts() {
        assert!(
            AgentEventQuery {
                after_attempt_number: Some(1),
                after_sequence: None,
                limit: None,
            }
            .cursor()
            .is_err()
        );
        assert!(
            AgentEventQuery {
                after_attempt_number: Some(2),
                after_sequence: Some(1),
                limit: None,
            }
            .cursor()
            .unwrap()
            .is_some()
        );
    }
}
