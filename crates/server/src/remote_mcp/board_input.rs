//! External identifiers for the shared Board tools. Domain operations use canonical UUIDs.
use std::sync::Arc;

use rmcp::model::Tool;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use utils::mcp_error::Category;
use uuid::Uuid;

use super::{Remote, errors, native_issue::Binding};

fn project_from_run(name: &str) -> bool {
    matches!(
        name,
        "get_project"
            | "list_issues"
            | "list_tags"
            | "search_issues"
            | "create_issue"
            | "create_tag"
    )
}

// These contracts keep their declared parent requirements (notably writer and push targets).
fn repository_keys(name: &str) -> bool {
    matches!(
        name,
        "list_project_repositories"
            | "list_repository_branches"
            | "query_repository"
            | "preview_repository_push"
            | "verify_repository_push"
            | "get_settings"
            | "update_settings"
            | "list_auto_merges"
            | "start_auto_merge"
            | "get_wiki_status"
            | "sync_wiki"
    )
}

pub(super) fn accepts_keys(name: &str) -> bool {
    super::board_operation(name)
        || repository_keys(name)
        || matches!(
            name,
            "list_merge_statuses"
                | "list_workspaces"
                | "list_runs"
                | "list_sessions"
                | "list_questions"
                | "start_workspace"
                | "update_workspace"
                | "get_workspace"
                | "start_session"
                | "control_dev_server"
        )
}

fn accepts_request_key(name: &str) -> bool {
    super::board_operation(name)
        || matches!(
            name,
            "change_filesystem"
                | "run_process"
                | "stop_process"
                | "update_settings"
                | "start_auto_merge"
                | "cancel_auto_merge"
                | "sync_wiki"
                | "push_repository_branch"
                | "verify_repository_push"
                | "start_workspace"
                | "update_workspace"
                | "archive_workspace"
                | "unarchive_workspace"
                | "confirm_workspace_delete"
                | "change_workspace_target_branch"
                | "start_session"
                | "update_session"
                | "continue_session"
                | "steer_run"
                | "cancel_run"
                | "control_goal"
                | "control_dev_server"
                | "answer_question"
                | "decide_approval"
        )
}

const REQUEST_ID: &str = "Use a stable UUID for new requests outside a managed Run. A bare Run-local key works only within a valid managed Run.";

pub(super) fn describe(tool: &mut Tool) {
    if !accepts_keys(&tool.name) && !accepts_request_key(&tool.name) {
        return;
    }
    let schema = Arc::make_mut(&mut tool.input_schema);
    let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) else {
        return;
    };
    let key_target = accepts_keys(&tool.name);
    let accepts_parent = props.contains_key("parent_issue_id");
    for field in [
        "project_id",
        "issue_id",
        "related_issue_id",
        "parent_issue_id",
        "request_id",
    ] {
        if field != "request_id" && !key_target {
            continue;
        }
        if let Some(prop) = props.get_mut(field) {
            if let Some(property) = prop.as_object_mut() {
                property.remove("format");
            }
            let description = match field {
                "project_id" if project_from_run(&tool.name) && accepts_parent => {
                    "Project UUID/key. Omit with parent_issue_id or in an Issue-linked Run."
                }
                "project_id" if project_from_run(&tool.name) => {
                    "Project UUID/key. Omit only in an Issue-linked Run."
                }
                "project_id" if repository_keys(&tool.name) => "Project UUID or key.",
                "project_id" => "Project UUID/key; omit if implied by target.",
                "request_id" if tool.name == "get_operation" => {
                    "A bare short key works only through a valid managed connection for the originating Run. For recovery from another connection, use the original UUID or origin-run-UUID/key. Reads the durable receipt for the authenticated operation owner."
                }
                "request_id" => REQUEST_ID,
                "issue_id" if tool.name == "set_issue_acceptance_result" => {
                    "Issue UUID or key. Required for the current version; may be omitted with an explicit version UUID."
                }
                _ => "Issue UUID or key.",
            };
            prop["description"] = if field == "request_id" {
                let recovery = if super::operations::state_tool(&tool.name).is_some() {
                    " Reuse it with identical input after a timeout or lost response. Use get_operation to read the durable receipt."
                } else {
                    ""
                };
                let local = prop["description"].as_str().unwrap_or_default();
                json!(format!("{description}{recovery} {local}").trim_end())
            } else {
                json!(description)
            };
        }
    }
    if tool.name == "get_issue_version" {
        props.insert("version_id".into(),json!({"oneOf":[{"type":"string","format":"uuid"},{"type":"integer","minimum":1}],"description":"Version UUID, or version number with issue_id."}));
    }
    let infer_project =
        key_target && !repository_keys(&tool.name) && props.contains_key("project_id");
    let infer_issue = [
        "comment_id",
        "attachment_id",
        "version_id",
        "confirmation_token",
    ]
    .iter()
    .any(|key| props.contains_key(*key));
    if let Some(required) = schema.get_mut("required").and_then(Value::as_array_mut) {
        required.retain(|field| {
            !(infer_project && field == "project_id"
                || infer_issue && field == "issue_id"
                || tool.name == "create_issue_comment" && field == "request_id")
        });
    }
}

