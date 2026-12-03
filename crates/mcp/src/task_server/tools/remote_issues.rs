use api_types::issue_search_mcp::{
    IssueQueryFailure, McpDiffIssueVersionsArgs, McpGetIssueArgs, McpGetIssueVersionArgs,
    McpIssueListArgs, McpIssueSearchArgs, StdioIssueReadReply,
};
use rmcp::{
    ErrorData, handler::server::wrapper::Parameters, model::CallToolResult, schemars, tool,
    tool_router,
};
use serde::{Deserialize, Serialize};
use utils::mcp_error::{Category, Outcome};
use uuid::Uuid;

use super::{McpServer, ToolError};

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct McpVersionRead {
    project_id: Uuid,
    issue_id: Uuid,
    /// Include each version's description. Omit for metadata only.
    #[serde(skip_serializing_if = "Option::is_none")]
    include_description: Option<bool>,
}
#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct McpVersionCreate {
    project_id: Uuid,
    issue_id: Uuid,
    request_id: Uuid,
    name: String,
    source_version_id: Option<Uuid>,
}
#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct McpVersionEdit {
    project_id: Uuid,
    issue_id: Uuid,
    request_id: Uuid,
    version_id: Uuid,
    expected_revision: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    /// Expected conditions for accepting the implementation. Empty clears this field.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 64000))]
    acceptance_criteria: Option<String>,
    /// Record verification evidence, limitations and the rationale for acceptance.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 64000))]
    acceptance_result: Option<String>,
    /// Required to edit the result. Supply null explicitly if never edited.
    #[serde(
        default,
        deserialize_with = "api_types::some_if_present",
        skip_serializing_if = "Option::is_none"
    )]
    expected_acceptance_result_updated_at: Option<Option<String>>,
}
#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct McpVersionSelect {
    project_id: Uuid,
    issue_id: Uuid,
    request_id: Uuid,
    version_id: Uuid,
    expected_current_revision: i64,
    expected_version_revision: i64,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct McpProjectStatusesRequest {
    /// Optional when the current Workspace is linked to a Project.
    project_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct McpCreateIssueRequest {
    /// Stable caller ID enables same-principal durable replay protection. Omitted: no replay guarantee.
    request_id: Option<Uuid>,
    #[schemars(
        description = "The ID of the project to create the issue in. Optional if running inside a workspace linked to a remote project."
    )]
    project_id: Option<Uuid>,
    /// Required Project status ID. Choose TODO for a candidate or investigation, or Ready for agreed implementation.
    status_id: Uuid,
    #[schemars(description = "The title of the issue")]
    title: String,
    #[schemars(description = "Optional description of the issue")]
    description: Option<String>,
    /// Expected conditions for accepting the implementation.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 64000))]
    acceptance_criteria: Option<String>,
    #[schemars(
        description = "Optional priority of the issue. Allowed values: 'urgent', 'high', 'medium', 'low'."
    )]
    priority: Option<String>,
    #[schemars(description = "Optional parent issue ID to create a subissue")]
    parent_issue_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
struct McpUpdateIssueRequest {
    /// Stable caller ID enables same-principal durable replay protection. Omitted: no replay guarantee.
    request_id: Option<Uuid>,
    /// Caller-observed Issue revision. Required for body, acceptance criteria or acceptance result edits.
    expected_revision: Option<String>,
    #[schemars(description = "The ID of the issue to update")]
    issue_id: Uuid,
    #[schemars(description = "New title for the issue")]
    title: Option<String>,
    #[schemars(description = "New description for the issue")]
    description: Option<String>,
    /// Expected conditions for accepting the implementation. Empty clears this field.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 64000))]
    acceptance_criteria: Option<String>,
    /// Record verification evidence, limitations and the rationale for acceptance.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 64000))]
    acceptance_result: Option<String>,
    /// Required to edit the result. Supply null explicitly if never edited.
    #[serde(
        default,
        deserialize_with = "api_types::some_if_present",
        skip_serializing_if = "Option::is_none"
    )]
    expected_acceptance_result_updated_at: Option<Option<String>>,
    /// Use current_version_id from get_issue when editing the body, criteria, or result.
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_version_id: Option<Uuid>,
    /// Use version_revision from get_issue when editing the body, criteria, or result.
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_version_revision: Option<i64>,
    #[schemars(description = "New status name for the issue (must match a project status name)")]
    status: Option<String>,
    #[schemars(
        description = "New priority for the issue. Allowed values: 'urgent', 'high', 'medium', 'low'."
    )]
    priority: Option<String>,
    #[schemars(
        description = "Set/replace the parent Issue. Omitted or null preserves it; clear_parent:true explicitly detaches."
    )]
    parent_issue_id: Option<Uuid>,
    clear_parent: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
