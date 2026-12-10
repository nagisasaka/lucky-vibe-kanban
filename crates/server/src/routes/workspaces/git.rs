use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use axum::{
    Extension, Json, Router,
    extract::State,
    response::{IntoResponse, Json as ResponseJson},
    routing::{get, post},
};
use db::models::{
    merge::{Merge, MergeStatus, PrMerge, PullRequestInfo},
    repo::{Repo, RepoError},
    workspace::Workspace,
    workspace_repo::WorkspaceRepo,
};
use deployment::Deployment;
use git::{ConflictOp, GitCliError, GitServiceError};
use serde::{Deserialize, Serialize};
use services::services::container::ContainerService;
use ts_rs::TS;
use utils::response::ApiResponse;
use uuid::Uuid;

use super::streams::stream_workspace_diff_ws;
use crate::{DeploymentImpl, error::ApiError, middleware::websocket::LocalWsUpgrade};

#[derive(Debug, Deserialize, Serialize, TS)]
pub struct RebaseWorkspaceRequest {
    pub repo_id: Uuid,
    pub old_base_branch: Option<String>,
    pub new_base_branch: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, TS)]
pub struct AbortConflictsRequest {
    pub repo_id: Uuid,
}

#[derive(Debug, Deserialize, Serialize, TS)]
pub struct ContinueRebaseRequest {
    pub repo_id: Uuid,
}

#[derive(Debug, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(tag = "type", rename_all = "snake_case")]
pub enum GitOperationError {
    MergeConflicts {
        message: String,
        op: ConflictOp,
        conflicted_files: Vec<String>,
        target_branch: String,
    },
    RebaseInProgress,
}

#[derive(Debug, Deserialize, Serialize, TS)]
pub struct PushWorkspaceRequest {
    pub repo_id: Uuid,
}

