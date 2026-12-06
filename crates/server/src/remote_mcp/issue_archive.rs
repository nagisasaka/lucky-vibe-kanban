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
        "Preview permanent deletion of the Issue, its history and originals. Optionally include directly linked managed Workspaces. Present the exact targets and obtain human confirmation before confirm_issue_delete.",
    )];
    for t in [
        definition::<ConfirmDelete>(
            "confirm_issue_delete",
            "After human confirmation, permanently delete the exact prepared targets. Returns DB and physical cleanup outcomes.",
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
    let owned = remote.clone();
    let receipt = remote
        .operations()
        .submit_and_wait(
            owner.clone(),
            request,
            project,
            name.into(),
            input,
            json!({"issue_id":issue}),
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
                issue_archive::outcome(result)
            },
        )
        .await?;
    Ok(remote.receipt_value(receipt))
}