struct McpDeleteIssueRequest {
    /// Stable caller ID enables same-principal durable replay protection. Omitted: no replay guarantee.
    request_id: Option<Uuid>,
    #[schemars(description = "The ID of the issue to delete")]
    issue_id: Uuid,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct McpListIssuePrioritiesResponse {
    priorities: Vec<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct PrepareIssueArchiveRequest {
    project_id: Uuid,
    issue_id: Uuid,
    /// true archives linked idle Workspaces and physically deletes their worktrees.
    archive_workspaces: bool,
}
#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ConfirmIssueArchiveRequest {
    project_id: Uuid,
    issue_id: Uuid,
    confirmation_token: Uuid,
    /// Reuse this ID after response loss. Never blindly prepare another deletion.
    request_id: Uuid,
}
#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct UnarchiveIssueRequest {
    project_id: Uuid,
    issue_id: Uuid,
    request_id: Uuid,
}
#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct IssueArchiveOperationRequest {
    request_id: Uuid,
}

#[tool_router(router = remote_issues_tools_router, vis = "pub")]
impl McpServer {
    #[tool(
        description = "Prepare Issue archive without mutation. Show the returned message and exact Workspace targets to the human once. After confirmation call confirm_issue_archive. The checkbox value and target set are bound; false leaves Workspaces unchanged. Busy child refuses the whole operation."
    )]
    async fn prepare_issue_archive(
        &self,
        Parameters(args): Parameters<PrepareIssueArchiveRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let url = self.url(&format!(
            "/api/board/issues/{}/archive/prepare",
            args.issue_id
        ));
        match self.send_json::<serde_json::Value>(self.client.post(url).json(&serde_json::json!({"project_id":args.project_id,"archive_workspaces":args.archive_workspaces}))).await {
            Ok(value)=>Self::success(&value),Err(error)=>Ok(Self::tool_error(error))
        }
    }
    #[tool(
        description = "After human confirmation, archive the exact prepared Issue and optional Workspaces without changing status. Reuse request_id after response loss; inspect get_issue_archive_operation. Never automatically retry an uncertain outcome or regenerate deleted worktrees."
    )]
    async fn confirm_issue_archive(
        &self,
        Parameters(args): Parameters<ConfirmIssueArchiveRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let url = self.url(&format!(
            "/api/board/issues/{}/archive/confirm",
            args.issue_id
        ));
        match self.send_json::<serde_json::Value>(self.client.post(url).json(&serde_json::json!({"project_id":args.project_id,"confirmation_token":args.confirmation_token,"request_id":args.request_id}))).await {
            Ok(value)=>Self::success(&value),Err(error)=>Ok(Self::tool_error(error))
        }
    }
    #[tool(
        description = "Unarchive only the Issue. Preserve status; do not unarchive Workspaces or regenerate worktrees. Reuse request_id for receipt recovery."
    )]
    async fn unarchive_issue(
        &self,
        Parameters(args): Parameters<UnarchiveIssueRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let url = self.url(&format!("/api/board/issues/{}/unarchive", args.issue_id));
        match self
            .send_json::<serde_json::Value>(self.client.post(url).json(
                &serde_json::json!({"project_id":args.project_id,"request_id":args.request_id}),
            ))
            .await
        {
            Ok(value) => Self::success(&value),
            Err(error) => Ok(Self::tool_error(error)),
        }
    }
    #[tool(
        description = "Read the original Issue archive/unarchive receipt after response loss. Unknown/uncertain outcomes must be inspected before any new request."
    )]
    async fn get_issue_archive_operation(
        &self,
        Parameters(args): Parameters<IssueArchiveOperationRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let url = self.url(&format!(
            "/api/board/issue-archive-operations/{}",
            args.request_id
        ));
        match self
            .send_json::<serde_json::Value>(self.client.get(url))
            .await
        {
            Ok(value) => Self::success(&value),
            Err(error) => Ok(Self::tool_error(error)),
        }
    }
    #[tool(
        description = "List the Project's Issue columns and their IDs. Use a returned ID as create_issue.status_id. Choose TODO for investigation, or Ready for agreed implementation."
    )]
    async fn list_project_statuses(
        &self,
        Parameters(args): Parameters<McpProjectStatusesRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let project_id = match self.resolve_project_id(args.project_id) {
            Ok(id) => id,
            Err(error) => return Ok(Self::tool_error(error)),
        };
        match self.fetch_project_statuses(project_id).await {
            Ok(statuses) => Self::success(&api_types::ListProjectStatusesResponse {
                project_statuses: statuses,
            }),
            Err(error) => Ok(Self::tool_error(error)),
        }
    }

    #[tool(
        description = "Create an Issue with an explicit status_id from the Project. Use TODO for investigation and Ready for implementation. Optional request_id gives durable same-principal deduplication; omission gives no replay guarantee. Read get_operation after response loss. Create a new issue in a project. `project_id` is optional if running inside a workspace linked to a remote project."
    )]
    async fn create_issue(
        &self,
        Parameters(mut args): Parameters<McpCreateIssueRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        args.project_id = match self.resolve_project_id(args.project_id) {
            Ok(id) => Some(id),
            Err(e) => return Ok(Self::tool_error(e)),
        };
        let input = serde_json::to_value(&args).expect("Issue input");
        let value = match self
            .send_json::<serde_json::Value>(
                self.client
                    .post(self.url("/api/mcp-stdio/issues/create_issue"))
                    .json(&input),
            )
            .await
        {
            Ok(value) => value,
            Err(error) => return Ok(Self::tool_error(error)),
        };
        Self::operation_result(value)
    }

    #[tool(
        description = "Inspect the board with mechanical conditions. Use parent_issue_id to list the direct children of an Issue. archived defaults to false (unarchived); use true or 'all' explicitly. Filters combine with AND. Default 50, maximum 200. Follow next_cursor with the same conditions in created_at DESC, ID DESC order. Use search_issues to find past or related work and get_issue to read a body.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn list_issues(
        &self,
        Parameters(args): Parameters<McpIssueListArgs<Option<Uuid>>>,
    ) -> Result<CallToolResult, ErrorData> {
        self.issue_discovery("list_issues", args.project_id, args)
            .await
    }

    #[tool(
        description = "Find work by keyword or semantic query. archived defaults to 'all'; false selects unarchived and true selects archived. Keyword mode combines literal terms (2+ Unicode code points each after normalization) with AND or OR. Semantic mode ranks Issues by their closest title, selected specification, acceptance result, or current comment chunk. For an acceptance_result match, read get_issue_version with section=acceptance_result. Mechanical filters are applied first. Default 50, maximum 200. Follow next_cursor with identical conditions. Coverage describes indexing of the eligible Issues. Combine candidates by ID and read their bodies with get_issue. To share a chosen subset, use the response ui_origin plus /projects/<project_id>/graph?issues=<comma-separated Issue UUIDs>. Optional title is URL-encoded plain text, issue focuses one UUID, and scope=all retains the selection while showing the whole graph. If ui_origin is null, no canonical UI origin is configured.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn search_issues(
        &self,
        Parameters(args): Parameters<McpIssueSearchArgs<Option<Uuid>>>,
    ) -> Result<CallToolResult, ErrorData> {
        self.issue_discovery("search_issues", args.project_id, args)
            .await
    }

    #[tool(
        description = "List version IDs, names, revisions and the current version. Use include_description=true for the previous body-inclusive list, or get_issue_version for one version.",
        annotations(read_only_hint = true, destructive_hint = false)
    )]
    async fn list_issue_versions(
        &self,
        Parameters(args): Parameters<McpVersionRead>,
    ) -> Result<CallToolResult, ErrorData> {
        self.issue_read("list_issue_versions", args).await
    }

    #[tool(
        description = "Read a version's body and acceptance criteria by default, or section=acceptance_result for evidence. Continue with next_offset and page_revision as expected_revision.",
        annotations(read_only_hint = true, destructive_hint = false)
    )]
    async fn get_issue_version(
        &self,
        Parameters(args): Parameters<McpGetIssueVersionArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.issue_read("get_issue_version", args).await
    }

    #[tool(
        description = "Compare two saved specifications. Omit both IDs to compare the previous created version to the current version. Continue with the returned IDs and revisions.",
        annotations(read_only_hint = true, destructive_hint = false)
    )]
    async fn diff_issue_versions(
        &self,
        Parameters(args): Parameters<McpDiffIssueVersionsArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.issue_read("diff_issue_versions", args).await
    }

    #[tool(
        description = "Explicitly create a named empty version or copy source_version_id. Does not select it or start execution. Reuse request_id after response loss. Receipt has metadata only; use get_issue_version to read a body."
    )]
    async fn create_issue_version(
        &self,
        Parameters(args): Parameters<McpVersionCreate>,
    ) -> Result<CallToolResult, ErrorData> {
        let value = match self
            .send_json::<serde_json::Value>(
                self.client
                    .post(self.url("/api/mcp-stdio/issues/create_issue_version"))
                    .json(&args),
            )
            .await
        {
            Ok(value) => value,
            Err(error) => return Ok(Self::tool_error(error)),
        };
        if matches!(value["status"].as_str(), Some("failed" | "uncertain")) {
            let mut result =
                CallToolResult::error(vec![rmcp::model::Content::text(value.to_string())]);
            result.structured_content = Some(value);
            return Ok(result);
        }
        Self::success(&value)
    }

    #[tool(
        description = "Edit one version with expected_revision. Omitted fields preserve content; empty description clears it. Does not create versions or steer runs. Receipt has metadata only; use get_issue_version to read a body."
    )]
    async fn update_issue_version(
        &self,
        Parameters(args): Parameters<McpVersionEdit>,
    ) -> Result<CallToolResult, ErrorData> {
        let value = match self
            .send_json::<serde_json::Value>(
                self.client
                    .post(self.url("/api/mcp-stdio/issues/update_issue_version"))
                    .json(&args),
            )
            .await
        {
            Ok(value) => value,
            Err(error) => return Ok(Self::tool_error(error)),
        };
        if matches!(value["status"].as_str(), Some("failed" | "uncertain")) {
            let mut result =
                CallToolResult::error(vec![rmcp::model::Content::text(value.to_string())]);
            result.structured_content = Some(value);
            return Ok(result);
        }
        Self::success(&value)
    }

    #[tool(
        description = "Explicitly select the current specification with observed current and target revisions. Does not change version contents or steer existing runs. Receipt has metadata only; use get_issue_version to read a body."
    )]
    async fn set_current_issue_version(
        &self,
        Parameters(args): Parameters<McpVersionSelect>,
    ) -> Result<CallToolResult, ErrorData> {
        let value = match self
            .send_json::<serde_json::Value>(
                self.client
                    .post(self.url("/api/mcp-stdio/issues/set_current_issue_version"))
                    .json(&args),
            )
            .await
        {
            Ok(value) => value,
            Err(error) => return Ok(Self::tool_error(error)),
        };
        if matches!(value["status"].as_str(), Some("failed" | "uncertain")) {
            let mut result =
                CallToolResult::error(vec![rmcp::model::Content::text(value.to_string())]);
            result.structured_content = Some(value);
            return Ok(result);
        }
        Self::success(&value)
    }

    #[tool(
        description = "Read the current body and acceptance criteria by UUID or simple_id, or section=acceptance_result for evidence. The linked Workspace supplies omitted context. Continue with next_offset and page_revision as expected_revision. Use revision for edits.",
        annotations(read_only_hint = true, destructive_hint = false)
    )]
    async fn get_issue(
        &self,
        Parameters(mut args): Parameters<McpGetIssueArgs<Option<Uuid>>>,
    ) -> Result<CallToolResult, ErrorData> {
        if args.issue_id.is_none() && args.simple_id.is_none() {
            args.issue_id = self.context.as_ref().and_then(|context| context.issue_id);
            args.project_id = args
                .project_id
                .or_else(|| self.context.as_ref().and_then(|context| context.project_id));
        }
        if args.simple_id.is_some() {
            args.project_id = match self.resolve_project_id(args.project_id) {
                Ok(id) => Some(id),
                Err(error) => return Ok(Self::tool_error(error)),
            };
        }
        self.issue_read("get_issue", args).await
    }

    #[tool(
        description = "Update an Issue without starting implementation. Optional request_id gives durable deduplication. For body, criteria or result edits, pass expected_revision, expected_version_id and expected_version_revision from get_issue. priority:null preserves it; set medium explicitly. Omitted fields and null parent IDs preserve existing values. parent_issue_id sets/replaces the parent; clear_parent:true explicitly removes only that link. Read get_issue before editing. Parent cycles are rejected."
    )]
    async fn update_issue(
        &self,
        Parameters(args): Parameters<McpUpdateIssueRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let input = serde_json::to_value(&args).expect("Issue input");
        let value = match self
            .send_json::<serde_json::Value>(
                self.client
                    .post(self.url("/api/mcp-stdio/issues/update_issue"))
                    .json(&input),
            )
            .await
        {
            Ok(value) => value,
            Err(error) => return Ok(Self::tool_error(error)),
        };
        Self::operation_result(value)
    }

    #[tool(description = "List allowed issue priority values.")]
    async fn list_issue_priorities(&self) -> Result<CallToolResult, ErrorData> {
        McpServer::success(&McpListIssuePrioritiesResponse {
            priorities: ["urgent", "high", "medium", "low"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
        })
    }

    #[tool(
        description = "Permanently delete an Issue with existing Board constraints; no worktree deletion. Optional request_id gives durable same-principal receipt/replay protection; omission gives none. Use get_operation after uncertainty. `issue_id` is required."
    )]
    async fn delete_issue(
        &self,
        Parameters(args): Parameters<McpDeleteIssueRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let input = serde_json::to_value(&args).expect("Issue input");
        let value = match self
            .send_json::<serde_json::Value>(
                self.client
                    .post(self.url("/api/mcp-stdio/issues/delete_issue"))
                    .json(&input),
            )
            .await
        {
            Ok(value) => value,
            Err(error) => return Ok(Self::tool_error(error)),
        };
        Self::operation_result(value)
    }
}

