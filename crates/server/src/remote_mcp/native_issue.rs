//! The first operation shared by remote and native MCP.
use api_types::issue_search_mcp::IssueTextPage;
use axum::http::HeaderMap;
use rmcp::model::Tool;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use utils::mcp_error::{Category, Diagnostic};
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

impl Binding {
    pub(super) async fn linked_issue(
        self,
        conn: &mut sqlx::SqliteConnection,
    ) -> anyhow::Result<Option<Uuid>> {
        let b = self;
        Ok(sqlx::query_scalar::<_, Option<Uuid>>(
            "SELECT i.id FROM agent_runs r JOIN sessions s ON s.id=r.session_id AND s.workspace_id=r.workspace_id
             JOIN agent_run_state st ON st.agent_run_id=r.id JOIN agent_run_attempts a ON a.agent_run_id=r.id AND a.id=st.last_run_attempt_id
             LEFT JOIN local_workspace_links l ON l.workspace_id=r.workspace_id
             LEFT JOIN local_issues i ON i.id=l.issue_id AND i.project_id=l.project_id
             WHERE r.id=? AND r.workspace_id=? AND a.id=? AND st.projection_status='current'
               AND a.projection_status='current'
               AND a.status IN ('starting','running','awaiting_input','awaiting_approval')
               AND r.status IN ('starting','running','awaiting_input','awaiting_approval')
               AND NOT EXISTS(SELECT 1 FROM agent_runs newer WHERE newer.session_id=r.session_id AND (newer.created_at,newer.rowid)>(r.created_at,r.rowid))")
            .bind(b.run).bind(b.workspace).bind(b.attempt).fetch_optional(conn).await?
            .ok_or_else(Diagnostic::run_context_mismatch)?)
    }
    pub(super) fn run(self) -> Uuid {
        self.run
    }
    pub(super) fn workspace(self) -> Uuid {
        self.workspace
    }
}

pub(super) async fn get(
    remote: &Remote,
    binding: Option<Binding>,
    input: Value,
) -> anyhow::Result<Value> {
    let args: GetIssue = read::arguments(input)?;
    let mut tx = remote.pool.begin().await?;
    let link = match binding {
        Some(binding) => binding.linked_issue(&mut tx).await?,
        None => None,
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
    let target = match args.issue_id {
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
    tx.commit().await?;
    Ok(value)
}