fn invalid() -> anyhow::Error {
    errors::rejection(Category::Validation)
}
fn missing() -> anyhow::Error {
    errors::rejection(Category::NotFound)
}

fn request_uuid(run: Uuid, key: &str) -> anyhow::Result<Uuid> {
    anyhow::ensure!(
        !key.is_empty()
            && key.len() <= 128
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
        invalid()
    );
    let mut hash = Sha256::new();
    hash.update(b"lvk:mcp:request:v1\0");
    hash.update(run.as_bytes());
    hash.update(key.as_bytes());
    let mut bytes: [u8; 16] = hash.finalize()[..16].try_into().unwrap();
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(Uuid::from_bytes(bytes))
}

async fn issue(
    remote: &Remote,
    conn: &mut sqlx::SqliteConnection,
    key: &str,
    project: Option<Uuid>,
) -> anyhow::Result<(Uuid, Uuid)> {
    let uuid = key.parse::<Uuid>().ok();
    let rows: Vec<(Uuid, Uuid)> = if let Some(id) = uuid {
        sqlx::query_as("SELECT id,project_id FROM local_issues WHERE id=?")
            .bind(id)
            .fetch_all(&mut *conn)
            .await?
    } else {
        sqlx::query_as("SELECT id,project_id FROM local_issues WHERE simple_id=? COLLATE NOCASE")
            .bind(key)
            .fetch_all(&mut *conn)
            .await?
    };
    let mut visible = rows.into_iter().filter(|(_, p)| {
        remote.config.project_ids.contains(p) && project.is_none_or(|asserted| asserted == *p)
    });
    let target = visible.next().ok_or_else(missing)?;
    anyhow::ensure!(
        visible.next().is_none(),
        errors::rejection_with_message(
            Category::Conflict,
            if project.is_some() {
                "Issue identifier is ambiguous"
            } else {
                "project_required: supply project_id"
            }
        )
    );
    Ok(target)
}

pub(super) async fn request_key(
    remote: &Remote,
    name: &str,
    input: &mut Value,
    binding: Option<Binding>,
) -> anyhow::Result<Option<String>> {
    if !accepts_request_key(name) {
        return Ok(None);
    }
    if name == "create_issue_comment" && input.get("request_id").is_none() {
        input["request_id"] = json!(Uuid::new_v4());
    }
    let mut key = None;
    if let Some(raw) = input.get("request_id").and_then(Value::as_str) {
        if let Ok(id) = raw.parse::<Uuid>() {
            input["request_id"] = json!(id);
        } else {
            let (origin, short) = if let Some((prefix, short)) = raw.split_once('/') {
                (prefix.parse::<Uuid>().map_err(|_| invalid())?, short)
            } else {
                let b = binding.ok_or_else(|| {
                    errors::rejection_with_message(
                        Category::Validation,
                        "Use a stable request UUID outside a managed Run",
                    )
                })?;
                b.linked_issue(&mut *remote.pool.acquire().await?).await?;
                (b.run(), raw)
            };
            let id = request_uuid(origin, short)?;
            key = Some(raw.to_owned());
            input["request_id"] = json!(id);
        }
    }
    Ok(key)
}