#[derive(Debug, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(tag = "type", rename_all = "snake_case")]
pub enum PushError {
    ForcePushRequired,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct BranchStatus {
    pub commits_behind: Option<usize>,
    pub commits_ahead: Option<usize>,
    pub has_uncommitted_changes: Option<bool>,
    pub head_oid: Option<String>,
    pub uncommitted_count: Option<usize>,
    pub untracked_count: Option<usize>,
    pub target_branch_name: String,
    pub remote_commits_behind: Option<usize>,
    pub remote_commits_ahead: Option<usize>,
    pub merges: Vec<Merge>,
    pub is_rebase_in_progress: bool,
    pub conflict_op: Option<ConflictOp>,
    pub conflicted_files: Vec<String>,
    pub is_target_remote: bool,
}

#[derive(Debug, Clone, Serialize, TS)]
pub struct RepoBranchStatus {
    pub repo_id: Uuid,
    pub repo_name: String,
    #[serde(flatten)]
    pub status: BranchStatus,
}

#[derive(Deserialize, Debug, TS)]
pub struct ChangeTargetBranchRequest {
    pub repo_id: Uuid,
    pub new_target_branch: String,
}

#[derive(Serialize, Debug, TS)]
pub struct ChangeTargetBranchResponse {
    pub repo_id: Uuid,
    pub new_target_branch: String,
    /// None when Git status could not be observed. The target was saved.
    pub status: Option<(usize, usize)>,
}

#[derive(Deserialize, Debug, TS)]
pub struct RenameBranchRequest {
    pub new_branch_name: String,
}

#[derive(Serialize, Debug, TS)]
pub struct RenameBranchResponse {
    pub branch: String,
}

#[derive(Debug, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(tag = "type", rename_all = "snake_case")]
pub enum RenameBranchError {
    EmptyBranchName,
    InvalidBranchNameFormat,
    OpenPullRequest,
    BranchAlreadyExists { repo_name: String },
    RebaseInProgress { repo_name: String },
    RenameFailed { repo_name: String, message: String },
}

pub fn router() -> Router<DeploymentImpl> {
    Router::new()
        .route("/status", get(get_workspace_branch_status))
        .route("/status/refresh", post(refresh_workspace_branch_status))
        .route("/diff/ws", get(stream_diff_ws))
        .route("/push", post(push_workspace_branch))
        .route("/push/force", post(force_push_workspace_branch))
        .route("/rebase", post(rebase_workspace))
        .route("/rebase/continue", post(continue_workspace_rebase))
        .route("/conflicts/abort", post(abort_workspace_conflicts))
        .route("/target-branch", axum::routing::put(change_target_branch))
        .route("/branch", axum::routing::put(rename_branch))
        .route_layer(axum::middleware::from_fn(require_git_workspace))
}

async fn require_git_workspace(
    Extension(workspace): Extension<Workspace>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Result<axum::response::Response, ApiError> {
    if workspace.is_direct_folder() {
        return Err(ApiError::BadRequest(
            "Direct folders do not support LVK Git operations".into(),
        ));
    }
    Ok(next.run(request).await)
}

#[axum::debug_handler]
pub async fn stream_diff_ws(
    ws: LocalWsUpgrade,
    workspace: Extension<Workspace>,
    deployment: State<DeploymentImpl>,
) -> impl IntoResponse {
    stream_workspace_diff_ws(ws, workspace, deployment).await
}

pub async fn push_workspace_branch(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<PushWorkspaceRequest>,
) -> Result<ResponseJson<ApiResponse<(), PushError>>, ApiError> {
    let pool = &deployment.db().pool;

    let workspace_repo =
        WorkspaceRepo::find_by_workspace_and_repo_id(pool, workspace.id, request.repo_id)
            .await?
            .ok_or(RepoError::NotFound)?;

    let repo = WorkspaceRepo::find_repo_for_workspace(pool, workspace.id, workspace_repo.repo_id)
        .await?
        .ok_or(RepoError::NotFound)?;

    let container_ref = deployment
        .container()
        .ensure_container_exists(&workspace)
        .await?;
    let workspace_path = Path::new(&container_ref);
    let worktree_path = repo.worktree_dir(workspace_path);

    services::services::repository_memory::prepare_workspace_source(
        pool,
        deployment.git(),
        &repo,
        &workspace,
        &worktree_path,
        &workspace_repo.target_branch,
        deployment.config().read().await.manifest_in_commit_body,
    )
    .await
    .map_err(|error| ApiError::BadRequest(error.to_string()))?;

    match deployment
        .git()
        .push_to_remote(&worktree_path, &workspace.branch, false)
    {
        Ok(_) => Ok(ResponseJson(ApiResponse::success(()))),
        Err(GitServiceError::GitCLI(GitCliError::PushRejected(_))) => Ok(ResponseJson(
            ApiResponse::error_with_data(PushError::ForcePushRequired),
        )),
        Err(e) => Err(ApiError::GitService(e)),
    }
}

pub async fn force_push_workspace_branch(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<PushWorkspaceRequest>,
) -> Result<ResponseJson<ApiResponse<(), PushError>>, ApiError> {
    let pool = &deployment.db().pool;

    let workspace_repo =
        WorkspaceRepo::find_by_workspace_and_repo_id(pool, workspace.id, request.repo_id)
            .await?
            .ok_or(RepoError::NotFound)?;

    let repo = WorkspaceRepo::find_repo_for_workspace(pool, workspace.id, workspace_repo.repo_id)
        .await?
        .ok_or(RepoError::NotFound)?;

    let container_ref = deployment
        .container()
        .ensure_container_exists(&workspace)
        .await?;
    let workspace_path = Path::new(&container_ref);
    let worktree_path = repo.worktree_dir(workspace_path);

    services::services::repository_memory::prepare_workspace_source(
        pool,
        deployment.git(),
        &repo,
        &workspace,
        &worktree_path,
        &workspace_repo.target_branch,
        deployment.config().read().await.manifest_in_commit_body,
    )
    .await
    .map_err(|error| ApiError::BadRequest(error.to_string()))?;

    deployment
        .git()
        .push_to_remote(&worktree_path, &workspace.branch, true)?;

    Ok(ResponseJson(ApiResponse::success(())))
}

pub async fn get_workspace_branch_status(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
) -> Result<ResponseJson<ApiResponse<Vec<RepoBranchStatus>>>, ApiError> {
    let pool = &deployment.db().pool;

    let repositories = WorkspaceRepo::find_repos_for_workspace(pool, workspace.id).await?;
    let workspace_repos = WorkspaceRepo::find_by_workspace_id(pool, workspace.id).await?;
    let target_branches: HashMap<_, _> = workspace_repos
        .iter()
        .map(|wr| (wr.repo_id, wr.target_branch.clone()))
        .collect();

    let all_merges = Merge::find_by_workspace_id(pool, workspace.id).await?;
    let merges_by_repo: HashMap<Uuid, Vec<Merge>> =
        all_merges
            .into_iter()
            .fold(HashMap::new(), |mut acc, merge| {
                let repo_id = match &merge {
                    Merge::Direct(dm) => dm.repo_id,
                    Merge::Pr(pm) => pm.repo_id,
                };
                acc.entry(repo_id).or_insert_with(Vec::new).push(merge);
                acc
            });

    let git = deployment.git().clone();
    let results = tokio::task::spawn_blocking(move || {
        repositories
            .into_iter()
            .filter_map(|repo| {
                let target_branch = target_branches.get(&repo.id)?.clone();
                let repo_merges = merges_by_repo.get(&repo.id).cloned().unwrap_or_default();
                let worktree =
                    services::services::workspace_usage::inspection_worktree(&workspace, &repo)
                        .ok();
                let head_oid = worktree
                    .as_deref()
                    .and_then(|path| git.get_head_info(path).ok())
                    .map(|head| head.oid);
                let (operation, conflicted_files) = worktree
                    .as_deref()
                    .and_then(|path| git.worktree_operation(path).ok())
                    .unwrap_or_default();
                let counts = worktree
                    .as_deref()
                    .and_then(|path| git.get_worktree_change_counts(path).ok());
                let target = git
                    .get_branch_status(&repo.path, &workspace.branch, &target_branch)
                    .ok();
                let upstream = has_open_pr(&repo_merges)
                    .then(|| git.get_upstream_status(&repo.path, &workspace.branch).ok())
                    .flatten();

                Some(RepoBranchStatus {
                    repo_id: repo.id,
                    repo_name: repo.name,
                    status: BranchStatus {
                        commits_ahead: target.map(|(ahead, _)| ahead),
                        commits_behind: target.map(|(_, behind)| behind),
                        has_uncommitted_changes: counts.map(|(tracked, _)| tracked > 0),
                        head_oid,
                        uncommitted_count: counts.map(|(tracked, _)| tracked),
                        untracked_count: counts.map(|(_, untracked)| untracked),
                        remote_commits_ahead: upstream.map(|(ahead, _)| ahead),
                        remote_commits_behind: upstream.map(|(_, behind)| behind),
                        merges: repo_merges,
                        is_rebase_in_progress: operation == Some(ConflictOp::Rebase),
                        conflict_op: (!conflicted_files.is_empty())
                            .then_some(operation)
                            .flatten(),
                        conflicted_files,
                        is_target_remote: git
                            .status_target_is_remote(&repo.path, &target_branch)
                            .unwrap_or(false),
                        target_branch_name: target_branch,
                    },
                })
            })
            .collect()
    })
    .await
    .map_err(std::io::Error::other)?;

    Ok(ResponseJson(ApiResponse::success(results)))
}

fn has_open_pr(merges: &[Merge]) -> bool {
    matches!(
        merges.first(),
        Some(Merge::Pr(PrMerge {
            pr_info: PullRequestInfo {
                status: MergeStatus::Open,
                ..
            },
            ..
        }))
    )
}

async fn refresh_workspace_branch_status(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
) -> Result<ResponseJson<ApiResponse<()>>, ApiError> {
    if workspace.archived {
        return Err(ApiError::BadRequest(
            "Archived workspaces cannot refresh remote refs".into(),
        ));
    }
    let pool = &deployment.db().pool;
    let repositories =
        WorkspaceRepo::find_repos_with_target_branch_for_workspace(pool, workspace.id).await?;
    let merges = Merge::find_by_workspace_id(pool, workspace.id).await?;
    let git = deployment.git().clone();
    tokio::task::spawn_blocking(move || {
        let mut result = Ok(());
        for entry in repositories {
            let latest = merges.iter().find(|merge| match merge {
                Merge::Pr(pr) => pr.repo_id == entry.repo.id,
                Merge::Direct(direct) => direct.repo_id == entry.repo.id,
            });
            let show_upstream =
                latest.is_some_and(|merge| has_open_pr(std::slice::from_ref(merge)));
            if let Err(error) = git.refresh_branch_status_refs(
                &entry.repo.path,
                &workspace.branch,
                &entry.target_branch,
                show_upstream,
            ) && result.is_ok()
            {
                result = Err(error);
            }
        }
        result
    })
    .await
    .map_err(std::io::Error::other)??;
    Ok(ResponseJson(ApiResponse::success(())))
}

#[axum::debug_handler]
pub async fn change_target_branch(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
    Json(payload): Json<ChangeTargetBranchRequest>,
) -> Result<ResponseJson<ApiResponse<ChangeTargetBranchResponse>>, ApiError> {
    // The workspace middleware already holds the integration admission lock.
    let pool = &deployment.db().pool;
    let _lifecycle = services::services::workspace_lifecycle::lock(workspace.id).await;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let result = match change_target_in(
        &mut tx,
        deployment.git(),
        workspace.id,
        payload.repo_id,
        &payload.new_target_branch,
        false,
    )
    .await
    {
        Ok(result) => result,
        Err(ApiError::BadRequest(message)) => {
            return Ok(ResponseJson(ApiResponse::error(&message)));
        }
        Err(error) => return Err(error),
    };
    db::ui_changes::commit(tx, pool, db::ui_changes::UiChange::Workspaces).await?;
    Ok(ResponseJson(ApiResponse::success(result)))
}

/// Caller holds integration admission and workspace lifecycle guards, in that order.
pub(crate) async fn change_target_in(
    conn: &mut sqlx::SqliteConnection,
    git: &git::GitService,
    workspace_id: Uuid,
    repo_id: Uuid,
    target_branch: &str,
    local_only: bool,
) -> Result<ChangeTargetBranchResponse, ApiError> {
    let workspace = Workspace::find_by_id(&mut *conn, workspace_id)
        .await?
        .ok_or(db::models::workspace::WorkspaceError::WorkspaceNotFound)?;
    if workspace.is_execution_only() {
        return Err(ApiError::Conflict(
            "Workspace is reserved for an execution".into(),
        ));
    }
    if workspace.is_direct_folder() {
        return Err(ApiError::BadRequest(
            "Direct folders do not support LVK Git operations".into(),
        ));
    }
    match super::archive::check_idle(conn, workspace.id).await {
        Err(ApiError::Conflict(_)) => {
            return Err(ApiError::Conflict(
                "Cannot change the target while the Workspace is in use".into(),
            ));
        }
        other => other?,
    }
    let repo = WorkspaceRepo::find_repos_for_workspace(&mut *conn, workspace.id)
        .await?
        .into_iter()
        .find(|repo| repo.id == repo_id)
        .ok_or(RepoError::NotFound)?;
    let current = WorkspaceRepo::find_by_workspace_and_repo_id(&mut *conn, workspace.id, repo_id)
        .await?
        .ok_or(RepoError::NotFound)?;

    let exists = if local_only {
        !target_branch.starts_with("refs/")
            && !target_branch.starts_with('-')
            && git.local_branch_exists(&repo.path, target_branch)?
    } else {
        git.check_branch_exists(&repo.path, target_branch)?
    };
    if !exists {
        return Err(ApiError::BadRequest(format!(
            "Branch '{target_branch}' does not exist in repository '{}'",
            repo.name
        )));
    }

    if let Some(root) = &workspace.container_ref {
        let checkout = repo.worktree_dir(root);
        let removed = workspace.worktree_deleted
            && std::fs::symlink_metadata(&checkout)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
        if !removed {
            let (operation, conflicts) = git.worktree_operation(&checkout).map_err(|_| {
                ApiError::Conflict("Cannot verify the Workspace Git operation state".into())
            })?;
            if operation.is_some() || !conflicts.is_empty() {
                return Err(ApiError::Conflict(
                    "Finish the Workspace Git operation before changing its target".into(),
                ));
            }
        }
    }

    if current.target_branch != target_branch {
        WorkspaceRepo::update_target_branch(&mut *conn, workspace.id, repo_id, target_branch)
            .await?;
    }
    let status = git
        .get_branch_status(&repo.path, &workspace.branch, target_branch)
        .ok();
    Ok(ChangeTargetBranchResponse {
        repo_id,
        new_target_branch: target_branch.to_owned(),
        status,
    })
}

#[axum::debug_handler]
pub async fn rename_branch(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
    Json(payload): Json<RenameBranchRequest>,
) -> Result<ResponseJson<ApiResponse<RenameBranchResponse, RenameBranchError>>, ApiError> {
    let new_branch_name = payload.new_branch_name.trim();

    if new_branch_name.is_empty() {
        return Ok(ResponseJson(ApiResponse::error_with_data(
            RenameBranchError::EmptyBranchName,
        )));
    }
    if !deployment.git().is_branch_name_valid(new_branch_name) {
        return Ok(ResponseJson(ApiResponse::error_with_data(
            RenameBranchError::InvalidBranchNameFormat,
        )));
    }
    if new_branch_name == workspace.branch {
        return Ok(ResponseJson(ApiResponse::success(RenameBranchResponse {
            branch: workspace.branch.clone(),
        })));
    }

    let pool = &deployment.db().pool;

    let merges = Merge::find_by_workspace_id(pool, workspace.id).await?;
    let has_open_pr = merges.into_iter().any(|merge| {
        matches!(merge, Merge::Pr(pr_merge) if matches!(pr_merge.pr_info.status, MergeStatus::Open))
    });
    if has_open_pr {
        return Ok(ResponseJson(ApiResponse::error_with_data(
            RenameBranchError::OpenPullRequest,
        )));
    }

    let repos = WorkspaceRepo::find_repos_for_workspace(pool, workspace.id).await?;
    let container_ref = deployment
        .container()
        .ensure_container_exists(&workspace)
        .await?;
    let workspace_dir = PathBuf::from(&container_ref);

    for repo in &repos {
        let worktree_path = repo.worktree_dir(&workspace_dir);

        if deployment
            .git()
            .check_branch_exists(&repo.path, new_branch_name)?
        {
            return Ok(ResponseJson(ApiResponse::error_with_data(
                RenameBranchError::BranchAlreadyExists {
                    repo_name: repo.name.clone(),
                },
            )));
        }

        if deployment.git().is_rebase_in_progress(&worktree_path)? {
            return Ok(ResponseJson(ApiResponse::error_with_data(
                RenameBranchError::RebaseInProgress {
                    repo_name: repo.name.clone(),
                },
            )));
        }
    }

    let old_branch = workspace.branch.clone();
    let mut renamed_repos: Vec<&Repo> = Vec::new();

    for repo in &repos {
        let worktree_path = repo.worktree_dir(&workspace_dir);

        match deployment.git().rename_local_branch(
            &worktree_path,
            &workspace.branch,
            new_branch_name,
        ) {
            Ok(()) => {
                renamed_repos.push(repo);
            }
            Err(e) => {
                for renamed_repo in &renamed_repos {
                    let rollback_path = workspace_dir.join(renamed_repo.worktree_name());
                    if let Err(rollback_err) = deployment.git().rename_local_branch(
                        &rollback_path,
                        new_branch_name,
                        &old_branch,
                    ) {
                        tracing::error!(
                            "Failed to rollback branch rename in '{}': {}",
                            renamed_repo.name,
                            rollback_err
                        );
                    }
                }
                return Ok(ResponseJson(ApiResponse::error_with_data(
                    RenameBranchError::RenameFailed {
                        repo_name: repo.name.clone(),
                        message: e.to_string(),
                    },
                )));
            }
        }
    }

    db::models::workspace::Workspace::update_branch_name(pool, workspace.id, new_branch_name)
        .await?;
    Ok(ResponseJson(ApiResponse::success(RenameBranchResponse {
        branch: new_branch_name.to_string(),
    })))
}

#[axum::debug_handler]
pub async fn rebase_workspace(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
    Json(payload): Json<RebaseWorkspaceRequest>,
) -> Result<ResponseJson<ApiResponse<(), GitOperationError>>, ApiError> {
    let pool = &deployment.db().pool;

    let workspace_repo =
        WorkspaceRepo::find_by_workspace_and_repo_id(pool, workspace.id, payload.repo_id)
            .await?
            .ok_or(RepoError::NotFound)?;

    let repo = WorkspaceRepo::find_repo_for_workspace(pool, workspace.id, workspace_repo.repo_id)
        .await?
        .ok_or(RepoError::NotFound)?;

    let old_base_branch = payload
        .old_base_branch
        .unwrap_or_else(|| workspace_repo.target_branch.clone());
    let new_base_branch = payload
        .new_base_branch
        .unwrap_or_else(|| workspace_repo.target_branch.clone());

    match deployment
        .git()
        .check_branch_exists(&repo.path, &new_base_branch)?
    {
        true => {
            WorkspaceRepo::update_target_branch(
                pool,
                workspace.id,
                payload.repo_id,
                &new_base_branch,
            )
            .await?;
        }
        false => {
            return Ok(ResponseJson(ApiResponse::error(
                format!(
                    "Branch '{}' does not exist in the repository",
                    new_base_branch
                )
                .as_str(),
            )));
        }
    }

    let container_ref = deployment
        .container()
        .ensure_container_exists(&workspace)
        .await?;
    let workspace_path = Path::new(&container_ref);
    let worktree_path = repo.worktree_dir(workspace_path);

    let result = deployment.git().rebase_branch(
        &repo.path,
        &worktree_path,
        &new_base_branch,
        &old_base_branch,
        &workspace.branch.clone(),
    );
    if let Err(e) = result {
        return match e {
            GitServiceError::MergeConflicts {
                message,
                conflicted_files,
            } => Ok(ResponseJson(
                ApiResponse::<(), GitOperationError>::error_with_data(
                    GitOperationError::MergeConflicts {
                        message,
                        op: ConflictOp::Rebase,
                        conflicted_files,
                        target_branch: new_base_branch.clone(),
                    },
                ),
            )),
            GitServiceError::RebaseInProgress => Ok(ResponseJson(ApiResponse::<
                (),
                GitOperationError,
            >::error_with_data(
                GitOperationError::RebaseInProgress,
            ))),
            other => Err(ApiError::GitService(other)),
        };
    }

    Ok(ResponseJson(ApiResponse::success(())))
}

#[axum::debug_handler]
pub async fn abort_workspace_conflicts(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
    Json(payload): Json<AbortConflictsRequest>,
) -> Result<ResponseJson<ApiResponse<()>>, ApiError> {
    let pool = &deployment.db().pool;

    let repo = WorkspaceRepo::find_repo_for_workspace(pool, workspace.id, payload.repo_id)
        .await?
        .ok_or(RepoError::NotFound)?;

    let container_ref = deployment
        .container()
        .ensure_container_exists(&workspace)
        .await?;
    let workspace_path = Path::new(&container_ref);
    let worktree_path = repo.worktree_dir(workspace_path);

    deployment.git().abort_conflicts(&worktree_path)?;

    Ok(ResponseJson(ApiResponse::success(())))
}

#[axum::debug_handler]
pub async fn continue_workspace_rebase(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
    Json(payload): Json<ContinueRebaseRequest>,
) -> Result<ResponseJson<ApiResponse<()>>, ApiError> {
    let pool = &deployment.db().pool;

    let repo = WorkspaceRepo::find_repo_for_workspace(pool, workspace.id, payload.repo_id)
        .await?
        .ok_or(RepoError::NotFound)?;

    let container_ref = deployment
        .container()
        .ensure_container_exists(&workspace)
        .await?;
    let workspace_path = Path::new(&container_ref);
    let worktree_path = repo.worktree_dir(workspace_path);

    deployment.git().continue_rebase(&worktree_path)?;

    Ok(ResponseJson(ApiResponse::success(())))
}
