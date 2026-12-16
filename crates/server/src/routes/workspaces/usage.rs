//! Read-only execution details and the owner's existing Stop, not a second job API.
use axum::{Extension, Json, extract::State};
use db::models::{
    agent_runtime::{AgentRunRecord, CommandTarget},
    integration::IntegrationRun,
    repo::Repo,
    repository_state::RepositoryMemoryStore,
    workspace::Workspace,
    workspace_usage::{INTEGRATION, OPENWIKI_SYNC, WorkspaceExecutionOwner},
};
use deployment::Deployment;
use executors::runtime::{
    AGENT_RUN_COMMAND_SCHEMA_VERSION, AgentRunPortCommand, AgentRunPortCommandEnvelope,
    AgentRunStatus,
};
use serde::Serialize;
use services::services::agent_runtime::AgentRunCommandService;
use ts_rs::TS;
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{DeploymentImpl, error::ApiError};

#[derive(Debug, Clone, Serialize, TS)]
pub struct WorkspaceExecutionView {
    pub workspace_id: Uuid,
    pub owner: Option<WorkspaceExecutionOwner>,
    pub status: String,
    pub terminal: bool,
    pub can_stop: bool,
    pub stop_requested: bool,
    pub error: Option<String>,
    pub files_available: bool,
    pub published: bool,
}

fn error(message: impl std::fmt::Display) -> ApiError {
    ApiError::Conflict(message.to_string())
}

pub async fn describe(
    deployment: &DeploymentImpl,
    workspace: &Workspace,
) -> Result<WorkspaceExecutionView, ApiError> {
    let pool = &deployment.db().pool;
    let mut view = WorkspaceExecutionView {
        workspace_id: workspace.id,
        owner: workspace
            .execution_owner
            .as_ref()
            .map(|owner| owner.0.clone()),
        status: "unknown".into(),
        terminal: false,
        can_stop: false,
        stop_requested: false,
        error: None,
        files_available: services::services::workspace_usage::inspection_root(workspace).is_ok(),
        published: false,
    };
    let Some(owner) = &workspace.execution_owner else {
        view.error = Some("Execution ownership is unavailable; inspection only".into());
        return Ok(view);
    };
    if let Some(result) = &owner.result {
        view.status = serde_json::to_value(result.status)
            .map_err(error)?
            .as_str()
            .unwrap_or("unknown")
            .into();
        view.terminal = true;
        view.error = result.error.clone();
        view.published = result.wiki_commit.is_some();
    }
    match (owner.kind.as_str(), owner.run_id) {
        (INTEGRATION, Some(id)) => {
            let run = IntegrationRun::find(pool, id).await?;
            if run.workspace_id != Some(workspace.id)
                || Some(run.repository_id) != owner.repository_id
            {
                return Err(error("Auto-merge workspace ownership mismatch"));
            }
            view.status = run.status;
            view.terminal = matches!(
                view.status.as_str(),
                "succeeded" | "failed" | "cancelled" | "blocked"
            );
            // A persisted owner intent alone does not prove the worker
            // accepted cancellation. Permit a fresh Stop after interruption.
            let retry = run.cancel_requested && sqlx::query_scalar::<_,bool>(
                "SELECT EXISTS(SELECT 1 FROM agent_runs r WHERE r.id=?
                 AND r.status IN ('pending','starting','running','awaiting_input','awaiting_approval')
                 AND coalesce((SELECT c.delivery_status FROM agent_run_commands c WHERE c.agent_run_id=r.id
                      AND json_extract(c.command_envelope,'$.command.type')='cancel'
                      ORDER BY c.rowid DESC LIMIT 1),'failed')='failed')"
            ).bind(run.agent_run_id).fetch_one(pool).await?;
            view.stop_requested = run.cancel_requested && !retry;
            view.can_stop = retry
                || (!run.cancel_requested
                    && matches!(
                        view.status.as_str(),
                        "queued" | "preparing" | "integrating" | "validating"
                    ));
            view.published = run.payload.published;
            view.error = run.error;
        }
        (OPENWIKI_SYNC, Some(id)) => {
            if let Some(store) = owner_store(deployment, owner).await? {
                let state = store.state().await?;
                if state.maintenance_workspace_id == Some(workspace.id)
                    && state.active_run_id == Some(id)
                {
                    let run = AgentRunRecord::find(pool, id)
                        .await?
                        .ok_or_else(|| error("Maintenance AgentRun missing"))?;
                    if run.workspace_id != workspace.id
                        || state.maintenance_session_id != Some(run.session_id)
                    {
                        return Err(error("Sync workspace ownership mismatch"));
                    }
                    view.terminal = false;
                    view.stop_requested = run.status == AgentRunStatus::Cancelling;
                    view.can_stop = !run.status.is_terminal()
                        && !view.stop_requested
                        && store.publication(id).await?.is_none();
                    view.status = if run.status.is_terminal() {
                        "finalizing".into()
                    } else {
                        serde_json::to_value(run.status)
                            .map_err(error)?
                            .as_str()
                            .unwrap_or("unknown")
                            .into()
                    };
                    view.error = state.error;
                }
            }
        }
        (OPENWIKI_SYNC, None) if owner.result.is_some() => {}
        (_, None) if owner.result.is_none() => {
            view.error = Some("Owner preparation incomplete or historical result unknown".into());
        }
        _ => {
            view.error = Some("Unrecognized execution owner; inspection only".into());
        }
    }
    Ok(view)
}

