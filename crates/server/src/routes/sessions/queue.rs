use axum::{
    Extension, Json, Router,
    extract::State,
    middleware::from_fn_with_state,
    response::{IntoResponse, Json as ResponseJson},
    routing::{get, post},
};
use db::models::{
    agent_runtime::{AgentRuntimePersistenceError, RunIssue, check_issue_run_mode},
    scratch::DraftFollowUpData,
    session::Session,
};
use deployment::Deployment;
use executors::{
    actions::SelectedSkill, executors::provider_adapter::resolve_execution_mode,
    profile::ExecutorConfig,
};
use serde::Deserialize;
use services::services::queued_message::QueueStatus;
use ts_rs::TS;
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{DeploymentImpl, error::ApiError, middleware::load_session_middleware};

/// Request body for queueing a follow-up message
#[derive(Debug, Deserialize, TS)]
struct QueueMessageRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub graph_snapshot_id: Option<String>,
    pub message: String,
    pub executor_config: ExecutorConfig,
    #[serde(default)]
    pub selected_skills: Option<Vec<SelectedSkill>>,
}

// Reject new delivery and resume on a stale or unreachable Worker. Existing
// drafts remain readable and users may still edit or discard them offline.
async fn check_delivery(pool: &sqlx::SqlitePool, session: &Session) -> Result<(), ApiError> {
    let (pinned, current): (Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT s.assignment_generation,a.generation FROM sessions s
         LEFT JOIN workspace_assignments a ON a.workspace_id=s.workspace_id WHERE s.id=?",
    )
    .bind(session.id)
    .fetch_one(pool)
    .await?;
    if pinned != current {
        return Err(ApiError::Conflict(
            "Workspace moved. Start a new Session.".into(),
        ));
    }
    if current.is_some() {
        services::services::remote_workspace::active(pool, session.workspace_id)
            .await
            .map_err(crate::routes::workspaces::remote::conflict)?;
    }
    Ok(())
}

/// Queue a follow-up message to be executed when the current execution finishes
async fn queue_message(
    Extension(session): Extension<Session>,
    State(deployment): State<DeploymentImpl>,
    Json(payload): Json<QueueMessageRequest>,
) -> Result<ResponseJson<ApiResponse<QueueStatus>>, ApiError> {
    if payload.message.trim().is_empty() {
        return Err(ApiError::BadRequest("Message must not be empty".into()));
    }
    let _queue_lock = deployment
        .queued_message_service()
        .lock_session(session.id)
        .await;
    let _admission = services::services::integration_admission::MUTATIONS
        .lock()
        .await;
    // The optional host maintenance gate also fences in-memory follow-ups.
    // The host reads queue status under the same lock after closing admission.
    if std::path::Path::new("/run/lvk-maintenance/active").try_exists()? {
        return Err(ApiError::Conflict(
            "Server maintenance is in progress; retry after it finishes".to_string(),
        ));
    }
    db::models::integration::guard_workspace(&deployment.db().pool, session.workspace_id).await?;
    check_delivery(&deployment.db().pool, &session).await?;
    check_issue_run_mode(
        &mut *deployment.db().pool.acquire().await?,
        RunIssue::LinkedWorkspace(session.workspace_id),
        resolve_execution_mode(&payload.executor_config),
    )
    .await
    .map_err(|error| match error {
        AgentRuntimePersistenceError::Database(error) => ApiError::Database(error),
        other => ApiError::BadRequest(other.to_string()),
    })?;
    super::validate_queued_follow_up_profile(
        &deployment.db().pool,
        &session,
        &payload.executor_config,
        payload.selected_skills.as_ref(),
    )
    .await?;
    if let Some(id) = &payload.graph_snapshot_id {
        services::services::graph_consultation::snapshot_path(
            &deployment.db().pool,
            session.workspace_id,
            &payload.executor_config,
            id,
        )
        .await
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    }
    let data = DraftFollowUpData {
        graph_snapshot_id: payload.graph_snapshot_id,
        message: payload.message,
        executor_config: payload.executor_config,
        selected_skills: payload.selected_skills,
    };

    if !super::agent_run::has_active_agent_run_for_session(&deployment.db().pool, session.id)
        .await?
        && !deployment.queued_message_service().has_queued(session.id)
    {
        return Err(ApiError::Conflict(
            "The run has finished. Send the message normally.".into(),
        ));
    }
    deployment
        .queued_message_service()
        .queue_message(session.id, data);

    Ok(ResponseJson(ApiResponse::success(
        deployment.queued_message_service().get_status(session.id),
    )))
}

