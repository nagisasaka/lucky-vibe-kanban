use rmcp::model::Tool;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use utils::mcp_error::Category;
use uuid::Uuid;

use super::{Remote, board_input, errors, issue_search, native_issue::Binding, read};
use crate::change_manifests::{
    ManifestQuery, Selection, page_boundary, ready_snapshot, search_page, target_projects,
    validate_filters,
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    project_id: Option<Uuid>,
    /// Run UUIDs matched directly to event_id (any). A surviving Run is not required.
    run_ids: Option<Vec<Uuid>>,
    #[serde(flatten)]
    query: ManifestQuery,
}

pub(super) fn tool() -> Tool {
    read::definition::<Args>(
        "list_change_manifests",
        "Read finalized Change Manifests, including unmerged work, newest first. Omit project_id with an unambiguous target or linked Run. Filters combine with AND. For one full record use repository_id, run_ids=[event_id], include_details=true. Follow next_cursor as cursor with the same conditions (32 KiB item budget, oversized records returned whole). No matches do not prove no changes. Share via ui_origin + /projects/<project_id>/change-history using the response Project UUID. Never guess a null origin. Use ?manifests=<repository_uuid>.<event_uuid> for one detail or comma-separated pairs for a fixed subset. Use ?issues=<comma-separated Issue UUIDs> for live Issue history. For live search combine issues with repository_id, workspace_id, keywords (URL-encoded JSON string array), operator, changed_path, commit_sha, since and until as URL-encoded query parameters.",
    )
}

pub(super) async fn call(
    remote: &Remote,
    args: Value,
    binding: Option<Binding>,
) -> anyhow::Result<Value> {
    let Args {
        project_id,
        run_ids,
        mut query,
    } = read::arguments(args)?;
    let selection = Selection {
        runs: run_ids,
        ..Default::default()
    };
    let invalid = |message| errors::rejection_with_message(Category::Validation, message);
    let terms = validate_filters(&query, &selection).map_err(invalid)?;
    let (mut tx, project) = loop {
        let mut tx = remote.pool.begin().await?;
        let project =
            resolve_project(remote, &mut tx, project_id, binding, &query, &selection).await?;
        if let Some(tx) = ready_snapshot(&remote.pool, tx, project).await? {
            break (tx, project);
        }
    };
    let boundary = page_boundary(project, &mut query, &selection).map_err(invalid)?;
    let page = search_page(&mut tx, project, query, selection, terms, boundary).await?;
    tx.commit().await?;
    let mut value = serde_json::to_value(page)?;
    value["ui_origin"] = json!(issue_search::ui_origin(&remote.config.public_base_url));
    Ok(value)
}

async fn resolve_project(
    remote: &Remote,
    conn: &mut sqlx::SqliteConnection,
    project_id: Option<Uuid>,
    binding: Option<Binding>,
    query: &ManifestQuery,
    selection: &Selection,
) -> anyhow::Result<Uuid> {
    let required = || {
        errors::rejection_with_message(
            Category::Validation,
            "project_required: Could not determine a single Project from accessible finalized Manifests or context. Retry with an explicit project_id.",
        )
    };
    let mut project = project_id;
    if project.is_none() {
        if let Some(issues) = &query.issue_ids {
            for key in issues {
                let (_, owner) = board_input::issue(remote, conn, key, project).await?;
                project = Some(owner);
            }
        } else if selection.runs.is_some()
            || query.workspace_id.is_some()
            || query.repository_id.is_some()
        {
            let projects = target_projects(conn, query, selection).await?;
            let mut visible = projects
                .into_iter()
                .filter(|p| remote.config.project_ids.contains(p));
            project = visible.next();
            if visible.next().is_some() {
                return Err(required());
            }
        }
    }
    if project.is_none()
        && let Some(binding) = binding
        && let Some(issue) = binding.linked_issue(conn).await?
    {
        project = Some(
            board_input::issue(remote, conn, &issue.to_string(), None)
                .await?
                .1,
        );
    }
    let project = project.ok_or_else(required)?;
    remote.require_project_on(conn, project).await?;
    Ok(project)
}
