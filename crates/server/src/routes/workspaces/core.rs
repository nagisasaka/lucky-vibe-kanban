use std::path::{Path, PathBuf};

use axum::{
    Extension, Json,
    extract::{Query, State},
    http::StatusCode,
    response::Json as ResponseJson,
};
use db::models::{
    agent_runtime::AgentRunRecord,
    execution_process::{ExecutionProcess, ExecutionProcessStatus},
    file::AttachmentOwner,
    merge::MergeStatus,
    pull_request::PullRequest,
    workspace::{Workspace, WorkspaceError},
    workspace_repo::WorkspaceRepo,
};
use deployment::Deployment;
use serde::{Deserialize, Serialize};
use services::services::container::ContainerService;
use sqlx::{Error as SqlxError, SqliteConnection};
use utils::response::ApiResponse;
use uuid::Uuid;
use workspace_manager::{WorkspaceDeletionContext, WorkspaceManager};

use crate::{DeploymentImpl, error::ApiError};

#[derive(Debug, Deserialize)]
pub struct DeleteWorkspaceQuery {
    #[serde(default)]
    pub delete_branches: bool,
}

pub async fn get_workspaces(
    State(deployment): State<DeploymentImpl>,
) -> Result<ResponseJson<ApiResponse<Vec<Workspace>>>, ApiError> {
    let pool = &deployment.db().pool;
    let workspaces = Workspace::fetch_all(pool).await?;
    Ok(ResponseJson(ApiResponse::success(workspaces)))
}

pub async fn get_workspace(
    Extension(workspace): Extension<Workspace>,
) -> Result<ResponseJson<ApiResponse<Workspace>>, ApiError> {
    Ok(ResponseJson(ApiResponse::success(workspace)))
}

pub async fn update_workspace(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<db::models::requests::UpdateWorkspace>,
) -> Result<ResponseJson<ApiResponse<Workspace>>, ApiError> {
    let pool = &deployment.db().pool;
    if request.archived == Some(true) {
        return Err(ApiError::BadRequest(
            "Use the archive confirmation flow".into(),
        ));
    }
    if request.archived == Some(false)
        && workspace.archived
        && (workspace.is_direct_folder()
            || !WorkspaceRepo::find_by_workspace_id(pool, workspace.id)
                .await?
                .is_empty())
    {
        deployment
            .container()
            .ensure_container_exists(&workspace)
            .await?;
    }

    Workspace::update(
        pool,
        workspace.id,
        request.archived,
        request.pinned,
        request.name.as_deref(),
    )
    .await?;
    let updated = Workspace::find_by_id(pool, workspace.id)
        .await?
        .ok_or(WorkspaceError::WorkspaceNotFound)?;

    Ok(ResponseJson(ApiResponse::success(updated)))
}

pub async fn get_first_user_message(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
) -> Result<ResponseJson<ApiResponse<Option<String>>>, ApiError> {
    let pool = &deployment.db().pool;
    let message = Workspace::get_first_user_message(pool, workspace.id).await?;
    Ok(ResponseJson(ApiResponse::success(message)))
}

pub async fn delete_workspace(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<DeleteWorkspaceQuery>,
) -> Result<(StatusCode, ResponseJson<ApiResponse<()>>), ApiError> {
    let workspace_id = workspace.id;
    let _lifecycle = services::services::workspace_lifecycle::lock(workspace_id).await;
    let managed_workspace = deployment
        .workspace_manager()
        .load_managed_workspace(workspace)
        .await?;
    let mut deletion_context = managed_workspace.prepare_deletion_context().await?;
    validate_workspace_deletion_path(
        &mut *deployment.db().pool.acquire().await?,
        &managed_workspace.workspace,
        &mut deletion_context,
        DeletionPath::Http,
    )
    .await?;
    settle_workspace_deletion(&deployment, workspace_id).await?;
    let rows_affected = managed_workspace.delete_record().await?;

    if rows_affected == 0 {
        return Err(ApiError::Database(SqlxError::RowNotFound));
    }

    WorkspaceManager::spawn_workspace_deletion_cleanup(deletion_context, query.delete_branches);

    deployment
        .file()
        .cleanup_originals(Some(AttachmentOwner::Workspace(workspace_id)))
        .await
        .map_err(|_| {
            ApiError::Conflict(
                "Workspace deleted. Attachment original cleanup is pending and will retry.".into(),
            )
        })?;

    Ok((StatusCode::ACCEPTED, ResponseJson(ApiResponse::success(()))))
}

#[derive(Clone, Copy)]
pub(crate) enum DeletionPath {
    Http,
    Mcp,
}

