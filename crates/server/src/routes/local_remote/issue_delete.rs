//! Shared Board and MCP deletion of one Issue and its selected managed Workspaces.
//! DB changes commit atomically before awaited cleanup; receipts retain unknown outcomes.
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::LazyLock,
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{Path as RoutePath, State},
    routing::{get, post},
};
use db::models::{file::AttachmentOwner, repo::Repo, workspace::Workspace};
use deployment::Deployment;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use services::services::{container::ContainerService, file::FileService};
use sqlx::{Row, SqliteConnection, SqlitePool};
use tokio::sync::Mutex;
use utils::response::ApiResponse;
use uuid::Uuid;
use workspace_manager::{
    WorkspaceDeletionContext, WorkspaceManager, delete_workspace_record_in_transaction,
};

use super::issue_archive::{local_operations, lock_issue};
use crate::{
    DeploymentImpl,
    error::ApiError,
    remote_mcp::operations::Receipt,
    routes::workspaces::{
        archive, archive_processes,
        branch_delete::{self, BranchTarget},
    },
};

#[derive(Clone, Debug, PartialEq, Serialize)]
struct Target {
    workspace_id: Uuid,
    name: Option<String>,
    branch: String,
    path: Option<String>,
    /// External folders are excluded entirely, including their Workspace history.
    excluded: bool,
    reason: Option<String>,
    #[serde(skip)]
    identity: Value,
    #[serde(skip)]
    repo_identity: Value,
    #[serde(skip)]
    physical_identity: Option<PathBuf>,
}
#[derive(Clone, Debug, PartialEq)]
struct Snapshot {
    history: History,
    revision: i64,
    issue_revision: i64,
    targets: Vec<Target>,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
struct History {
    versions: usize,
    comments: usize,
    originals: usize,
    #[serde(skip)]
    fingerprint: [u8; 32],
}

async fn deletion_history(conn: &mut SqliteConnection, issue: Uuid) -> Result<History, ApiError> {
    use futures_util::TryStreamExt;
    use sha2::{Digest, Sha256};
    let mut history = History::default();
    let mut hash = Sha256::new();
    // Bind the confirmation to the identities of the records that will be lost.
    let mut rows = sqlx::query_as::<_, (i64, Uuid)>(
        "SELECT 0 AS kind,id FROM issue_versions WHERE issue_id=?1 UNION ALL
         SELECT 1,id FROM local_issue_comments WHERE issue_id=?1 UNION ALL
         SELECT 2,id FROM attachments WHERE issue_id=?1 AND deleted_at IS NULL ORDER BY 1,2",
    )
    .bind(issue)
    .fetch(conn);
    while let Some((kind, id)) = rows.try_next().await? {
        match kind {
            0 => history.versions += 1,
            1 => history.comments += 1,
            _ => history.originals += 1,
        }
        hash.update(kind.to_be_bytes());
        hash.update(id.as_bytes());
    }
    history.fingerprint = hash.finalize().into();
    Ok(history)
}
struct Confirmation {
    principal: String,
    project: Uuid,
    issue: Uuid,
    snapshot: Snapshot,
    branches: Option<Vec<BranchTarget>>,
    delete_workspaces: bool,
    expires: Instant,
}
static CONFIRMATIONS: LazyLock<Mutex<HashMap<Uuid, Confirmation>>> = LazyLock::new(Mutex::default);
#[derive(Deserialize, Serialize)]
struct Prepare {
    project_id: Uuid,
}
#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Confirm {
    pub project_id: Uuid,
    pub confirmation_token: Uuid,
    pub request_id: Uuid,
}
fn conflict(message: impl ToString) -> ApiError {
    ApiError::Conflict(message.to_string())
}
fn principal() -> String {
    format!(
        "issue-delete-local:{}:{}",
        server_access::actor_issuer(),
        server_access::actor_id()
    )
}

async fn repos(conn: &mut SqliteConnection, id: Uuid) -> Result<Vec<Repo>, ApiError> {
    Ok(sqlx::query("SELECT r.*,wr.worktree_name FROM repos r JOIN workspace_repos wr ON wr.repo_id=r.id WHERE wr.workspace_id=? ORDER BY r.id")
        .bind(id).try_map(|row: sqlx::sqlite::SqliteRow| Ok(Repo {
            path: PathBuf::from(row.try_get::<String, _>("path")?),
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            display_name: row.try_get("display_name")?,
            worktree_name: row.try_get("worktree_name")?,
            setup_script: row.try_get("setup_script")?,
            cleanup_script: row.try_get("cleanup_script")?,
            archive_script: row.try_get("archive_script")?,
            copy_files: row.try_get("copy_files")?,
            parallel_setup_script: row.try_get("parallel_setup_script")?,
            dev_server_script: row.try_get("dev_server_script")?,
            default_target_branch: row.try_get("default_target_branch")?,
            default_working_dir: row.try_get("default_working_dir")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })).fetch_all(conn).await?)
}

/// Resolve missing archived paths through their real parent; never follow a target symlink.
fn physical_path(path: &Path) -> std::io::Result<PathBuf> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => {
            Err(std::io::Error::other("Symlink target is not owned"))
        }
        Ok(_) => path.canonicalize(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(path
            .parent()
            .ok_or_else(|| std::io::Error::other("Missing parent"))?
            .canonicalize()?
            .join(
                path.file_name()
                    .ok_or_else(|| std::io::Error::other("Missing name"))?,
            )),
        Err(e) => Err(e),
    }
}
fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}
fn owned_worktree(repo: &Repo, child: &Path, branch: &str) -> bool {
    fn check(repo: &Repo, child: &Path, branch: &str) -> Option<bool> {
        let source = git2::Repository::open(&repo.path).ok()?;
        let tree = git2::Repository::open(child).ok()?;
        Some(
            tree.is_worktree()
                && tree.commondir().canonicalize().ok()?
                    == source.commondir().canonicalize().ok()?
                && !tree.path().join("locked").exists()
                && tree.head().ok()?.shorthand() == Some(branch),
        )
    }
    check(repo, child, branch).unwrap_or(false)
}
fn shared_root() -> std::io::Result<PathBuf> {
    let path = utils::path::get_vibe_kanban_temp_dir_read_only()?.join("shared");
    Ok(path.canonicalize().unwrap_or(path))
}
pub(crate) fn owned_container_path(ws: &Workspace, repos: &[Repo], base: &Path) -> Option<PathBuf> {
    let path = Path::new(ws.container_ref.as_deref()?);
    let physical = physical_path(path).ok()?;
    let base = base.canonicalize().ok()?;
    if (physical.exists() && !physical.is_dir()) || overlaps(&physical, &shared_root().ok()?) {
        return None;
    }
    // Only one immediate, UUID-labelled managed container; never its parent/shared store.
    if physical.parent()? != base
        || !path
            .file_name()?
            .to_str()?
            .starts_with(&format!("{}-", utils::text::short_uuid(&ws.id)))
    {
        return None;
    }
    for repo in repos {
        let child = repo.worktree_dir(&physical);
        if child.parent()? != physical || child.file_name()?.to_str()? == ".lvk" {
            return None;
        }
    }
    Some(physical)
}

