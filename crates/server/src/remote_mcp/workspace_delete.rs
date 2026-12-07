//! Permanent deletion uses the existing Workspace deletion/cleanup services.
//! Confirmation fixes the DB history and physical destination before admission.
use std::{
    collections::HashMap,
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
    workspaces::{archive, archive_processes},
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Prepare {
    workspace_id: Uuid,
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
            "Preview permanent deletion of Workspace history and managed files. Show the target to the human and obtain explicit confirmation.",
        ),
        definition::<Confirm>(
            "confirm_workspace_delete",
            "Delete only the confirmed Workspace using the expiring token. Branches, external folders and shared storage are preserved.",
        ),
    ]
}

struct Prepared {
    owner: String,
    workspace: Uuid,
    project: Option<Uuid>,
    snapshot: Value,
    expires: Instant,
}
static PREPARED: LazyLock<Mutex<HashMap<Uuid, Prepared>>> = LazyLock::new(Mutex::default);

async fn snapshot(
    remote: &Remote,
    conn: &mut sqlx::SqliteConnection,
    id: Uuid,
) -> anyhow::Result<(Workspace, Option<Uuid>, Value)> {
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
    let history:Vec<(i64,Uuid)>=sqlx::query_as("SELECT 0,id FROM sessions WHERE workspace_id=?1 UNION ALL SELECT 1,id FROM agent_runs WHERE workspace_id=?1 UNION ALL SELECT 2,id FROM attachments WHERE workspace_id=?1 AND deleted_at IS NULL ORDER BY 1,2").bind(id).fetch_all(conn).await?;
    let mut repositories = repos.iter().map(|r| (r.id, &r.path)).collect::<Vec<_>>();
    repositories.sort_by_key(|r| r.0);
    let snapshot = json!({"workspace_id":id,"project_id":project,"issue_id":issue,"name":ws.name,"branch":ws.branch,"kind":ws.workspace_kind,"ownership":ws.container_ownership,"container":ws.container_ref,"managed_path":path,"repositories":repositories,"history":history});
    Ok((ws, project, snapshot))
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
        let (ws, project, snap) =
            snapshot(remote, &mut *remote.pool.acquire().await?, a.workspace_id).await?;
        let token = Uuid::new_v4();
        let history = snap["history"].as_array().unwrap();
        let count = |k: i64| history.iter().filter(|row| row[0] == k).count();
        let result = json!({"workspace_id":ws.id,"name":ws.name,"branch":ws.branch,"managed_path":snap["managed_path"],"session_count":count(0),"run_count":count(1),"attachment_count":count(2),"confirmation_token":token,"expires_at":chrono::Utc::now()+chrono::Duration::minutes(10),"message":"Confirm permanent removal of this Workspace and its history. Keep Git branches and external folders."});
        let mut tokens = PREPARED.lock().await;
        tokens.retain(|_, p| p.expires > Instant::now());
        tokens.insert(
            token,
            Prepared {
                owner,
                workspace: ws.id,
                project,
                snapshot: snap,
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
    let (id, project) = PREPARED
        .lock()
        .await
        .get(&a.confirmation_token)
        .filter(|p| p.owner == owner && p.expires > Instant::now())
        .map(|p| (p.workspace, p.project))
        .ok_or_else(|| {
            errors::rejection_with_message(
                Category::Conflict,
                "Confirmation unavailable; check get_operation before preparing again",
            )
        })?;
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
            let cleanup=d.workspace_manager().load_managed_workspace(ws).await?.prepare_deletion_context().await?;
            let mut tx=owned.pool.begin_with("BEGIN IMMEDIATE").await?;
            ensure!(snapshot(&owned,&mut tx,id).await?.2==p.snapshot,errors::rejection(Category::Conflict));
            workspace_manager::delete_workspace_record_in_transaction(&mut tx,id).await?;
            commit_many(tx,&owned.pool,[UiChange::All,UiChange::WorkspaceSessions(id)]).await.map_err(|e|
                if db::commit_definitely_rejected(&e) {anyhow::Error::from(e)} else {errors::unknown()}
            )?;
            workspace_manager::WorkspaceManager::spawn_workspace_deletion_cleanup(cleanup,false);
            let originals=d.file().cleanup_originals(Some(AttachmentOwner::Workspace(id))).await;
            Ok::<_,anyhow::Error>(json!({"workspace_id":id,"database_deleted":true,"worktree_cleanup":"queued","original_cleanup":if originals.is_ok(){"completed"}else{"pending_retry"}}))
        }.await;
        match result {
            Ok(v) => ("succeeded", v),
            Err(e) => {
                let diagnostic = errors::diagnostic(&e, true);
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
            json!({"workspace_id":id}),
            execute,
        )
        .await?;
    Ok(remote.receipt_value(receipt))
}
