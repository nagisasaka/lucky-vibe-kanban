//! Manual archive protocol shared by the UI and stdio MCP. Preparing never
//! changes Workspace state. A token authorizes one attempt for one exact target.
use std::{
    collections::HashMap,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::LazyLock,
    time::{Duration, Instant},
};

use axum::{Extension, Json, extract::State};
use db::models::{
    repo::Repo,
    repository_state::RepositoryMemoryStore,
    workspace::{ContainerOwnership, Workspace, WorkspaceKind},
    workspace_repo::WorkspaceRepo,
};
use deployment::Deployment;
use serde::{Deserialize, Serialize};
use services::services::container::ContainerService;
use sqlx::{SqliteConnection, SqlitePool};
use tokio::sync::Mutex;
use utils::response::ApiResponse;
use uuid::Uuid;
use workspace_manager::WorkspaceManager;

use crate::{DeploymentImpl, error::ApiError, routes::frontend::check_debug_frontend_dist};

pub const CONFIRMATION: &str = "ワークツリーが削除されます";
pub(crate) const RETRY_CONFIRMATION: &str =
    "アーカイブ済みWorkspaceの残存ワークツリーを物理削除します。";
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ConfirmationScope {
    Local,
    WorkspaceOperation { project: Option<Uuid> },
}
struct Confirmation {
    risk: Risk,
    generation: Option<i64>,
    scope: ConfirmationScope,
    workspace_id: Uuid,
    container_ref: Option<String>,
    branch: String,
    archived: bool,
    worktree_deleted: bool,
    ownership: ContainerOwnership,
    kind: WorkspaceKind,
    retry_root: Option<(u64, u64)>,
    expires: Instant,
}
static CONFIRMATIONS: LazyLock<Mutex<HashMap<Uuid, Confirmation>>> = LazyLock::new(Mutex::default);

#[derive(Serialize)]
pub struct PreparedArchive {
    pub(crate) risk: Risk,
    pub(crate) confirmation_token: Uuid,
    pub(crate) expires_at: chrono::DateTime<chrono::Utc>,
    pub(crate) message: &'static str,
}
#[derive(Deserialize)]
pub struct ConfirmArchive {
    confirmation_token: Uuid,
}
#[derive(Serialize)]
pub struct ArchiveResult {
    pub(crate) worker_retained: bool,
    pub(crate) workspace: Workspace,
    pub(crate) deletion_error: Option<String>,
}

// The same predicate runs before presenting confirmation and under the final
// admission barrier. Persisted unfinished host work also counts as busy after
// its AgentRun ends; usage alone never determines whether work is active.
use db::models::workspace_assignment::{Assignment, Intent};
use services::services::remote_workspace::{placement, store_path, transport};

#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
pub(crate) struct Risk {
    pub(crate) offline: bool,
    uncollected: bool,
}

pub(crate) const RETAINED: &str = "Worker disconnected. Its files remain on the Worker and unsynchronized changes will not be restored.";

pub(crate) async fn risk(
    pool: &SqlitePool,
    conn: &mut SqliteConnection,
    id: Uuid,
) -> Result<Risk, ApiError> {
    let Some(a) = Assignment::find(&mut *conn, id).await? else {
        return Ok(Risk::default());
    };
    if matches!(a.pending, Some(Intent::Move { .. } | Intent::Place { .. })) {
        return Err(ApiError::Conflict("Workspace placement in progress".into()));
    }
    let offline = a.revoked || !transport::online(pool, a.worker_id).await;
    if offline {
        if db::models::integration::workspace_owner(&mut *conn, id)
            .await?
            .is_some()
            || crate::routes::openwiki::preparation::is_active(id)
        {
            return Err(ApiError::Conflict("Workspace in use".into()));
        }
    } else if !matches!(a.pending, Some(Intent::Archive { .. })) {
        a.check_next_run(conn)
            .await
            .map_err(|e| ApiError::Conflict(e.to_string()))?;
    }
    Ok(Risk {
        offline,
        uncollected: a.uncollected(conn).await?,
    })
}

