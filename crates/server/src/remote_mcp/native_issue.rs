//! The first operation shared by remote and native MCP.
use api_types::issue_search_mcp::IssueTextPage;
use axum::http::HeaderMap;
use rmcp::model::Tool;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use utils::mcp_error::{Category, Diagnostic, Outcome};
use uuid::Uuid;

use super::{Remote, errors, read};

pub(super) const NAME: &str = "get_issue";
pub(super) const SCOPE: &str = "lvk:read";
pub(super) const PATH: &str = "/api/mcp/native";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GetIssue {
    /// UUID or complete stored key for an explicitly requested Issue. Omit for the linked Issue.
    issue_id: Option<String>,
    // Used by the existing remote clients during the first vertical slice.
    #[schemars(skip)]
    simple_id: Option<String>,
    /// Optional Project UUID or key to disambiguate or assert membership.
    project_id: Option<String>,
    #[serde(flatten)]
    text: IssueTextPage<String>,
}

pub(super) fn tool() -> Tool {
    read::definition::<GetIssue>(
        NAME,
        "Read the current specification and acceptance criteria. For the linked Issue call with {}. Supply identifiers only for an explicitly selected target. Use section=acceptance_result for results. Continue with next_offset and page_revision as expected_revision.",
    )
}

#[derive(Clone, Copy)]
pub(super) struct Binding {
    workspace: Uuid,
    run: Uuid,
    attempt: Uuid,
}

// Only installed by the internal-authenticated route, never by the public caller.
#[derive(Clone, Copy)]
pub(super) struct Native(pub Option<Binding>);

impl Native {
    pub fn from_headers(headers: &HeaderMap) -> Result<Self, ()> {
        let ids = ["x-lvk-workspace", "x-lvk-run", "x-lvk-attempt"].map(|key| headers.get(key));
        if ids.iter().all(Option::is_none) {
            return Ok(Self(None));
        }
        let parse = |v: Option<&axum::http::HeaderValue>| {
            v.and_then(|s| s.to_str().ok())
                .and_then(|s| s.parse().ok())
                .ok_or(())
        };
        let [workspace, run, attempt] = ids;
        Ok(Self(Some(Binding {
            workspace: parse(workspace)?,
            run: parse(run)?,
            attempt: parse(attempt)?,
        })))
    }
}

pub(super) async fn get(
    remote: &Remote,
    binding: Option<Binding>,
    input: Value,
) -> anyhow::Result<Value> {
    let args: GetIssue = read::arguments(input)?;
    let mut tx = remote.pool.begin().await?;
    let link = if let Some(b) = binding {
        let current = sqlx::query_scalar::<_, Option<Uuid>>(
            "SELECT i.id FROM agent_runs r JOIN sessions s ON s.id=r.session_id AND s.workspace_id=r.workspace_id
             JOIN agent_run_state st ON st.agent_run_id=r.id JOIN agent_run_attempts a ON a.agent_run_id=r.id AND a.id=st.last_run_attempt_id
             LEFT JOIN local_workspace_links l ON l.workspace_id=r.workspace_id
             LEFT JOIN local_issues i ON i.id=l.issue_id AND i.project_id=l.project_id
             WHERE r.id=? AND r.workspace_id=? AND a.id=? AND st.projection_status='current'
               AND a.projection_status='current'
               AND a.status IN ('starting','running','awaiting_input','awaiting_approval')
               AND r.status IN ('starting','running','awaiting_input','awaiting_approval')
               AND NOT EXISTS(SELECT 1 FROM agent_runs newer WHERE newer.session_id=r.session_id AND (newer.created_at,newer.rowid)>(r.created_at,r.rowid))")
            .bind(b.run).bind(b.workspace).bind(b.attempt).fetch_optional(&mut *tx).await?
            .ok_or_else(|| Diagnostic {
                recovery: "reconnect_current_run",
                message: "Workspace Run context mismatch. Reconnect from the current Workspace Run.",
                ..Diagnostic::new(Category::Conflict, Outcome::Failed)
            })?;
        current
    } else {
        None
    };

    let missing = || errors::rejection(Category::NotFound);
    let project = match args.project_id {
        Some(id) => Some(match Uuid::parse_str(&id) {
            Ok(id) => id,
            Err(_) => sqlx::query_scalar("SELECT id FROM projects WHERE key=? COLLATE NOCASE")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(missing)?,
        }),
        None => None,
    };
    anyhow::ensure!(
        args.issue_id.is_none() || args.simple_id.is_none(),
        errors::rejection(Category::Validation)
    );
    let target = match args.issue_id.or(args.simple_id) {
        Some(id) => id,
        None => link
            .ok_or_else(|| {
                errors::rejection_with_message(
                    Category::Validation,
                    "target_required: provide issue_id or link this Workspace",
                )
            })?
            .to_string(),
    };
    let id = Uuid::parse_str(&target).ok();
    let project = match project {
        Some(p) => p,
        None => {
            // Resolve the stored key, including historical prefixes, inside the authorized set.
            let query = match id {
                Some(uuid) => {
                    sqlx::query_scalar("SELECT project_id FROM local_issues WHERE id=?").bind(uuid)
                }
                None => sqlx::query_scalar(
                    "SELECT project_id FROM local_issues WHERE simple_id=? COLLATE NOCASE",
                )
                .bind(&target),
            };
            let candidates: Vec<Uuid> = query.fetch_all(&mut *tx).await?;
            let mut visible = candidates
                .into_iter()
                .filter(|p| remote.config.project_ids.contains(p));
            let p = visible.next().ok_or_else(missing)?;
            anyhow::ensure!(
                visible.next().is_none(),
                errors::rejection_with_message(
                    Category::Conflict,
                    "project_required: supply project_id"
                )
            );
            p
        }
    };
    anyhow::ensure!(
        remote.config.project_ids.contains(&project),
        errors::rejection(Category::Permission)
    );
    let key = id.is_none().then_some(target);
    let mut value = read::read_issue(&mut tx, Some(project), id, key, &args.text).await?;
    let issue: Uuid = serde_json::from_value(value["id"].clone())?;
    value["url"] = json!(remote.config.issue_url(project, issue));
    // Attachment list retains metadata after an original is deleted.
    let (comments, attachments): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM local_issue_comments WHERE issue_id=?),
                (SELECT count(*) FROM attachments WHERE issue_id=?)",
    )
    .bind(issue)
    .bind(issue)
    .fetch_one(&mut *tx)
    .await?;
    value["comment_count"] = json!(comments);
    value["attachment_count"] = json!(attachments);
    let tags: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT t.id,t.name FROM local_issue_tags it JOIN local_tags t ON t.id=it.tag_id
         WHERE it.issue_id=? AND t.project_id=? ORDER BY t.name,t.id",
    )
    .bind(issue)
    .bind(project)
    .fetch_all(&mut *tx)
    .await?;
    value["tags"] = tags.into_iter().map(|(id,name)| {
        json!({"id":id,"name":name,"system":db::models::board_tag::is_system(&name)})
    }).collect();
    tx.commit().await?;
    Ok(value)
}
