//! One confirmation for an Issue and its exact linked Workspace set. No status
//! writes. Receipts prevent replay of unknown outcomes.
use std::{
    collections::HashMap,
    sync::LazyLock,
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{get, post},
};
use db::models::{workspace::Workspace, workspace_repo::WorkspaceRepo};
use deployment::Deployment;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use services::services::container::ContainerService;
use sqlx::{Row, SqliteConnection, SqlitePool};
use tokio::sync::Mutex;
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{
    DeploymentImpl,
    error::ApiError,
    remote_mcp::operations::{Operations, Receipt},
    routes::{
        frontend::check_debug_frontend_dist,
        workspaces::archive::{self, ConfirmationScope},
    },
};

// New creation holds this guard through initial run/setup admission, or the
// workflow run/ready bind. Existing Workspace continuation does not take it.
// Archive order: MUTATIONS -> Issue -> sorted WS -> DB.
static ISSUE_LOCKS: LazyLock<std::sync::Mutex<HashMap<Uuid, std::sync::Weak<Mutex<()>>>>> =
    LazyLock::new(std::sync::Mutex::default);
pub(crate) async fn lock_issue(issue: Uuid) -> tokio::sync::OwnedMutexGuard<()> {
    let mutex = {
        let mut locks = ISSUE_LOCKS.lock().unwrap();
        locks.retain(|_, lock| lock.strong_count() > 0);
        let mutex = locks
            .get(&issue)
            .and_then(std::sync::Weak::upgrade)
            .unwrap_or_else(|| std::sync::Arc::new(Mutex::new(())));
        locks.insert(issue, std::sync::Arc::downgrade(&mutex));
        mutex
    };
    mutex.lock_owned().await
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Target {
    #[serde(default)]
    pub generation: Option<i64>,
    pub workspace_id: Uuid,
    pub path: Option<String>,
    pub branch: String,
    pub archived: bool,
    pub worktree_deleted: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Snapshot {
    revision: i64,
    targets: Vec<Target>,
}
type Risks = std::collections::HashMap<Uuid, archive::Risk>;
struct Confirmation {
    risks: Risks,
    scope: ConfirmationScope,
    project_id: Uuid,
    issue_id: Uuid,
    archive_workspaces: bool,
    snapshot: Snapshot,
    expires: Instant,
}
static CONFIRMATIONS: LazyLock<Mutex<HashMap<Uuid, Confirmation>>> = LazyLock::new(Mutex::default);
#[derive(Deserialize, Serialize)]
pub(crate) struct Prepare {
    pub project_id: Uuid,
    pub archive_workspaces: bool,
}
#[derive(Deserialize, Serialize)]
pub(crate) struct Confirm {
    pub project_id: Uuid,
    pub confirmation_token: Uuid,
    pub request_id: Uuid,
}
#[derive(Deserialize, Serialize)]
pub(crate) struct Unarchive {
    pub project_id: Uuid,
    pub request_id: Uuid,
}

pub(crate) fn local_operations(pool: &SqlitePool) -> Operations {
    Operations {
        pool: pool.clone(),
        process_instance: *crate::remote_mcp::PROCESS_INSTANCE.get_or_init(Uuid::new_v4),
    }
}
fn local_principal() -> String {
    // Same authenticated actor namespace on every local request; remote tokens
    // use their connection-bound namespace and cannot cross this boundary.
    format!(
        "issue-archive-local:{}:{}",
        server_access::actor_issuer(),
        server_access::actor_id()
    )
}
fn failure(error: impl std::fmt::Display) -> ApiError {
    ApiError::Conflict(error.to_string())
}

async fn snapshot(
    conn: &mut SqliteConnection,
    project: Uuid,
    issue: Uuid,
    expected_archived: bool,
) -> Result<Snapshot, ApiError> {
    let row = sqlx::query(
        "SELECT archived,archive_link_revision FROM local_issues WHERE id=? AND project_id=?",
    )
    .bind(issue)
    .bind(project)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| ApiError::BadRequest("Issue not found in Project".into()))?;
    if row.try_get::<bool, _>("archived")? != expected_archived {
        return Err(failure(
            "Issue archive state changed; refresh and confirm again",
        ));
    }
    let rows = sqlx::query("SELECT w.id,w.container_ref,w.branch,w.archived,w.worktree_deleted,(SELECT generation FROM workspace_assignments WHERE workspace_id=w.id) AS generation FROM local_workspace_links l JOIN workspaces w ON w.id=l.workspace_id WHERE l.issue_id=? AND l.project_id=? ORDER BY w.id")
        .bind(issue).bind(project).fetch_all(&mut *conn).await?;
    let targets = rows
        .iter()
        .map(|r| {
            Ok(Target {
                generation: r.try_get("generation")?,
                workspace_id: r.try_get("id")?,
                path: r.try_get("container_ref")?,
                branch: r.try_get("branch")?,
                archived: r.try_get("archived")?,
                worktree_deleted: r.try_get("worktree_deleted")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    Ok(Snapshot {
        revision: row.try_get("archive_link_revision")?,
        targets,
    })
}

pub(crate) async fn require_unarchived<'a>(
    pool: impl sqlx::SqliteExecutor<'a>,
    project: Uuid,
    issue: Uuid,
) -> Result<(), ApiError> {
    let archived: bool =
        sqlx::query_scalar("SELECT archived FROM local_issues WHERE id=? AND project_id=?")
            .bind(issue)
            .bind(project)
            .fetch_optional(pool)
            .await?
            .ok_or_else(|| ApiError::BadRequest("Issue not found in Project".into()))?;
    if archived {
        return Err(failure("アーカイブ解除すると利用できます"));
    }
    Ok(())
}

pub(crate) async fn prepare_scoped<F, Fut>(
    pool: &SqlitePool,
    issue: Uuid,
    request: Prepare,
    scope: ConfirmationScope,
    settled: F,
) -> Result<Value, ApiError>
where
    F: Fn(Uuid) -> Fut,
    Fut: std::future::Future<Output = Result<bool, ApiError>>,
{
    let before = snapshot(
        &mut *pool.acquire().await?,
        request.project_id,
        issue,
        false,
    )
    .await?;
    let mut risks = Risks::new();
    let mut guards = Vec::new();
    if request.archive_workspaces {
        for target in before.targets.iter().filter(|t| !t.archived) {
            guards.push(services::services::workspace_lifecycle::lock(target.workspace_id).await);
            let (risk, _) =
                archive::risk(pool, &mut *pool.acquire().await?, target.workspace_id).await?;
            risks.insert(target.workspace_id, risk);
            if !risk.offline && !settled(target.workspace_id).await? {
                return Err(failure(
                    "使用中のWorkspaceはarchiveできません。チェックを外すとIssueのみアーカイブできます。",
                ));
            }
        }
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if snapshot(&mut tx, request.project_id, issue, false).await? != before {
        return Err(failure("Workspace links changed; confirm again"));
    }
    if request.archive_workspaces {
        for target in before.targets.iter().filter(|t| !t.archived) {
            if !risks[&target.workspace_id].offline {
                archive::check_idle(&mut tx, target.workspace_id).await?;
            }
            check_debug_frontend_dist(target.path.as_deref())?;
        }
    }
    tx.rollback().await?;
    let token = Uuid::new_v4();
    let response = json!({"issue_id":issue,"project_id":request.project_id,"archive_workspaces":request.archive_workspaces,
        "workspaces":before.targets,"risks":risks,"confirmation_token":token,"expires_at":chrono::Utc::now()+chrono::Duration::minutes(10),
        "message": if request.archive_workspaces { "Issueと未アーカイブの配下Workspaceをアーカイブします。対象のワークツリーを物理削除します。IssueとWorkspaceの添付原本、本文・履歴・Gitブランチは保持します。" } else { "Issueのみアーカイブします。Workspace・プロセス・ファイルは変更しません。" }});
    let mut tokens = CONFIRMATIONS.lock().await;
    tokens.retain(|_, c| c.expires > Instant::now());
    tokens.insert(
        token,
        Confirmation {
            risks,
            scope,
            project_id: request.project_id,
            issue_id: issue,
            archive_workspaces: request.archive_workspaces,
            snapshot: before,
            expires: Instant::now() + Duration::from_secs(600),
        },
    );
    Ok(response)
}

#[cfg(test)]
pub(crate) async fn archive_scoped<F, Fut>(
    pool: &SqlitePool,
    issue: Uuid,
    request: &Confirm,
    scope: ConfirmationScope,
    settled: F,
) -> Result<Value, ApiError>
where
    F: Fn(Uuid) -> Fut,
    Fut: std::future::Future<Output = Result<bool, ApiError>>,
{
    archive_confirmed(pool, issue, request, scope, None, None, settled).await
}

async fn archive_confirmed<F, Fut>(
    pool: &SqlitePool,
    issue: Uuid,
    request: &Confirm,
    scope: ConfirmationScope,
    operation: Option<(&Operations, Uuid)>,
    deployment: Option<&DeploymentImpl>,
    settled: F,
) -> Result<Value, ApiError>
where
    F: Fn(Uuid) -> Fut,
    Fut: std::future::Future<Output = Result<bool, ApiError>>,
{
    let _admission = services::services::integration_admission::MUTATIONS
        .lock()
        .await;
    let _issue = lock_issue(issue).await;
    let confirmation = {
        let mut tokens = CONFIRMATIONS.lock().await;
        if !tokens.get(&request.confirmation_token).is_some_and(|c| {
            c.scope == scope
                && c.issue_id == issue
                && c.project_id == request.project_id
                && c.expires > Instant::now()
        }) {
            return Err(failure(
                "Confirmation expired, used or belongs to another caller/target; confirm again",
            ));
        }
        tokens
            .remove(&request.confirmation_token)
            .expect("validated token")
    };
    apply_archive(
        pool,
        request.project_id,
        issue,
        ArchivePlan {
            archive_workspaces: confirmation.archive_workspaces,
            before: confirmation.snapshot,
            expected: Some(confirmation.risks),
        },
        operation,
        deployment,
        settled,
    )
    .await
}

// Public Board MCP archives take their target snapshot while the lifecycle locks are held.
pub(crate) async fn archive_current<F, Fut>(
    pool: &SqlitePool,
    project: Uuid,
    issue: Uuid,
    archive_workspaces: bool,
    operation: (&Operations, Uuid),
    deployment: Option<&DeploymentImpl>,
    settled: F,
) -> Result<Value, ApiError>
where
    F: Fn(Uuid) -> Fut,
    Fut: std::future::Future<Output = Result<bool, ApiError>>,
{
    let _admission = services::services::integration_admission::MUTATIONS
        .lock()
        .await;
    let _issue = lock_issue(issue).await;
    let mut tx = pool.begin().await?;
    let before = snapshot(&mut tx, project, issue, false).await?;
    tx.rollback().await?;
    apply_archive(
        pool,
        project,
        issue,
        ArchivePlan {
            archive_workspaces,
            before,
            expected: None,
        },
        Some(operation),
        deployment,
        settled,
    )
    .await
}

struct ArchivePlan {
    archive_workspaces: bool,
    before: Snapshot,
    expected: Option<Risks>,
}

async fn apply_archive<F, Fut>(
    pool: &SqlitePool,
    project: Uuid,
    issue: Uuid,
    ArchivePlan {
        archive_workspaces,
        before,
        expected,
    }: ArchivePlan,
    operation: Option<(&Operations, Uuid)>,
    deployment: Option<&DeploymentImpl>,
    settled: F,
) -> Result<Value, ApiError>
where
    F: Fn(Uuid) -> Fut,
    Fut: std::future::Future<Output = Result<bool, ApiError>>,
{
    let mut guards = Vec::new();
    let mut workspaces = Vec::new();
    if archive_workspaces {
        for target in before.targets.iter().filter(|t| !t.archived) {
            guards.push(services::services::workspace_lifecycle::lock(target.workspace_id).await);
            let stopped = settled(target.workspace_id).await?;
            let ws = Workspace::find_by_id(pool, target.workspace_id)
                .await?
                .ok_or_else(|| failure("Workspace changed; confirm again"))?;
            let repos = WorkspaceRepo::find_repos_for_workspace(pool, ws.id).await?;
            workspaces.push((ws, repos, stopped));
        }
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if snapshot(&mut tx, project, issue, false).await? != before {
        return Err(failure("Workspace links or targets changed; confirm again"));
    }
    // Complete all checks before the first logical or physical mutation.
    let mut risks = Risks::new();
    let mut assignments = Vec::new();
    for (ws, _, stopped) in &workspaces {
        let (risk, assignment) = archive::risk(pool, &mut tx, ws.id).await?;
        if !risk.offline {
            if !stopped {
                return Err(failure("使用中のWorkspaceはarchiveできません。"));
            }
            archive::check_idle(&mut tx, ws.id).await?;
        }
        risks.insert(ws.id, risk);
        assignments.extend(assignment);
        check_debug_frontend_dist(ws.container_ref.as_deref())?;
    }
    if expected.is_some_and(|r| r != risks) {
        return Err(failure("Archive conditions changed; confirm again"));
    }
    let mut tx = archive::remove_remote(pool, tx, &mut assignments, &risks, deployment).await?;
    if snapshot(&mut tx, project, issue, false).await? != before {
        return Err(failure("Workspace links or targets changed; confirm again"));
    }
    sqlx::query("UPDATE local_issues SET archived=1,updated_at=(SELECT next_updated_at FROM local_issue_next_revision WHERE id=local_issues.id) WHERE id=? AND project_id=?")
        .bind(issue).bind(project).execute(&mut *tx).await?;
    for (ws, _, _) in &workspaces {
        archive::archive_checked(&mut tx, ws).await?;
    }
    if let Some((store, id)) = operation {
        if workspaces.is_empty() {
            let value = json!({"issue_id":issue,"archived":true,"workspaces":[]});
            store.succeed_in(&mut tx, id, &value).await?;
        } else {
            let ids = workspaces
                .iter()
                .map(|(ws, _, _)| ws.id)
                .collect::<Vec<_>>();
            store.archive_in(&mut tx, id, &ids).await?;
        }
    }
    use db::domain_events::Detail;
    let details = std::iter::once(Detail::IssueArchived)
        .chain(
            workspaces
                .iter()
                .map(|(ws, _, _)| Detail::WorkspaceArchived {
                    workspace_id: ws.id,
                }),
        )
        .collect::<Vec<_>>();
    let events = db::domain_events::for_issue(pool, &mut tx, issue, details).await;
    if let Err(error) = archive::commit_archive(tx, pool, events, &assignments).await {
        if db::commit_definitely_rejected(&error) {
            return Err(error.into());
        }
        return Ok(uncertain(error, vec![]));
    }

    let mut outcomes = Vec::new();
    for (ws, repos, _) in &workspaces {
        match archive::cleanup_archived(pool, ws, repos).await {
            Ok(error) => outcomes.push(json!({"workspace_id":ws.id,"warning":risks[&ws.id].offline.then_some(archive::RETAINED),"archived":true,"worktree_deleted":ws.can_delete_container_path() && error.is_none(),"deletion_error":error})),
            Err(error) => {
                outcomes.push(json!({"workspace_id":ws.id,"physical_deletion_may_have_occurred":true}));
                let mut result = uncertain(error, outcomes);
                result["archive_commit_confirmed"] = json!(true);
                return Ok(result);
            }
        }
    }
    Ok(json!({"issue_id":issue,"archived":true,"workspaces":outcomes}))
}

fn uncertain(_error: impl std::fmt::Display, mut physical_results: Vec<Value>) -> Value {
    for result in &mut physical_results {
        if let Some(object) = result.as_object_mut() {
            object.remove("archived");
        }
    }
    let diagnostic = utils::mcp_error::Diagnostic::new(
        utils::mcp_error::Category::OutcomeUnknown,
        utils::mcp_error::Outcome::Unknown,
    );
    json!({"outcome":"uncertain","message":"結果不明。対象の変更が完了した可能性があります。自動再実行せず対象の状態とreceiptを確認してください。","error":diagnostic.value(),"physical_results":physical_results})
}

pub(crate) async fn unarchive(
    pool: &SqlitePool,
    project: Uuid,
    issue: Uuid,
    operation: Option<(&Operations, Uuid)>,
) -> Result<Value, ApiError> {
    let _issue = lock_issue(issue).await;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let result = sqlx::query("UPDATE local_issues SET archived=0,updated_at=(SELECT next_updated_at FROM local_issue_next_revision WHERE id=local_issues.id) WHERE id=? AND project_id=?")
        .bind(issue).bind(project).execute(&mut *tx).await?;
    if result.rows_affected() != 1 {
        return Err(failure("Issue not found in Project"));
    }
    let value = json!({"issue_id":issue,"archived":false});
    if let Some((store, id)) = operation {
        store.succeed_in(&mut tx, id, &value).await?;
    }
    if let Err(error) = tx.commit().await {
        if db::commit_definitely_rejected(&error) {
            return Err(error.into());
        }
        return Ok(uncertain(error, vec![]));
    }
    Ok(value)
}
pub(crate) fn outcome(result: Result<Value, ApiError>) -> (&'static str, Value) {
    match result {
        Ok(value) if value.get("outcome").and_then(Value::as_str) == Some("uncertain") => {
            ("uncertain", value)
        }
        Ok(value) => ("succeeded", value),
        Err(error) => {
            let diagnostic = archive::archive_rejection(&error);
            (
                "failed",
                json!({"message":diagnostic.message,"error":diagnostic.value()}),
            )
        }
    }
}

async fn prepare(
    State(d): State<DeploymentImpl>,
    Path(issue): Path<Uuid>,
    Json(request): Json<Prepare>,
) -> Result<Json<ApiResponse<Value>>, ApiError> {
    Ok(Json(ApiResponse::success(
        prepare_scoped(
            &d.db().pool,
            issue,
            request,
            ConfirmationScope::Local,
            |id| {
                let d = d.clone();
                async move { Ok(d.container().scripts_settled(id).await?) }
            },
        )
        .await?,
    )))
}
async fn confirm(
    State(d): State<DeploymentImpl>,
    Path(issue): Path<Uuid>,
    Json(request): Json<Confirm>,
) -> Result<Json<ApiResponse<Receipt>>, ApiError> {
    let store = local_operations(&d.db().pool);
    let input = json!({"issue_id":issue,"request":request});
    let receipt = store
        .submit_and_wait(
            local_principal(),
            request.request_id,
            request.project_id,
            "confirm_issue_archive".into(),
            input,
            json!({"issue_id":issue}),
            move |operation| async move {
                outcome(
                    archive_confirmed(
                        &d.db().pool,
                        issue,
                        &request,
                        ConfirmationScope::Local,
                        Some((&local_operations(&d.db().pool), operation)),
                        Some(&d),
                        |id| {
                            let d = d.clone();
                            async move { Ok(d.container().scripts_settled(id).await?) }
                        },
                    )
                    .await,
                )
            },
        )
        .await
        .map_err(failure)?;
    Ok(Json(ApiResponse::success(receipt)))
}
async fn restore(
    State(d): State<DeploymentImpl>,
    Path(issue): Path<Uuid>,
    Json(request): Json<Unarchive>,
) -> Result<Json<ApiResponse<Receipt>>, ApiError> {
    let store = local_operations(&d.db().pool);
    let input = json!({"issue_id":issue,"project_id":request.project_id});
    let receipt = store
        .submit_and_wait(
            local_principal(),
            request.request_id,
            request.project_id,
            "unarchive_issue".into(),
            input,
            json!({"issue_id":issue}),
            move |id| async move {
                outcome(
                    unarchive(
                        &d.db().pool,
                        request.project_id,
                        issue,
                        Some((&local_operations(&d.db().pool), id)),
                    )
                    .await,
                )
            },
        )
        .await
        .map_err(failure)?;
    Ok(Json(ApiResponse::success(receipt)))
}
async fn receipt(
    State(d): State<DeploymentImpl>,
    Path(request): Path<Uuid>,
) -> Result<Json<ApiResponse<Receipt>>, ApiError> {
    Ok(Json(ApiResponse::success(
        local_operations(&d.db().pool)
            .by_request(&local_principal(), request)
            .await
            .map_err(failure)?,
    )))
}
pub(crate) fn router() -> Router<DeploymentImpl> {
    Router::new()
        .route("/issues/{issue_id}/archive/prepare", post(prepare))
        .route("/issues/{issue_id}/archive/confirm", post(confirm))
        .route("/issues/{issue_id}/unarchive", post(restore))
        .route("/issue-archive-operations/{request_id}", get(receipt))
}

/// Release any settled execution-only reservation. Only standalone Wiki Sync
/// opts into automatic archival, including when release happens at startup.
pub(crate) async fn release_generated(deployment: &DeploymentImpl, id: Uuid) {
    match services::services::workspace_usage::release_completed_workspace(
        &deployment.db().pool,
        id,
    )
    .await
    {
        Ok(Some(workspace)) => archive_released_wiki(deployment, workspace).await,
        Ok(None) => {}
        Err(error) => tracing::warn!(workspace_id = %id, %error, "Workspace release failed"),
    }
}

pub(crate) async fn archive_released_wiki(deployment: &DeploymentImpl, released: Workspace) {
    let pool = &deployment.db().pool;
    let result = archive_generated_for_pool(pool, &released, || async {
        Ok(deployment.container().scripts_settled(released.id).await?)
    })
    .await;
    if let Err(error) = result {
        tracing::warn!(workspace_id=%released.id, %error, "Generated archive deferred; product success retained");
    }
}

async fn archive_generated_for_pool<F, Fut>(
    pool: &SqlitePool,
    released: &Workspace,
    settled: F,
) -> Result<(), ApiError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<bool, ApiError>>,
{
    use db::models::workspace_usage::{OPENWIKI_SYNC, WorkspaceExecutionTerminalStatus};

    // Historical Auto-merge reservations become interactive again. Never
    // claim their generated archive record or touch the Issue or worktree.
    if released
        .execution_owner
        .as_ref()
        .is_none_or(|owner| owner.kind != OPENWIKI_SYNC)
    {
        return Ok(());
    }
    let Some((issue, project, kind, repo, run_id, revision)) = sqlx::query_as::<_, (Uuid, Uuid, String, Uuid, Option<String>, i64)>(
        "SELECT issue_id,project_id,owner_kind,repository_id,owner_run_id,eligibility_revision FROM generated_issue_workspaces WHERE workspace_id=? AND attempt_result IS NULL"
    ).bind(released.id).fetch_optional(pool).await? else { return Ok(()); };
    let _admission = services::services::integration_admission::MUTATIONS
        .lock()
        .await;
    let _issue = lock_issue(issue).await;
    let _workspace = services::services::workspace_lifecycle::lock(released.id).await;
    // Persist before touching the filesystem. Interrupted or uncertain outcomes
    // are deliberately never retried by a duplicate completion event.
    let claimed = sqlx::query("UPDATE generated_issue_workspaces SET attempt_result='attempt started; outcome may be uncertain' WHERE workspace_id=? AND attempt_result IS NULL AND eligibility_revision=?")
        .bind(released.id).bind(revision).execute(pool).await?;
    if claimed.rows_affected() == 0 {
        return Ok(());
    }
    let result = async {
        if !settled().await? { return Err(failure("Workspace scripts still active")); }
        let repos = WorkspaceRepo::find_repos_for_workspace(pool, released.id).await?;
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        let eligible: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM generated_issue_workspaces WHERE workspace_id=? AND eligibility_revision=? AND attempt_result='attempt started; outcome may be uncertain')")
            .bind(released.id).bind(revision).fetch_one(&mut *tx).await?;
        if !eligible { return Err(failure("Generated archive eligibility invalidated after claim")); }
        let ws = sqlx::query_as::<_, Workspace>("SELECT * FROM workspaces WHERE id=?")
            .bind(released.id).fetch_optional(&mut *tx).await?.ok_or_else(|| failure("Workspace missing"))?;
        if ws.archived || ws.is_execution_only() || ws.execution_owner != released.execution_owner
            || ws.container_ref != released.container_ref || ws.branch != released.branch {
            return Err(failure("Released Workspace changed"));
        }
        let owner = ws.execution_owner.as_ref().ok_or_else(|| failure("Owner missing"))?;
        if owner.kind != kind || owner.repository_id != Some(repo) || owner.run_id.is_none() || owner.run_id.map(|id| id.to_string()) != run_id {
            return Err(failure("Generated owner mismatch"));
        }
        let current_repos: Vec<(Uuid, String, String)> = sqlx::query_as("SELECT r.id,r.path,r.name FROM repos r JOIN workspace_repos wr ON wr.repo_id=r.id WHERE wr.workspace_id=?")
            .bind(ws.id).fetch_all(&mut *tx).await?;
        if repos.len() != 1 || repos[0].id != repo || current_repos.len() != 1
            || current_repos[0].0 != repo || current_repos[0].1.as_str() != repos[0].path.to_string_lossy().as_ref()
            || current_repos[0].2 != repos[0].name { return Err(failure("Generated repository mismatch")); }
        let linked: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM local_workspace_links l JOIN local_issues i ON i.id=l.issue_id AND i.project_id=l.project_id WHERE l.workspace_id=? AND l.issue_id=? AND l.project_id=? AND i.archived=0)")
            .bind(ws.id).bind(issue).bind(project).fetch_one(&mut *tx).await?;
        if !linked { return Err(failure("Generated Issue link changed")); }
        let run_matches: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_runs WHERE id=? AND workspace_id=? AND status='succeeded')")
            .bind(owner.run_id).bind(ws.id).fetch_one(&mut *tx).await?;
        if !run_matches || !owner.result.as_ref().is_some_and(|r| r.status == WorkspaceExecutionTerminalStatus::Succeeded) {
            return Err(failure("Generated product has no matching success"));
        }
        let cancelled: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM local_issues i JOIN local_project_statuses s ON s.id=i.status_id WHERE i.id=? AND s.kind='cancelled')")
            .bind(issue).fetch_one(&mut *tx).await?;
        if cancelled { return Err(failure("Issue was cancelled by operator; automatic archive refused")); }
        let status_pending: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM generated_issue_status t JOIN local_issues i ON i.id=? JOIN local_project_statuses s ON s.id=i.status_id WHERE t.workspace_id=? AND (t.projected_status IS NOT 'done' OR s.kind IS NOT 'done'))")
            .bind(issue).bind(ws.id).fetch_one(&mut *tx).await?;
        if status_pending { return Err(failure("Generated Issue has not reached Done; automatic archive refused")); }
        archive::check_idle(&mut tx, ws.id).await?;
        check_debug_frontend_dist(ws.container_ref.as_deref())?;
        // Write the Issue before worktree deletion so an unadvanceable legacy
        // revision aborts before filesystem effects. Only this Workspace is being archived.
        let issue_archived = sqlx::query("UPDATE local_issues SET archived=1,updated_at=(SELECT next_updated_at FROM local_issue_next_revision WHERE id=local_issues.id) WHERE id=? AND project_id=? AND NOT EXISTS(SELECT 1 FROM local_workspace_links l JOIN workspaces w ON w.id=l.workspace_id WHERE l.issue_id=? AND w.id!=? AND w.archived=0)")
            .bind(issue).bind(project).bind(issue).bind(ws.id).execute(&mut *tx).await?.rows_affected() == 1;
        archive::archive_checked(&mut tx, &ws).await?;
        use db::domain_events::Detail;
        let details=std::iter::once(Detail::WorkspaceArchived{workspace_id:ws.id})
            .chain(issue_archived.then_some(Detail::IssueArchived));
        let events=db::domain_events::for_issue(pool,&mut tx,issue,details).await;
        archive::commit_archive(tx, pool, events, &[]).await?;
        let deletion_error = archive::cleanup_archived(pool, &ws, &repos).await?;
        Ok::<_, ApiError>(json!({"workspace_id":ws.id,"archived":true,"worktree_deleted":ws.can_delete_container_path() && deletion_error.is_none(),"issue_id":issue,"issue_archived":issue_archived,"deletion_error":deletion_error}))
    }.await;
    let detail = match &result {
        Ok(value) => value.to_string(),
        // These two domain facts are static operator decisions, not arbitrary
        // ApiError prose. Keep them visible without forwarding error chains.
        Err(ApiError::Conflict(message))
            if matches!(
                message.as_str(),
                "Issue was cancelled by operator; automatic archive refused"
                    | "Generated Issue has not reached Done; automatic archive refused"
            ) =>
        {
            message.clone()
        }
        Err(_) => "archive refused or uncertain; inspect target state".to_owned(),
    };
    match &result {
        Ok(value) if value["deletion_error"].is_null() => {
            tracing::info!(workspace_id=%released.id, issue_id=%issue, result=%detail, "Generated archive attempt finished")
        }
        _ => {
            tracing::warn!(workspace_id=%released.id, issue_id=%issue, result=%detail, "Generated archive refused, uncertain or deletion incomplete")
        }
    }
    sqlx::query("UPDATE generated_issue_workspaces SET attempt_result=? WHERE workspace_id=?")
        .bind(detail)
        .bind(released.id)
        .execute(pool)
        .await?;
    result.map(|_| ())
}

#[cfg(test)]
mod tests {
    mod remote;
    mod split;

    use api_types::ProjectStatusKind;
    use db::models::{
        workspace::CreateWorkspace,
        workspace_usage::{
            INTEGRATION, OPENWIKI_SYNC, WorkspaceExecutionOwner, WorkspaceExecutionResult,
            WorkspaceExecutionTerminalStatus,
        },
    };

    use super::*;
    use crate::routes::workspaces::archive::tests::fixture;

    async fn issue(pool: &SqlitePool, kind: ProjectStatusKind) -> (Uuid, Uuid, Uuid) {
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,name,key) SELECT ?,'Issue archive fixture','ARC'||(count(*)+1) FROM projects")
            .bind(project)
            .execute(pool)
            .await
            .unwrap();
        let statuses = super::super::ensure_default_statuses(pool, project)
            .await
            .unwrap();
        let id = Uuid::new_v4();
        let status = statuses
            .iter()
            .find(|status| status.kind == Some(kind))
            .unwrap()
            .id;
        sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) VALUES(?,?,1,'LOCAL-1',?,'archive fixture',0)").bind(id).bind(project).bind(status).execute(pool).await.unwrap();
        (project, id, status)
    }
    async fn link(pool: &SqlitePool, ws: Uuid, project: Uuid, id: Uuid) {
        sqlx::query(
            "INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)",
        )
        .bind(ws)
        .bind(project)
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    }
    async fn prepare(pool: &SqlitePool, project: Uuid, id: Uuid, children: bool) -> Confirm {
        let prepared = prepare_scoped(
            pool,
            id,
            Prepare {
                project_id: project,
                archive_workspaces: children,
            },
            ConfirmationScope::Local,
            |_| async { Ok(true) },
        )
        .await
        .unwrap();
        Confirm {
            project_id: project,
            confirmation_token: serde_json::from_value(prepared["confirmation_token"].clone())
                .unwrap(),
            request_id: Uuid::new_v4(),
        }
    }
    async fn assert_issue(pool: &SqlitePool, id: Uuid, status: Uuid, archived: bool) {
        let value = super::super::get_local_issue(pool, id).await.unwrap();
        assert_eq!(value.status_id, status);
        assert_eq!(value.archived, archived);
    }
    async fn generated_fixture(
        kind: &str,
    ) -> (tempfile::TempDir, SqlitePool, Workspace, Uuid, Uuid, Uuid) {
        generated_from(kind, fixture().await).await
    }

    async fn generated_from(
        kind: &str,
        (root, pool, ws, repo, session): archive::tests::Fixture,
    ) -> (tempfile::TempDir, SqlitePool, Workspace, Uuid, Uuid, Uuid) {
        let (project, id, _) = issue(&pool, ProjectStatusKind::Ready).await;
        link(&pool, ws.id, project, id).await;
        let run = Uuid::new_v4();
        let mut owner = WorkspaceExecutionOwner::new(kind, repo.id, Some(run));
        if kind == OPENWIKI_SYNC {
            owner.result = Some(WorkspaceExecutionResult {
                status: WorkspaceExecutionTerminalStatus::Succeeded,
                completed_at: chrono::Utc::now(),
                error: None,
                wiki_commit: Some("published-wiki-commit".into()),
                no_op: false,
            });
            sqlx::query("INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,status,request_envelope,execution_mode) VALUES(?,?,?,?,?,?,1,1,'fixture','codex','isolated_worktree','/fixture','succeeded','{}','code')")
                .bind(run).bind(session.id).bind(ws.id).bind(Uuid::new_v4()).bind(run.to_string()).bind(run).execute(&pool).await.unwrap();
        } else {
            assert_eq!(kind, INTEGRATION);
            sqlx::query("INSERT INTO integration_runs(id,request_key,project_id,repository_id,storage_identity,target_ref,status,workspace_id,payload) VALUES(?,?,?,?,?,'refs/heads/main','succeeded',?,?)")
                .bind(run).bind(run.to_string()).bind(project).bind(repo.id).bind(run.to_string()).bind(ws.id)
                .bind(serde_json::to_string(&db::models::integration::IntegrationPayload { published: true, card_id: Some(id), ..Default::default() }).unwrap()).execute(&pool).await.unwrap();
        }
        sqlx::query("UPDATE workspaces SET execution_owner=? WHERE id=?")
            .bind(sqlx::types::Json(&owner))
            .bind(ws.id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO generated_issue_workspaces(workspace_id,issue_id,project_id,owner_kind,repository_id,owner_run_id) VALUES(?,?,?,?,?,?)")
            .bind(ws.id).bind(id).bind(project).bind(kind).bind(repo.id).bind(run.to_string()).execute(&pool).await.unwrap();
        let status: Uuid = sqlx::query_scalar("SELECT i.status_id FROM local_issues i JOIN local_project_statuses s ON s.id=i.status_id WHERE i.id=? AND s.kind='done'")
            .bind(id).fetch_one(&pool).await.unwrap();
        let released = Workspace::find_by_id(&pool, ws.id).await.unwrap().unwrap();
        (root, pool, released, project, id, status)
    }

    #[tokio::test]
    async fn generated_archive_preserves_operator_cancelled_or_reopened_issue() {
        for name in ["Cancelled", "In Review"] {
            let (_root, pool, ws, project, id, _) = generated_fixture(OPENWIKI_SYNC).await;
            let status: Uuid = sqlx::query_scalar(
                "SELECT id FROM local_project_statuses WHERE project_id=? AND name=?",
            )
            .bind(project)
            .bind(name)
            .fetch_one(&pool)
            .await
            .unwrap();
            sqlx::query("UPDATE local_issues SET status_id=? WHERE id=?")
                .bind(status)
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
            assert!(
                archive_generated_for_pool(&pool, &ws, || async { Ok(true) })
                    .await
                    .is_err()
            );
            assert_issue(&pool, id, status, false).await;
            assert!(
                !Workspace::find_by_id(&pool, ws.id)
                    .await
                    .unwrap()
                    .unwrap()
                    .archived
            );
            let result: String = sqlx::query_scalar(
                "SELECT attempt_result FROM generated_issue_workspaces WHERE workspace_id=?",
            )
            .bind(ws.id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert!(result.contains(if name == "Cancelled" {
                "cancelled by operator"
            } else {
                "has not reached Done"
            }));
        }
    }

    #[tokio::test]
    async fn generated_integration_retains_done_issue_and_worktree_on_release_and_startup() {
        use services::services::workspace_usage::{release_completed, release_completed_workspace};

        for startup in [false, true] {
            let (_root, pool, ws, _, id, status) = generated_fixture(INTEGRATION).await;
            // Current Auto-merge workspaces are already interactive.
            assert!(
                release_completed_workspace(&pool, ws.id)
                    .await
                    .unwrap()
                    .is_none()
            );
            sqlx::query("UPDATE workspaces SET usage='execution_only' WHERE id=?")
                .bind(ws.id)
                .execute(&pool)
                .await
                .unwrap();
            let released = if startup {
                release_completed(&pool).await.unwrap().pop().unwrap()
            } else {
                release_completed_workspace(&pool, ws.id)
                    .await
                    .unwrap()
                    .unwrap()
            };
            archive_generated_for_pool(&pool, &released, || async {
                panic!("Auto-merge cannot claim archive eligibility")
            })
            .await
            .unwrap();
            let retained = Workspace::find_by_id(&pool, ws.id).await.unwrap().unwrap();
            assert!(
                !retained.is_execution_only() && !retained.archived && !retained.worktree_deleted
            );
            assert_eq!(retained.execution_owner, ws.execution_owner);
            assert!(std::path::Path::new(ws.container_ref.as_ref().unwrap()).exists());
            assert_issue(&pool, id, status, false).await;
            let archive_attempt: Option<String> = sqlx::query_scalar(
                "SELECT attempt_result FROM generated_issue_workspaces WHERE workspace_id=?",
            )
            .bind(ws.id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert!(archive_attempt.is_none());
            assert!(release_completed(&pool).await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn generated_archive_runs_only_on_owner_release_transition() {
        let (_root, pool, ws, _, id, status) = generated_fixture(OPENWIKI_SYNC).await;
        sqlx::query("UPDATE workspaces SET usage='execution_only' WHERE id=?")
            .bind(ws.id)
            .execute(&pool)
            .await
            .unwrap();
        let released = services::services::workspace_usage::release_completed(&pool)
            .await
            .unwrap();
        assert_eq!(released.len(), 1);
        archive_generated_for_pool(&pool, &released[0], || async { Ok(true) })
            .await
            .unwrap();
        assert_issue(&pool, id, status, true).await;
        assert!(
            services::services::workspace_usage::release_completed(&pool)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn issue_archive_retains_both_owners() -> anyhow::Result<()> {
        if !archive::tests::in_retry_test_instance() {
            return Ok(());
        }
        let (_root, pool, ws, repo, _) = fixture().await;
        let (_guard, mut notifications) = crate::outbound::observe(&pool);
        let tree = std::path::Path::new(ws.container_ref.as_ref().unwrap());
        let files = services::services::file::FileService::new(pool.clone());
        let local = files
            .store_workspace_file(b"local", "local.txt", ws.id, tree)
            .await?;
        let (project, id, _) = issue(&pool, ProjectStatusKind::Ready).await;
        link(&pool, ws.id, project, id).await;
        crate::change_manifests::tests::publish_fixture(&pool, repo.id, ws.id, id, Uuid::new_v4())
            .await;
        let shared = files
            .store_workspace_file(b"issue", "issue.txt", ws.id, tree)
            .await?;
        sqlx::query("CREATE TRIGGER reject_archive_cleanup BEFORE INSERT ON attachment_cleanup BEGIN SELECT RAISE(ABORT,'unexpected original cleanup'); END").execute(&pool).await?;
        let copies = tree.join(utils::path::LVK_ATTACHMENTS_DIR);
        let request = prepare(&pool, project, id, false).await;
        archive_scoped(&pool, id, &request, ConfirmationScope::Local, |_| async {
            Ok(true)
        })
        .await?;
        assert_eq!(std::fs::read(copies.join(&shared.file_path))?, b"issue");
        assert_eq!(std::fs::read(copies.join(&local.file_path))?, b"local");
        unarchive(&pool, project, id, None).await?;

        let token = archive::prepare_scoped(&pool, &ws, ConfirmationScope::Local, true).await?;
        archive::archive_scoped(
            &pool,
            ws.id,
            token.confirmation_token,
            ConfirmationScope::Local,
            || async { Ok(true) },
        )
        .await?;
        assert!(!tree.exists());
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM repository_change_manifests WHERE workspace_id=?"
            )
            .bind(ws.id)
            .fetch_one(&pool)
            .await?,
            1
        );
        for branch in ["second", "third"] {
            let child = Workspace::create(
                &pool,
                &CreateWorkspace {
                    branch: branch.into(),
                    name: None,
                },
                Uuid::new_v4(),
            )
            .await?;
            link(&pool, child.id, project, id).await;
        }
        for expected in [2, 0] {
            let request = prepare(&pool, project, id, true).await;
            let result = archive_scoped(&pool, id, &request, ConfirmationScope::Local, |_| async {
                Ok(true)
            })
            .await?;
            assert_eq!(result["workspaces"].as_array().unwrap().len(), expected);
            assert!(result.get("attachment_cleanup_completed").is_none());
            for (original, bytes) in [(&shared, b"issue"), (&local, b"local")] {
                let record = files
                    .history_file(ws.id, &original.file_path)
                    .await?
                    .unwrap();
                assert_eq!(record.id, original.id);
                assert!(record.deleted_at.is_none() && !record.deletion_pending);
                assert_eq!(files.read_original(&record)?, bytes);
            }
            assert!(!tree.exists());
            unarchive(&pool, project, id, None).await?;
            assert!(Workspace::find_by_id(&pool, ws.id).await?.unwrap().archived);
        }
        let names: Vec<_> = std::iter::from_fn(|| notifications.try_recv().ok())
            .map(|e| e.name())
            .collect();
        assert_eq!(
            names,
            [
                "issue.archived",
                "workspace.archived",
                "issue.archived",
                "workspace.archived",
                "workspace.archived",
                "issue.archived"
            ]
        );
        Workspace::set_archived(&pool, ws.id, false).await?;
        workspace_manager::WorkspaceManager::ensure_workspace_exists(
            tree,
            &[workspace_manager::RepoWorkspaceInput::new(
                repo,
                "main".into(),
            )],
            &ws.branch,
        )
        .await?;
        files.copy_workspace_files(tree, ws.id).await?;
        assert_eq!(std::fs::read(copies.join(shared.file_path))?, b"issue");
        assert_eq!(std::fs::read(copies.join(local.file_path))?, b"local");
        Ok(())
    }

    #[tokio::test]
    async fn issue_archive_missing_running_receipt_prevents_cleanup() {
        let (_root, pool, ws, _, _) = fixture().await;
        let (project, id, status) = issue(&pool, ProjectStatusKind::Ready).await;
        link(&pool, ws.id, project, id).await;
        // No running receipt exists for this operation ID.
        let result = archive_current(
            &pool,
            project,
            id,
            true,
            (&local_operations(&pool), Uuid::new_v4()),
            None,
            |_| async { Ok(true) },
        )
        .await;
        assert!(result.is_err());
        assert!(std::path::Path::new(ws.container_ref.as_ref().unwrap()).exists());
        assert_issue(&pool, id, status, false).await;
    }

    #[tokio::test]
    async fn generated_wiki_success_replay_and_manual_unarchive() {
        if !archive::tests::in_retry_test_instance() {
            return;
        }
        let (_root, pool, ws, project, id, status) = generated_fixture(OPENWIKI_SYNC).await;
        let files = services::services::file::FileService::new(pool.clone());
        let original = files
            .store_issue_file(b"evidence", "auto.txt", project, id)
            .await
            .unwrap();
        sqlx::query("UPDATE local_issues SET updated_at='2100-01-01 00:00:00.000' WHERE id=?")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        archive_generated_for_pool(&pool, &ws, || async { Ok(true) })
            .await
            .unwrap();
        assert_issue(&pool, id, status, true).await;
        let record = super::super::issue_attachments::find(&pool, project, id, original.id)
            .await
            .unwrap();
        assert!(record.deleted_at.is_none() && !record.deletion_pending);
        assert_eq!(files.read_original(&record).unwrap(), b"evidence");
        let revision: String = sqlx::query_scalar("SELECT updated_at FROM local_issues WHERE id=?")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(revision, "2100-01-01 00:00:00.001");
        let archived = Workspace::find_by_id(&pool, ws.id).await.unwrap().unwrap();
        assert!(archived.archived && archived.worktree_deleted);
        unarchive(&pool, project, id, None).await.unwrap();
        Workspace::set_archived(&pool, ws.id, false).await.unwrap();
        archive_generated_for_pool(&pool, &ws, || async {
            panic!("replay must not attempt cleanup")
        })
        .await
        .unwrap();
        assert_issue(&pool, id, status, false).await;
        assert!(
            !Workspace::find_by_id(&pool, ws.id)
                .await
                .unwrap()
                .unwrap()
                .archived
        );
    }

    #[tokio::test]
    async fn generated_archive_revision_overflow_preserves_issue_and_worktree() {
        let (_root, pool, ws, _, id, status) = generated_fixture(OPENWIKI_SYNC).await;
        sqlx::query(
            "UPDATE local_issues SET updated_at='9999-12-31T23:59:59.999+00:00' WHERE id=?",
        )
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
        assert!(
            archive_generated_for_pool(&pool, &ws, || async { Ok(true) })
                .await
                .is_err()
        );
        assert_issue(&pool, id, status, false).await;
        let stored = Workspace::find_by_id(&pool, ws.id).await.unwrap().unwrap();
        assert!(!stored.archived && !stored.worktree_deleted);
        assert!(std::path::Path::new(ws.container_ref.as_ref().unwrap()).exists());
    }

    #[tokio::test]
    async fn generated_wiki_noop_releases_and_archives_with_matching_run() {
        let (_root, pool, ws, _, id, status) = generated_fixture(OPENWIKI_SYNC).await;
        let mut owner = ws.execution_owner.unwrap();
        let result = owner.result.as_mut().unwrap();
        result.wiki_commit = None;
        result.no_op = true;
        sqlx::query("UPDATE workspaces SET execution_owner=?, usage='execution_only' WHERE id=?")
            .bind(owner)
            .bind(ws.id)
            .execute(&pool)
            .await
            .unwrap();
        let released =
            services::services::workspace_usage::release_completed_workspace(&pool, ws.id)
                .await
                .unwrap()
                .unwrap();
        archive_generated_for_pool(&pool, &released, || async { Ok(true) })
            .await
            .unwrap();
        assert_issue(&pool, id, status, true).await;
    }

    #[tokio::test]
    async fn generated_archive_refuses_busy_owner_mismatch_and_aba() {
        for case in [
            "busy",
            "db_busy",
            "owner",
            "run",
            "repository",
            "aba",
            "manual",
            "ordinary",
            "failed_run",
        ] {
            let (_root, pool, ws, project, id, status) = generated_fixture(OPENWIKI_SYNC).await;
            match case {
                "db_busy" => {
                    sqlx::query("INSERT INTO execution_processes(id,session_id,run_reason,status) SELECT ?,id,'devserver','running' FROM sessions WHERE workspace_id=?")
                        .bind(Uuid::new_v4()).bind(ws.id).execute(&pool).await.unwrap();
                }
                "owner" => {
                    sqlx::query("UPDATE workspaces SET execution_owner=json_set(execution_owner,'$.kind','integration') WHERE id=?").bind(ws.id).execute(&pool).await.unwrap();
                }
                "run" => {
                    sqlx::query("UPDATE generated_issue_workspaces SET owner_run_id=?")
                        .bind(Uuid::new_v4().to_string())
                        .execute(&pool)
                        .await
                        .unwrap();
                }
                "repository" => {
                    sqlx::query("UPDATE generated_issue_workspaces SET repository_id=?")
                        .bind(Uuid::new_v4())
                        .execute(&pool)
                        .await
                        .unwrap();
                }
                "aba" => {
                    sqlx::query("DELETE FROM local_workspace_links WHERE workspace_id=?")
                        .bind(ws.id)
                        .execute(&pool)
                        .await
                        .unwrap();
                    link(&pool, ws.id, project, id).await;
                }
                "manual" => {
                    sqlx::query("UPDATE local_issues SET archived=1 WHERE id=?")
                        .bind(id)
                        .execute(&pool)
                        .await
                        .unwrap();
                    unarchive(&pool, project, id, None).await.unwrap();
                }
                "ordinary" => {
                    sqlx::query("DELETE FROM generated_issue_workspaces")
                        .execute(&pool)
                        .await
                        .unwrap();
                }
                "failed_run" => {
                    sqlx::query("UPDATE agent_runs SET status='failed' WHERE workspace_id=?")
                        .bind(ws.id)
                        .execute(&pool)
                        .await
                        .unwrap();
                }
                _ => {}
            }
            let _ = archive_generated_for_pool(&pool, &ws, || async { Ok(case != "busy") }).await;
            assert_issue(&pool, id, status, false).await;
            assert!(
                !Workspace::find_by_id(&pool, ws.id)
                    .await
                    .unwrap()
                    .unwrap()
                    .archived,
                "{case}"
            );
            assert!(std::path::Path::new(ws.container_ref.as_ref().unwrap()).exists());
        }
    }

    #[tokio::test]
    async fn generated_archive_invalidates_intervention_after_claim_before_deletion() {
        for intervention in [
            "unarchive",
            "archive_unarchive",
            "link_aba",
            "owner_aba",
            "path_aba",
        ] {
            let (_root, pool, ws, project, id, status) = generated_fixture(OPENWIKI_SYNC).await;
            let result = archive_generated_for_pool(&pool, &ws, || async {
                let started: String = sqlx::query_scalar(
                    "SELECT attempt_result FROM generated_issue_workspaces WHERE workspace_id=?",
                )
                .bind(ws.id)
                .fetch_one(&pool)
                .await
                .unwrap();
                assert_eq!(started, "attempt started; outcome may be uncertain");
                match intervention {
                    "unarchive" | "archive_unarchive" => {
                        // Inject the DB intervention directly. The public unarchive
                        // now waits for the Issue lock held by this very callback.
                        if intervention == "archive_unarchive" {
                            sqlx::query("UPDATE local_issues SET archived=1 WHERE id=?")
                                .bind(id)
                                .execute(&pool)
                                .await
                                .unwrap();
                        }
                        sqlx::query("UPDATE local_issues SET archived=0 WHERE id=?")
                            .bind(id)
                            .execute(&pool)
                            .await
                            .unwrap();
                    }
                    "link_aba" => {
                        sqlx::query("DELETE FROM local_workspace_links WHERE workspace_id=?")
                            .bind(ws.id)
                            .execute(&pool)
                            .await
                            .unwrap();
                        link(&pool, ws.id, project, id).await;
                    }
                    "owner_aba" => {
                        sqlx::query("UPDATE workspaces SET execution_owner=NULL WHERE id=?")
                            .bind(ws.id)
                            .execute(&pool)
                            .await
                            .unwrap();
                        sqlx::query("UPDATE workspaces SET execution_owner=? WHERE id=?")
                            .bind(ws.execution_owner.clone())
                            .bind(ws.id)
                            .execute(&pool)
                            .await
                            .unwrap();
                    }
                    "path_aba" => {
                        sqlx::query("UPDATE workspaces SET container_ref=NULL WHERE id=?")
                            .bind(ws.id)
                            .execute(&pool)
                            .await
                            .unwrap();
                        sqlx::query("UPDATE workspaces SET container_ref=? WHERE id=?")
                            .bind(&ws.container_ref)
                            .bind(ws.id)
                            .execute(&pool)
                            .await
                            .unwrap();
                    }
                    _ => unreachable!(),
                }
                Ok(true)
            })
            .await;
            assert!(result.is_err(), "{intervention}");
            assert_issue(&pool, id, status, false).await;
            assert!(
                !Workspace::find_by_id(&pool, ws.id)
                    .await
                    .unwrap()
                    .unwrap()
                    .archived
            );
            assert!(std::path::Path::new(ws.container_ref.as_ref().unwrap()).exists());
            archive_generated_for_pool(&pool, &ws, || async {
                panic!("invalidated attempt must not replay")
            })
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn generated_archive_preserves_other_workspace_and_issue_status() {
        let (_root, pool, ws, project, id, status) = generated_fixture(OPENWIKI_SYNC).await;
        let other = Workspace::create(
            &pool,
            &CreateWorkspace {
                branch: "ordinary".into(),
                name: None,
            },
            Uuid::new_v4(),
        )
        .await
        .unwrap();
        link(&pool, other.id, project, id).await;
        archive_generated_for_pool(&pool, &ws, || async { Ok(true) })
            .await
            .unwrap();
        assert_issue(&pool, id, status, false).await;
        assert!(
            Workspace::find_by_id(&pool, ws.id)
                .await
                .unwrap()
                .unwrap()
                .archived
        );
        assert!(
            !Workspace::find_by_id(&pool, other.id)
                .await
                .unwrap()
                .unwrap()
                .archived
        );
    }

    #[tokio::test]
    async fn issue_archive_zero_targets_all_statuses_preserve_status_and_unarchive_only_issue() {
        let (_root, pool, ws, _repo, _session) = fixture().await;
        for (kind, ..) in ProjectStatusKind::DEFAULTS {
            let (project, id, status) = issue(&pool, kind).await;
            assert_issue(&pool, id, status, false).await;
            sqlx::query("UPDATE local_issues SET updated_at='2100-01-01 00:00:00.000' WHERE id=?")
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
            let request = prepare(&pool, project, id, true).await;
            let result = archive_scoped(&pool, id, &request, ConfirmationScope::Local, |_| async {
                Ok(true)
            })
            .await
            .unwrap();
            assert_eq!(result["workspaces"], json!([]));
            assert_issue(&pool, id, status, true).await;
            let revision: String =
                sqlx::query_scalar("SELECT updated_at FROM local_issues WHERE id=?")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(revision, "2100-01-01 00:00:00.001");
            unarchive(&pool, project, id, None).await.unwrap();
            assert_issue(&pool, id, status, false).await;
        }
        assert!(
            !Workspace::find_by_id(&pool, ws.id)
                .await
                .unwrap()
                .unwrap()
                .archived
        );
        assert!(std::path::Path::new(ws.container_ref.as_ref().unwrap()).exists());
    }
    #[tokio::test]
    async fn issue_archive_and_unarchive_advance_transferred_leap_second() {
        let (_root, pool, _, _, _) = fixture().await;
        let (project, id, status) = issue(&pool, ProjectStatusKind::Ready).await;
        let seed_leap_second = || {
            sqlx::query(
                "UPDATE local_issues SET updated_at='2099-12-31T23:59:60.500+00:00' WHERE id=?",
            )
            .bind(id)
            .execute(&pool)
        };
        let assert_revision = || async {
            let revision: String =
                sqlx::query_scalar("SELECT updated_at FROM local_issues WHERE id=?")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(revision, "2100-01-01 00:00:00.501");
        };
        seed_leap_second().await.unwrap();
        let request = prepare(&pool, project, id, false).await;
        archive_scoped(&pool, id, &request, ConfirmationScope::Local, |_| async {
            Ok(true)
        })
        .await
        .unwrap();
        assert_issue(&pool, id, status, true).await;
        assert_revision().await;

        seed_leap_second().await.unwrap();
        unarchive(&pool, project, id, None).await.unwrap();
        assert_issue(&pool, id, status, false).await;
        assert_revision().await;
    }
    #[tokio::test]
    async fn issue_archive_checkbox_off_allows_busy_workspace_and_retains_everything() {
        let (_root, pool, ws, _repo, session) = fixture().await;
        let (project, id, status) = issue(&pool, ProjectStatusKind::Ready).await;
        link(&pool, ws.id, project, id).await;
        sqlx::query("INSERT INTO execution_processes(id,session_id,run_reason,status) VALUES(?,?,'devserver','running')").bind(Uuid::new_v4()).bind(session.id).execute(&pool).await.unwrap();
        assert!(
            prepare_scoped(
                &pool,
                id,
                Prepare {
                    project_id: project,
                    archive_workspaces: true
                },
                ConfirmationScope::Local,
                |_| async { Ok(true) }
            )
            .await
            .is_err()
        );
        let request = prepare(&pool, project, id, false).await;
        archive_scoped(&pool, id, &request, ConfirmationScope::Local, |_| async {
            panic!("OFF must not inspect scripts")
        })
        .await
        .unwrap();
        assert_issue(&pool, id, status, true).await;
        assert!(
            !Workspace::find_by_id(&pool, ws.id)
                .await
                .unwrap()
                .unwrap()
                .archived
        );
        assert!(std::path::Path::new(ws.container_ref.as_ref().unwrap()).exists());
        // Later workflow transitions remain writable without unarchiving Issue.
        let statuses = super::super::ensure_default_statuses(&pool, project)
            .await
            .unwrap();
        let in_progress = statuses
            .iter()
            .find(|status| status.kind == Some(ProjectStatusKind::InProgress))
            .unwrap()
            .id;
        sqlx::query("UPDATE local_issues SET status_id=? WHERE id=?")
            .bind(in_progress)
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        assert_issue(&pool, id, in_progress, true).await;
    }
    #[tokio::test]
    async fn issue_archive_multiple_targets_busy_one_rejects_all_before_mutation() {
        let (_root, pool, ws, _repo, _session) = fixture().await;
        let (project, id, status) = issue(&pool, ProjectStatusKind::Done).await;
        link(&pool, ws.id, project, id).await;
        let second = Workspace::create(
            &pool,
            &CreateWorkspace {
                branch: "second".into(),
                name: None,
            },
            Uuid::from_u128(u128::MAX),
        )
        .await
        .unwrap();
        link(&pool, second.id, project, id).await;
        let request = prepare(&pool, project, id, true).await;
        assert!(
            archive_scoped(
                &pool,
                id,
                &request,
                ConfirmationScope::Local,
                |target| async move { Ok(target != second.id) }
            )
            .await
            .is_err()
        );
        assert_issue(&pool, id, status, false).await;
        assert!(
            !Workspace::find_by_id(&pool, ws.id)
                .await
                .unwrap()
                .unwrap()
                .archived
        );
        assert!(
            !Workspace::find_by_id(&pool, second.id)
                .await
                .unwrap()
                .unwrap()
                .archived
        );
        assert!(std::path::Path::new(ws.container_ref.as_ref().unwrap()).exists());
        let request = prepare(&pool, project, id, true).await;
        let result = archive_scoped(&pool, id, &request, ConfirmationScope::Local, |_| async {
            Ok(true)
        })
        .await
        .unwrap();
        assert_eq!(result["workspaces"].as_array().unwrap().len(), 2);
        assert_issue(&pool, id, status, true).await;
        unarchive(&pool, project, id, None).await.unwrap();
        assert!(
            Workspace::find_by_id(&pool, ws.id)
                .await
                .unwrap()
                .unwrap()
                .archived
        );
        assert!(!std::path::Path::new(ws.container_ref.as_ref().unwrap()).exists());
    }
    #[tokio::test]
    async fn issue_archive_link_aba_and_changed_path_require_confirmation_again() {
        let (_root, pool, ws, _repo, _session) = fixture().await;
        let (project, id, status) = issue(&pool, ProjectStatusKind::Ready).await;
        link(&pool, ws.id, project, id).await;
        let request = prepare(&pool, project, id, true).await;
        sqlx::query("DELETE FROM local_workspace_links WHERE workspace_id=?")
            .bind(ws.id)
            .execute(&pool)
            .await
            .unwrap();
        link(&pool, ws.id, project, id).await;
        assert!(
            archive_scoped(&pool, id, &request, ConfirmationScope::Local, |_| async {
                Ok(true)
            })
            .await
            .is_err()
        );
        let request = prepare(&pool, project, id, true).await;
        sqlx::query("UPDATE workspaces SET branch='changed' WHERE id=?")
            .bind(ws.id)
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            archive_scoped(&pool, id, &request, ConfirmationScope::Local, |_| async {
                Ok(true)
            })
            .await
            .is_err()
        );
        assert_issue(&pool, id, status, false).await;
        assert!(std::path::Path::new(ws.container_ref.as_ref().unwrap()).exists());
    }
    #[tokio::test]
    async fn issue_archive_cleanup_failure_commits_but_logical_failure_rolls_back_all() {
        for crash in [false, true] {
            let (root, pool, ws, _repo, _session) = fixture().await;
            let (project, id, status) = issue(&pool, ProjectStatusKind::Ready).await;
            link(&pool, ws.id, project, id).await;
            if crash {
                let second = Workspace::create(
                    &pool,
                    &CreateWorkspace {
                        branch: "second".into(),
                        name: None,
                    },
                    Uuid::from_u128(u128::MAX),
                )
                .await
                .unwrap();
                link(&pool, second.id, project, id).await;
                sqlx::query("CREATE TRIGGER injected_crash BEFORE UPDATE OF archived ON workspaces WHEN NEW.id=x'ffffffffffffffffffffffffffffffff' BEGIN SELECT RAISE(ABORT,'injected database failure'); END").execute(&pool).await.unwrap();
            } else {
                let invalid = root.path().join("not-directory");
                std::fs::write(&invalid, "retain").unwrap();
                Workspace::update_container_ref(&pool, ws.id, invalid.to_str().unwrap())
                    .await
                    .unwrap();
            }
            let request = prepare(&pool, project, id, true).await;
            let (_observer, mut events) = crate::outbound::observe(&pool);
            let value = archive_scoped(&pool, id, &request, ConfirmationScope::Local, |_| async {
                Ok(true)
            })
            .await;
            if crash {
                assert!(value.is_err());
                assert_issue(&pool, id, status, false).await;
                assert!(std::path::Path::new(ws.container_ref.as_ref().unwrap()).exists());
                assert!(events.try_recv().is_err());
                for target in [ws.id, Uuid::from_u128(u128::MAX)] {
                    assert!(
                        !Workspace::find_by_id(&pool, target)
                            .await
                            .unwrap()
                            .unwrap()
                            .archived
                    );
                }
            } else {
                let value = value.unwrap();
                assert_issue(&pool, id, status, true).await;
                assert!(
                    value["workspaces"][0]["deletion_error"]
                        .as_str()
                        .unwrap()
                        .contains("物理削除に失敗")
                );
                assert!(
                    !Workspace::find_by_id(&pool, ws.id)
                        .await
                        .unwrap()
                        .unwrap()
                        .worktree_deleted
                );
            }
        }
    }
    #[tokio::test]
    async fn issue_archive_refuses_new_links_preserves_existing_links_and_checks_token_scope() {
        let (_root, pool, ws, _repo, _session) = fixture().await;
        let (project, id, status) = issue(&pool, ProjectStatusKind::Ready).await;
        link(&pool, ws.id, project, id).await;
        let request = prepare(&pool, project, id, false).await;
        assert!(
            archive_scoped(
                &pool,
                id,
                &request,
                ConfirmationScope::WorkspaceOperation {
                    project: Some(project)
                },
                |_| async { Ok(true) }
            )
            .await
            .is_err()
        );
        archive_scoped(&pool, id, &request, ConfirmationScope::Local, |_| async {
            Ok(true)
        })
        .await
        .unwrap();
        assert!(require_unarchived(&pool, project, id).await.is_err());
        let second = Workspace::create(
            &pool,
            &CreateWorkspace {
                branch: "second".into(),
                name: None,
            },
            Uuid::new_v4(),
        )
        .await
        .unwrap();
        assert!(
            sqlx::query(
                "INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)"
            )
            .bind(second.id)
            .bind(project)
            .bind(id)
            .execute(&pool)
            .await
            .is_err()
        );
        // A workflow reusing its existing link is allowed; no automatic unarchive.
        sqlx::query("INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?) ON CONFLICT(workspace_id) DO UPDATE SET issue_id=excluded.issue_id").bind(ws.id).bind(project).bind(id).execute(&pool).await.unwrap();
        assert_issue(&pool, id, status, true).await;
        let row =
            sqlx::query("SELECT count(*) AS n FROM local_workspace_links WHERE workspace_id=?")
                .bind(ws.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(row.get::<i64, _>("n"), 1);
    }
    #[test]
    fn archive_public_errors_keep_physical_facts_without_source_text() {
        let marker = "SELECT secret FROM /private/database";
        let value = uncertain(
            marker,
            vec![json!({"workspace_id":Uuid::new_v4(),"archived":true,"worktree_deleted":true})],
        );
        assert_eq!(value["error"]["outcome"], "unknown");
        assert_eq!(value["physical_results"][0]["worktree_deleted"], true);
        assert!(value["physical_results"][0].get("archived").is_none());
        assert!(!value.to_string().contains(marker));
        let (status, value) = outcome(Err(ApiError::Conflict(marker.into())));
        assert_eq!(status, "failed");
        assert_eq!(value["error"]["category"], "conflict");
        assert!(!value.to_string().contains(marker));
    }
}
