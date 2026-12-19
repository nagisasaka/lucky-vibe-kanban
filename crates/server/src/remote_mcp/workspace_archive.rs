use anyhow::ensure;
use axum::{Extension, Json, extract::State};
use db::models::{requests::UpdateWorkspace, session::Session, workspace::Workspace};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use utils::mcp_error::Category;
use uuid::Uuid;

use super::{
    Remote,
    auth::Principal,
    errors,
    read::{arguments, definition},
};
use crate::routes::workspaces::{archive, core, links};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Change {
    workspace_id: Uuid,
    request_id: Uuid,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Patch {
    workspace_id: Uuid,
    request_id: Uuid,
    name: Option<String>,
    pinned: Option<bool>,
    /// Omit to preserve the link. Null unlinks the current Issue.
    issue_id: Option<Uuid>,
    project_id: Option<Uuid>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Rename {
    session_id: Uuid,
    request_id: Uuid,
    name: Option<String>,
}

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    let mut tools = vec![
        definition::<Change>(
            "archive_workspace",
            "Archive this Workspace. Check that necessary commits have been collected on Main first. Uncollected results may be lost. A disconnected Worker retains its files. Keep the Workspace record, Session and Run history, Git branches and attachment originals. Unarchiving cannot recover uncommitted changes or files stored only there.",
        ),
        definition::<Change>(
            "unarchive_workspace",
            "Reactivate this Workspace. Former remote Workspaces reopen locally on Main from the Main working branch without contacting the old Worker or restoring uncollected changes. This cannot restore uncommitted changes, files lost with the working directory or previously deleted attachment originals.",
        ),
        definition::<Patch>(
            "update_workspace",
            "Change Workspace name, pin or Issue link. Unlink before selecting a different Issue.",
        ),
        definition::<Rename>(
            "update_session",
            "Set this Session’s display name; null clears it.",
        ),
    ];
    tools.extend(super::workspace_delete::tools());
    for t in &mut tools {
        if t.name == "prepare_workspace_delete" {
            continue;
        }
        let mut v = serde_json::to_value(&*t).unwrap();
        if t.name == "update_session" {
            v["inputSchema"]["required"]
                .as_array_mut()
                .unwrap()
                .push(json!("name"));
        }
        let destructive = matches!(
            t.name.as_ref(),
            "archive_workspace" | "confirm_workspace_delete"
        );
        v["annotations"] = json!({"readOnlyHint":false,"destructiveHint":destructive,"idempotentHint":true,"openWorldHint":false});
        v["_meta"] =
            json!({"securitySchemes":[{"type":"oauth2","scopes":["lvk:read","lvk:write"]}]});
        *t = serde_json::from_value(v).unwrap();
    }
    tools
}

pub(super) async fn call(
    remote: &Remote,
    principal: &Principal,
    name: &str,
    input: Value,
) -> anyhow::Result<Value> {
    ensure!(
        principal.allows("lvk:read")
            && (name == "prepare_workspace_delete" || principal.allows("lvk:write")),
        errors::rejection(Category::Permission)
    );
    let owner = remote.principal_key(principal);
    if matches!(
        name,
        "prepare_workspace_delete" | "confirm_workspace_delete"
    ) {
        return super::workspace_delete::call(remote, owner, name, input).await;
    }
    if name == "update_session" {
        let a: Rename = arguments(input.clone())?;
        ensure!(
            input.get("name").is_some()
                && a.name
                    .as_deref()
                    .is_none_or(|s| !s.trim().is_empty() && s.chars().count() <= 500),
            errors::rejection(Category::Validation)
        );
        let session = Session::find_by_id(&remote.pool, a.session_id)
            .await?
            .ok_or_else(|| errors::rejection(Category::NotFound))?;
        let (project, _) = remote.workspace_membership(session.workspace_id).await?;
        let owned = remote.clone();
        let receipt = remote
            .operations()
            .submit_and_wait(
                owner,
                a.request_id,
                project,
                name.into(),
                input,
                json!({"workspace_id":session.workspace_id,"session_id":session.id}),
                move |_| async move {
                    if owned
                        .workspace_membership(session.workspace_id)
                        .await
                        .map(|m| m.0)
                        .ok()
                        != Some(project)
                    {
                        return ("failed", json!({"code":"target_changed"}));
                    }
                    match Session::update(
                        &owned.pool,
                        &session,
                        Some(a.name.as_deref().unwrap_or("")),
                    )
                    .await
                    {
                        Ok(()) => ("succeeded", json!({"session_id":session.id,"name":a.name})),
                        Err(_) => ("uncertain", json!({"code":"update_unconfirmed"})),
                    }
                },
            )
            .await?;
        return Ok(remote.receipt_value(receipt));
    }
    let mut patch = None;
    let (id, request) = if name == "update_workspace" {
        let a: Patch = arguments(input.clone())?;
        ensure!(
            input.get("name").is_some() || a.pinned.is_some() || input.get("issue_id").is_some(),
            errors::rejection(Category::Validation)
        );
        let ids = (a.workspace_id, a.request_id);
        patch = Some(a);
        ids
    } else {
        let a: Change = arguments(input.clone())?;
        (a.workspace_id, a.request_id)
    };
    let membership = remote.workspace_membership(id).await?;
    let runtime = remote
        .runtime
        .clone()
        .ok_or_else(|| errors::rejection(Category::Unavailable))?;
    let owned = remote.clone();
    let archive_op = name == "archive_workspace";
    let change_link = input.get("issue_id").is_some();
    let clear_name = input.get("name") == Some(&Value::Null);
    let execute = move |operation| async move {
        let _admission = services::services::integration_admission::MUTATIONS
            .lock()
            .await;
        if owned.workspace_membership(id).await.ok() != Some(membership) {
            return ("failed", json!({"code":"workspace_scope_changed"}));
        }
        if archive_op {
            return match archive::archive_scoped_observed(
                &owned.pool,
                id,
                None,
                archive::ConfirmationScope::WorkspaceOperation {
                    project: membership.0,
                },
                Some((&owned.operations(), operation)),
                runtime.deployment(),
                || runtime.archive_scripts_settled(id),
            )
            .await
            {
                Ok(result) => (
                    "succeeded",
                    json!({"workspace_id":id,"archived":result.workspace.archived,"worktree_deleted":result.workspace.worktree_deleted,"deletion_error":result.deletion_error,"warning":result.worker_retained.then_some(archive::RETAINED)}),
                ),
                Err(e) => (
                    if e.diagnostic.outcome == utils::mcp_error::Outcome::Unknown {
                        "uncertain"
                    } else {
                        "failed"
                    },
                    json!({"code":"archive_refused","error":e.diagnostic.value(),"physical_deletion_may_have_occurred":e.physical_deletion_may_have_occurred,"archive_commit_confirmed":e.archive_commit_confirmed}),
                ),
            };
        }
        let Some(d) = runtime.deployment() else {
            return ("failed", json!({"code":"runtime_unavailable"}));
        };
        // Container preparation owns the lifecycle lock during unarchive.
        let _guard = match patch {
            Some(_) => Some(services::services::workspace_lifecycle::lock(id).await),
            None => None,
        };
        let result=async {
            let ws=Workspace::find_by_id(&owned.pool,id).await?.ok_or_else(||errors::rejection(Category::NotFound))?;
            ws.require_interactive()?;
            db::models::integration::guard_workspace(&owned.pool,id).await?;
            if let Some(p)=patch {
                let mut tx=owned.pool.begin_with("BEGIN IMMEDIATE").await?;
                ensure!(owned.workspace_membership_on(&mut tx,id).await?==membership,errors::rejection(Category::Conflict));
                let before=db::domain_events::linked_issue(&owned.pool,&mut tx,id).await;
                if change_link {
                    if let Some(issue)=p.issue_id {
                        let project=p.project_id.ok_or_else(||errors::rejection(Category::Validation))?;
                        ensure!(membership.0.is_none_or(|old|old==project),errors::rejection(Category::Permission));
                        crate::routes::local_remote::issue_archive::require_unarchived(&mut *tx,project,issue).await?;
                        links::upsert_local_workspace_link(&mut *tx,id,project,issue).await?;
                    }else{db::models::agent_runtime::unlink_workspace_from_issue_in(&mut tx,id).await?;}
                }
                Workspace::update_in(&mut tx,id,None,p.pinned,p.name.as_deref().or(clear_name.then_some(""))).await?;
                let updated=Workspace::find_by_id(&mut *tx,id).await?.ok_or_else(||errors::rejection(Category::NotFound))?;
                let result=json!({"workspace_id":id,"name":updated.name,"pinned":updated.pinned,"archived":updated.archived,"issue_id":if change_link{p.issue_id}else{membership.1}});
                owned.operations().succeed_in(&mut tx,operation,&result).await?;
                db::domain_events::commit_workspace_update(tx,&owned.pool,before).await?;
                return Ok(result);
            }
            let prepare=ws.archived && (ws.is_direct_folder() || !db::models::workspace_repo::WorkspaceRepo::find_by_workspace_id(&owned.pool,id).await?.is_empty());
            let updated=core::update_workspace(Extension(ws),State(d.clone()),Json(UpdateWorkspace{archived:Some(false),name:None,pinned:None})).await?.0.into_data().ok_or_else(||errors::rejection(Category::Unavailable))?;
            Ok::<_,anyhow::Error>(json!({"workspace_id":id,"archived":updated.archived,"name":updated.name,"pinned":updated.pinned,"container_preparation":if prepare{"completed"}else{"not_needed"},"worktree_deleted":updated.worktree_deleted}))
        }.await;
        match result {
            Ok(v) => ("succeeded", v),
            Err(e) => ("failed", json!({"error":errors::diagnostic(&e,true)})),
        }
    };
    let receipt = remote
        .operations()
        .submit_and_wait(
            owner,
            request,
            membership.0,
            name.into(),
            input,
            json!({"workspace_id":id}),
            execute,
        )
        .await?;
    Ok(remote.receipt_value(receipt))
}

#[cfg(test)]
mod tests;