async fn owner_store(
    deployment: &DeploymentImpl,
    owner: &WorkspaceExecutionOwner,
) -> Result<Option<RepositoryMemoryStore>, ApiError> {
    let Some(id) = owner.repository_id else {
        return Ok(None);
    };
    let Some(repo) = Repo::find_by_id(&deployment.db().pool, id).await? else {
        return Ok(None);
    };
    Ok(RepositoryMemoryStore::read_only_configured_for_repository(
        &deployment.db().pool,
        &repo.name,
        id,
    )
    .await?)
}

pub async fn get(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
) -> Result<Json<ApiResponse<WorkspaceExecutionView>>, ApiError> {
    Ok(Json(ApiResponse::success(
        describe(&deployment, &workspace).await?,
    )))
}

pub async fn list(
    State(deployment): State<DeploymentImpl>,
) -> Result<Json<ApiResponse<Vec<WorkspaceExecutionView>>>, ApiError> {
    let mut views = Vec::new();
    for ws in Workspace::find_all_with_status(&deployment.db().pool, None, None).await? {
        if !ws.workspace.is_execution_only() {
            continue;
        }
        let view = match describe(&deployment, &ws.workspace).await {
            Ok(view) => view,
            Err(error) => WorkspaceExecutionView {
                workspace_id: ws.workspace.id,
                owner: ws.workspace.execution_owner.map(|owner| owner.0),
                status: "unknown".into(),
                terminal: false,
                can_stop: false,
                stop_requested: false,
                error: Some(error.to_string()),
                files_available: false,
                published: false,
            },
        };
        views.push(view);
    }
    Ok(Json(ApiResponse::success(views)))
}

pub async fn stop(deployment: &DeploymentImpl, workspace: &Workspace) -> Result<(), ApiError> {
    stop_with_command(deployment, workspace, None).await
}

pub(crate) async fn stop_with_command(
    deployment: &DeploymentImpl,
    workspace: &Workspace,
    supplied: Option<(AgentRunPortCommandEnvelope, CommandTarget)>,
) -> Result<(), ApiError> {
    let view = describe(deployment, workspace).await?;
    if view.terminal || view.stop_requested {
        if supplied.is_some()
            && view
                .owner
                .as_ref()
                .is_some_and(|owner| owner.kind == INTEGRATION)
        {
            return Err(error(
                "Owner cancellation is already in progress or complete",
            ));
        }
        return Ok(());
    }
    if !view.can_stop {
        return Err(error(
            "Owner cannot stop in this phase; inspect its result or recovery state. Published Git changes are not undone.",
        ));
    }
    let owner = workspace
        .execution_owner
        .as_ref()
        .ok_or_else(|| error("Owner missing"))?;
    let id = owner.run_id.ok_or_else(|| error("Owner is unbound"))?;
    match owner.kind.as_str() {
        INTEGRATION => {
            super::super::integrations::request_cancel(deployment, id, supplied).await?;
        }
        OPENWIKI_SYNC => {
            let store = owner_store(deployment, owner)
                .await?
                .ok_or_else(|| error("Maintenance owner missing"))?;
            let _lock = store.try_lock().map_err(error)?;
            let state = store.state().await?;
            if state.active_run_id != Some(id)
                || state.maintenance_workspace_id != Some(workspace.id)
            {
                return Err(error("Wiki maintenance ownership changed; stop rejected"));
            }
            if store.publication(id).await?.is_some() {
                return Err(error(
                    "Wiki publication already started; its outcome must be reconciled, not undone",
                ));
            }
            let run = AgentRunRecord::find(&deployment.db().pool, id)
                .await?
                .ok_or_else(|| error("Maintenance AgentRun missing"))?;
            if run.status.is_terminal() {
                return Ok(());
            }
            // An explicit Workspace Stop has no client ID. A direct Run
            // cancellation must retain the caller's identity and Attempt.
            let (command, target) = supplied.unwrap_or_else(|| {
                let command_id = Uuid::new_v4();
                (
                    AgentRunPortCommandEnvelope {
                        schema_version: AGENT_RUN_COMMAND_SCHEMA_VERSION,
                        command_id,
                        idempotency_key: format!("workspace-owner-stop:{id}:{command_id}"),
                        agent_run_id: id,
                        correlation_id: run.correlation_id,
                        created_at: chrono::Utc::now(),
                        command: AgentRunPortCommand::Cancel {
                            reason: match state.active_operation {
                                utils::repository_memory::RepositoryWikiOperation::Sync => {
                                    "OpenWiki Sync cancelled by the user"
                                }
                                _ => "OpenWiki generation cancelled by the user",
                            }
                            .into(),
                        },
                    },
                    CommandTarget::default(),
                )
            });
            if command.agent_run_id != id {
                return Err(error("Maintenance run changed; stop rejected"));
            }
            AgentRunCommandService::new(&deployment.db().pool, deployment.agent_run_port())
                .dispatch_targeted(command, target)
                .await
                .map_err(error)?;
        }
        _ => {
            return Err(error(
                "Unknown execution owner; stop must not bypass audit/ownership",
            ));
        }
    }
    Ok(())
}

/// Verified Workspace counters, including Codex child observations.
pub async fn tokens(
    State(deployment): State<DeploymentImpl>,
    Extension(workspace): Extension<Workspace>,
) -> Result<Json<ApiResponse<db::models::workspace_tokens::WorkspaceTokenUsage>>, ApiError> {
    Ok(Json(ApiResponse::success(
        crate::remote_mcp::usage_read::workspace::get(&deployment.db().pool, workspace.id).await?,
    )))
}
