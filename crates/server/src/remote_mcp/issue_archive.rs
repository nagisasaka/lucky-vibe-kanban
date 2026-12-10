//! MCP adapters for the same Issue lifecycle operations as the Board.
use anyhow::ensure;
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
use crate::routes::local_remote::{issue_archive, issue_delete};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PrepareDelete {
    project_id: Uuid,
    issue_id: Uuid,
    #[serde(default)]
    delete_workspaces: bool,
    /// Include eligible local branches. Requires delete_workspaces=true. A branch must have a retained local ref containing its tip.
    #[serde(default)]
    delete_branches: bool,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ConfirmDelete {
    project_id: Uuid,
    issue_id: Uuid,
    request_id: Uuid,
    confirmation_token: Uuid,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Archive {
    project_id: Uuid,
    issue_id: Uuid,
    request_id: Uuid,
    archive_workspaces: bool,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Unarchive {
    project_id: Uuid,
    issue_id: Uuid,
    request_id: Uuid,
}

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    let mut tools = vec![definition::<PrepareDelete>(
        "prepare_issue_delete",
        "Preview permanent Issue deletion and obtain a confirmation token. Optionally include linked Workspaces and their local Git branches. This operation does not delete anything.",
    )];
    for t in [
        definition::<ConfirmDelete>(
            "confirm_issue_delete",
            "Permanently delete the confirmed Issue using its confirmation token, including its body, history and owned attachment originals. Delete linked Workspaces and local Git branches according to the confirmed selection.",
        ),
        definition::<Archive>(
            "archive_issue",
            "Archive the Issue in its current column. Explicitly choose whether to archive associated Workspaces and remove originals.",
        ),
        definition::<Unarchive>(
            "unarchive_issue",
            "Reactivate the Issue in its original column. Deleted originals and Workspace worktrees are not restored.",
        ),
    ] {
        let mut v = serde_json::to_value(t).unwrap();
        v["annotations"] = json!({"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":false});
        v["_meta"] =
            json!({"securitySchemes":[{"type":"oauth2","scopes":["lvk:read","lvk:write"]}]});
        tools.push(serde_json::from_value(v).unwrap());
    }
    tools
}

enum Action {
    Delete(Uuid),
    Archive(bool),
    Unarchive,
}

pub(super) async fn resolve_delete_confirmation(
    remote: &Remote,
    principal: &Principal,
    input: &mut Value,
) -> anyhow::Result<()> {
    let token = input["confirmation_token"]
        .as_str()
        .and_then(|raw| raw.parse().ok())
        .ok_or_else(|| errors::rejection(Category::Validation))?;
    let owner = remote.principal_key(principal);
    if let Some((issue, project)) = issue_delete::prepared_target(token, &owner).await {
        if input["issue_id"].is_null() {
            input["issue_id"] = json!(issue);
        }
        if input["project_id"].is_null() {
            input["project_id"] = json!(project);
        }
        return Ok(());
    }

    // After deletion, neither the token nor the live Issue can resolve an omitted
    // target. Recover only defaults from the caller's receipt. Admission still
    // compares the full canonical input, including the confirmation token.
    let request = input["request_id"]
        .as_str()
        .and_then(|raw| raw.parse().ok())
        .ok_or_else(|| errors::rejection(Category::Validation))?;
    let receipt = remote.operations().by_request(&owner, request).await?;
    ensure!(
        receipt.operation == "confirm_issue_delete",
        errors::rejection(Category::Conflict)
    );
    if input["issue_id"].is_null() {
        let targets: Value = serde_json::from_str(&receipt.targets)?;
        input["issue_id"] = targets
            .get("issue_id")
            .cloned()
            .ok_or_else(|| errors::rejection(Category::Conflict))?;
    }
    if input["project_id"].is_null() {
        input["project_id"] = json!(
            receipt
                .project_id
                .ok_or_else(|| errors::rejection(Category::Conflict))?
        );
    }
    Ok(())
}

pub(super) async fn call(
    remote: &Remote,
    principal: &Principal,
    name: &str,
    input: Value,
) -> anyhow::Result<Value> {
    ensure!(
        principal.allows("lvk:read"),
        errors::rejection(Category::Permission)
    );
    let owner = remote.principal_key(principal);
    if name == "prepare_issue_delete" {
        let a: PrepareDelete = arguments(input)?;
        remote.require_issue(a.project_id, a.issue_id).await?;
        let base = worktree_manager::WorktreeManager::get_worktree_base_dir_read_only()?;
        return Ok(issue_delete::prepare_for_pool(
            &remote.pool,
            a.project_id,
            a.issue_id,
            owner,
            &base,
            a.delete_workspaces,
            a.delete_branches,
        )
        .await?);
    }
    ensure!(
        principal.allows("lvk:write"),
        errors::rejection(Category::Permission)
    );
    let (project, issue, request, action) = match name {
        "confirm_issue_delete" => {
            let a: ConfirmDelete = arguments(input.clone())?;
            (
                a.project_id,
                a.issue_id,
                a.request_id,
                Action::Delete(a.confirmation_token),
            )
        }
        "archive_issue" => {
            let a: Archive = arguments(input.clone())?;
            (
                a.project_id,
                a.issue_id,
                a.request_id,
                Action::Archive(a.archive_workspaces),
            )
        }
        "unarchive_issue" => {
            let a: Unarchive = arguments(input.clone())?;
            (a.project_id, a.issue_id, a.request_id, Action::Unarchive)
        }
        _ => return Err(errors::rejection(Category::Validation)),
    };
    remote.require_project(project).await?;
    let targets = match &action {
        Action::Delete(token) => {
            issue_delete::branch_receipt_targets(*token, &owner, project, issue).await
        }
        _ => json!({"issue_id":issue}),
    };
    let owned = remote.clone();
    let receipt = remote
        .operations()
        .submit_and_wait(
            owner.clone(),
            request,
            project,
            name.into(),
            input,
            targets,
            move |operation| async move {
                let result = async {
                    let runtime = owned.runtime.as_ref();
                    let settled = |id| async move {
                        runtime
                            .ok_or_else(|| {
                                crate::error::ApiError::BadGateway(
                                    "Workspace runtime unavailable".into(),
                                )
                            })?
                            .archive_scripts_settled(id)
                            .await
                    };
                    match action {
                        Action::Unarchive => {
                            issue_archive::unarchive(
                                &owned.pool,
                                project,
                                issue,
                                Some((&owned.operations(), operation)),
                            )
                            .await
                        }
                        Action::Archive(include) => {
                            issue_archive::archive_current(
                                &owned.pool,
                                project,
                                issue,
                                include,
                                (&owned.operations(), operation),
                                settled,
                            )
                            .await
                        }
                        Action::Delete(token) => {
                            let base =
                                worktree_manager::WorktreeManager::get_worktree_base_dir_read_only(
                                )?;
                            issue_delete::delete_for_pool(
                                &owned.pool,
                                issue,
                                &issue_delete::Confirm {
                                    project_id: project,
                                    confirmation_token: token,
                                    request_id: request,
                                },
                                &owner,
                                &base,
                                settled,
                                |context| async move {
                                    workspace_manager::WorkspaceManager::cleanup_deleted_workspace(
                                        &context,
                                        &utils::assets::asset_dir(),
                                    )
                                    .await
                                },
                            )
                            .await
                        }
                    }
                }
                .await;
                match result {
                    Ok(value) if value["outcome"] == "partial" => ("failed", value),
                    other => issue_archive::outcome(other),
                }
            },
        )
        .await?;
    Ok(remote.receipt_value(receipt))
}