pub(crate) fn checkouts_are_owned(ws: &Workspace, repos: &[Repo], physical: &Path) -> bool {
    repos.iter().all(|repo| {
        let Ok(source) = repo.path.canonicalize() else {
            return false;
        };
        let child = repo.worktree_dir(physical);
        !overlaps(physical, &source)
            && match std::fs::symlink_metadata(&child) {
                Ok(meta) => {
                    !meta.file_type().is_symlink()
                        && child
                            .canonicalize()
                            .is_ok_and(|path| path.parent() == Some(physical))
                        && owned_worktree(repo, &child, &ws.branch)
                }
                Err(error) => error.kind() == std::io::ErrorKind::NotFound,
            }
    })
}

fn owned_path(ws: &Workspace, repos: &[Repo], base: &Path) -> Option<PathBuf> {
    let path = owned_container_path(ws, repos, base)?;
    checkouts_are_owned(ws, repos, &path).then_some(path)
}

/// Prevent deleting a registered repository or another Workspace through an overlapping path.
pub(crate) async fn registered_path_conflict(
    conn: &mut SqliteConnection,
    id: Uuid,
    path: &Path,
) -> Result<Option<&'static str>, ApiError> {
    let others: Vec<String> = sqlx::query_scalar(
        "SELECT container_ref FROM workspaces WHERE id!=? AND container_ref IS NOT NULL",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    if others.iter().any(|other| {
        Path::new(other)
            .canonicalize()
            .or_else(|_| physical_path(Path::new(other)))
            .is_ok_and(|other| overlaps(path, &other))
    }) {
        return Ok(Some("shared"));
    }
    let sources: Vec<String> = sqlx::query_scalar("SELECT path FROM repos")
        .fetch_all(conn)
        .await?;
    if sources.iter().any(|source| {
        Path::new(source)
            .canonicalize()
            .is_ok_and(|source| overlaps(path, &source))
    }) {
        return Ok(Some("ownership"));
    }
    Ok(None)
}

async fn snapshot(
    conn: &mut SqliteConnection,
    project: Uuid,
    issue: Uuid,
    base: &Path,
    delete_workspaces: bool,
) -> Result<Snapshot, ApiError> {
    let row = sqlx::query("SELECT archive_link_revision,integration_revision FROM local_issues WHERE id=? AND project_id=?")
        .bind(issue).bind(project).fetch_optional(&mut *conn).await?.ok_or_else(|| conflict("Issue not found in Project"))?;
    let history = deletion_history(conn, issue).await?;
    if !delete_workspaces {
        return Ok(Snapshot {
            history,
            revision: row.try_get("archive_link_revision")?,
            issue_revision: row.try_get("integration_revision")?,
            targets: vec![],
        });
    }
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT workspace_id FROM local_workspace_links WHERE issue_id=? ORDER BY workspace_id",
    )
    .bind(issue)
    .fetch_all(&mut *conn)
    .await?;
    let mut targets = Vec::new();
    for id in ids {
        let ws = sqlx::query_as::<_, Workspace>("SELECT * FROM workspaces WHERE id=?")
            .bind(id)
            .fetch_one(&mut *conn)
            .await?;
        let repos = repos(conn, id).await?;
        let excluded = ws.is_direct_folder() || !ws.can_delete_container_path();
        let mut reason = if excluded {
            Some("external".to_owned())
        } else {
            None
        };
        if !excluded && (ws.is_execution_only() || ws.execution_owner.is_some() || ws.pinned) {
            reason = Some("protected".into());
        }
        let shared: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM local_workspace_links WHERE workspace_id=?1 AND (issue_id!=?2 OR project_id!=?3)) OR EXISTS(SELECT 1 FROM workflow_runs WHERE workspace_id=?1 AND issue_id IS NOT ?2) OR EXISTS(SELECT 1 FROM workflow_attempts WHERE workspace_id=?1 AND issue_id IS NOT ?2)")
            .bind(id).bind(issue).bind(project).fetch_one(&mut *conn).await?;
        if !excluded && shared {
            reason = Some("shared".into());
        }
        let protected_refs: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM integration_runs WHERE workspace_id=?1 OR session_id IN (SELECT id FROM sessions WHERE workspace_id=?1)) OR EXISTS(SELECT 1 FROM orchestration_agent_run_links l JOIN agent_runs r ON r.id=l.agent_run_id WHERE r.workspace_id=?1)")
            .bind(id).fetch_one(&mut *conn).await?;
        if !excluded && protected_refs {
            reason = Some("protected".into());
        }
        let physical = if excluded {
            None
        } else {
            owned_path(&ws, &repos, base)
        };
        if !excluded && physical.is_none() {
            reason = Some("ownership".into());
        }
        if let Some(path) = &physical
            && let Some(conflict) = registered_path_conflict(conn, id, path).await?
        {
            reason = Some(conflict.into());
        }
        if !excluded && reason.is_none() {
            match archive::check_idle(conn, id).await {
                Ok(()) => {}
                Err(ApiError::Conflict(_)) => reason = Some("busy".into()),
                Err(error) => return Err(error),
            }
        }
        targets.push(Target {
            workspace_id: id, name: ws.name.clone(), branch: ws.branch.clone(), path: ws.container_ref.clone(), excluded, reason,
            identity: json!({"kind":ws.workspace_kind,"ownership":ws.container_ownership,"usage":ws.usage,"owner":ws.execution_owner,"archived":ws.archived,"deleted":ws.worktree_deleted,"pinned":ws.pinned}),
            repo_identity: json!(repos.iter().map(|r| json!({"id":r.id,"path":r.path,"name":r.name,"placement":r.worktree_name})).collect::<Vec<_>>()), physical_identity: physical,
        });
    }
    Ok(Snapshot {
        history,
        revision: row.try_get("archive_link_revision")?,
        issue_revision: row.try_get("integration_revision")?,
        targets,
    })
}

async fn deletion_contexts(
    conn: &mut SqliteConnection,
    current: &Snapshot,
) -> Result<Vec<WorkspaceDeletionContext>, ApiError> {
    let mut contexts = Vec::new();
    for target in &current.targets {
        if target.excluded {
            continue;
        }
        if let Some(reason) = &target.reason {
            return Err(conflict(format!(
                "Workspace {}: {reason}",
                target.workspace_id
            )));
        }
        archive::check_idle(&mut *conn, target.workspace_id).await?;
        archive_processes::check(target.path.as_deref()).await?;
        let id = target.workspace_id;
        contexts.push(WorkspaceDeletionContext {
            workspace_id: id,
            branch_name: target.branch.clone(),
            workspace_dir: target.physical_identity.clone(),
            repositories: repos(&mut *conn, id).await?,
            repo_paths: Vec::new(),
            session_ids: sqlx::query_scalar(
                "SELECT id FROM sessions WHERE workspace_id=? ORDER BY id",
            )
            .bind(id)
            .fetch_all(&mut *conn)
            .await?,
        });
    }
    Ok(contexts)
}

pub(crate) async fn prepared_target(token: Uuid, principal: &str) -> Option<(Uuid, Uuid)> {
    CONFIRMATIONS
        .lock()
        .await
        .get(&token)
        .filter(|c| c.expires > Instant::now() && c.principal == principal)
        .map(|c| (c.issue, c.project))
}

