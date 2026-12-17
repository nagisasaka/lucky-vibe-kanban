//! The first operation shared by remote and native MCP.
use api_types::issue_search_mcp::IssueTextPage;
use axum::http::HeaderMap;
use rmcp::model::Tool;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use utils::mcp_error::{Category, Diagnostic};
use uuid::Uuid;

use super::{Remote, board_input, errors, read};

pub(super) const NAME: &str = "get_issue";
pub(super) const SCOPE: &str = "lvk:read";
pub(super) const PATH: &str = "/api/mcp/native";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GetIssue {
    /// UUID or complete stored key for an explicitly requested Issue.
    issue_id: Option<Uuid>,
    /// Optional Project UUID or key to disambiguate or assert membership.
    project_id: Option<Uuid>,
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
    mut input: Value,
) -> anyhow::Result<Value> {
    let mut tx = remote.pool.begin().await?;
    board_input::resolve(remote, &mut tx, NAME, &mut input, binding).await?;
    let args: GetIssue = read::arguments(input)?;
    let project = args
        .project_id
        .ok_or_else(|| errors::rejection(Category::Validation))?;
    let issue = args
        .issue_id
        .ok_or_else(|| errors::rejection(Category::Validation))?;
    let mut value = read::read_issue(&mut tx, project, issue, &args.text).await?;
    value["url"] = json!(remote.config.issue_url(project, issue));
    tx.commit().await?;
    Ok(value)
}

/// Dispatch through the same scoped, audited native entry used by local
/// stdio. Only this authenticated WSS path can supply the Worker binding.
pub(crate) async fn worker_native(
    app: axum::Router,
    hosts: crate::execution_hosts::Hosts,
    target: execution_host::Target,
    message: execution_host::NativeRequest,
) -> anyhow::Result<execution_host::NativeResponse> {
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use services::services::remote_workspace::authorize_transfer;
    use tower::ServiceExt;

    authorize_transfer(&hosts.pool, &target, "mcp").await?;
    let (Some(run), Some(attempt)) = (target.run_id, target.attempt_id) else {
        anyhow::bail!("Missing Worker Agent identity");
    };
    let binding = Binding {
        workspace: target.workspace_id,
        run,
        attempt,
    };
    binding
        .linked_issue(&mut *hosts.pool.acquire().await?)
        .await?;

    let mut request = Request::post(PATH)
        .header("host", "127.0.0.1")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("x-lvk-workspace", target.workspace_id.to_string())
        .header("x-lvk-run", run.to_string())
        .header("x-lvk-attempt", attempt.to_string())
        .extension(server_access::WorkerNative)
        .extension(hosts);
    if let Some(version) = message.version {
        request = request.header("mcp-protocol-version", version);
    }
    if message.workspace_cwd {
        request = request.extension(target);
    }
    let response = app
        .oneshot(request.body(Body::from(serde_json::to_vec(&message.body)?))?)
        .await?;
    let status = response.status().as_u16();
    let bytes = to_bytes(
        response.into_body(),
        utils::mcp_connection::STDIO_RESPONSE_LIMIT,
    )
    .await?;
    let body = if bytes.is_empty() {
        None
    } else {
        Some(serde_json::from_slice(&bytes)?)
    };
    Ok(execution_host::NativeResponse { status, body })
}
