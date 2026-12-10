//! Permanent deletion uses the existing Workspace deletion/cleanup services.
//! Confirmation fixes the DB history and physical destination before admission.
use std::{
    collections::{BTreeSet, HashMap},
    sync::LazyLock,
    time::{Duration, Instant},
};

use anyhow::ensure;
use db::{
    models::{file::AttachmentOwner, workspace::Workspace, workspace_repo::WorkspaceRepo},
    ui_changes::{UiChange, commit_many},
};
use deployment::Deployment;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use utils::mcp_error::Category;
use uuid::Uuid;

use super::{
    Remote, errors,
    read::{arguments, definition},
};
use crate::routes::{
    local_remote::issue_delete,
    workspaces::{
        archive, archive_processes,
        branch_delete::{self, BranchTarget},
    },
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Prepare {
    workspace_id: Uuid,
    /// Include eligible local branches. A retained local branch or tag must contain each tip.
    #[serde(default)]
    delete_branches: bool,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Confirm {
    confirmation_token: Uuid,
    request_id: Uuid,
}

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    vec![
        definition::<Prepare>(
            "prepare_workspace_delete",
            "Preview permanent Workspace deletion and obtain a confirmation token. Optionally include its local Git branches. This operation does not delete anything.",
        ),
        definition::<Confirm>(
            "confirm_workspace_delete",
            "Permanently delete the confirmed Workspace using its confirmation token, including its records, execution history, owned attachment originals and LVK-managed working directory. Delete or retain local Git branches according to the confirmed selection. Preserve Project shared storage.",
        ),
    ]
}

struct Prepared {
    owner: String,
    workspace: Uuid,
    project: Option<Uuid>,
    snapshot: Value,
    branches: Option<Vec<BranchTarget>>,
    expires: Instant,
}
static PREPARED: LazyLock<Mutex<HashMap<Uuid, Prepared>>> = LazyLock::new(Mutex::default);

async fn snapshot(
    remote: &Remote,
    conn: &mut sqlx::SqliteConnection,
    id: Uuid,
    delete_branches: bool,
) -> anyhow::Result<(Workspace, Option<Uuid>, Value, Option<Vec<BranchTarget>>)> {
    let (project, issue) = remote.workspace_membership_on(conn, id).await?;
    archive::check_idle(conn, id).await?;
    let ws = Workspace::find_by_id(&mut *conn, id)
        .await?
        .ok_or_else(|| errors::rejection(Category::NotFound))?;
    ws.require_interactive()?;
    archive_processes::check(ws.container_ref.as_deref()).await?;
    let repos = WorkspaceRepo::find_repos_for_workspace(&mut *conn, id).await?;
    let path = if ws.can_delete_container_path() && ws.container_ref.is_some() {
        let base = worktree_manager::WorktreeManager::get_worktree_base_dir_read_only()?;
        let p = issue_delete::owned_container_path(&ws, &repos, &base)
            .ok_or_else(|| errors::rejection(Category::Conflict))?;
        ensure!(
            issue_delete::registered_path_conflict(conn, id, &p)
                .await?
                .is_none()
                && issue_delete::checkouts_are_owned(&ws, &repos, &p),
            errors::rejection(Category::Conflict)
        );
        Some(p)
    } else {
        None
    };
    let history:Vec<(i64,Uuid)>=sqlx::query_as("SELECT 0,id FROM sessions WHERE workspace_id=?1 UNION ALL SELECT 1,id FROM agent_runs WHERE workspace_id=?1 UNION ALL SELECT 2,id FROM attachments WHERE workspace_id=?1 AND deleted_at IS NULL ORDER BY 1,2").bind(id).fetch_all(&mut *conn).await?;
    let mut repositories = repos
        .iter()
        .map(|r| (r.id, &r.path, &r.name, &r.worktree_name))
        .collect::<Vec<_>>();
    repositories.sort_by_key(|r| r.0);
    let snapshot = json!({"workspace_id":id,"project_id":project,"issue_id":issue,"name":ws.name,"branch":ws.branch,"kind":ws.workspace_kind,"ownership":ws.container_ownership,"container":ws.container_ref,"managed_path":path,"repositories":repositories,"history":history});
    let branches = if delete_branches {
        ensure!(
            ws.can_delete_container_path() && !ws.is_direct_folder(),
            errors::rejection_with_message(
                Category::Conflict,
                "Branch deletion requires a managed Git Workspace"
            )
        );
        let context = workspace_manager::WorkspaceDeletionContext {
            workspace_id: id,
            branch_name: ws.branch.clone(),
            workspace_dir: path,
            repositories: repos,
            repo_paths: Vec::new(),
            session_ids: Vec::new(),
        };
        Some(branch_delete::prepare(conn, &[context]).await?)
    } else {
        None
    };
    Ok((ws, project, snapshot, branches))
}

pub(super) async fn call(
    remote: &Remote,
    owner: String,
    name: &str,
    input: Value,
) -> anyhow::Result<Value> {
    let runtime = remote
        .runtime
        .clone()
        .ok_or_else(|| errors::rejection(Category::Unavailable))?;
    if name == "prepare_workspace_delete" {
        let a: Prepare = arguments(input)?;
        let _guard = services::services::workspace_lifecycle::lock(a.workspace_id).await;
        ensure!(
            runtime.archive_scripts_settled(a.workspace_id).await?,
            errors::rejection(Category::Busy)
        );
        let mut tx = remote.pool.begin().await?;
        let (ws, project, snap, branches) =
            snapshot(remote, &mut tx, a.workspace_id, a.delete_branches).await?;
        tx.rollback().await?;
        let token = Uuid::new_v4();
        let history = snap["history"].as_array().unwrap();
        let count = |k: i64| history.iter().filter(|row| row[0] == k).count();
        let result = json!({"workspace_id":ws.id,"name":ws.name,"branch":ws.branch,"managed_path":snap["managed_path"],"session_count":count(0),"run_count":count(1),"attachment_count":count(2),"confirmation_token":token,"expires_at":chrono::Utc::now()+chrono::Duration::minutes(10),"delete_branches":a.delete_branches,"branches":branches.as_deref().unwrap_or_default(),"managed_files_warning":snap["managed_path"].is_string().then_some(branch_delete::MANAGED_FILES_WARNING),"message":if a.delete_branches {"Confirm permanent removal of the Workspace and the listed local branches. External folders are kept."}else{"Confirm permanent removal of this Workspace and its history. Keep Git branches and external folders."}});
        let mut tokens = PREPARED.lock().await;
        tokens.retain(|_, p| p.expires > Instant::now());
        tokens.insert(
            token,
            Prepared {
                owner,
                workspace: ws.id,
                project,
                snapshot: snap,
                branches,
                expires: Instant::now() + Duration::from_secs(600),
            },
        );
        return Ok(result);
    }
    let a: Confirm = arguments(input.clone())?;
    let store = remote.operations();
    if let Some(receipt) = store.replay(&owner, a.request_id, name, &input).await? {
        if let Some(p) = receipt.project_id {
            remote.require_project(p).await?;
        }
        return Ok(remote.receipt_value(receipt));
    }
    let (id, project, targets) = PREPARED
        .lock()
        .await
        .get(&a.confirmation_token)
        .filter(|p| p.owner == owner && p.expires > Instant::now())
        .map(|p| {
            (
                p.workspace,
                p.project,
                if let Some(branches) = &p.branches {
                    json!({"workspace_id":p.workspace,"branches":branches})
                } else {
                    json!({"workspace_id":p.workspace})
                },
            )
        })
        .ok_or_else(|| {
            errors::rejection_with_message(
                Category::Conflict,
                "Confirmation unavailable; check get_operation before preparing again",
            )
        })?;
    let delete_branches = targets.get("branches").is_some();
    let owned = remote.clone();
    let remote_owner = owner.clone();
    let token = a.confirmation_token;
    let execute = move |_| async move {
        let result=async {
            let d=runtime.deployment().ok_or_else(||errors::rejection(Category::Unavailable))?;
            let _admission=services::services::integration_admission::MUTATIONS.lock().await;
            let _guard=services::services::workspace_lifecycle::lock(id).await;
            let p=PREPARED.lock().await.remove(&token).ok_or_else(||errors::rejection(Category::Conflict))?;
            ensure!(p.owner==owner && p.expires>Instant::now(),errors::rejection(Category::Conflict));
            ensure!(runtime.archive_scripts_settled(id).await?,errors::rejection(Category::Busy));
            let ws=Workspace::find_by_id(&owned.pool,id).await?.ok_or_else(||errors::rejection(Category::NotFound))?;
            let mut cleanup=d.workspace_manager().load_managed_workspace(ws).await?.prepare_deletion_context().await?;
            let mut tx=owned.pool.begin_with("BEGIN IMMEDIATE").await?;
            let (_, _, current, branches) = snapshot(&owned, &mut tx, id, p.branches.is_some()).await?;
            ensure!(current == p.snapshot && branches == p.branches, errors::rejection_with_message(Category::Conflict,"Deletion targets changed; prepare again"));
            if branches.is_some() {
                cleanup.workspace_dir = serde_json::from_value(current["managed_path"].clone())?;
                cleanup.repositories = WorkspaceRepo::find_repos_for_workspace(&mut *tx, id).await?;
                cleanup.session_ids = sqlx::query_scalar("SELECT id FROM sessions WHERE workspace_id=? ORDER BY id")
                    .bind(id).fetch_all(&mut *tx).await?;
            }
            workspace_manager::delete_workspace_record_in_transaction(&mut tx,id).await?;
            commit_many(tx,&owned.pool,[UiChange::All,UiChange::WorkspaceSessions(id)]).await.map_err(|e|
                if db::commit_definitely_rejected(&e) {anyhow::Error::from(e)} else {errors::unknown()}
            )?;
            if let Some(branches) = branches {
                let cleanup_errors = issue_delete::cleanup_confirmed(&owned.pool, cleanup, true, |context| async move {
                    workspace_manager::WorkspaceManager::cleanup_deleted_workspace(&context, &utils::assets::asset_dir()).await
                }).await;
                let originals = d.file().cleanup_originals(Some(AttachmentOwner::Workspace(id))).await;
                let cleaned = if cleanup_errors.is_empty() { BTreeSet::from([id]) } else { BTreeSet::new() };
                let (branches, branch_status) = branch_delete::finish(&owned.pool, branches, &cleaned).await;
                let status = if branch_status == "uncertain" {"uncertain"}
                    else if branch_status == "failed" || !cleanup_errors.is_empty() || originals.is_err() {"failed"}
                    else {"succeeded"};
                return Ok((status, json!({
                    "workspace_id":id,"database_deleted":true,
                    "outcome":match status {"uncertain"=>"uncertain", "failed"=>"partial", _=>"completed"},
                    "worktree_cleanup":if cleanup_errors.is_empty() {"completed"} else {"failed"},
                    "cleanup_errors":cleanup_errors,"branches":branches,
                    "original_cleanup":if originals.is_ok() {"completed"} else {"pending_retry"}
                })));
            }
            workspace_manager::WorkspaceManager::spawn_workspace_deletion_cleanup(cleanup,false);
            let originals=d.file().cleanup_originals(Some(AttachmentOwner::Workspace(id))).await;
            Ok::<_,anyhow::Error>(("succeeded", json!({"workspace_id":id,"database_deleted":true,"worktree_cleanup":"queued","original_cleanup":if originals.is_ok(){"completed"}else{"pending_retry"}})))
        }.await;
        match result {
            Ok(v) => v,
            Err(e) => {
                let diagnostic = errors::diagnostic(&e, !delete_branches);
                (
                    if diagnostic.outcome == utils::mcp_error::Outcome::Unknown {
                        "uncertain"
                    } else {
                        "failed"
                    },
                    json!({"error":diagnostic}),
                )
            }
        }
    };
    let receipt = store
        .submit_and_wait(
            remote_owner,
            a.request_id,
            project,
            name.into(),
            input,
            targets,
            execute,
        )
        .await?;
    Ok(remote.receipt_value(receipt))
}