pub(crate) async fn branch_receipt_targets(
    token: Uuid,
    actor: &str,
    project: Uuid,
    issue: Uuid,
) -> Value {
    CONFIRMATIONS
        .lock()
        .await
        .get(&token)
        .filter(|confirmation| {
            confirmation.principal == actor
                && confirmation.project == project
                && confirmation.issue == issue
                && confirmation.expires > Instant::now()
        })
        .and_then(|confirmation| confirmation.branches.as_ref())
        .map_or_else(
            || json!({"issue_id":issue}),
            |branches| json!({"issue_id":issue,"branches":branches}),
        )
}

pub(crate) async fn prepare_for_pool(
    pool: &SqlitePool,
    project: Uuid,
    issue: Uuid,
    actor: String,
    base: &Path,
    delete_workspaces: bool,
    delete_branches: bool,
) -> Result<Value, ApiError> {
    if delete_branches && !delete_workspaces {
        return Err(ApiError::BadRequest(
            "Branch deletion requires deleting the linked Workspaces".into(),
        ));
    }
    let mut tx = pool.begin().await?;
    let snapshot = snapshot(&mut tx, project, issue, base, delete_workspaces).await?;
    let branches = if delete_branches {
        let contexts = deletion_contexts(&mut tx, &snapshot).await?;
        Some(branch_delete::prepare(&mut tx, &contexts).await?)
    } else {
        None
    };
    tx.rollback().await?;
    let token = Uuid::new_v4();
    let mut response = json!({"issue_id":issue,"project_id":project,"delete_workspaces":delete_workspaces,"history":snapshot.history,"deletes_issue_history":true,"confirmation_token":token,"deletes_issue_attachment_originals":true,"workspaces":snapshot.targets,"expires_at":chrono::Utc::now()+chrono::Duration::minutes(10)});
    response["delete_branches"] = json!(delete_branches);
    response["branches"] = json!(branches.as_deref().unwrap_or_default());
    if delete_workspaces {
        response["managed_files_warning"] = json!(branch_delete::MANAGED_FILES_WARNING);
    }
    let mut tokens = CONFIRMATIONS.lock().await;
    tokens.retain(|_, c| c.expires > Instant::now());
    tokens.insert(
        token,
        Confirmation {
            principal: actor,
            project,
            issue,
            snapshot,
            branches,
            delete_workspaces,
            expires: Instant::now() + Duration::from_secs(600),
        },
    );
    Ok(response)
}