/// Reserve all remote deletions before dispatch, close the transaction before
/// any network I/O, then revalidate each request in the archive transaction.
pub(crate) async fn remove_remote(
    pool: &SqlitePool,
    mut tx: sqlx::Transaction<'static, sqlx::Sqlite>,
    ids: &[Uuid],
    risks: &std::collections::HashMap<Uuid, Risk>,
    deployment: Option<&DeploymentImpl>,
) -> Result<sqlx::Transaction<'static, sqlx::Sqlite>, ApiError> {
    let mut reserved = Vec::new();
    let mut offline = vec![];
    for &id in ids {
        let current = risk(pool, &mut tx, id).await?;
        if risks.get(&id) != Some(&current) {
            return Err(ApiError::Conflict(
                "Archive conditions changed; retry".into(),
            ));
        }
        if let Some(mut a) = Assignment::find(&mut *tx, id).await? {
            if current.offline {
                sqlx::query(
                    "UPDATE workspace_assignments SET revoked=1,pending=NULL WHERE workspace_id=?",
                )
                .bind(id)
                .execute(&mut *tx)
                .await?;
                offline.push(a);
                continue;
            }
            if a.pending.is_none() {
                a.pending = Some(Intent::Archive {
                    request: Uuid::new_v4(),
                });
                sqlx::query("UPDATE workspace_assignments SET pending=? WHERE workspace_id=?")
                    .bind(sqlx::types::Json(a.pending))
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
            reserved.push(a);
        }
    }
    if reserved.is_empty() && offline.is_empty() {
        return Ok(tx);
    }
    tx.commit().await?;
    for a in &offline {
        if let Some(d) = deployment {
            d.agent_run_port()
                .abandon_remote(a.workspace_id, a.generation)
                .await
                .map_err(super::remote::conflict)?;
        }
        delete_store(a).await?;
    }
    for a in &reserved {
        let Some(Intent::Archive { request }) = a.pending else {
            unreachable!()
        };
        let repos = WorkspaceRepo::find_repos_for_workspace(pool, a.workspace_id).await?;
        let scripts = services::services::container::workspace_scripts(
            &repos,
            executors::actions::script::ScriptContext::ArchiveScript,
        );
        if !placement::remove(pool, a, request, false, scripts)
            .await
            .map_err(super::remote::conflict)?
        {
            return Err(ApiError::Conflict("Worker deletion unconfirmed".into()));
        }
        delete_store(a).await?;
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for a in offline {
        check_idle(&mut tx, a.workspace_id).await?;
        if !Assignment::find(&mut *tx, a.workspace_id)
            .await?
            .is_some_and(|current| current.revoked && current.generation == a.generation)
        {
            return Err(ApiError::Conflict("Assignment changed".into()));
        }
    }
    for a in reserved {
        check_idle(&mut tx, a.workspace_id).await?;
        a.finish_archive(&mut tx).await?;
    }
    Ok(tx)
}

async fn delete_store(a: &Assignment) -> Result<(), ApiError> {
    let store = store_path(a);
    if store.try_exists()? {
        tokio::fs::remove_dir_all(store).await?;
    }
    Ok(())
}

/// A reconnect may confirm a completed deletion, never issue a new one.
pub(crate) async fn recover_remote(pool: &SqlitePool, worker: Uuid) -> Result<(), ApiError> {
    let assignments=sqlx::query_as::<_,Assignment>("SELECT * FROM workspace_assignments WHERE worker_id=? AND pending IS NOT NULL AND revoked=0")
        .bind(worker).fetch_all(pool).await?;
    for a in assignments {
        let Some(Intent::Archive { request }) = a.pending else {
            continue;
        };
        if let Err(error) = confirm_removal(pool, &a, request).await {
            tracing::warn!(%error,workspace=%a.workspace_id,"Could not confirm Worker deletion");
        }
    }
    Ok(())
}

async fn confirm_removal(pool: &SqlitePool, a: &Assignment, request: Uuid) -> Result<(), ApiError> {
    if !placement::remove(pool, a, request, true, vec![])
        .await
        .map_err(super::remote::conflict)?
    {
        return Ok(());
    }
    let id = a.workspace_id;
    let _guard = services::services::workspace_lifecycle::lock(id).await;
    if a.check(pool).await.is_err() {
        return Ok(());
    }
    delete_store(a).await?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    check_idle(&mut tx, id).await?;
    let ws = Workspace::find_by_id(&mut *tx, id)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    a.finish_archive(&mut tx).await?;
    archive_checked(&mut tx, &ws).await?;
    let events = db::domain_events::for_workspace(
        pool,
        &mut tx,
        id,
        db::domain_events::Detail::WorkspaceArchived { workspace_id: id },
    )
    .await;
    commit_archive(tx, pool, events).await?;
    Ok(())
}

pub(crate) async fn check_idle(conn: &mut SqliteConnection, id: Uuid) -> Result<(), ApiError> {
    if crate::routes::openwiki::preparation::is_active(id) {
        return Err(ApiError::Conflict(
            "使用中のWorkspaceはarchiveできません。".into(),
        ));
    }
    let busy = services::services::workspace_lifecycle::has_active_writers(conn, id).await?;
    if busy {
        return Err(ApiError::Conflict(
            "使用中のWorkspaceはarchiveできません。".into(),
        ));
    }
    // Read the current owner through the same connection, including inside the
    // final SQLite transaction. Do not use cleanup_allowed: its usage/unknown-
    // owner policy applies to automatic release, not manual archive permission.
    let owner: Option<sqlx::types::Json<db::models::workspace_usage::WorkspaceExecutionOwner>> =
        sqlx::query_scalar("SELECT execution_owner FROM workspaces WHERE id=?")
            .bind(id)
            .fetch_one(&mut *conn)
            .await?;
    if let Some(owner) = owner
        && matches!(
            owner.kind.as_str(),
            db::models::workspace_usage::OPENWIKI_SYNC
        )
        && let Some(repo_id) = owner.repository_id
    {
        let state = RepositoryMemoryStore::state_on(conn, repo_id).await?;
        if let Some(state) = state
            && state.maintenance_workspace_id == Some(id)
            && (state.active_source_commit.is_some()
                || state.active_run_id.is_some()
                || state.file_operation.is_some())
        {
            return Err(ApiError::Conflict(
                "使用中のWorkspaceはarchiveできません。".into(),
            ));
        }
    }
    Ok(())
}

pub async fn prepare(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
) -> Result<Json<ApiResponse<PreparedArchive>>, ApiError> {
    let _lifecycle = services::services::workspace_lifecycle::lock(workspace.id).await;
    if !deployment.container().scripts_settled(workspace.id).await?
        && !risk(
            &deployment.db().pool,
            &mut *deployment.db().pool.acquire().await?,
            workspace.id,
        )
        .await?
        .offline
    {
        return Err(ApiError::Conflict(
            "使用中のWorkspaceはarchiveできません。".into(),
        ));
    }
    let pool = &deployment.db().pool;
    let workspace = Workspace::find_by_id(pool, workspace.id)
        .await?
        .ok_or_else(|| ApiError::BadRequest("Workspace missing".into()))?;
    prepare_for_pool(pool, &workspace)
        .await
        .map(|v| Json(ApiResponse::success(v)))
}

async fn prepare_for_pool(
    pool: &SqlitePool,
    workspace: &Workspace,
) -> Result<PreparedArchive, ApiError> {
    prepare_scoped(pool, workspace, ConfirmationScope::Local).await
}

pub(crate) async fn prepare_scoped(
    pool: &SqlitePool,
    workspace: &Workspace,
    scope: ConfirmationScope,
) -> Result<PreparedArchive, ApiError> {
    let mut connection = pool.acquire().await?;
    check_project(&mut connection, workspace.id, &scope).await?;
    let risk = risk(pool, &mut connection, workspace.id).await?;
    if !risk.offline {
        check_idle(&mut connection, workspace.id).await?;
    }
    let generation = Assignment::find(&mut *connection, workspace.id)
        .await?
        .map(|a| a.generation);
    let retry_root = if workspace.archived {
        let repos = WorkspaceRepo::find_repos_for_workspace(&mut *connection, workspace.id).await?;
        retry_root_identity(&mut connection, workspace, &repos).await?
    } else {
        None
    };
    drop(connection);
    check_debug_frontend_dist(workspace.container_ref.as_deref())?;
    let token = Uuid::new_v4();
    let mut confirmations = CONFIRMATIONS.lock().await;
    confirmations.retain(|_, value| value.expires > Instant::now());
    confirmations.insert(
        token,
        Confirmation {
            risk,
            generation,
            scope,
            workspace_id: workspace.id,
            container_ref: workspace.container_ref.clone(),
            branch: workspace.branch.clone(),
            archived: workspace.archived,
            worktree_deleted: workspace.worktree_deleted,
            ownership: workspace.container_ownership,
            kind: workspace.workspace_kind,
            retry_root,
            expires: Instant::now() + Duration::from_secs(600),
        },
    );
    Ok(PreparedArchive {
        risk,
        confirmation_token: token,
        expires_at: chrono::Utc::now() + chrono::Duration::seconds(600),
        message: if workspace.archived {
            RETRY_CONFIRMATION
        } else {
            CONFIRMATION
        },
    })
}

/// An archived path can have been repurposed since the first attempt. Apply the
/// stronger placement checks only to retries, and bind confirmation to the observed root.
async fn retry_root_identity(
    conn: &mut SqliteConnection,
    workspace: &Workspace,
    repos: &[Repo],
) -> Result<Option<(u64, u64)>, ApiError> {
    use crate::routes::local_remote::issue_delete::{
        checkouts_are_owned, owned_container_path, registered_path_conflict,
    };

    if workspace.worktree_deleted
        || workspace.is_direct_folder()
        || !workspace.can_delete_container_path()
    {
        return Err(ApiError::Conflict("Workspace is already archived".into()));
    }
    let base = worktree_manager::WorktreeManager::get_worktree_base_dir_read_only()?;
    let target = owned_container_path(workspace, repos, &base)
        .filter(|physical| {
            // Workspace creation may have saved the configured base through an alias.
            let recorded = workspace.container_ref.as_deref().map(Path::new);
            recorded == Some(physical.as_path())
                || recorded.and_then(Path::parent) == Some(base.as_path())
        })
        .ok_or_else(|| ApiError::Conflict("Cannot verify the archived Workspace path".into()))?;
    if registered_path_conflict(conn, workspace.id, &target)
        .await?
        .is_some()
    {
        return Err(ApiError::Conflict(
            "Workspace path is referenced elsewhere".into(),
        ));
    }
    match std::fs::symlink_metadata(&target) {
        Ok(meta) if meta.is_dir() && checkouts_are_owned(workspace, repos, &target) => {
            Ok(Some((meta.dev(), meta.ino())))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => Err(ApiError::Conflict(
            "Cannot verify the archived Workspace path".into(),
        )),
    }
}

pub async fn confirm(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<ConfirmArchive>,
) -> Result<Json<ApiResponse<ArchiveResult>>, ApiError> {
    // Finish an admitted deletion even if the browser disconnects.
    let pool = deployment.db().pool.clone();
    let result = tokio::spawn(async move {
        let _admission = services::services::integration_admission::MUTATIONS
            .lock()
            .await;
        archive_scoped_observed(
            &pool,
            workspace.id,
            request.confirmation_token,
            ConfirmationScope::Local,
            None,
            Some(&deployment),
            || async { Ok(deployment.container().scripts_settled(workspace.id).await?) },
        )
        .await
        .map_err(|failure| failure.source)
    })
    .await
    .map_err(|error| ApiError::Io(std::io::Error::other(error.to_string())))??;
    Ok(Json(ApiResponse::success(result)))
}

#[cfg(test)]
async fn archive_for_pool<F, Fut>(
    pool: &SqlitePool,
    id: Uuid,
    token: Uuid,
    settled: F,
) -> Result<ArchiveResult, ApiError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<bool, ApiError>>,
{
    archive_scoped(pool, id, token, ConfirmationScope::Local, settled).await
}

#[cfg(test)]
pub(crate) async fn archive_scoped<F, Fut>(
    pool: &SqlitePool,
    id: Uuid,
    token: Uuid,
    scope: ConfirmationScope,
    settled: F,
) -> Result<ArchiveResult, ApiError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<bool, ApiError>>,
{
    archive_scoped_observed(pool, id, token, scope, None, None, settled)
        .await
        .map_err(|failure| failure.source)
}

#[derive(Debug)]
pub(crate) struct ArchiveFailure {
    source: ApiError,
    pub(crate) diagnostic: utils::mcp_error::Diagnostic,
    pub(crate) physical_deletion_may_have_occurred: bool,
    pub(crate) archive_commit_confirmed: bool,
}
impl From<ApiError> for ArchiveFailure {
    fn from(source: ApiError) -> Self {
        Self {
            diagnostic: archive_rejection(&source),
            source,
            physical_deletion_may_have_occurred: false,
            archive_commit_confirmed: false,
        }
    }
}
impl From<sqlx::Error> for ArchiveFailure {
    fn from(error: sqlx::Error) -> Self {
        ApiError::from(error).into()
    }
}
impl ArchiveFailure {
    fn unknown(
        source: ApiError,
        physical_deletion_may_have_occurred: bool,
        archive_commit_confirmed: bool,
    ) -> Self {
        Self {
            source,
            physical_deletion_may_have_occurred,
            archive_commit_confirmed,
            diagnostic: utils::mcp_error::Diagnostic::new(
                utils::mcp_error::Category::OutcomeUnknown,
                utils::mcp_error::Outcome::Unknown,
            ),
        }
    }
}
pub(crate) fn archive_rejection(error: &ApiError) -> utils::mcp_error::Diagnostic {
    use utils::mcp_error::{Category, Diagnostic, Outcome};
    let category = match error {
        ApiError::Conflict(_) => Category::Conflict,
        ApiError::BadRequest(_) => Category::Validation,
        ApiError::Unauthorized | ApiError::Forbidden(_) => Category::Permission,
        ApiError::Database(error) => crate::remote_mcp::database_category(error),
        _ => Category::Internal,
    };
    Diagnostic::new(category, Outcome::Failed)
}

pub(crate) async fn archive_scoped_observed<F, Fut>(
    pool: &SqlitePool,
    id: Uuid,
    token: impl Into<Option<Uuid>>,
    scope: ConfirmationScope,
    operation: Option<(&crate::remote_mcp::operations::Operations, Uuid)>,
    deployment: Option<&DeploymentImpl>,
    settled: F,
) -> Result<ArchiveResult, ArchiveFailure>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<bool, ApiError>>,
{
    // Initial creation holds the linked Issue guard through first-run admission.
    // Join it before the Workspace guard, so archive cannot race that admission.
    let issue_id: Option<Uuid> =
        sqlx::query_scalar("SELECT issue_id FROM local_workspace_links WHERE workspace_id=?")
            .bind(id)
            .fetch_optional(pool)
            .await?;
    let _issue = if let Some(issue) = issue_id {
        Some(crate::routes::local_remote::issue_archive::lock_issue(issue).await)
    } else {
        None
    };
    let _lifecycle = services::services::workspace_lifecycle::lock(id).await;
    let confirmation = if let Some(token) = token.into() {
        let mut confirmations = CONFIRMATIONS.lock().await;
        if !confirmations.get(&token).is_some_and(|value| {
            value.workspace_id == id && value.scope == scope && value.expires > Instant::now()
        }) {
            return Err(ApiError::Conflict(
                "Archive confirmation expired, used or belongs to another caller/target".into(),
            )
            .into());
        }
        Some(
            confirmations
                .remove(&token)
                .expect("validated confirmation"),
        )
    } else {
        None
    };
    let settled = settled().await?;
    let risk = risk(pool, &mut *pool.acquire().await?, id).await?;
    if !risk.offline && !settled {
        return Err(ApiError::Conflict("使用中のWorkspaceはarchiveできません。".into()).into());
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    check_project(&mut tx, id, &scope).await?;
    let workspace = Workspace::find_by_id(&mut *tx, id)
        .await?
        .ok_or_else(|| ApiError::BadRequest("Workspace missing".into()))?;
    if let Some(confirmation) = &confirmation
        && (confirmation.risk != risk
            || confirmation.generation
                != Assignment::find(&mut *tx, id).await?.map(|a| a.generation)
            || workspace.archived != confirmation.archived
            || workspace.worktree_deleted != confirmation.worktree_deleted
            || workspace.container_ownership != confirmation.ownership
            || workspace.workspace_kind != confirmation.kind
            || workspace.container_ref != confirmation.container_ref
            || workspace.branch != confirmation.branch)
    {
        return Err(ApiError::Conflict("Workspace changed; confirm again".into()).into());
    }
    if !risk.offline {
        check_idle(&mut tx, id).await?;
    }
    let repos = WorkspaceRepo::find_repos_for_workspace(&mut *tx, id).await?;
    if workspace.archived {
        let root = retry_root_identity(&mut tx, &workspace, &repos).await?;
        if confirmation.as_ref().is_some_and(|c| c.retry_root != root) {
            return Err(ApiError::Conflict("Workspace changed; confirm again".into()).into());
        }
    }
    check_debug_frontend_dist(workspace.container_ref.as_deref())?;
    let mut tx = remove_remote(
        pool,
        tx,
        &[id],
        &std::collections::HashMap::from([(id, risk)]),
        deployment,
    )
    .await?;
    check_project(&mut tx, id, &scope).await?;
    archive_checked(&mut tx, &workspace).await?;
    if let Some((store, operation)) = operation {
        store.archive_in(&mut tx, operation, &[id]).await?;
    }
    let events = if workspace.archived {
        vec![]
    } else {
        db::domain_events::for_workspace(
            pool,
            &mut tx,
            id,
            db::domain_events::Detail::WorkspaceArchived { workspace_id: id },
        )
        .await
    };
    commit_archive(tx, pool, events).await.map_err(|error| {
        if db::commit_definitely_rejected(&error) {
            ArchiveFailure::from(ApiError::from(error))
        } else {
            ArchiveFailure::unknown(ApiError::from(error), false, false)
        }
    })?;
    let physical_effects_possible =
        workspace.can_delete_container_path() && workspace.container_ref.is_some();
    let deletion_error = cleanup_archived(pool, &workspace, &repos)
        .await
        .map_err(|error| ArchiveFailure::unknown(error.into(), true, true))?;
    Ok(ArchiveResult {
        worker_retained: risk.offline,
        workspace: Workspace::find_by_id(pool, id)
            .await
            .map_err(|error| {
                ArchiveFailure::unknown(error.into(), physical_effects_possible, true)
            })?
            .ok_or_else(|| {
                ArchiveFailure::unknown(
                    ApiError::BadRequest("Workspace missing".into()),
                    physical_effects_possible,
                    true,
                )
            })?,
        deletion_error,
    })
}

/// Called after admission for the whole set. A confirmed retry is already
/// archived and unverified. A managed Workspace without a path has no cleanup.
pub(crate) async fn archive_checked(
    conn: &mut SqliteConnection,
    workspace: &Workspace,
) -> sqlx::Result<()> {
    if !workspace.archived {
        let deleted = if workspace.can_delete_container_path() {
            workspace.container_ref.is_none()
        } else {
            workspace.worktree_deleted
        };
        sqlx::query_scalar::<_, Uuid>("UPDATE workspaces SET archived=1, worktree_deleted=?, updated_at=datetime('now','subsec') WHERE id=? AND archived=0 RETURNING id")
            .bind(deleted)
            .bind(workspace.id)
            .fetch_one(conn)
            .await?;
    }
    Ok(())
}

pub(crate) async fn commit_archive(
    tx: sqlx::Transaction<'static, sqlx::Sqlite>,
    pool: &SqlitePool,
    events: Vec<db::domain_events::Event>,
) -> sqlx::Result<()> {
    db::ui_changes::commit(tx, pool, db::ui_changes::UiChange::Workspaces).await?;
    #[cfg(test)]
    tests::checkpoint(tests::Phase::LogicalCommit)?;
    db::domain_events::publish(pool, events);
    Ok(())
}

/// Caller still holds admission and lifecycle guards, but no DB connection.
/// A cleanup warning leaves the committed false flag intact. A DB error
/// after cleanup must stop the batch, even if the write may have committed.
pub(crate) async fn cleanup_archived(
    pool: &SqlitePool,
    workspace: &Workspace,
    repos: &[Repo],
) -> sqlx::Result<Option<String>> {
    let Some(path) = workspace
        .container_ref
        .as_deref()
        .filter(|_| workspace.can_delete_container_path())
    else {
        return Ok(None);
    };
    let id = workspace.id;
    if let Err(error) = WorkspaceManager::cleanup_workspace_strict(Path::new(path), repos).await {
        tracing::warn!(workspace_id = %id, path, %error, "Workspace physical deletion failed");
        return Ok(Some(
            "ワークツリーの物理削除に失敗しました。対象の状態を確認してください。".to_owned(),
        ));
    }
    #[cfg(test)]
    tests::checkpoint(tests::Phase::Removed(id))?;
    let mut tx = pool.begin().await?;
    sqlx::query_scalar::<_, Uuid>(
        "UPDATE workspaces SET worktree_deleted=1, updated_at=datetime('now','subsec')
        WHERE id=? AND archived=1 AND worktree_deleted=0 AND container_ref=? RETURNING id",
    )
    .bind(id)
    .bind(path)
    .fetch_one(&mut *tx)
    .await?;
    db::ui_changes::commit(tx, pool, db::ui_changes::UiChange::Workspaces).await?;
    #[cfg(test)]
    tests::checkpoint(tests::Phase::ResultCommit(id))?;
    Ok(None)
}

async fn check_project(
    conn: &mut SqliteConnection,
    id: Uuid,
    scope: &ConfirmationScope,
) -> Result<(), ApiError> {
    if let ConfirmationScope::WorkspaceOperation { project } = scope {
        let owners:Vec<Uuid>=sqlx::query_scalar("SELECT project_id FROM local_workspace_links WHERE workspace_id=?1 UNION SELECT project_id FROM integration_runs WHERE workspace_id=?1")
            .bind(id).fetch_all(&mut *conn).await?;
        if owners.as_slice() != project.as_slice() {
            return Err(ApiError::Conflict("Workspace membership changed".into()));
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;

    use db::models::{
        repo::Repo,
        session::{CreateSession, Session},
        workspace::CreateWorkspace,
        workspace_repo::CreateWorkspaceRepo,
    };

    use super::*;

    #[derive(Clone, Copy, PartialEq)]
    pub(crate) enum Phase {
        LogicalCommit,
        Removed(Uuid),
        ResultCommit(Uuid),
    }

    tokio::task_local! {
        pub(crate) static INTERRUPT: Phase;
    }

    pub(super) fn checkpoint(phase: Phase) -> sqlx::Result<()> {
        if INTERRUPT.try_with(|stop| *stop == phase).unwrap_or(false) {
            return Err(sqlx::Error::Protocol(
                "Injected loss of acknowledgement".into(),
            ));
        }
        Ok(())
    }

    fn git(path: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    pub(crate) type Fixture = (tempfile::TempDir, SqlitePool, Workspace, Repo, Session);

    pub(crate) async fn fixture() -> Fixture {
        fixture_in(None).await
    }

    // Retry uses the configured instance's real managed base. Isolate the
    // process-wide instance selection without changing other parallel tests.
    pub(crate) fn in_retry_test_instance() -> bool {
        let thread = std::thread::current();
        let test = thread.name().unwrap();
        const CHILD: &str = "LVK_ARCHIVE_TEST_CHILD";
        if std::env::var(CHILD).as_deref() == Ok(test) {
            return true;
        }
        let isolated = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env(CHILD, test)
            .env("LVK_INSTANCE_DIR", isolated.path().canonicalize().unwrap())
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        false
    }

    pub(crate) fn retry_base() -> std::path::PathBuf {
        let base = worktree_manager::WorktreeManager::get_worktree_base_dir_read_only().unwrap();
        std::fs::create_dir_all(&base).unwrap();
        base
    }

    pub(crate) async fn fixture_in(base: Option<&Path>) -> Fixture {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
        fixture_on(pool, base).await
    }

    pub(crate) async fn fixture_on(pool: SqlitePool, base: Option<&Path>) -> Fixture {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("repo");
        std::fs::create_dir(&source).unwrap();
        git(&source, &["init", "-b", "main"]);
        git(
            &source,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "--allow-empty",
                "-m",
                "initial",
            ],
        );
        let repo = Repo::find_or_create(&pool, &source, "Archive fixture")
            .await
            .unwrap();
        let workspace = Workspace::create(
            &pool,
            &CreateWorkspace {
                branch: "archive-fixture".into(),
                name: Some("fixture".into()),
            },
            Uuid::new_v4(),
        )
        .await
        .unwrap();
        WorkspaceRepo::create_many(
            &pool,
            workspace.id,
            &[CreateWorkspaceRepo {
                repo_id: repo.id,
                target_branch: "main".into(),
            }],
        )
        .await
        .unwrap();
        let worktree = match base {
            Some(base) => base.join(format!(
                "{}-archive",
                utils::text::short_uuid(&workspace.id)
            )),
            None => root.path().join("workspace"),
        };
        std::fs::create_dir(&worktree).unwrap();
        git(
            &source,
            &[
                "worktree",
                "add",
                "-b",
                "archive-fixture",
                worktree.join(&repo.name).to_str().unwrap(),
            ],
        );
        Workspace::update_container_ref(&pool, workspace.id, worktree.to_str().unwrap())
            .await
            .unwrap();
        let session = Session::create(
            &pool,
            &CreateSession {
                executor: None,
                name: Some("retained conversation".into()),
            },
            Uuid::new_v4(),
            workspace.id,
        )
        .await
        .unwrap();
        let workspace = Workspace::find_by_id(&pool, workspace.id)
            .await
            .unwrap()
            .unwrap();
        (root, pool, workspace, repo, session)
    }

    async fn busy(pool: &SqlitePool, session: &Session, reason: &str) {
        sqlx::query("INSERT INTO execution_processes(id,session_id,run_reason,status) VALUES(?,?,?,'running')")
            .bind(Uuid::new_v4()).bind(session.id).bind(reason).execute(pool).await.unwrap();
    }

    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn manual_archive_allows_unregistered_process_with_workspace_cwd() {
        struct FixtureChild(std::process::Child);
        impl Drop for FixtureChild {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let (_root, pool, ws, _repo, _session) = fixture().await;
        let worktree = Path::new(ws.container_ref.as_ref().unwrap());
        let mut child = FixtureChild(
            std::process::Command::new("/bin/sleep")
                .arg("60")
                .current_dir(worktree)
                .spawn()
                .unwrap(),
        );
        let prepared = prepare_for_pool(&pool, &ws).await.unwrap();
        let result = archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
            Ok(true)
        })
        .await
        .unwrap();
        assert!(result.workspace.archived && result.workspace.worktree_deleted);
        assert!(!worktree.exists());
        assert!(child.0.try_wait().unwrap().is_none());
    }

    #[tokio::test]
    async fn manual_archive_rejects_host_preparation_wait_and_prevents_late_start() {
        let (_root, pool, ws, _repo, _session) = fixture().await;
        let prepared = prepare_for_pool(&pool, &ws).await.unwrap();
        // Simulate an installer lock wait: the actual host preparation guard is
        // held, but no Agent/process/Workflow or durable run exists yet.
        let preparation = crate::routes::openwiki::preparation::begin(&pool, ws.id)
            .await
            .unwrap();
        let refusal = tokio::time::timeout(Duration::from_secs(1), prepare_for_pool(&pool, &ws))
            .await
            .unwrap();
        assert!(matches!(refusal, Err(ApiError::Conflict(_))));
        assert!(matches!(
            archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
                Ok(true)
            })
            .await,
            Err(ApiError::Conflict(_))
        ));
        assert!(
            !Workspace::find_by_id(&pool, ws.id)
                .await
                .unwrap()
                .unwrap()
                .archived
        );
        assert!(Path::new(ws.container_ref.as_ref().unwrap()).exists());
        drop(preparation);
        assert!(!crate::routes::openwiki::preparation::is_active(ws.id));
        // Cancellation drops the future's guard, just as normal completion or
        // a preparation error does; no permanent usage-based refusal remains.
        let started = std::sync::Arc::new(tokio::sync::Notify::new());
        let task = tokio::spawn({
            let pool = pool.clone();
            let started = started.clone();
            async move {
                let _preparation = crate::routes::openwiki::preparation::begin(&pool, ws.id)
                    .await
                    .unwrap();
                started.notify_one();
                std::future::pending::<()>().await;
            }
        });
        started.notified().await;
        assert!(prepare_for_pool(&pool, &ws).await.is_err());
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        let prepared = prepare_for_pool(&pool, &ws).await.unwrap();
        let result = archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
            Ok(true)
        })
        .await
        .unwrap();
        assert!(result.workspace.archived && result.workspace.worktree_deleted);
        // Archive wins admission first: host preparation cannot resume it.
        assert!(
            crate::routes::openwiki::preparation::begin(&pool, ws.id)
                .await
                .is_err()
        );
        assert!(!Path::new(ws.container_ref.as_ref().unwrap()).exists());
    }

    #[tokio::test]
    async fn manual_archive_rechecks_unfinished_host_maintenance_without_active_agent() {
        use utils::repository_memory::RepositoryMemoryState;

        for (kind, files) in [("openwiki_sync", false), ("openwiki_sync", true)] {
            let (root, pool, ws, repo, _session) = fixture().await;
            let persistent = root.path().join("isolated-memory");
            std::fs::create_dir(&persistent).unwrap();
            let store = RepositoryMemoryStore::with_artifacts(
                &pool,
                repo.id,
                utils::repository_memory::RepositoryMemoryStore::at_artifacts(&persistent).unwrap(),
            );
            let owner = db::models::workspace_usage::WorkspaceExecutionOwner::new(
                kind,
                repo.id,
                Some(Uuid::new_v4()),
            );
            sqlx::query(
                "UPDATE workspaces SET usage='execution_only',execution_owner=? WHERE id=?",
            )
            .bind(sqlx::types::Json(owner))
            .bind(ws.id)
            .execute(&pool)
            .await
            .unwrap();
            let mut state = RepositoryMemoryState::default();
            store.save_state(&state).await.unwrap();
            check_idle(&mut pool.acquire().await.unwrap(), ws.id)
                .await
                .unwrap();
            state.maintenance_workspace_id = Some(ws.id);
            if files {
                state.file_operation =
                    Some(utils::repository_memory::RepositoryWikiFileOperation {
                        id: Uuid::new_v4(),
                        workspace_id: ws.id,
                        source: "a".repeat(40),
                        branch: "main".into(),
                        paths: vec!["openwiki/index.md".into()],
                        delete: true,
                    });
            } else {
                state.active_run_id = Some(Uuid::new_v4());
            }
            store.save_state(&state).await.unwrap();
            // No live Agent/process exists. Host finalization alone must reject
            // both a fresh prepare and a recheck after an earlier idle result.
            assert!(matches!(
                check_idle(&mut pool.acquire().await.unwrap(), ws.id).await,
                Err(ApiError::Conflict(_))
            ));
            let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
            assert!(matches!(
                check_idle(&mut tx, ws.id).await,
                Err(ApiError::Conflict(_))
            ));
            tx.rollback().await.unwrap();
            assert!(
                !Workspace::find_by_id(&pool, ws.id)
                    .await
                    .unwrap()
                    .unwrap()
                    .archived
            );
            assert!(Path::new(ws.container_ref.as_ref().unwrap()).exists());
            // An unrelated maintenance workspace does not block this one.
            state.maintenance_workspace_id = Some(Uuid::new_v4());
            store.save_state(&state).await.unwrap();
            check_idle(&mut pool.acquire().await.unwrap(), ws.id)
                .await
                .unwrap();
            // Historical attribution and execution-only usage are not busy.
            state.maintenance_workspace_id = Some(ws.id);
            state.active_run_id = None;

            state.file_operation = None;
            store.save_state(&state).await.unwrap();
            check_idle(&mut pool.acquire().await.unwrap(), ws.id)
                .await
                .unwrap();
            // A damaged known ownership record cannot authorize deletion.
            sqlx::query(
                "UPDATE repository_wiki_state SET payload='\"invalid\"' WHERE repository_id=?",
            )
            .bind(repo.id)
            .execute(&pool)
            .await
            .unwrap();
            assert!(matches!(
                check_idle(&mut pool.acquire().await.unwrap(), ws.id).await,
                Err(ApiError::Io(_))
            ));
        }
    }

    #[tokio::test]
    async fn manual_archive_completed_execution_only_before_and_after_release() {
        for usage in ["execution_only", "interactive"] {
            let (_root, pool, ws, _repo, session) = fixture().await;
            // A completed preparation result, with no active Integration run.
            // Use the real release function for the after-release variant.
            let owner = serde_json::json!({
                "kind": "integration", "run_id": null, "repository_id": null,
                "result": { "status": "succeeded", "completed_at": chrono::Utc::now(),
                    "error": null, "wiki_commit": null, "no_op": false }
            });
            sqlx::query(
                "UPDATE workspaces SET usage='execution_only',execution_owner=? WHERE id=?",
            )
            .bind(owner.to_string())
            .bind(ws.id)
            .execute(&pool)
            .await
            .unwrap();
            let ws = Workspace::find_by_id(&pool, ws.id).await.unwrap().unwrap();
            busy(&pool, &session, "devserver").await;
            assert!(prepare_for_pool(&pool, &ws).await.is_err());
            sqlx::query("UPDATE execution_processes SET status='completed'")
                .execute(&pool)
                .await
                .unwrap();
            if usage == "interactive" {
                services::services::workspace_usage::release_completed(&pool)
                    .await
                    .unwrap();
            }
            let ws = Workspace::find_by_id(&pool, ws.id).await.unwrap().unwrap();
            assert_eq!(ws.is_execution_only(), usage == "execution_only");
            let prepared = prepare_for_pool(&pool, &ws).await.unwrap();
            let result = archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
                Ok(true)
            })
            .await
            .unwrap();
            assert!(result.workspace.archived && result.workspace.worktree_deleted);
            assert_eq!(
                result.workspace.usage, ws.usage,
                "archive must not grant reuse permissions"
            );
        }
    }

    #[tokio::test]
    async fn manual_archive_success_cancel_single_confirmation_and_retained_history_branch() {
        let (_root, pool, ws, repo, session) = fixture().await;
        let tree = Path::new(ws.container_ref.as_ref().unwrap()).join(&repo.name);
        std::fs::write(tree.join("retained.txt"), "committed work\n").unwrap();
        git(&tree, &["add", "."]);
        git(
            &tree,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-m",
                "retained work",
            ],
        );
        let prepared = prepare_for_pool(&pool, &ws).await.unwrap();
        assert_eq!(prepared.message, "ワークツリーが削除されます");
        // Preparing/cancelling has no data or filesystem effect.
        assert!(
            !Workspace::find_by_id(&pool, ws.id)
                .await
                .unwrap()
                .unwrap()
                .archived
        );
        assert!(Path::new(ws.container_ref.as_ref().unwrap()).exists());
        let result = archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
            Ok(true)
        })
        .await
        .unwrap();
        assert!(result.workspace.archived && result.workspace.worktree_deleted);
        assert!(result.deletion_error.is_none());
        assert!(!Path::new(ws.container_ref.as_ref().unwrap()).exists());
        assert!(
            Session::find_by_id(&pool, session.id)
                .await
                .unwrap()
                .is_some()
        );
        git(
            &repo.path,
            &["show-ref", "--verify", "refs/heads/archive-fixture"],
        );
        let git_service = git::GitService::new();
        let base = git_service
            .get_base_commit(&repo.path, &ws.branch, "main")
            .unwrap();
        let diffs = git_service
            .get_branch_diffs(&repo.path, &base, &ws.branch)
            .unwrap();
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].new_content.as_deref(), Some("committed work\n"));

        assert!(
            archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
                Ok(true)
            })
            .await
            .is_err()
        );
        assert!(services::services::workspace_usage::inspection_root(&result.workspace).is_err());
        assert!(!Path::new(ws.container_ref.as_ref().unwrap()).exists());
        WorkspaceManager::ensure_workspace_exists(
            Path::new(ws.container_ref.as_ref().unwrap()),
            &[workspace_manager::RepoWorkspaceInput::new(
                repo,
                "main".into(),
            )],
            &ws.branch,
        )
        .await
        .unwrap();
        assert!(Path::new(ws.container_ref.as_ref().unwrap()).is_dir());
    }

    #[tokio::test]
    async fn manual_archive_rejects_busy_before_confirmation_and_after_confirmation() {
        for reason in ["devserver", "setupscript"] {
            let (_root, pool, ws, _repo, session) = fixture().await;
            let prepared = prepare_for_pool(&pool, &ws).await.unwrap();
            busy(&pool, &session, reason).await;
            assert!(matches!(
                prepare_for_pool(&pool, &ws).await,
                Err(ApiError::Conflict(_))
            ));
            assert!(matches!(
                archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
                    Ok(true)
                })
                .await,
                Err(ApiError::Conflict(_))
            ));
            assert!(
                !Workspace::find_by_id(&pool, ws.id)
                    .await
                    .unwrap()
                    .unwrap()
                    .archived
            );
            assert!(Path::new(ws.container_ref.as_ref().unwrap()).exists());
        }
    }

    #[tokio::test]
    async fn manual_archive_failure_commits_archived_but_not_deleted() {
        let (root, pool, ws, _repo, _session) = fixture().await;
        // A file as container root yields a real OS NotADirectory failure, even
        // when tests run as root. Only this test-owned path is ever targeted.
        let invalid = root.path().join("not-a-directory");
        std::fs::write(&invalid, "retain").unwrap();
        Workspace::update_container_ref(&pool, ws.id, invalid.to_str().unwrap())
            .await
            .unwrap();
        // A stale successful-deletion flag must not hide this new failure.
        sqlx::query("UPDATE workspaces SET worktree_deleted=1 WHERE id=?")
            .bind(ws.id)
            .execute(&pool)
            .await
            .unwrap();
        let ws = Workspace::find_by_id(&pool, ws.id).await.unwrap().unwrap();
        let prepared = prepare_for_pool(&pool, &ws).await.unwrap();
        let result = archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
            Ok(true)
        })
        .await
        .unwrap();
        assert!(result.workspace.archived);
        assert!(!result.workspace.worktree_deleted);
        let message = result.deletion_error.unwrap();
        assert_eq!(
            message,
            "ワークツリーの物理削除に失敗しました。対象の状態を確認してください。"
        );
        assert!(!message.contains(invalid.to_string_lossy().as_ref()));
        assert!(invalid.exists());
    }

    #[tokio::test]
    async fn manual_archive_token_is_bound_to_target_and_archive_state() {
        let (_root, pool, ws, _repo, _session) = fixture().await;
        let prepared = prepare_for_pool(&pool, &ws).await.unwrap();
        assert!(
            archive_for_pool(
                &pool,
                Uuid::new_v4(),
                prepared.confirmation_token,
                || async { Ok(true) }
            )
            .await
            .is_err()
        );
        Workspace::set_archived(&pool, ws.id, true).await.unwrap();
        let archived = Workspace::find_by_id(&pool, ws.id).await.unwrap().unwrap();
        assert!(
            archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
                Ok(true)
            })
            .await
            .is_err()
        );
        // This legacy fixture is outside the configured managed base.
        assert!(prepare_for_pool(&pool, &archived).await.is_err());
        assert!(Path::new(ws.container_ref.as_ref().unwrap()).exists());
        assert!(!archived.worktree_deleted);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn manual_archive_retries_old_bundle_after_operator_correction() {
        use std::{
            fs,
            os::unix::fs::{PermissionsExt, symlink},
        };

        use tracing::instrument::WithSubscriber;

        // A privileged process bypasses the directory write-bit check.
        if unsafe { libc::geteuid() } == 0 || !in_retry_test_instance() {
            return;
        }
        let (root, pool, ws, repo, session) = fixture_in(Some(&retry_base())).await;
        let path = Path::new(ws.container_ref.as_ref().unwrap());
        let bundle = path.join(".lvk/local/frontend");
        fs::create_dir_all(&bundle).unwrap();
        let retained = root.path().join("retained");
        fs::write(&retained, "keep").unwrap();
        fs::set_permissions(&retained, fs::Permissions::from_mode(0o400)).unwrap();
        fs::hard_link(&retained, bundle.join("chunk.js")).unwrap();
        symlink(&retained, bundle.join("external-link")).unwrap();
        fs::create_dir(path.join(".lvk/shared")).unwrap();
        symlink(root.path(), path.join(".lvk/shared/persistent")).unwrap();
        fs::set_permissions(&bundle, fs::Permissions::from_mode(0o500)).unwrap();

        let prepared = prepare_for_pool(&pool, &ws).await.unwrap();
        let logfile = root.path().join("archive.log");
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(fs::File::create(&logfile).unwrap()))
            .finish();
        let failed = archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
            Ok(true)
        })
        .with_subscriber(subscriber)
        .await
        .unwrap();
        assert!(failed.workspace.archived && !failed.workspace.worktree_deleted);
        assert!(failed.deletion_error.is_some());
        assert!(!repo.worktree_dir(path).exists());
        assert_eq!(
            fs::metadata(&bundle).unwrap().permissions().mode() & 0o777,
            0o500
        );
        let log = fs::read_to_string(logfile).unwrap();
        for field in [
            ws.id.to_string().as_str(),
            path.to_str().unwrap(),
            "Workspace directory removal",
            "os error 13",
        ] {
            assert!(log.contains(field), "Missing {field}: {log}");
        }

        let prepared = prepare_for_pool(&pool, &failed.workspace).await.unwrap();
        assert_eq!(prepared.message, RETRY_CONFIRMATION);
        busy(&pool, &session, "devserver").await;
        assert!(prepare_for_pool(&pool, &failed.workspace).await.is_err());
        assert!(
            archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
                Ok(true)
            })
            .await
            .is_err()
        );
        sqlx::query("UPDATE execution_processes SET status='completed'")
            .execute(&pool)
            .await
            .unwrap();

        let prepared = prepare_for_pool(&pool, &failed.workspace).await.unwrap();
        let still_failed = archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
            Ok(true)
        })
        .await
        .unwrap();
        assert!(still_failed.workspace.archived && !still_failed.workspace.worktree_deleted);
        assert!(still_failed.deletion_error.is_some());
        assert_eq!(
            still_failed.workspace.updated_at,
            failed.workspace.updated_at
        );

        // The operator fixes only the directory on the isolated fixture.
        fs::set_permissions(&bundle, fs::Permissions::from_mode(0o700)).unwrap();
        let prepared = prepare_for_pool(&pool, &failed.workspace).await.unwrap();
        let result = archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
            Ok(true)
        })
        .await
        .unwrap();
        assert!(result.workspace.archived && result.workspace.worktree_deleted);
        assert!(result.deletion_error.is_none());
        assert!(!path.exists());
        assert_eq!(fs::read_to_string(&retained).unwrap(), "keep");
        assert_eq!(
            fs::metadata(retained).unwrap().permissions().mode() & 0o777,
            0o400
        );
        git(
            &repo.path,
            &["show-ref", "--verify", "refs/heads/archive-fixture"],
        );
        assert!(
            Session::find_by_id(&pool, session.id)
                .await
                .unwrap()
                .is_some()
        );
        assert!(prepare_for_pool(&pool, &result.workspace).await.is_err());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn manual_archive_checkout_residue_requires_git_ownership_after_correction() {
        use std::{fs, os::unix::fs::PermissionsExt};

        if unsafe { libc::geteuid() } == 0 || !in_retry_test_instance() {
            return;
        }
        let (_root, pool, ws, repo, _session) = fixture_in(Some(&retry_base())).await;
        let path = Path::new(ws.container_ref.as_ref().unwrap());
        let checkout = repo.worktree_dir(path);
        let bundle = checkout.join("old-bundle");
        fs::create_dir(&bundle).unwrap();
        let asset = bundle.join("chunk.js");
        fs::write(&asset, "retained").unwrap();
        fs::set_permissions(&asset, fs::Permissions::from_mode(0o400)).unwrap();
        fs::set_permissions(&bundle, fs::Permissions::from_mode(0o500)).unwrap();

        let prepared = prepare_for_pool(&pool, &ws).await.unwrap();
        let failed = archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
            Ok(true)
        })
        .await
        .unwrap();
        assert!(failed.workspace.archived && !failed.workspace.worktree_deleted);
        assert!(failed.deletion_error.is_some());
        fs::set_permissions(&bundle, fs::Permissions::from_mode(0o700)).unwrap();
        let retry = prepare_for_pool(&pool, &failed.workspace).await;
        // Git can dismantle registration before returning a directory removal error.
        if git2::Repository::open(&checkout).is_ok_and(|r| r.is_worktree()) {
            let result =
                archive_for_pool(&pool, ws.id, retry.unwrap().confirmation_token, || async {
                    Ok(true)
                })
                .await
                .unwrap();
            assert!(result.workspace.worktree_deleted && !path.exists());
            assert!(result.deletion_error.is_none());
        } else {
            assert!(retry.is_err());
            assert_eq!(fs::read(asset).unwrap(), b"retained");
            let stored = Workspace::find_by_id(&pool, ws.id).await.unwrap().unwrap();
            assert!(stored.archived && !stored.worktree_deleted);
        }
    }

    #[tokio::test]
    async fn managed_archive_paths_separate_new_names_and_reuse_legacy_paths() -> anyhow::Result<()>
    {
        use crate::routes::local_remote::issue_delete::owned_container_path;

        if !in_retry_test_instance() {
            return Ok(());
        }
        let shutdown = tokio_util::sync::CancellationToken::new();
        let d = DeploymentImpl::new(shutdown.clone()).await?;
        let base = retry_base();
        let (_root, pool, legacy, repo, _) = fixture_on(d.db().pool.clone(), Some(&base)).await;
        let mut targets = vec![legacy.clone()];
        for (prefix, create) in [(0x00ab1234, true), (0x00ab5678, false)] {
            let id = Uuid::from_fields(prefix, 0, 0, &[0; 8]);
            let branch = d
                .container()
                .git_branch_from_workspace(&id, "Same Name!")
                .await;
            assert_eq!(branch.rsplit('/').next(), Some("00ab-same-name"));
            let ws = Workspace::create(
                &pool,
                &CreateWorkspace {
                    name: Some("Same Name!".into()),
                    branch: format!("fixture-{prefix}"),
                },
                id,
            )
            .await?;
            WorkspaceRepo::create_many(
                &pool,
                id,
                &[CreateWorkspaceRepo {
                    repo_id: repo.id,
                    target_branch: "main".into(),
                }],
            )
            .await?;
            let path = if create {
                d.container().create(&ws).await?
            } else {
                d.container().ensure_container_exists(&ws).await?
            };
            assert_eq!(
                Path::new(&path),
                base.join(format!("{prefix:08x}-same-name"))
            );
            targets.push(Workspace::find_by_id(&pool, id).await?.unwrap());
        }
        let mut wrong = targets[1].clone();
        wrong.container_ref = targets[2].container_ref.clone();
        assert!(owned_container_path(&wrong, &[], &base).is_none());

        for ws in targets {
            let path = Path::new(ws.container_ref.as_ref().unwrap());
            assert!(repo.worktree_dir(path).is_dir());
            Workspace::set_archived(&pool, ws.id, true).await?;
            let stored = Workspace::find_by_id(&pool, ws.id).await?.unwrap();
            let token = prepare_for_pool(&pool, &stored).await?.confirmation_token;
            let result = archive_for_pool(&pool, ws.id, token, || async { Ok(true) }).await?;
            assert!(result.workspace.worktree_deleted && !path.exists());
        }
        let reused = d.container().ensure_container_exists(&legacy).await?;
        assert_eq!(Some(reused), legacy.container_ref);
        assert_eq!(
            Workspace::find_by_id(&pool, legacy.id)
                .await?
                .unwrap()
                .container_ref,
            legacy.container_ref
        );
        shutdown.cancel();
        Ok(())
    }

    #[tokio::test]
    async fn manual_archive_retry_rechecks_absent_root_and_other_workspace_claims() {
        if !in_retry_test_instance() {
            return;
        }
        // Workspace creation preserves the spelling of a configured, symlinked base.
        let config = tempfile::tempdir().unwrap();
        let real = config.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let alias = config.path().join("alias");
        std::os::unix::fs::symlink(real, &alias).unwrap();
        worktree_manager::WorktreeManager::set_workspace_dir_override(alias);
        let (root, pool, ws, repo, _session) = fixture_in(Some(&retry_base())).await;
        let path = Path::new(ws.container_ref.as_ref().unwrap());
        WorkspaceManager::cleanup_workspace_strict(path, std::slice::from_ref(&repo))
            .await
            .unwrap();
        Workspace::set_archived(&pool, ws.id, true).await.unwrap();
        let ws = Workspace::find_by_id(&pool, ws.id).await.unwrap().unwrap();
        let prepared = prepare_for_pool(&pool, &ws).await.unwrap();
        std::fs::create_dir(path).unwrap();
        assert!(
            archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
                Ok(true)
            })
            .await
            .is_err()
        );
        assert!(path.is_dir());

        let prepared = prepare_for_pool(&pool, &ws).await.unwrap();
        let other = Workspace::create(
            &pool,
            &CreateWorkspace {
                branch: "other".into(),
                name: None,
            },
            Uuid::new_v4(),
        )
        .await
        .unwrap();
        Workspace::update_container_ref(&pool, other.id, path.to_str().unwrap())
            .await
            .unwrap();
        assert!(
            archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
                Ok(true)
            })
            .await
            .is_err()
        );
        assert!(prepare_for_pool(&pool, &ws).await.is_err());
        assert!(path.is_dir());
        assert!(
            !Workspace::find_by_id(&pool, ws.id)
                .await
                .unwrap()
                .unwrap()
                .worktree_deleted
        );
        sqlx::query("UPDATE workspaces SET container_ref=NULL WHERE id=?")
            .bind(other.id)
            .execute(&pool)
            .await
            .unwrap();
        std::fs::remove_dir(path).unwrap();
        // Reconcile the absent Workspace even if its registered source is now offline.
        std::fs::rename(&repo.path, root.path().join("offline-source")).unwrap();
        let prepared = prepare_for_pool(&pool, &ws).await.unwrap();
        let result = archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
            Ok(true)
        })
        .await
        .unwrap();
        assert!(result.workspace.archived && result.workspace.worktree_deleted);
        assert!(result.deletion_error.is_none());
        assert!(!path.exists());
        assert!(prepare_for_pool(&pool, &result.workspace).await.is_err());
    }

    #[tokio::test]
    async fn manual_archive_retry_reconciles_absent_root_with_git_registration() {
        if !in_retry_test_instance() {
            return;
        }
        let (_root, pool, ws, repo, _session) = fixture_in(Some(&retry_base())).await;
        let path = Path::new(ws.container_ref.as_ref().unwrap());
        let registrations = repo.path.join(".git/worktrees");
        std::fs::remove_dir_all(path).unwrap();
        assert!(registrations.read_dir().unwrap().next().is_some());
        Workspace::set_archived(&pool, ws.id, true).await.unwrap();
        let ws = Workspace::find_by_id(&pool, ws.id).await.unwrap().unwrap();
        let prepared = prepare_for_pool(&pool, &ws).await.unwrap();
        let result = archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
            Ok(true)
        })
        .await
        .unwrap();
        assert!(result.workspace.archived && result.workspace.worktree_deleted);
        assert!(result.deletion_error.is_none());
        assert!(registrations.read_dir().unwrap().next().is_none());
        git(
            &repo.path,
            &["show-ref", "--verify", "refs/heads/archive-fixture"],
        );
    }

    #[tokio::test]
    async fn manual_archive_keeps_external_folder_and_refuses_cleanup_retry() {
        let (root, pool, ws, _repo, _session) = fixture().await;
        let external = root.path().join("external");
        std::fs::create_dir(&external).unwrap();
        std::fs::write(external.join("keep"), b"retained").unwrap();
        sqlx::query("UPDATE workspaces SET container_ownership='external',workspace_kind='direct_folder',container_ref=? WHERE id=?")
            .bind(external.to_str().unwrap()).bind(ws.id).execute(&pool).await.unwrap();
        let ws = Workspace::find_by_id(&pool, ws.id).await.unwrap().unwrap();
        let prepared = prepare_for_pool(&pool, &ws).await.unwrap();
        let result = archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
            Ok(true)
        })
        .await
        .unwrap();
        assert!(result.workspace.archived && !result.workspace.worktree_deleted);
        assert!(result.deletion_error.is_none());
        assert!(prepare_for_pool(&pool, &result.workspace).await.is_err());
        assert_eq!(std::fs::read(external.join("keep")).unwrap(), b"retained");
    }
    #[tokio::test]
    async fn manual_archive_rejects_agent_and_integration_and_unsettled_script() {
        let (_root, pool, ws, repo, session) = fixture().await;
        let prepared = prepare_for_pool(&pool, &ws).await.unwrap();
        assert!(
            archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
                Ok(false)
            })
            .await
            .is_err()
        );
        assert!(Path::new(ws.container_ref.as_ref().unwrap()).exists());
        let run = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,status,request_envelope) VALUES(?,?,?,?,?,?,1,1,'CODEX','codex','isolated_worktree',?,'awaiting_input','{}')")
            .bind(run).bind(session.id).bind(ws.id).bind(Uuid::new_v4()).bind(run.to_string()).bind(Uuid::new_v4()).bind(ws.container_ref.as_deref()).execute(&pool).await.unwrap();
        assert!(prepare_for_pool(&pool, &ws).await.is_err());
        sqlx::query("UPDATE agent_runs SET status='succeeded' WHERE id=?")
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        let prepared = prepare_for_pool(&pool, &ws).await.unwrap();
        let project = Uuid::new_v4();
        let integration = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,name) VALUES(?,'fixture')")
            .bind(project)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO integration_runs(id,request_key,project_id,repository_id,storage_identity,target_ref,status,payload) VALUES(?,?,?,?,'fixture','main','preparing','{}')")
            .bind(integration).bind(integration.to_string()).bind(project).bind(repo.id).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO integration_reservations VALUES('workspace',?,?)")
            .bind(db::models::integration::resource_key(ws.id))
            .bind(integration)
            .execute(&pool)
            .await
            .unwrap();
        assert!(prepare_for_pool(&pool, &ws).await.is_err());
        assert!(
            archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
                Ok(true)
            })
            .await
            .is_err()
        );
        assert!(
            !Workspace::find_by_id(&pool, ws.id)
                .await
                .unwrap()
                .unwrap()
                .archived
        );
        assert!(Path::new(ws.container_ref.as_ref().unwrap()).exists());
    }

    #[tokio::test]
    async fn manual_archive_execution_only_integration_without_reservation_is_busy_until_terminal()
    {
        let (_root, pool, ws, repo, _session) = fixture().await;
        sqlx::query("UPDATE workspaces SET usage='execution_only' WHERE id=?")
            .bind(ws.id)
            .execute(&pool)
            .await
            .unwrap();
        let project = Uuid::new_v4();
        let integration = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,name) VALUES(?,'fixture')")
            .bind(project)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO integration_runs(id,request_key,project_id,repository_id,workspace_id,storage_identity,target_ref,status,payload) VALUES(?,?,?,?,?,'fixture','main','preparing','{}')")
            .bind(integration).bind(integration.to_string()).bind(project).bind(repo.id).bind(ws.id).execute(&pool).await.unwrap();
        let ws = Workspace::find_by_id(&pool, ws.id).await.unwrap().unwrap();
        assert!(prepare_for_pool(&pool, &ws).await.is_err());
        sqlx::query("UPDATE integration_runs SET status='succeeded' WHERE id=?")
            .bind(integration)
            .execute(&pool)
            .await
            .unwrap();
        let prepared = prepare_for_pool(&pool, &ws).await.unwrap();
        let result = archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
            Ok(true)
        })
        .await
        .unwrap();
        assert!(result.workspace.archived && result.workspace.worktree_deleted);
        assert!(result.workspace.is_execution_only());
    }

    #[tokio::test]
    async fn manual_archive_waiting_for_admission_rechecks_usage() {
        let (_root, pool, ws, _repo, session) = fixture().await;
        let prepared = prepare_for_pool(&pool, &ws).await.unwrap();
        let guard = services::services::workspace_lifecycle::lock(ws.id).await;
        let attempt = tokio::spawn({
            let pool = pool.clone();
            async move {
                archive_for_pool(&pool, ws.id, prepared.confirmation_token, || async {
                    Ok(true)
                })
                .await
            }
        });
        busy(&pool, &session, "devserver").await;
        drop(guard);
        assert!(attempt.await.unwrap().is_err());
        assert!(Path::new(ws.container_ref.as_ref().unwrap()).exists());
    }

    #[tokio::test]
    async fn archive_phase_keeps_preflight_failed_and_post_cleanup_unknown() {
        let (_root, pool, ws, _repo, _session) = fixture().await;
        let rejection = match archive_scoped_observed(
            &pool,
            ws.id,
            Uuid::new_v4(),
            ConfirmationScope::Local,
            None,
            None,
            || async { Ok(true) },
        )
        .await
        {
            Err(error) => error,
            Ok(_) => panic!("invalid confirmation accepted"),
        };
        assert_eq!(
            rejection.diagnostic.outcome,
            utils::mcp_error::Outcome::Failed
        );
        assert!(Path::new(ws.container_ref.as_ref().unwrap()).exists());
        let prepared = prepare_for_pool(&pool, &ws).await.unwrap();
        sqlx::query("CREATE TRIGGER injected_archive_failure BEFORE UPDATE OF worktree_deleted ON workspaces WHEN NEW.worktree_deleted=1 BEGIN SELECT RAISE(ABORT, 'secret /private/database SELECT token'); END").execute(&pool).await.unwrap();
        let failure = match archive_scoped_observed(
            &pool,
            ws.id,
            prepared.confirmation_token,
            ConfirmationScope::Local,
            None,
            None,
            || async { Ok(true) },
        )
        .await
        {
            Err(error) => error,
            Ok(_) => panic!("injected database failure ignored"),
        };
        assert_eq!(
            failure.diagnostic.outcome,
            utils::mcp_error::Outcome::Unknown
        );
        assert!(failure.physical_deletion_may_have_occurred);
        assert!(failure.archive_commit_confirmed);
        assert!(!Path::new(ws.container_ref.as_ref().unwrap()).exists());
        assert!(
            Workspace::find_by_id(&pool, ws.id)
                .await
                .unwrap()
                .unwrap()
                .archived
        );
        let public = failure.diagnostic.value().to_string();
        assert!(!public.contains("secret"));
        assert!(!public.contains("/private"));
        assert!(!public.contains("SELECT"));
    }
}