impl McpServer {
    async fn issue_read(
        &self,
        name: &str,
        input: impl Serialize,
    ) -> Result<CallToolResult, ErrorData> {
        match self
            .send_read_json(
                self.client
                    .post(self.url(&format!("/api/mcp-stdio/issues/{name}")))
                    .json(&input),
            )
            .await
        {
            Ok(value) => Self::issue_read_result(value),
            Err(error) => Ok(Self::tool_error(error)),
        }
    }

    fn issue_read_result(value: serde_json::Value) -> Result<CallToolResult, ErrorData> {
        if let Some(error) = value.get("error") {
            let message = error["message"].as_str().unwrap_or("Issue read failed");
            let mut result =
                CallToolResult::error(vec![rmcp::model::Content::text(message.to_string())]);
            result.structured_content = Some(value);
            return Ok(result);
        }
        Self::success(&value)
    }

    async fn issue_discovery(
        &self,
        tool: &str,
        project: Option<Uuid>,
        args: impl Serialize,
    ) -> Result<CallToolResult, ErrorData> {
        let project = match self.resolve_project_id(project) {
            Ok(project) => project,
            Err(error) => return Ok(Self::tool_error(error)),
        };
        let mut input = serde_json::to_value(args).expect("Issue discovery parameters");
        input["project_id"] = serde_json::json!(project);
        let request = self
            .client
            .post(self.url(&format!("/api/mcp-stdio/issues/{tool}")))
            .json(&input);
        match self.send_read_json(request).await {
            Ok(StdioIssueReadReply::Page(page)) => Self::success(&page),
            Ok(StdioIssueReadReply::Failure(failure)) => {
                let category = match failure {
                    IssueQueryFailure::NotFound => Category::NotFound,
                    IssueQueryFailure::Busy => Category::Busy,
                    IssueQueryFailure::Unavailable => Category::Unavailable,
                    IssueQueryFailure::Internal => Category::Internal,
                    _ => Category::Validation,
                };
                let mut error = ToolError::classified(category, Outcome::Failed);
                error.message = failure.message();
                error.diagnostic.message = failure.message();
                Ok(Self::tool_error(error))
            }
            Err(error) => Ok(Self::tool_error(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stdio_update_returns_receipt_without_a_board_readback() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

        super::super::tests::install_rustls_provider();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let issue = Uuid::new_v4();
        let request_id = Uuid::new_v4();
        let operation = Uuid::new_v4();
        let receipt = serde_json::json!({
            "request_id":request_id,"operation_id":operation,"status":"succeeded",
            "result":{"issue_id":issue,"implementation_started":false},
        });
        let response_body = serde_json::json!({"success":true,"data":receipt}).to_string();
        let backend = tokio::spawn(async move {
            let expected = "POST /api/mcp-stdio/issues/update_issue HTTP/1.1";
            let body = response_body;
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut first = String::new();
            socket.read_line(&mut first).await.unwrap();
            assert_eq!(first.trim_end(), expected);
            let mut length = 0;
            loop {
                let mut header = String::new();
                socket.read_line(&mut header).await.unwrap();
                if header == "\r\n" {
                    break;
                }
                if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse::<usize>().unwrap();
                }
            }
            socket.read_exact(&mut vec![0; length]).await.unwrap();
            socket.get_mut().write_all(format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ).as_bytes()).await.unwrap();
        });
        let mcp = McpServer::new_global(&format!("http://{address}"));
        let request = serde_json::from_value(serde_json::json!({
            "issue_id":issue,"request_id":request_id,"title":"Saved title",
        }))
        .unwrap();
        let result = mcp.update_issue(Parameters(request)).await.unwrap();
        assert_ne!(result.is_error, Some(true));
        let output: serde_json::Value =
            serde_json::from_str(&result.content[0].as_text().unwrap().text).unwrap();
        assert_eq!(output, receipt);
        backend.await.unwrap();
    }

    #[tokio::test]
    async fn stdio_manual_version_tools_forward_targets_revisions_and_receipts() {
        use serde_json::{Value, json};
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        super::super::tests::install_rustls_provider();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let project = Uuid::new_v4();
        let issue = Uuid::new_v4();
        let version = Uuid::new_v4();
        let request = Uuid::new_v4();
        let operation = Uuid::new_v4();
        let read = json!({"project_id":project,"issue_id":issue});
        let get = json!({"project_id":project,"issue_id":issue,"version_id":version});
        let create = json!({"project_id":project,"issue_id":issue,"request_id":request,"name":"proposal","source_version_id":version});
        let edit = json!({"project_id":project,"issue_id":issue,"request_id":request,"version_id":version,"expected_revision":7,"description":"proposal body"});
        let select = json!({"project_id":project,"issue_id":issue,"request_id":request,"version_id":version,"expected_current_revision":3,"expected_version_revision":8});
        let response = json!({"operation_id":operation,"request_id":request,"status":"succeeded","result":{"state":{"current_version_id":version,"current_revision":4},"implementation_started":false}});
        let cases = vec![
            ("list_issue_versions", read.clone()),
            ("get_issue_version", get.clone()),
            ("create_issue_version", create.clone()),
            ("update_issue_version", edit.clone()),
            ("set_current_issue_version", select.clone()),
        ];
        let backend_response = response.clone();
        let backend = tokio::spawn(async move {
            for (name, expected) in cases {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut first = String::new();
                socket.read_line(&mut first).await.unwrap();
                assert_eq!(
                    first,
                    format!("POST /api/mcp-stdio/issues/{name} HTTP/1.1\r\n")
                );
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    socket.read_line(&mut header).await.unwrap();
                    if header == "\r\n" {
                        break;
                    }
                    if let Some(value) = header.to_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse::<usize>().unwrap();
                    }
                }
                let mut bytes = vec![0; length];
                socket.read_exact(&mut bytes).await.unwrap();
                assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);
                let body = json!({"success":true,"data":backend_response}).to_string();
                socket.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            }
        });
        let server = McpServer::new_global(&format!("http://{address}"));
        let results = [
            server
                .list_issue_versions(Parameters(serde_json::from_value(read).unwrap()))
                .await
                .unwrap(),
            server
                .get_issue_version(Parameters(serde_json::from_value(get).unwrap()))
                .await
                .unwrap(),
            server
                .create_issue_version(Parameters(serde_json::from_value(create).unwrap()))
                .await
                .unwrap(),
            server
                .update_issue_version(Parameters(serde_json::from_value(edit).unwrap()))
                .await
                .unwrap(),
            server
                .set_current_issue_version(Parameters(serde_json::from_value(select).unwrap()))
                .await
                .unwrap(),
        ];
        for result in results {
            assert_ne!(result.is_error, Some(true));
            let value: Value =
                serde_json::from_str(&result.content[0].as_text().unwrap().text).unwrap();
            assert_eq!(value, response);
        }
        backend.await.unwrap();
    }

    #[tokio::test]
    async fn stdio_discovery_preserves_scope_args_page_and_safe_error() {
        use serde_json::{Value, json};
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

        super::super::tests::install_rustls_provider();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let project = Uuid::new_v4();
        let tag = Uuid::new_v4();
        let backend = tokio::spawn(async move {
            for tool in ["list_issues", "search_issues", "search_issues"] {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut first = String::new();
                socket.read_line(&mut first).await.unwrap();
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    socket.read_line(&mut header).await.unwrap();
                    if header == "\r\n" {
                        break;
                    }
                    if let Some(value) = header.to_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse::<usize>().unwrap();
                    }
                }
                let mut bytes = vec![0; length];
                socket.read_exact(&mut bytes).await.unwrap();
                assert_eq!(
                    first,
                    format!("POST /api/mcp-stdio/issues/{tool} HTTP/1.1\r\n")
                );
                let input: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(input["project_id"], json!(project));
                assert_eq!(input["tag_id"], json!(tag));
                assert_eq!(input["tag_name"], "BuG");
                assert_eq!(input["limit"], 200);
                let data = if tool == "list_issues" {
                    assert!(input.get("archived").is_none());
                    assert!(input.get("search").is_none());
                    StdioIssueReadReply::Page(json!({
                        "issues":[], "total_count":2, "limit":200, "returned_count":0,
                        "archived": false, "archived_count":0, "has_more":true,
                        "next_cursor":"next"
                    }))
                } else if input["keywords"] == json!(["A"]) {
                    StdioIssueReadReply::Failure(IssueQueryFailure::InvalidKeyword)
                } else {
                    assert_eq!(input["mode"], "keyword");
                    assert_eq!(input["keywords"], json!([" Needle "]));
                    assert_eq!(input["archived"], "all");
                    assert_eq!(input["cursor"], "next");
                    StdioIssueReadReply::Page(json!({
                        "issues":[], "total_count":0, "limit":200, "returned_count":0,
                        "archived":"all", "archived_count":0, "has_more":false,
                        "coverage":{"total_issues":2,"indexed_issues":1,"complete":false}
                    }))
                };
                let body = json!({"success":true,"data":data}).to_string();
                socket.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            }
        });
        let server = McpServer::new_global(&format!("http://{address}"));
        let input = json!({"project_id":project,"tag_id":tag,"tag_name":"BuG","limit":200});
        let result = server
            .list_issues(Parameters(serde_json::from_value(input.clone()).unwrap()))
            .await
            .unwrap();
        assert_ne!(result.is_error, Some(true), "{result:?}");
        let result: Value =
            serde_json::from_str(&result.content[0].as_text().unwrap().text).unwrap();
        assert_eq!(result["total_count"], 2);
        assert_eq!(result["next_cursor"], "next");
        assert_eq!(result["limit"], 200);

        let mut input = input;
        input["mode"] = json!("keyword");
        input["keywords"] = json!([" Needle "]);
        input["archived"] = json!("all");
        input["cursor"] = json!("next");
        let result = server
            .search_issues(Parameters(serde_json::from_value(input.clone()).unwrap()))
            .await
            .unwrap();
        assert_ne!(result.is_error, Some(true), "{result:?}");
        let result: Value =
            serde_json::from_str(&result.content[0].as_text().unwrap().text).unwrap();
        assert_eq!(result["total_count"], 0);
        assert_eq!(result["coverage"]["indexed_issues"], 1);
        assert_eq!(result["coverage"]["complete"], false);

        input["keywords"] = json!(["A"]);
        let error = server
            .search_issues(Parameters(serde_json::from_value(input).unwrap()))
            .await
            .unwrap();
        assert_eq!(error.is_error, Some(true));
        let data = error.structured_content.unwrap();
        assert_eq!(data["diagnostic"]["category"], "validation");
        assert_eq!(data["diagnostic"]["outcome"], "failed");
        assert_eq!(data["error"], IssueQueryFailure::InvalidKeyword.message());

        backend.await.unwrap();
    }

    #[tokio::test]
    async fn stdio_issue_archive_adapter_preserves_confirmation_and_receipt_requests() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        super::super::tests::install_rustls_provider();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let project = Uuid::new_v4();
        let issue = Uuid::new_v4();
        let token = Uuid::new_v4();
        let request = Uuid::new_v4();
        let backend = tokio::spawn(async move {
            for action in ["archive/prepare", "archive/confirm", "unarchive", "receipt"] {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut first = String::new();
                socket.read_line(&mut first).await.unwrap();
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    socket.read_line(&mut header).await.unwrap();
                    if header == "\r\n" {
                        break;
                    }
                    if let Some(value) = header.to_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse::<usize>().unwrap();
                    }
                }
                let mut body = vec![0; length];
                socket.read_exact(&mut body).await.unwrap();
                if action == "receipt" {
                    assert_eq!(
                        first,
                        format!("GET /api/board/issue-archive-operations/{request} HTTP/1.1\r\n")
                    );
                } else {
                    assert_eq!(
                        first,
                        format!("POST /api/board/issues/{issue}/{action} HTTP/1.1\r\n")
                    );
                    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(body["project_id"], serde_json::json!(project));
                    if action == "archive/prepare" {
                        assert_eq!(body["archive_workspaces"], false);
                        assert!(body.get("confirmation_token").is_none());
                    } else {
                        assert_eq!(body["request_id"], serde_json::json!(request));
                        if action == "archive/confirm" {
                            assert_eq!(body["confirmation_token"], serde_json::json!(token));
                        }
                    }
                }
                let body=serde_json::json!({"success":true,"data":{"request_id":request,"status":"succeeded"}}).to_string();
                socket.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            }
        });
        let server = McpServer::new_global(&format!("http://{address}"));
        assert_ne!(
            server
                .prepare_issue_archive(Parameters(PrepareIssueArchiveRequest {
                    project_id: project,
                    issue_id: issue,
                    archive_workspaces: false
                }))
                .await
                .unwrap()
                .is_error,
            Some(true)
        );
        assert_ne!(
            server
                .confirm_issue_archive(Parameters(ConfirmIssueArchiveRequest {
                    project_id: project,
                    issue_id: issue,
                    confirmation_token: token,
                    request_id: request
                }))
                .await
                .unwrap()
                .is_error,
            Some(true)
        );
        assert_ne!(
            server
                .unarchive_issue(Parameters(UnarchiveIssueRequest {
                    project_id: project,
                    issue_id: issue,
                    request_id: request
                }))
                .await
                .unwrap()
                .is_error,
            Some(true)
        );
        assert_ne!(
            server
                .get_issue_archive_operation(Parameters(IssueArchiveOperationRequest {
                    request_id: request
                }))
                .await
                .unwrap()
                .is_error,
            Some(true)
        );
        backend.await.unwrap();
    }
}