/// Cancel a queued follow-up message
async fn cancel_queued_message(
    Extension(session): Extension<Session>,
    State(deployment): State<DeploymentImpl>,
) -> Result<ResponseJson<ApiResponse<QueueStatus>>, ApiError> {
    let _queue_lock = deployment
        .queued_message_service()
        .lock_session(session.id)
        .await;
    deployment
        .queued_message_service()
        .cancel_queued(session.id);

    Ok(ResponseJson(ApiResponse::success(QueueStatus::Empty)))
}

/// Get the current queue status for a session's workspace
async fn get_queue_status(
    Extension(session): Extension<Session>,
    State(deployment): State<DeploymentImpl>,
) -> Result<impl IntoResponse, ApiError> {
    let _admission = services::services::integration_admission::MUTATIONS
        .lock()
        .await;
    let status = deployment.queued_message_service().get_status(session.id);

    Ok((
        [("x-lvk-maintenance-fence", "1")],
        ResponseJson(ApiResponse::<QueueStatus>::success(status)),
    ))
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum QueueEdit {
    Edit { id: Uuid, message: String },
    Remove { id: Uuid },
    Reorder { ids: Vec<Uuid> },
}

async fn edit_queue(
    Extension(session): Extension<Session>,
    State(deployment): State<DeploymentImpl>,
    Json(payload): Json<QueueEdit>,
) -> Result<ResponseJson<ApiResponse<QueueStatus>>, ApiError> {
    let service = deployment.queued_message_service();
    let _lock = service.lock_session(session.id).await;
    let changed = match payload {
        QueueEdit::Edit { id, message } => {
            if message.trim().is_empty() {
                return Err(ApiError::BadRequest("Message must not be empty".into()));
            }
            service.edit(session.id, id, message)
        }
        QueueEdit::Remove { id } => service.remove(session.id, id),
        QueueEdit::Reorder { ids } => service.reorder(session.id, &ids),
    };
    if !changed {
        return Err(ApiError::Conflict(
            "Queue changed; refresh and try again.".into(),
        ));
    }
    Ok(ResponseJson(ApiResponse::success(
        service.get_status(session.id),
    )))
}

async fn resume_queue(
    Extension(session): Extension<Session>,
    State(deployment): State<DeploymentImpl>,
) -> Result<ResponseJson<ApiResponse<QueueStatus>>, ApiError> {
    let id = session.id;
    let service = deployment.queued_message_service();
    let _lock = service.lock_session(id).await;
    if super::agent_run::has_active_agent_run_for_session(&deployment.db().pool, id).await? {
        return Err(ApiError::Conflict(
            "Wait until the current run finishes before resuming the queue.".into(),
        ));
    }
    if std::path::Path::new("/run/lvk-maintenance/active").try_exists()? {
        return Err(ApiError::Conflict(
            "Server maintenance is in progress".into(),
        ));
    }
    db::models::integration::guard_workspace(&deployment.db().pool, session.workspace_id).await?;
    check_delivery(&deployment.db().pool, &session).await?;
    service.resume(id);
    let message = service
        .take_queued(id)
        .ok_or_else(|| ApiError::BadRequest("Queue is empty".into()))?;
    let result = super::prepare_coding_agent_execution_for_session(
        &deployment,
        session,
        super::CreateFollowUpAttempt {
            graph_snapshot_id: message.data.graph_snapshot_id.clone(),
            prompt: message.data.message.clone(),
            selected_skills: message.data.selected_skills.clone(),
            executor_config: message.data.executor_config.clone(),
            resume_session_id: None,
            resume_scope_path: None,
        },
        super::AgentRunDispatch::Immediate,
        None,
        false,
    )
    .await;
    let reason = db::models::agent_runtime::TODO_RUN_REJECTION;
    let result = result.and_then(|run| {
        if run
            .state
            .last_error
            .is_some_and(|error| error.message.contains(reason))
        {
            return Err(ApiError::BadRequest(reason.into()));
        }
        Ok(())
    });
    if let Err(error) = result {
        service.restore_and_pause(
            message,
            error.to_string().contains(reason).then(|| reason.into()),
        );
        return Err(error);
    }
    Ok(ResponseJson(ApiResponse::success(service.get_status(id))))
}

pub(super) fn router(deployment: &DeploymentImpl) -> Router<DeploymentImpl> {
    Router::new()
        .route(
            "/",
            get(get_queue_status)
                .post(queue_message)
                .patch(edit_queue)
                .delete(cancel_queued_message),
        )
        .route("/resume", post(resume_queue))
        .layer(from_fn_with_state(
            deployment.clone(),
            load_session_middleware,
        ))
}