pub(crate) async fn delete_for_pool<F, Fut, C, CFut>(
    pool: &SqlitePool,
    issue: Uuid,
    request: &Confirm,
    actor: &str,
    base: &Path,
    settled: F,
    cleanup: C,
) -> Result<Value, ApiError>
where
    F: Fn(Uuid) -> Fut,
    Fut: std::future::Future<Output = Result<bool, ApiError>>,
    C: Fn(WorkspaceDeletionContext) -> CFut,
    CFut: std::future::Future<Output = Vec<String>>,
{
    let _admission = services::services::integration_admission::MUTATIONS
        .lock()
        .await;
    let _issue = lock_issue(issue).await;
    let confirmation = {
        let mut tokens = CONFIRMATIONS.lock().await;
        if !tokens.get(&request.confirmation_token).is_some_and(|c| {
            c.principal == actor
                && c.project == request.project_id
                && c.issue == issue
                && c.expires > Instant::now()
        }) {
            return Err(conflict(
                "Confirmation expired or caller/target changed; confirm again",
            ));
        }
        tokens
            .remove(&request.confirmation_token)
            .expect("validated token")
    };
    let mut guards = Vec::new();
    for target in &confirmation.snapshot.targets {
        if !target.excluded {
            guards.push(services::services::workspace_lifecycle::lock(target.workspace_id).await);
            if !settled(target.workspace_id).await? {
                return Err(conflict(format!(
                    "Workspace {}: scripts are not settled",
                    target.workspace_id
                )));
            }
        }
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let current = snapshot(
        &mut tx,
        request.project_id,
        issue,
        base,
        confirmation.delete_workspaces,
    )
    .await?;
    if current != confirmation.snapshot {
        return Err(conflict(
            "Deletion targets changed; refresh and confirm again",
        ));
    }
    let contexts = deletion_contexts(&mut tx, &current).await?;
    if let Some(approved) = &confirmation.branches
        && branch_delete::prepare(&mut tx, &contexts).await? != *approved
    {
        return Err(conflict("Branch deletion targets changed; prepare again"));
    }
    // The existing lifecycle primitive and every FK/trigger run before any filesystem change.
    // A failure on the last Workspace rolls back the entire batch, including the Issue.
    for context in &contexts {
        delete_workspace_record_in_transaction(&mut tx, context.workspace_id)
            .await
            .map_err(conflict)?;
    }
    sqlx::query("DELETE FROM local_issues WHERE id=? AND project_id=?")
        .bind(issue)
        .bind(request.project_id)
        .execute(&mut *tx)
        .await?;
    use db::ui_changes::{UiChange, commit_many};
    let changes = contexts
        .iter()
        .map(|context| UiChange::WorkspaceSessions(context.workspace_id))
        .collect::<Vec<_>>();
    if let Err(error) = commit_many(tx, pool, [UiChange::All].into_iter().chain(changes)).await {
        return Ok(
            json!({"outcome":"uncertain","issue_deleted":null,"attachment_cleanup_completed":null,"message":error.to_string(),"workspaces":[]}),
        );
    }
    let files = FileService::new(pool.clone());
    let attachment_cleanup_completed = files
        .cleanup_originals(Some(AttachmentOwner::Issue(issue)))
        .await
        .is_ok();
    let mut outcomes = Vec::new();
    let mut cleaned = BTreeSet::new();
    for context in contexts {
        let id = context.workspace_id;
        let errors =
            cleanup_confirmed(pool, context, confirmation.branches.is_some(), &cleanup).await;
        if errors.is_empty() {
            cleaned.insert(id);
        }
        let originals_removed = files
            .cleanup_originals(Some(AttachmentOwner::Workspace(id)))
            .await
            .is_ok();
        outcomes.push(json!({"workspace_id":id,"db_deleted":true,"cleanup_completed":errors.is_empty(),"cleanup_errors":errors,"attachment_cleanup_completed":originals_removed}));
    }
    let mut result = json!({"issue_deleted":true,"attachment_cleanup_completed":attachment_cleanup_completed,"workspaces":outcomes,"excluded":current.targets.iter().filter(|t|t.excluded).collect::<Vec<_>>()});
    if let Some(branches) = confirmation.branches {
        let (branches, branch_status) = branch_delete::finish(pool, branches, &cleaned).await;
        result["branches"] = json!(branches);
        let cleanups_complete = outcomes.iter().all(|outcome| {
            outcome["cleanup_completed"] == true && outcome["attachment_cleanup_completed"] == true
        });
        if branch_status == "uncertain" {
            result["outcome"] = json!("uncertain");
        } else if branch_status == "failed" || !cleanups_complete || !attachment_cleanup_completed {
            result["outcome"] = json!("partial");
        }
    }
    Ok(result)
}

/// A new registration must not acquire the path after DB deletion. Recheck it
/// under a write barrier and retain the barrier through physical cleanup.
pub(crate) async fn cleanup_confirmed<C, Fut>(
    pool: &SqlitePool,
    context: WorkspaceDeletionContext,
    check_uncommitted: bool,
    cleanup: C,
) -> Vec<String>
where
    C: FnOnce(WorkspaceDeletionContext) -> Fut,
    Fut: std::future::Future<Output = Vec<String>>,
{
    if context.workspace_dir.is_none() {
        return cleanup(context).await;
    }
    match pool.begin_with("BEGIN IMMEDIATE").await {
        Ok(mut barrier) => {
            let validation = async {
                    let path = context.workspace_dir.as_deref().ok_or_else(|| conflict("Missing owned path"))?;
                    if physical_path(path)? != path || overlaps(path, &shared_root()?) { return Err(conflict("Physical target changed")); }
                    let paths: Vec<String> = sqlx::query_scalar("SELECT container_ref FROM workspaces WHERE container_ref IS NOT NULL UNION SELECT path FROM repos")
                        .fetch_all(&mut *barrier).await?;
                    if paths.iter().any(|other| Path::new(other).canonicalize().or_else(|_| physical_path(Path::new(other))).is_ok_and(|other| overlaps(path, &other))) {
                        return Err(conflict("Physical target is now referenced elsewhere"));
                    }
                    let git = git::GitService::new();
                    for repo in &context.repositories {
                        let child = repo.worktree_dir(path);
                        if child.parent() != Some(path) || std::fs::symlink_metadata(&child).is_ok_and(|m| m.file_type().is_symlink() || !owned_worktree(repo, &child, &context.branch_name)) { return Err(conflict("Worktree ownership changed")); }
                        if check_uncommitted { branch_delete::check_checkout(&child, &git)?; }
                    }
                    Ok::<_,ApiError>(())
                }.await;
            let errors = match validation {
                Ok(()) => cleanup(context).await,
                Err(e) => vec![e.to_string()],
            };
            // This barrier performs no DB writes. Rollback only releases the lock.
            let _ = barrier.rollback().await;
            errors
        }
        Err(error) => vec![error.to_string()],
    }
}

async fn prepare(
    State(d): State<DeploymentImpl>,
    RoutePath(issue): RoutePath<Uuid>,
    Json(request): Json<Prepare>,
) -> Result<Json<ApiResponse<Value>>, ApiError> {
    let base = worktree_manager::WorktreeManager::get_worktree_base_dir_read_only()?;
    Ok(Json(ApiResponse::success(
        prepare_for_pool(
            &d.db().pool,
            request.project_id,
            issue,
            principal(),
            &base,
            true,
            false,
        )
        .await?,
    )))
}
async fn confirm(
    State(d): State<DeploymentImpl>,
    RoutePath(issue): RoutePath<Uuid>,
    Json(request): Json<Confirm>,
) -> Result<Json<ApiResponse<Receipt>>, ApiError> {
    let store = local_operations(&d.db().pool);
    let actor = principal();
    // Retain the confirmed identifiers/paths for operator recovery even when
    // a crash happens after DB commit and before cleanup results are settled.
    let targets = {
        let tokens = CONFIRMATIONS.lock().await;
        tokens
            .get(&request.confirmation_token)
            .filter(|c| c.principal == actor && c.project == request.project_id && c.issue == issue)
            .map(|c| json!({"issue_id":issue,"workspaces":c.snapshot.targets}))
            .unwrap_or_else(|| json!({"issue_id":issue}))
    };
    let receipt = store
        .submit_and_wait(
            actor.clone(),
            request.request_id,
            request.project_id,
            "confirm_issue_delete".into(),
            json!({"issue_id":issue,"request":request}),
            targets,
            move |_| async move {
                let result = async {
                    let base =
                        worktree_manager::WorktreeManager::get_worktree_base_dir_read_only()?;
                    delete_for_pool(
                        &d.db().pool,
                        issue,
                        &request,
                        &actor,
                        &base,
                        |id| {
                            let d = d.clone();
                            async move { Ok(d.container().scripts_settled(id).await?) }
                        },
                        |context| async move {
                            WorkspaceManager::cleanup_deleted_workspace(
                                &context,
                                &utils::assets::asset_dir(),
                            )
                            .await
                        },
                    )
                    .await
                }
                .await;
                match result {
                    Ok(value) if value["outcome"] == "uncertain" => ("uncertain", value),
                    Ok(value) => ("succeeded", value),
                    Err(error) => ("failed", json!({"message":error.to_string()})),
                }
            },
        )
        .await
        .map_err(conflict)?;
    Ok(Json(ApiResponse::success(receipt)))
}
async fn receipt(
    State(d): State<DeploymentImpl>,
    RoutePath(id): RoutePath<Uuid>,
) -> Result<Json<ApiResponse<Receipt>>, ApiError> {
    Ok(Json(ApiResponse::success(
        local_operations(&d.db().pool)
            .by_request(&principal(), id)
            .await
            .map_err(conflict)?,
    )))
}
pub(crate) fn router() -> Router<DeploymentImpl> {
    Router::new()
        .route("/issues/{issue_id}/delete/prepare", post(prepare))
        .route("/issues/{issue_id}/delete/confirm", post(confirm))
        .route("/issue-delete-operations/{request_id}", get(receipt))
}

#[cfg(test)]
mod tests {
    use db::models::{session::Session, workspace::CreateWorkspace};

    use super::*;

    struct Fixture {
        root: tempfile::TempDir,
        pool: SqlitePool,
        ws: Workspace,
        repo: Repo,
        session: Session,
        project: Uuid,
        issue: Uuid,
    }
    async fn fixture() -> Fixture {
        let (root, pool, ws, repo, session) =
            crate::routes::workspaces::archive::tests::fixture().await;
        let path = root
            .path()
            .join(format!("{}-fixture", utils::text::short_uuid(&ws.id)));
        std::fs::rename(ws.container_ref.as_ref().unwrap(), &path).unwrap();
        git::GitCli::new()
            .git(
                &repo.path,
                [
                    "worktree",
                    "repair",
                    repo.worktree_dir(&path).to_str().unwrap(),
                ],
            )
            .unwrap();
        Workspace::update_container_ref(&pool, ws.id, path.to_str().unwrap())
            .await
            .unwrap();
        let project = Uuid::new_v4();
        let issue = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,name,key) VALUES (?,'Delete fixture','DEL')")
            .bind(project)
            .execute(&pool)
            .await
            .unwrap();
        let status = super::super::ensure_default_statuses(&pool, project)
            .await
            .unwrap()[0]
            .id;
        sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) VALUES(?,?,1,'DEL-1',?,'Delete fixture',0)").bind(issue).bind(project).bind(status).execute(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO local_workspace_links(workspace_id,issue_id,project_id) VALUES(?,?,?)",
        )
        .bind(ws.id)
        .bind(issue)
        .bind(project)
        .execute(&pool)
        .await
        .unwrap();
        let ws = Workspace::find_by_id(&pool, ws.id).await.unwrap().unwrap();
        Fixture {
            root,
            pool,
            ws,
            repo,
            session,
            project,
            issue,
        }
    }
    async fn prepare(f: &Fixture) -> Confirm {
        let p = prepare_for_pool(
            &f.pool,
            f.project,
            f.issue,
            "fixture".into(),
            f.root.path(),
            true,
            false,
        )
        .await
        .unwrap();
        Confirm {
            project_id: f.project,
            confirmation_token: serde_json::from_value(p["confirmation_token"].clone()).unwrap(),
            request_id: Uuid::new_v4(),
        }
    }
    async fn run(f: &Fixture, request: &Confirm) -> Result<Value, ApiError> {
        delete_for_pool(
            &f.pool,
            f.issue,
            request,
            "fixture",
            f.root.path(),
            |_| async { Ok(true) },
            |context| async move {
                WorkspaceManager::cleanup_deleted_workspace(&context, f.root.path()).await
            },
        )
        .await
    }
    async fn kept(f: &Fixture) {
        assert!(
            Workspace::find_by_id(&f.pool, f.ws.id)
                .await
                .unwrap()
                .is_some()
        );
        assert!(Path::new(f.ws.container_ref.as_ref().unwrap()).exists());
        assert!(
            sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM local_issues WHERE id=?)")
                .bind(f.issue)
                .fetch_one(&f.pool)
                .await
                .unwrap()
        );
    }

    async fn prepare_branch_deletion(f: &Fixture) -> Result<(Confirm, Value), ApiError> {
        let preview = prepare_for_pool(
            &f.pool,
            f.project,
            f.issue,
            "fixture".into(),
            f.root.path(),
            true,
            true,
        )
        .await?;
        let request = Confirm {
            project_id: f.project,
            confirmation_token: serde_json::from_value(preview["confirmation_token"].clone())
                .unwrap(),
            request_id: Uuid::new_v4(),
        };
        Ok((request, preview))
    }

    #[tokio::test]
    async fn issue_delete_branch_selection_fixes_the_oid_and_preserves_the_witness() {
        let f = fixture().await;
        assert!(
            prepare_for_pool(
                &f.pool,
                f.project,
                f.issue,
                "fixture".into(),
                f.root.path(),
                false,
                true,
            )
            .await
            .is_err()
        );
        let (request, preview) = prepare_branch_deletion(&f).await.unwrap();
        assert_eq!(preview["delete_branches"], true);
        assert_eq!(
            preview["branches"][0]["ref"],
            format!("refs/heads/{}", f.ws.branch)
        );
        assert_eq!(preview["branches"][0]["retained_ref"], "refs/heads/main");
        let git = git::GitService::new();
        let main = git.get_branch_oid(&f.repo.path, "main").unwrap();
        assert_eq!(preview["branches"][0]["oid"], main);
        let result = run(&f, &request).await.unwrap();
        assert_eq!(result["issue_deleted"], true, "{result}");
        assert_eq!(result["branches"][0]["status"], "deleted", "{result}");
        assert!(git.get_branch_oid(&f.repo.path, &f.ws.branch).is_err());
        assert_eq!(git.get_branch_oid(&f.repo.path, "main").unwrap(), main);
        assert!(run(&f, &request).await.is_err());
    }

    #[tokio::test]
    async fn issue_delete_branch_refuses_dirty_unretained_and_changed_tips() {
        let f = fixture().await;
        let tree = f.repo.worktree_dir(f.ws.container_ref.as_ref().unwrap());
        let dirty = tree.join("untracked");
        std::fs::write(&dirty, "work").unwrap();
        assert!(prepare_branch_deletion(&f).await.is_err());
        std::fs::remove_file(dirty).unwrap();
        let (request, _) = prepare_branch_deletion(&f).await.unwrap();
        let cli = git::GitCli::new();
        cli.git(
            &tree,
            [
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "--allow-empty",
                "-m",
                "unretained",
            ],
        )
        .unwrap();
        let changed = git::GitService::new()
            .get_branch_oid(&f.repo.path, &f.ws.branch)
            .unwrap();
        cli.git(
            &f.repo.path,
            ["update-ref", "refs/remotes/origin/backup", &changed],
        )
        .unwrap();
        assert!(
            prepare_branch_deletion(&f).await.is_err(),
            "remote-tracking ref is insufficient"
        );
        cli.git(&f.repo.path, ["tag", "local-backup", &changed])
            .unwrap();
        assert!(
            run(&f, &request).await.is_err(),
            "newly retained tip still needs confirmation"
        );
        kept(&f).await;
        let (request, _) = prepare_branch_deletion(&f).await.unwrap();
        let result = run(&f, &request).await.unwrap();
        assert_eq!(result["branches"][0]["status"], "deleted", "{result}");
        assert_eq!(
            cli.git(&f.repo.path, ["rev-parse", "local-backup"])
                .unwrap()
                .trim(),
            changed
        );
    }

    async fn refuses_hidden_worktree_file(index_flag: Option<&str>) {
        let f = fixture().await;
        let tree = f.repo.worktree_dir(f.ws.container_ref.as_ref().unwrap());
        let cli = git::GitCli::new();
        std::fs::write(tree.join(".gitignore"), "local-only\n").unwrap();
        std::fs::write(tree.join("tracked"), "committed").unwrap();
        cli.git(&tree, ["add", ".gitignore", "tracked"]).unwrap();
        cli.git(
            &tree,
            [
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-m",
                "track fixture file",
            ],
        )
        .unwrap();
        cli.git(&tree, ["tag", "retained"]).unwrap();
        let (request, _) = prepare_branch_deletion(&f).await.unwrap();
        let file = if let Some(flag) = index_flag {
            cli.git(&tree, ["update-index", flag, "--", "tracked"])
                .unwrap();
            tree.join("tracked")
        } else {
            tree.join("local-only")
        };
        std::fs::write(&file, "uncommitted local work").unwrap();
        assert!(
            cli.git(&tree, ["status", "--porcelain"])
                .unwrap()
                .is_empty()
        );
        assert!(prepare_branch_deletion(&f).await.is_err());
        assert!(run(&f, &request).await.is_err());
        kept(&f).await;
        assert_eq!(
            std::fs::read_to_string(file).unwrap(),
            "uncommitted local work"
        );
        assert!(
            git::GitService::new()
                .get_branch_oid(&f.repo.path, &f.ws.branch)
                .is_ok()
        );
    }

    #[tokio::test]
    async fn issue_delete_branch_refuses_assume_unchanged() {
        refuses_hidden_worktree_file(Some("--assume-unchanged")).await;
    }

    #[tokio::test]
    async fn issue_delete_branch_refuses_skip_worktree() {
        refuses_hidden_worktree_file(Some("--skip-worktree")).await;
    }

    #[tokio::test]
    async fn issue_delete_branch_refuses_ignored_local_file() {
        refuses_hidden_worktree_file(None).await;
    }

    #[tokio::test]
    async fn issue_delete_branch_preserves_ignored_files_in_submodules() {
        let f = fixture().await;
        let tree = f.repo.worktree_dir(f.ws.container_ref.as_ref().unwrap());
        let source = f.root.path().join("submodule-source");
        std::fs::create_dir(&source).unwrap();
        let cli = git::GitCli::new();
        cli.git(&source, ["init", "-b", "main"]).unwrap();
        std::fs::write(source.join(".gitignore"), "local-only\n").unwrap();
        cli.git(&source, ["add", ".gitignore"]).unwrap();
        let commit = |path: &Path| {
            cli.git(
                path,
                [
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "commit",
                    "-m",
                    "fixture",
                ],
            )
            .unwrap();
        };
        commit(&source);
        cli.git(
            &tree,
            [
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                source.to_str().unwrap(),
                "sub",
            ],
        )
        .unwrap();
        commit(&tree);
        cli.git(&tree, ["tag", "retained"]).unwrap();
        let hidden = tree.join("sub/local-only");
        std::fs::write(&hidden, "submodule local work").unwrap();
        assert!(
            cli.git(
                &tree,
                [
                    "status",
                    "--porcelain",
                    "--ignored",
                    "--ignore-submodules=none"
                ]
            )
            .unwrap()
            .is_empty()
        );
        assert!(prepare_branch_deletion(&f).await.is_err());
        kept(&f).await;
        assert_eq!(
            std::fs::read_to_string(hidden).unwrap(),
            "submodule local work"
        );
    }

    #[tokio::test]
    async fn issue_delete_branch_refuses_bisect_without_checkout() {
        let f = fixture().await;
        let tree = f.repo.worktree_dir(f.ws.container_ref.as_ref().unwrap());
        let (request, _) = prepare_branch_deletion(&f).await.unwrap();
        let cli = git::GitCli::new();
        cli.git(&tree, ["bisect", "start", "--no-checkout"])
            .unwrap();
        assert_eq!(
            cli.git(&tree, ["symbolic-ref", "--short", "HEAD"])
                .unwrap()
                .trim(),
            f.ws.branch
        );
        assert!(prepare_branch_deletion(&f).await.is_err());
        assert!(run(&f, &request).await.is_err());
        kept(&f).await;
    }

    #[tokio::test]
    async fn issue_delete_branch_reports_known_ref_refusal_without_current_ref() {
        let f = fixture().await;
        let (request, _) = prepare_branch_deletion(&f).await.unwrap();
        let result = delete_for_pool(
            &f.pool,
            f.issue,
            &request,
            "fixture",
            f.root.path(),
            |_| async { Ok(true) },
            |context| {
                let root = f.root.path();
                let repo = &f.repo.path;
                let branch = &f.ws.branch;
                async move {
                    let errors = WorkspaceManager::cleanup_deleted_workspace(&context, root).await;
                    git::GitCli::new()
                        .git(repo, ["branch", "-D", branch])
                        .unwrap();
                    errors
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(result["issue_deleted"], true, "{result}");
        assert_eq!(result["outcome"], "partial", "{result}");
        assert_eq!(result["branches"][0]["status"], "not_deleted", "{result}");
        assert_eq!(result["branches"][0]["reason"], "Approved branch changed");
    }

    #[tokio::test]
    async fn issue_delete_branch_keeps_approved_ref_on_late_cleanup_failure() {
        let f = fixture().await;
        let (request, _) = prepare_branch_deletion(&f).await.unwrap();
        let result = delete_for_pool(
            &f.pool,
            f.issue,
            &request,
            "fixture",
            f.root.path(),
            |_| async { Ok(true) },
            |_| async { vec!["fixture cleanup refusal".into()] },
        )
        .await
        .unwrap();
        assert_eq!(result["issue_deleted"], true, "{result}");
        assert_eq!(result["outcome"], "partial");
        assert_eq!(result["branches"][0]["status"], "retained");
        assert!(
            git::GitService::new()
                .get_branch_oid(&f.repo.path, &f.ws.branch)
                .is_ok()
        );
        assert!(Path::new(f.ws.container_ref.as_ref().unwrap()).exists());
    }

    #[tokio::test]
    async fn issue_delete_branch_multi_repo_reports_post_commit_ref_changes() {
        let f = fixture().await;
        let second_path = f.root.path().join("second-repo");
        std::fs::create_dir(&second_path).unwrap();
        let cli = git::GitCli::new();
        cli.git(&second_path, ["init", "-b", "main"]).unwrap();
        cli.git(
            &second_path,
            [
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "--allow-empty",
                "-m",
                "base",
            ],
        )
        .unwrap();
        cli.git(&second_path, ["branch", &f.ws.branch]).unwrap();
        let second = Repo::find_or_create(&f.pool, &second_path, "Second deletion repo")
            .await
            .unwrap();
        db::models::workspace_repo::WorkspaceRepo::create_many(
            &f.pool,
            f.ws.id,
            &[db::models::workspace_repo::CreateWorkspaceRepo {
                repo_id: second.id,
                target_branch: "main".into(),
            }],
        )
        .await
        .unwrap();
        let (request, preview) = prepare_branch_deletion(&f).await.unwrap();
        assert_eq!(preview["branches"].as_array().unwrap().len(), 2);
        let git = git::GitService::new();
        let second_base = git.get_branch_oid(&second.path, "main").unwrap();
        // Change the witness only after the DB transaction and after worktree cleanup.
        let result = delete_for_pool(
            &f.pool,
            f.issue,
            &request,
            "fixture",
            f.root.path(),
            |_| async { Ok(true) },
            |context| {
                let root = f.root.path();
                let path = &second.path;
                let cli = &cli;
                async move {
                    let errors = WorkspaceManager::cleanup_deleted_workspace(&context, root).await;
                    cli.git(
                        path,
                        [
                            "-c",
                            "user.name=Fixture",
                            "-c",
                            "user.email=fixture@example.invalid",
                            "commit",
                            "--allow-empty",
                            "-m",
                            "witness advanced",
                        ],
                    )
                    .unwrap();
                    errors
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(result["outcome"], "partial", "{result}");
        assert_eq!(result["issue_deleted"], true);
        let outcomes = result["branches"].as_array().unwrap();
        assert!(
            outcomes.iter().any(|branch| branch["status"] == "deleted"),
            "{result}"
        );
        assert!(
            outcomes.iter().any(|branch| branch["status"] == "retained"),
            "{result}"
        );
        assert_eq!(
            git.get_branch_oid(&second.path, &f.ws.branch).unwrap(),
            second_base
        );
        assert!(git.get_branch_oid(&f.repo.path, &f.ws.branch).is_err());
    }

    #[tokio::test]
    async fn issue_delete_branch_protects_open_pr_and_same_git_storage_alias() {
        let f = fixture().await;
        let pr = db::models::pull_request::PullRequest::create_for_workspace(
            &f.pool,
            f.ws.id,
            f.repo.id,
            "main",
            12,
            "https://example.invalid/pull/12",
        )
        .await
        .unwrap();
        let error = prepare_branch_deletion(&f).await.unwrap_err();
        assert!(error.to_string().contains("open pull request"), "{error}");
        sqlx::query("DELETE FROM pull_requests WHERE id=?")
            .bind(pr.id)
            .execute(&f.pool)
            .await
            .unwrap();

        let alias_path = f.root.path().join("same-git-storage");
        git::GitCli::new()
            .git(
                &f.repo.path,
                [
                    "worktree",
                    "add",
                    "--detach",
                    alias_path.to_str().unwrap(),
                    "main",
                ],
            )
            .unwrap();
        let alias = Repo::find_or_create(&f.pool, &alias_path, "Alias")
            .await
            .unwrap();
        let survivor = Workspace::create(
            &f.pool,
            &CreateWorkspace {
                branch: "survivor".into(),
                name: None,
            },
            Uuid::new_v4(),
        )
        .await
        .unwrap();
        db::models::workspace_repo::WorkspaceRepo::create_many(
            &f.pool,
            survivor.id,
            &[db::models::workspace_repo::CreateWorkspaceRepo {
                repo_id: alias.id,
                target_branch: f.ws.branch.clone(),
            }],
        )
        .await
        .unwrap();
        let error = prepare_branch_deletion(&f).await.unwrap_err();
        assert!(error.to_string().contains("Branch is protected"), "{error}");
        kept(&f).await;
    }

    #[tokio::test]
    async fn issue_delete_branch_protects_queued_source_and_target_without_reservations() {
        let f = fixture().await;
        let storage = git::GitService::new()
            .storage_identity(&f.repo.path)
            .unwrap();
        for (target, sources) in [
            (format!("refs/heads/{}", f.ws.branch), json!([])),
            ("refs/heads/main".into(), json!([{"branch":f.ws.branch}])),
        ] {
            let id = Uuid::new_v4();
            sqlx::query("INSERT INTO integration_runs(id,request_key,project_id,repository_id,storage_identity,target_ref,status,payload) VALUES(?,?,?,?,?,?,'queued',?)")
                .bind(id).bind(id.to_string()).bind(f.project).bind(f.repo.id)
                .bind(storage.to_str().unwrap()).bind(target).bind(json!({"sources":sources}).to_string())
                .execute(&f.pool).await.unwrap();
            let error = prepare_branch_deletion(&f).await.unwrap_err();
            assert!(
                error.to_string().contains("unfinished Auto-merge"),
                "{error}"
            );
            sqlx::query("DELETE FROM integration_runs WHERE id=?")
                .bind(id)
                .execute(&f.pool)
                .await
                .unwrap();
        }
        kept(&f).await;
    }

    #[tokio::test]
    async fn issue_delete_on_removes_history_files_keeps_branch_source_shared_and_child() {
        let f = fixture().await;
        let tree = Path::new(f.ws.container_ref.as_ref().unwrap());
        std::fs::write(f.repo.worktree_dir(tree).join("untracked"), "fixture").unwrap();
        let persistent = f.root.path().join("persistent");
        std::fs::create_dir(&persistent).unwrap();
        std::fs::write(persistent.join("keep"), "retained").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&persistent, tree.join("shared")).unwrap();
        let logs =
            utils::execution_logs::process_logs_session_dir_in_root(f.root.path(), f.session.id);
        let audit = utils::native_audit::session_dir_in_root(f.root.path(), f.session.id);
        for path in [&logs, &audit] {
            std::fs::create_dir_all(path).unwrap();
            std::fs::write(path.join("fixture"), "fixture").unwrap();
        }
        let child = Uuid::new_v4();
        sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order,parent_issue_id) SELECT ?,project_id,2,'DEL-2',status_id,'Child',1,id FROM local_issues WHERE id=?").bind(child).bind(f.issue).execute(&f.pool).await.unwrap();
        let request = prepare(&f).await;
        let result = run(&f, &request).await.unwrap();
        assert_eq!(result["issue_deleted"], true);
        assert_eq!(result["workspaces"][0]["cleanup_completed"], true);
        assert!(
            Workspace::find_by_id(&f.pool, f.ws.id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            Session::find_by_id(&f.pool, f.session.id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(!tree.exists() && !logs.exists() && !audit.exists());
        assert!(f.repo.path.exists() && persistent.join("keep").exists());
        git::GitCli::new()
            .git(
                &f.repo.path,
                [
                    "show-ref",
                    "--verify",
                    &format!("refs/heads/{}", f.ws.branch),
                ],
            )
            .unwrap();
        let parent: Option<Uuid> =
            sqlx::query_scalar("SELECT parent_issue_id FROM local_issues WHERE id=?")
                .bind(child)
                .fetch_one(&f.pool)
                .await
                .unwrap();
        assert!(parent.is_none());
        assert!(run(&f, &request).await.is_err());
    }

    #[tokio::test]
    async fn issue_delete_external_is_explicitly_excluded_with_history_and_files_kept() {
        let f = fixture().await;
        sqlx::query("UPDATE workspaces SET container_ownership='external',workspace_kind='direct_folder' WHERE id=?").bind(f.ws.id).execute(&f.pool).await.unwrap();
        let request = prepare(&f).await;
        let result = run(&f, &request).await.unwrap();
        assert_eq!(result["excluded"][0]["reason"], "external");
        assert!(result["workspaces"].as_array().unwrap().is_empty());
        assert!(
            Workspace::find_by_id(&f.pool, f.ws.id)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            Session::find_by_id(&f.pool, f.session.id)
                .await
                .unwrap()
                .is_some()
        );
        assert!(Path::new(f.ws.container_ref.as_ref().unwrap()).exists());
    }

    #[tokio::test]
    async fn issue_delete_busy_protected_shared_and_unknown_ownership_refuse_before_any_deletion() {
        for case in [
            "busy",
            "pinned",
            "owner",
            "usage",
            "outside",
            "shared",
            "integration",
        ] {
            let f = fixture().await;
            match case {
                "busy" => {
                    sqlx::query("INSERT INTO execution_processes(id,session_id,run_reason,status) VALUES(?,?,'devserver','running')").bind(Uuid::new_v4()).bind(f.session.id).execute(&f.pool).await.unwrap();
                }
                "pinned" => {
                    sqlx::query("UPDATE workspaces SET pinned=1 WHERE id=?")
                        .bind(f.ws.id)
                        .execute(&f.pool)
                        .await
                        .unwrap();
                }
                "owner" => {
                    sqlx::query("UPDATE workspaces SET execution_owner=? WHERE id=?")
                        .bind(r#"{"kind":"unknown","run_id":null,"repository_id":null}"#)
                        .bind(f.ws.id)
                        .execute(&f.pool)
                        .await
                        .unwrap();
                }
                "usage" => {
                    sqlx::query("UPDATE workspaces SET usage='execution_only' WHERE id=?")
                        .bind(f.ws.id)
                        .execute(&f.pool)
                        .await
                        .unwrap();
                }
                "outside" => {
                    sqlx::query("UPDATE workspaces SET container_ref=? WHERE id=?")
                        .bind(f.repo.path.to_str().unwrap())
                        .bind(f.ws.id)
                        .execute(&f.pool)
                        .await
                        .unwrap();
                }
                "shared" => {
                    let other = Workspace::create(
                        &f.pool,
                        &CreateWorkspace {
                            branch: "other".into(),
                            name: None,
                        },
                        Uuid::new_v4(),
                    )
                    .await
                    .unwrap();
                    Workspace::update_container_ref(
                        &f.pool,
                        other.id,
                        f.ws.container_ref.as_ref().unwrap(),
                    )
                    .await
                    .unwrap();
                }
                "integration" => {
                    let run = Uuid::new_v4();
                    sqlx::query("INSERT INTO integration_runs(id,request_key,project_id,repository_id,storage_identity,target_ref,status,payload) VALUES(?,?,?,?,'fixture','main','preparing','{}')")
                        .bind(run).bind(run.to_string()).bind(f.project).bind(f.repo.id).execute(&f.pool).await.unwrap();
                    sqlx::query("INSERT INTO integration_reservations VALUES('workspace',?,?)")
                        .bind(db::models::integration::resource_key(f.ws.id))
                        .bind(run)
                        .execute(&f.pool)
                        .await
                        .unwrap();
                }
                _ => unreachable!(),
            }
            let request = prepare(&f).await;
            assert!(run(&f, &request).await.is_err(), "{case}");
            kept(&f).await;
        }
    }

    #[tokio::test]
    async fn issue_delete_target_changes_and_scope_require_reconfirmation() {
        for case in [
            "link_aba",
            "branch",
            "pinned",
            "principal",
            "project",
            "expired",
            "path",
            "repo",
        ] {
            let f = fixture().await;
            let mut request = prepare(&f).await;
            match case {
                "link_aba" => {
                    sqlx::query("DELETE FROM local_workspace_links WHERE workspace_id=?")
                        .bind(f.ws.id)
                        .execute(&f.pool)
                        .await
                        .unwrap();
                    sqlx::query("INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)").bind(f.ws.id).bind(f.project).bind(f.issue).execute(&f.pool).await.unwrap();
                }
                "branch" => {
                    sqlx::query("UPDATE workspaces SET branch='changed' WHERE id=?")
                        .bind(f.ws.id)
                        .execute(&f.pool)
                        .await
                        .unwrap();
                }
                "pinned" => {
                    sqlx::query("UPDATE workspaces SET pinned=1 WHERE id=?")
                        .bind(f.ws.id)
                        .execute(&f.pool)
                        .await
                        .unwrap();
                }
                "path" => {
                    let changed = f
                        .root
                        .path()
                        .join(format!("{}-changed", utils::text::short_uuid(&f.ws.id)));
                    std::fs::create_dir(&changed).unwrap();
                    Workspace::update_container_ref(&f.pool, f.ws.id, changed.to_str().unwrap())
                        .await
                        .unwrap();
                }
                "repo" => {
                    sqlx::query(
                        "UPDATE workspace_repos SET worktree_name='changed' WHERE workspace_id=?",
                    )
                    .bind(f.ws.id)
                    .execute(&f.pool)
                    .await
                    .unwrap();
                }
                "principal" => {
                    CONFIRMATIONS
                        .lock()
                        .await
                        .get_mut(&request.confirmation_token)
                        .unwrap()
                        .principal = "other".into();
                }
                "project" => request.project_id = Uuid::new_v4(),
                "expired" => {
                    CONFIRMATIONS
                        .lock()
                        .await
                        .get_mut(&request.confirmation_token)
                        .unwrap()
                        .expires = Instant::now() - Duration::from_secs(1)
                }
                _ => unreachable!(),
            }
            assert!(run(&f, &request).await.is_err(), "{case}");
            kept(&f).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn issue_delete_rejects_symlink_swap_after_confirmation() {
        let f = fixture().await;
        let request = prepare(&f).await;
        let original = Path::new(f.ws.container_ref.as_ref().unwrap());
        let moved = f.root.path().join("saved-worktree");
        std::fs::rename(original, &moved).unwrap();
        std::os::unix::fs::symlink(&f.repo.path, original).unwrap();
        assert!(run(&f, &request).await.is_err());
        kept(&f).await;
        assert!(f.repo.path.join(".git").is_dir() && moved.exists());
    }

    #[tokio::test]
    async fn issue_delete_late_db_failure_rolls_back_all_without_cleanup() {
        let f = fixture().await;
        let request = prepare(&f).await;
        sqlx::query("CREATE TRIGGER fixture_delete_failure BEFORE DELETE ON local_issues BEGIN SELECT RAISE(ABORT,'fixture refusal'); END").execute(&f.pool).await.unwrap();
        assert!(run(&f, &request).await.is_err());
        kept(&f).await;
        assert!(
            Session::find_by_id(&f.pool, f.session.id)
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn issue_delete_last_workspace_failure_rolls_back_previous_workspace() {
        let f = fixture().await;
        let second = Workspace::create(
            &f.pool,
            &CreateWorkspace {
                branch: "second".into(),
                name: None,
            },
            Uuid::from_u128(u128::MAX),
        )
        .await
        .unwrap();
        let path = f.root.path().join("ffff-second");
        std::fs::create_dir(&path).unwrap();
        Workspace::update_container_ref(&f.pool, second.id, path.to_str().unwrap())
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)",
        )
        .bind(second.id)
        .bind(f.project)
        .bind(f.issue)
        .execute(&f.pool)
        .await
        .unwrap();
        let request = prepare(&f).await;
        sqlx::query("CREATE TRIGGER fixture_last_refusal BEFORE DELETE ON workspaces WHEN OLD.id=x'ffffffffffffffffffffffffffffffff' BEGIN SELECT RAISE(ABORT,'last workspace protected'); END").execute(&f.pool).await.unwrap();
        assert!(run(&f, &request).await.is_err());
        kept(&f).await;
        assert!(
            Workspace::find_by_id(&f.pool, second.id)
                .await
                .unwrap()
                .is_some()
                && path.exists()
        );
    }

    #[tokio::test]
    async fn issue_delete_already_archived_missing_tree_still_deletes_history() {
        let f = fixture().await;
        WorkspaceManager::cleanup_workspace_strict(
            Path::new(f.ws.container_ref.as_ref().unwrap()),
            std::slice::from_ref(&f.repo),
        )
        .await
        .unwrap();
        sqlx::query("UPDATE workspaces SET archived=1,worktree_deleted=1 WHERE id=?")
            .bind(f.ws.id)
            .execute(&f.pool)
            .await
            .unwrap();
        let request = prepare(&f).await;
        let result = run(&f, &request).await.unwrap();
        assert_eq!(result["workspaces"][0]["cleanup_completed"], true);
        assert!(
            Session::find_by_id(&f.pool, f.session.id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(f.repo.path.exists());
    }

    #[tokio::test]
    async fn issue_delete_cleanup_failure_and_same_request_receipt_do_not_repeat() {
        let f = fixture().await;
        let request = prepare(&f).await;
        let id = request.request_id;
        let store = local_operations(&f.pool);
        let input = json!({"issue":f.issue,"request":request});
        let input2 = input.clone();
        let pool = f.pool.clone();
        let issue = f.issue;
        let base = f.root.path().to_owned();
        let project = f.project;
        let result = store
            .submit_and_wait(
                "fixture".into(),
                id,
                project,
                "delete_fixture".into(),
                input,
                json!({}),
                move |_| async move {
                    let v = delete_for_pool(
                        &pool,
                        issue,
                        &request,
                        "fixture",
                        &base,
                        |_| async { Ok(true) },
                        |_| async { vec!["injected cleanup failure".into()] },
                    )
                    .await
                    .unwrap();
                    ("succeeded", v)
                },
            )
            .await
            .unwrap();
        assert_eq!(result.status, "succeeded");
        let value: Value = serde_json::from_str(result.result.as_ref().unwrap()).unwrap();
        assert_eq!(value["issue_deleted"], true);
        assert_eq!(value["workspaces"][0]["cleanup_completed"], false);
        assert!(Path::new(f.ws.container_ref.as_ref().unwrap()).exists());
        let repeated = store
            .submit_and_wait(
                "fixture".into(),
                id,
                project,
                "delete_fixture".into(),
                input2,
                json!({}),
                |_| async { panic!("must not replay deletion") },
            )
            .await
            .unwrap();
        assert_eq!(result.result, repeated.result);
    }
}