/// Validate the saved deletion target. MCP also checks the configured root and Git lock.
pub(crate) async fn validate_workspace_deletion_path(
    conn: &mut SqliteConnection,
    workspace: &Workspace,
    context: &mut WorkspaceDeletionContext,
    deletion_path: DeletionPath,
) -> Result<(), ApiError> {
    use worktree_manager::WorktreeManager;

    use crate::routes::local_remote::issue_delete::{
        managed_container_path, owned_container_path, registered_path_conflict,
    };

    if context.workspace_dir.is_none() {
        return Ok(());
    }
    let unowned = || ApiError::Conflict("Cannot verify the owned Workspace path".into());
    let path = match deletion_path {
        DeletionPath::Http => managed_container_path(workspace, &context.repositories),
        DeletionPath::Mcp => owned_container_path(
            workspace,
            &context.repositories,
            &WorktreeManager::get_worktree_base_dir_read_only()?,
        ),
    }
    .ok_or_else(unowned)?;
    for repo in &context.repositories {
        let checkout = repo.worktree_dir(&path);
        let owned = WorktreeManager::owned_worktree_or_absent(&repo.path, &checkout)
            .map_err(|_| unowned())?;
        if owned && matches!(deletion_path, DeletionPath::Mcp) {
            let tree = git2::Repository::open(&checkout).map_err(|_| unowned())?;
            if tree.path().join("locked").exists() {
                return Err(ApiError::Conflict("Workspace worktree is locked".into()));
            }
        }
    }
    if registered_path_conflict(conn, workspace.id, &path)
        .await?
        .is_some()
    {
        return Err(ApiError::Conflict(
            "Workspace path is referenced elsewhere".into(),
        ));
    }
    context.workspace_dir = Some(path);
    Ok(())
}

/// The existing standalone HTTP delete admission. Call with the lifecycle lock held.
pub(crate) async fn settle_workspace_deletion(
    deployment: &DeploymentImpl,
    workspace_id: Uuid,
) -> Result<(), ApiError> {
    let pool = &deployment.db().pool;
    db::models::integration::guard_workspace(pool, workspace_id).await?;

    if ExecutionProcess::has_running_non_dev_server_processes_for_workspace(pool, workspace_id)
        .await?
    {
        return Err(ApiError::Conflict(
            "Cannot delete workspace while processes are running. Stop all processes first."
                .to_string(),
        ));
    }

    let dev_servers =
        ExecutionProcess::find_running_dev_servers_by_workspace(pool, workspace_id).await?;

    for dev_server in dev_servers {
        tracing::info!(
            "Stopping dev server {} before deleting workspace {}",
            dev_server.id,
            workspace_id
        );

        if let Err(e) = deployment
            .container()
            .stop_execution(&dev_server, ExecutionProcessStatus::Killed)
            .await
        {
            tracing::error!(
                "Failed to stop dev server {} for workspace {}: {}",
                dev_server.id,
                workspace_id,
                e
            );
        }
    }

    Ok(())
}

pub(crate) const MANAGED_FILES_WARNING: &str = "Deleting a managed Workspace also removes local files and uncommitted work in its work directory, even when Git branches are kept.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BranchDeletionTarget {
    workspace_ids: [Uuid; 1],
    pub repository_ids: [Uuid; 1],
    #[serde(rename = "ref")]
    reference: String,
    #[serde(skip)]
    repository_path: PathBuf,
}

impl BranchDeletionTarget {
    pub(crate) fn new(
        workspace_id: Uuid,
        repository_id: Uuid,
        repository_path: &Path,
        branch: &str,
    ) -> Self {
        Self {
            workspace_ids: [workspace_id],
            repository_ids: [repository_id],
            reference: format!("refs/heads/{branch}"),
            repository_path: repository_path.to_owned(),
        }
    }
}

#[derive(Serialize)]
pub(crate) struct BranchDeletionResult {
    #[serde(flatten)]
    target: BranchDeletionTarget,
    pub status: &'static str,
}

/// Match Kanban: an open PR linked to the Workspace keeps its branches.
pub(crate) async fn workspace_has_open_pr(
    conn: &mut SqliteConnection,
    workspace_id: Uuid,
) -> Result<bool, sqlx::Error> {
    Ok(PullRequest::find_by_workspace_id(conn, workspace_id)
        .await?
        .iter()
        .any(|pr| matches!(pr.pr_status, MergeStatus::Open)))
}

/// The Git cleanup is the same operation used by standalone HTTP deletion.
/// Detailed failures stay in the server log.
pub(crate) fn delete_workspace_branches(
    context: &WorkspaceDeletionContext,
    has_open_pr: bool,
) -> Vec<BranchDeletionResult> {
    if has_open_pr {
        return context
            .repositories
            .iter()
            .map(|repo| BranchDeletionResult {
                target: BranchDeletionTarget::new(
                    context.workspace_id,
                    repo.id,
                    &repo.path,
                    &context.branch_name,
                ),
                status: "retained",
            })
            .collect();
    }
    WorkspaceManager::delete_workspace_branches(context)
        .into_iter()
        .map(|(repo, result)| BranchDeletionResult {
            target: BranchDeletionTarget::new(
                context.workspace_id,
                repo.id,
                &repo.path,
                &context.branch_name,
            ),
            status: if result.is_ok() { "deleted" } else { "failed" },
        })
        .collect()
}

#[axum::debug_handler]
pub async fn mark_seen(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
) -> Result<ResponseJson<ApiResponse<()>>, ApiError> {
    let pool = &deployment.db().pool;
    AgentRunRecord::mark_seen_by_workspace_id(pool, workspace.id).await?;
    Ok(ResponseJson(ApiResponse::success(())))
}
