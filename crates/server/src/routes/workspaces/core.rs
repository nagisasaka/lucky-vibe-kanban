use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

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
    workspace_assignment::Assignment,
    workspace_repo::WorkspaceRepo,
};
use deployment::Deployment;
use serde::{Deserialize, Serialize};
use services::services::container::ContainerService;
use sqlx::{Error as SqlxError, SqliteConnection};
use utils::response::ApiResponse;
use uuid::Uuid;
use workspace_manager::{
    WorkspaceDeletionCleanup, WorkspaceDeletionContext, WorkspaceManager,
    delete_workspace_record_in_transaction,
};
use worktree_manager::WorktreeManager;

use crate::{
    DeploymentImpl,
    error::ApiError,
    middleware::model_loaders::{
        WorkspaceMembership, check_workspace_mutation, workspace_membership,
    },
    routes::local_remote::issue_delete::{checkouts_match, owned_container_path},
};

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
    if workspace.archived
        && db::models::workspace_assignment::Assignment::is_remote(pool, workspace.id).await?
    {
        if request.archived != Some(false) || request.name.is_some() || request.pinned.is_some() {
            return Err(ApiError::Conflict("Only unarchive is allowed".into()));
        }
        let updated = deployment
            .restore_remote_archive(workspace.id)
            .await
            .map_err(super::remote::conflict)?;
        return Ok(ResponseJson(ApiResponse::success(updated)));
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
    let deletion =
        delete_workspace_and_start_cleanup(&deployment, workspace.id, query.delete_branches, None)
            .await
            .map_err(|error| match error {
                WorkspaceDeleteError::Rejected(error) => error,
                WorkspaceDeleteError::Commit(error) => error.into(),
            })?;
    if !deletion.originals_removed {
        return Err(ApiError::Conflict(
            "Workspace deleted. Attachment original cleanup is pending and will retry.".into(),
        ));
    }
    Ok((StatusCode::ACCEPTED, ResponseJson(ApiResponse::success(()))))
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum WorkspaceDeleteError {
    #[error(transparent)]
    Rejected(#[from] ApiError),
    #[error(transparent)]
    Commit(sqlx::Error),
}

impl From<sqlx::Error> for WorkspaceDeleteError {
    fn from(error: sqlx::Error) -> Self {
        Self::Rejected(error.into())
    }
}

pub(crate) struct WorkspaceDeletion {
    pub originals_removed: bool,
    pub cleanup: tokio::task::JoinHandle<(WorkspaceDeletionCleanup, Vec<BranchDeletionResult>)>,
}

pub(crate) struct ConfirmedWorkspaceDeletion {
    pub workspace_id: Uuid,
    pub membership: WorkspaceMembership,
    pub managed_path: Option<PathBuf>,
    pub branches: Option<Vec<BranchDeletionTarget>>,
}

impl ConfirmedWorkspaceDeletion {
    async fn validate(
        &self,
        conn: &mut SqliteConnection,
        workspace: &Workspace,
        context: &mut WorkspaceDeletionContext,
        project_ids: &BTreeSet<Uuid>,
    ) -> Result<(), ApiError> {
        if workspace_membership(conn, workspace.id, project_ids).await? != Some(self.membership) {
            return Err(ApiError::Conflict("Workspace scope changed".into()));
        }
        validate_workspace_deletion_path(workspace, context)?;
        if context.workspace_dir != self.managed_path
            || self
                .branches
                .as_ref()
                .is_some_and(|approved| *approved != branch_targets(context))
        {
            return Err(ApiError::Conflict(
                "Deletion targets changed; prepare again".into(),
            ));
        }
        Ok(())
    }
}

pub(crate) const ARCHIVE_REQUIRED: &str =
    "Archive the remote Workspace before permanently deleting it.";

/// Worker files are never a permanent deletion target. Only a settled,
/// revoked assignment can be discarded using Main's normal record cleanup.
pub(crate) async fn remote_deletion_blocker(
    conn: &mut SqliteConnection,
    workspace: &Workspace,
    assignment: &Assignment,
) -> Result<Option<&'static str>, ApiError> {
    if !assignment.revoked {
        return Ok(Some("archive_required"));
    }
    if assignment.pending.is_some() || assignment.has_outstanding_run(conn).await? {
        return Ok(Some("busy"));
    }
    if workspace.container_ref.is_some() || !workspace.can_delete_container_path() {
        return Ok(Some("ownership"));
    }
    Ok(None)
}

pub(crate) async fn check_workspace_deletion(
    conn: &mut SqliteConnection,
    workspace: &Workspace,
) -> Result<(), ApiError> {
    if let Some(assignment) = Assignment::find(&mut *conn, workspace.id).await? {
        match remote_deletion_blocker(conn, workspace, &assignment).await? {
            Some("archive_required") => return Err(ApiError::Conflict(ARCHIVE_REQUIRED.into())),
            Some(_) => {
                return Err(ApiError::Conflict(
                    "Remote Workspace cannot be deleted".into(),
                ));
            }
            None => super::archive::check_idle(conn, workspace.id).await?,
        }
    }
    check_workspace_mutation(conn, workspace, false, !workspace.is_execution_only()).await
}

/// Both callers hold the existing integration admission lock.
pub(crate) async fn delete_workspace_and_start_cleanup(
    deployment: &DeploymentImpl,
    workspace_id: Uuid,
    delete_branches: bool,
    confirmation: Option<(&ConfirmedWorkspaceDeletion, &BTreeSet<Uuid>)>,
) -> Result<WorkspaceDeletion, WorkspaceDeleteError> {
    let _lifecycle = services::services::workspace_lifecycle::lock(workspace_id).await;
    let pool = &deployment.db().pool;
    if ExecutionProcess::has_running_non_dev_server_processes_for_workspace(pool, workspace_id)
        .await?
    {
        return Err(ApiError::Conflict(
            "Cannot delete workspace while processes are running. Stop all processes first.".into(),
        )
        .into());
    }

    let dev_servers =
        ExecutionProcess::find_running_dev_servers_by_workspace(pool, workspace_id).await?;
    let load = async |conn: &mut SqliteConnection| {
        let workspace = Workspace::find_by_id(&mut *conn, workspace_id)
            .await?
            .ok_or(SqlxError::RowNotFound)?;
        check_workspace_deletion(conn, &workspace).await?;
        let mut context = WorkspaceDeletionContext::load(conn, &workspace).await?;
        if let Some((confirmation, project_ids)) = confirmation {
            confirmation
                .validate(conn, &workspace, &mut context, project_ids)
                .await?;
        }
        check_workspace_deletion_path_overlap(conn, &context).await?;
        let keep_branches = delete_branches && workspace_has_open_pr(conn, workspace_id).await?;
        Ok::<_, ApiError>((context, keep_branches))
    };
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let (mut context, mut keep_branches) = load(&mut tx).await?;
    if !dev_servers.is_empty() {
        // Stopping a DevServer writes via a separate connection. Revalidate
        // only when that stop requires releasing the deletion transaction.
        tx.rollback().await?;
        stop_workspace_dev_servers(deployment, workspace_id, dev_servers).await;
        tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        (context, keep_branches) = load(&mut tx).await?;
    }
    delete_workspace_record_in_transaction(&mut tx, workspace_id)
        .await
        .map_err(ApiError::from)?;
    db::ui_changes::commit_many(
        tx,
        pool,
        [
            db::ui_changes::UiChange::All,
            db::ui_changes::UiChange::WorkspaceSessions(workspace_id),
        ],
    )
    .await
    .map_err(WorkspaceDeleteError::Commit)?;
    services::services::remote_workspace::remove_workspace_stores(workspace_id).await;

    let cleanup = tokio::spawn(async move {
        let report = WorkspaceManager::cleanup_workspace_deletion(&context).await;
        let branches = if delete_branches {
            delete_workspace_branches(&context, keep_branches)
        } else {
            Vec::new()
        };
        (report, branches)
    });
    let originals_removed = deployment
        .file()
        .cleanup_originals(Some(AttachmentOwner::Workspace(workspace_id)))
        .await
        .is_ok();
    Ok(WorkspaceDeletion {
        originals_removed,
        cleanup,
    })
}

pub(crate) fn validate_workspace_deletion_path(
    workspace: &Workspace,
    context: &mut WorkspaceDeletionContext,
) -> Result<(), ApiError> {
    if context.workspace_dir.is_none() {
        return Ok(());
    }
    let unowned = || ApiError::Conflict("Cannot verify the owned Workspace path".into());
    let base = WorktreeManager::get_worktree_base_dir_read_only()?;
    let path = owned_container_path(workspace, &context.repositories, &base).ok_or_else(unowned)?;
    if !checkouts_match(&context.repositories, &path, None) {
        return Err(unowned());
    }
    context.workspace_dir = Some(path);
    Ok(())
}

pub(crate) async fn check_workspace_deletion_path_overlap(
    conn: &mut SqliteConnection,
    context: &WorkspaceDeletionContext,
) -> Result<(), ApiError> {
    if let Some(path) = &context.workspace_dir {
        // Compare the saved path even when the configured worktree root has changed.
        let path = path.canonicalize().unwrap_or_else(|_| path.clone());
        if crate::routes::local_remote::issue_delete::registered_path_conflict(
            conn,
            context.workspace_id,
            &path,
        )
        .await?
        .is_some()
        {
            return Err(ApiError::Conflict(
                "Workspace path is referenced elsewhere".into(),
            ));
        }
    }
    Ok(())
}

async fn stop_workspace_dev_servers(
    deployment: &DeploymentImpl,
    workspace_id: Uuid,
    dev_servers: Vec<ExecutionProcess>,
) {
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
}

pub(crate) const MANAGED_FILES_WARNING: &str = "Deleting a managed Workspace also removes local files and uncommitted work in its work directory, even when Git branches are kept.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BranchDeletionTarget {
    workspace_id: Uuid,
    pub repository_id: Uuid,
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
            workspace_id,
            repository_id,
            reference: format!("refs/heads/{branch}"),
            repository_path: repository_path.to_owned(),
        }
    }
}

pub(crate) fn branch_targets(context: &WorkspaceDeletionContext) -> Vec<BranchDeletionTarget> {
    let mut targets = context
        .repositories
        .iter()
        .map(|repo| {
            BranchDeletionTarget::new(
                context.workspace_id,
                repo.id,
                &repo.path,
                &context.branch_name,
            )
        })
        .collect::<Vec<_>>();
    targets.sort_by_key(|target| target.repository_id);
    targets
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