pub(super) async fn resolve(
    remote: &Remote,
    conn: &mut sqlx::SqliteConnection,
    name: &str,
    input: &mut Value,
    binding: Option<Binding>,
) -> anyhow::Result<()> {
    if let Some(project) = input.get("project_id") {
        anyhow::ensure!(project.is_string() || project.is_null(), invalid());
        if project_from_run(name) && project.is_null() {
            return Err(errors::rejection_with_message(
                Category::Validation,
                "project_required: supply project_id",
            ));
        }
    }
    if name == "get_issue" {
        let link = match binding {
            Some(b) => b.linked_issue(conn).await?,
            None => None,
        };
        if input["issue_id"].is_null() {
            input["issue_id"] = json!(link.ok_or_else(|| errors::rejection_with_message(
                Category::Validation,
                "target_required: provide issue_id or link this Workspace",
            ))?);
        }
    }
    let mut project = None;
    if let Some(raw) = input.get("project_id").and_then(Value::as_str) {
        let id = match raw.parse::<Uuid>() {
            Ok(id) => id,
            Err(_) => sqlx::query_scalar("SELECT id FROM projects WHERE key=? COLLATE NOCASE")
                .bind(raw)
                .fetch_optional(&mut *conn)
                .await?
                .ok_or_else(missing)?,
        };
        remote.require_project_on(conn, id).await?;
        project = Some(id);
        input["project_id"] = json!(id);
    }
    if name == "start_auto_merge"
        && let Some(selections) = input["selections"].as_array_mut()
    {
        anyhow::ensure!(selections.len() <= 100, invalid());
        for selection in selections {
            if let Some(key) = selection["issue_id"].as_str()
                && key.parse::<Uuid>().is_err()
            {
                selection["issue_id"] = json!(issue(remote, conn, key, project).await?.0);
            }
        }
    }
    if input["issue_id"].is_null() {
        let child = match name {
            "get_issue_comment" | "update_issue_comment" => Some((
                "comment_id",
                "SELECT issue_id FROM local_issue_comments WHERE id=?",
            )),
            "get_issue_attachment" => Some((
                "attachment_id",
                "SELECT issue_id FROM attachments WHERE id=? AND issue_id IS NOT NULL",
            )),
            "get_issue_version" | "update_issue_version" | "set_issue_acceptance_result" => Some((
                "version_id",
                "SELECT issue_id FROM issue_versions WHERE id=?",
            )),
            _ => None,
        };
        if let Some((field, sql)) = child
            && let Some(raw) = input[field].as_str()
        {
            let id: Uuid = raw.parse().map_err(|_| invalid())?;
            let parent: Uuid = sqlx::query_scalar(sql)
                .bind(id)
                .fetch_optional(&mut *conn)
                .await?
                .ok_or_else(missing)?;
            input["issue_id"] = json!(parent);
        }
    }
    for field in ["issue_id", "related_issue_id", "parent_issue_id"] {
        if let Some(raw) = input.get(field).and_then(Value::as_str) {
            if let Ok(id) = raw.parse::<Uuid>()
                && project.is_some()
            {
                // The domain checks membership under its transaction. Explicit UUIDs also allow receipt replay after deletion.
                input[field] = json!(id);
            } else {
                let (id, p) = issue(remote, conn, raw, project).await?;
                input[field] = json!(id);
                if field == "issue_id" || (field == "parent_issue_id" && project.is_none()) {
                    project = Some(p);
                    input["project_id"] = json!(p);
                }
            }
        }
    }
    // An explicit parent may already identify the Project. Only default from
    // the current Run when the caller did not supply a target that resolves it.
    if project.is_none() && project_from_run(name) {
        let link = match binding {
            Some(b) => b.linked_issue(conn).await?,
            None => None,
        };
        let id = link.ok_or_else(|| {
            errors::rejection_with_message(
                Category::Validation,
                "project_required: supply project_id",
            )
        })?;
        let (_, owner) = issue(remote, conn, &id.to_string(), None).await?;
        input["project_id"] = json!(owner);
    }
    if name == "get_issue_version"
        && let Some(number) = input["version_id"].as_i64()
    {
        let issue_id: Uuid = input["issue_id"]
            .as_str()
            .ok_or_else(invalid)?
            .parse()
            .map_err(|_| invalid())?;
        let id: Uuid = sqlx::query_scalar(
            "SELECT id FROM issue_versions WHERE issue_id=? AND version_number=?",
        )
        .bind(issue_id)
        .bind(number)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(missing)?;
        input["version_id"] = json!(id);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_mcp::{
        native_issue::Native,
        runtime_write_tests::{emit_questions, fixture},
    };

    #[tokio::test]
    async fn short_request_is_stable_across_continuations_and_never_proves_authority() {
        let (remote, _, _, target, _) = fixture().await;
        let q = emit_questions(&remote.pool, &target).await;
        let attempt: Uuid = q.split(':').next().unwrap().parse().unwrap();
        sqlx::query("UPDATE agent_run_state SET last_run_attempt_id=? WHERE agent_run_id=?")
            .bind(attempt)
            .bind(target.agent_run_id)
            .execute(&remote.pool)
            .await
            .unwrap();
        let mut headers = axum::http::HeaderMap::new();
        for (name, id) in [
            ("x-lvk-workspace", target.workspace_id),
            ("x-lvk-run", target.agent_run_id),
            ("x-lvk-attempt", attempt),
        ] {
            headers.insert(name, id.to_string().parse().unwrap());
        }
        let binding = Native::from_headers(&headers).unwrap().0;
        let mut short = json!({"request_id":"create.1"});
        assert!(
            request_key(&remote, "create_issue", &mut short, None)
                .await
                .is_err()
        );
        request_key(&remote, "create_issue", &mut short, binding)
            .await
            .unwrap();
        let mut original = json!({"request_id":format!("{}/create.1",target.agent_run_id)});
        request_key(&remote, "get_operation", &mut original, None)
            .await
            .unwrap();
        assert_eq!(short, original);
        assert_ne!(
            request_uuid(Uuid::new_v4(), "create.1")
                .unwrap()
                .to_string(),
            short["request_id"].as_str().unwrap()
        );
        sqlx::query("UPDATE agent_runs SET status='succeeded' WHERE id=?")
            .bind(target.agent_run_id)
            .execute(&remote.pool)
            .await
            .unwrap();
        assert!(
            request_key(
                &remote,
                "create_issue",
                &mut json!({"request_id":"later"}),
                binding
            )
            .await
            .is_err()
        );
    }
}
