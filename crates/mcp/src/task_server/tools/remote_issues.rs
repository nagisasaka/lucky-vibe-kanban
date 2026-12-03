use std::collections::HashMap;

use api_types::{
    Issue, IssuePriority, IssueRelationshipType, ListIssueRelationshipsResponse,
    ListIssueTagsResponse, ListPullRequestsResponse, ListTagsResponse, PullRequestStatus,
    issue_search_mcp::{
        IssueQueryFailure, McpDiffIssueVersionsArgs, McpGetIssueArgs, McpGetIssueVersionArgs,
        McpIssueListArgs, McpIssueSearchArgs, StdioIssueReadReply,
    },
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

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct PullRequestSummary {
    #[schemars(description = "PR number")]
    number: i32,
    #[schemars(description = "URL of the pull request")]
    url: String,
    #[schemars(description = "Status of the pull request: 'open', 'merged', or 'closed'")]
    status: PullRequestStatus,
    #[schemars(description = "When the PR was merged, if applicable")]
    merged_at: Option<String>,
    #[schemars(description = "Target branch for the PR")]
    target_branch_name: String,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct McpTagSummary {
    #[schemars(description = "The tag ID")]
    id: String,
    #[schemars(description = "The tag name")]
    name: String,
    #[schemars(description = "The tag color")]
    color: String,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct McpRelationshipSummary {
    #[schemars(description = "The relationship ID (use this to delete)")]
    id: String,
    #[schemars(description = "The related issue ID")]
    related_issue_id: String,
    #[schemars(description = "The related issue's simple ID (e.g. 'PROJ-42')")]
    related_simple_id: String,
    #[schemars(description = "Relationship type: blocking, related, or has_duplicate")]
    relationship_type: String,
    /// This Issue is the source or target of the stored relationship.
    direction: String,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct McpSubIssueSummary {
    #[schemars(description = "The sub-issue ID")]
    id: String,
    #[schemars(description = "Short human-readable identifier (e.g. 'PROJ-43')")]
    simple_id: String,
    #[schemars(description = "The sub-issue title")]
    title: String,
    #[schemars(description = "Current status of the sub-issue")]
    status: String,
    archived: bool,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct IssueDetails {
    project_id: Uuid,
    #[schemars(description = "The unique identifier of the issue")]
    id: String,
    #[schemars(description = "The title of the issue")]
    title: String,
    #[schemars(description = "The human-readable issue simple ID")]
    simple_id: String,
    #[schemars(description = "Optional description of the issue")]
    description: Option<String>,
    #[schemars(description = "Current status of the issue")]
    status: String,
    #[schemars(description = "The status ID (UUID)")]
    status_id: String,
    archived: bool,
    #[schemars(description = "Current priority of the issue")]
    priority: Option<String>,
    #[schemars(description = "Parent issue ID if this is a subissue")]
    parent_issue_id: Option<String>,
    #[schemars(description = "Optional planned start date")]
    start_date: Option<String>,
    #[schemars(description = "Optional planned target date")]
    target_date: Option<String>,
    #[schemars(description = "Optional completion date")]
    completed_at: Option<String>,
    #[schemars(description = "When the issue was created")]
    created_at: String,
    #[schemars(description = "When the issue was last updated")]
    updated_at: String,
    #[schemars(description = "Pull requests linked to this issue")]
    pull_requests: Vec<PullRequestSummary>,
    #[schemars(description = "Tags attached to this issue")]
    tags: Vec<McpTagSummary>,
    #[schemars(description = "Relationships to other issues")]
    relationships: Vec<McpRelationshipSummary>,
    #[schemars(description = "Sub-issues under this issue")]
    sub_issues: Vec<McpSubIssueSummary>,
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
struct McpUpdateIssueRequest {
    /// Stable caller ID enables same-principal durable replay protection. Omitted: no replay guarantee.
    request_id: Option<Uuid>,
    /// Caller-observed Issue revision. Required when updating description; otherwise optional. Independent of request_id.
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
    /// Current version ID returned by get_issue. Required to edit the result.
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_version_id: Option<Uuid>,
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
        let mut value = match self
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
        if value["status"] != "succeeded" {
            if matches!(value["status"].as_str(), Some("failed" | "uncertain")) {
                let mut result =
                    CallToolResult::error(vec![rmcp::model::Content::text(value.to_string())]);
                result.structured_content = Some(value);
                return Ok(result);
            }
            return Self::success(&value);
        }
        value["issue_id"] = value["result"]["issue_id"].clone();
        if let Some(simple_id) = value["result"].get("simple_id") {
            value["simple_id"] = simple_id.clone();
        }
        Self::success(&value)
    }

    #[tool(
        description = "Inspect the board with mechanical conditions. archived defaults to false (unarchived); use true or 'all' explicitly. Filters combine with AND. Default 50, maximum 200. Follow next_cursor with the same conditions in created_at DESC, ID DESC order. Use search_issues to find past or related work and get_issue to read a body.",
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
        self.issue_version_read("list_issue_versions", args).await
    }

    #[tool(
        description = "Read one version and its revision. Use section=specification for body and acceptance criteria, or section=acceptance_result for recorded evidence.",
        annotations(read_only_hint = true, destructive_hint = false)
    )]
    async fn get_issue_version(
        &self,
        Parameters(args): Parameters<McpGetIssueVersionArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.issue_version_read("get_issue_version", args).await
    }

    #[tool(
        description = "Compare two saved specifications. Omit both IDs to compare the previous created version to the current version. Continue with the returned IDs and revisions.",
        annotations(read_only_hint = true, destructive_hint = false)
    )]
    async fn diff_issue_versions(
        &self,
        Parameters(args): Parameters<McpDiffIssueVersionsArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.issue_version_read("diff_issue_versions", args).await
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
        description = "Read an Issue by UUID or simple_id. Use section=specification for body and acceptance criteria, or section=acceptance_result for recorded evidence. The linked Workspace supplies omitted context.",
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
        let mut value: serde_json::Value = match self
            .send_read_json(
                self.client
                    .post(self.url("/api/mcp-stdio/issues/get_issue"))
                    .json(&args),
            )
            .await
        {
            Ok(value) => value,
            Err(error) => return Ok(Self::tool_error(error)),
        };
        if value.get("error").is_some() || args.simple_id.is_some() || !args.text.is_legacy() {
            return Self::issue_read_result(value);
        }
        let issue = match serde_json::from_value::<Issue>(value["issue"].take()) {
            Ok(issue) => issue,
            Err(_) => {
                return Ok(Self::tool_error(ToolError::classified(
                    Category::Internal,
                    Outcome::Failed,
                )));
            }
        };
        let pull_requests = self.fetch_pull_requests(issue.id).await;
        let mut details = match self.issue_to_details(&issue, pull_requests).await {
            Ok(details) => serde_json::to_value(details).expect("Issue details"),
            Err(error) => return Ok(Self::tool_error(error)),
        };
        for key in [
            "status_name",
            "revision",
            "current_version_id",
            "version_revision",
            "acceptance_result_updated_at",
        ] {
            details[key] = value[key].clone();
        }
        value["issue"] = details;
        Self::success(&value)
    }

    #[tool(
        description = "Update an Issue without starting implementation. Optional request_id gives durable deduplication; expected_revision checks the caller-observed revision and is required for description updates. request_id provides independent deduplication. priority:null preserves it; set medium explicitly. Omitted fields and null parent IDs preserve existing values. parent_issue_id sets/replaces the parent; clear_parent:true explicitly removes only that link. Read get_issue before/after. Parent cycles are rejected."
    )]
    async fn update_issue(
        &self,
        Parameters(args): Parameters<McpUpdateIssueRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let updates_acceptance =
            args.acceptance_criteria.is_some() || args.acceptance_result.is_some();
        let input = serde_json::to_value(&args).expect("Issue input");
        let mut value = match self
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
        if value["status"] != "succeeded" {
            if matches!(value["status"].as_str(), Some("failed" | "uncertain")) {
                let mut result =
                    CallToolResult::error(vec![rmcp::model::Content::text(value.to_string())]);
                result.structured_content = Some(value);
                return Ok(result);
            }
            return Self::success(&value);
        }
        if updates_acceptance {
            return Self::success(&value);
        }
        // The durable receipt already establishes completion. Preserve the
        // legacy Issue readback when available without downgrading that receipt.
        if let Ok(issue) = self
            .send_read_json::<Issue>(
                self.client
                    .get(self.url(&format!("/api/board/issues/{}", args.issue_id))),
            )
            .await
        {
            let prs = self.fetch_pull_requests(args.issue_id).await;
            if let Ok(details) = self.issue_to_details(&issue, prs).await {
                value["issue"] = serde_json::to_value(details).expect("Issue details");
            }
        }
        Self::success(&value)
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
        let mut value = match self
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
        if value["status"] != "succeeded" {
            if matches!(value["status"].as_str(), Some("failed" | "uncertain")) {
                let mut result =
                    CallToolResult::error(vec![rmcp::model::Content::text(value.to_string())]);
                result.structured_content = Some(value);
                return Ok(result);
            }
            return Self::success(&value);
        }
        value["deleted_issue_id"] = value["result"]["deleted_issue_id"].clone();
        Self::success(&value)
    }
}

impl McpServer {
    async fn issue_version_read(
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

    async fn issue_to_details(
        &self,
        issue: &Issue,
        pull_requests: ListPullRequestsResponse,
    ) -> Result<IssueDetails, ToolError> {
        let status = self
            .resolve_status_name(issue.project_id, issue.status_id)
            .await;

        let tags = self
            .fetch_issue_tags_resolved(issue.project_id, issue.id)
            .await;

        let relationships = self
            .fetch_issue_relationships_resolved(issue.project_id, issue.id)
            .await?;

        let sub_issues = self.fetch_sub_issues(issue.project_id, issue.id).await;

        Ok(IssueDetails {
            project_id: issue.project_id,
            id: issue.id.to_string(),
            title: issue.title.clone(),
            simple_id: issue.simple_id.clone(),
            description: issue.description.clone(),
            status,
            status_id: issue.status_id.to_string(),
            archived: issue.archived,
            priority: issue
                .priority
                .map(Self::issue_priority_label)
                .map(str::to_string),
            parent_issue_id: issue.parent_issue_id.map(|id| id.to_string()),
            start_date: issue.start_date.map(|date| date.to_rfc3339()),
            target_date: issue.target_date.map(|date| date.to_rfc3339()),
            completed_at: issue.completed_at.map(|date| date.to_rfc3339()),
            created_at: issue.created_at.to_rfc3339(),
            updated_at: issue.updated_at.to_rfc3339(),
            pull_requests: pull_requests
                .pull_requests
                .into_iter()
                .map(|pr| PullRequestSummary {
                    number: pr.number,
                    url: pr.url,
                    status: pr.status,
                    merged_at: pr.merged_at.map(|dt| dt.to_rfc3339()),
                    target_branch_name: pr.target_branch_name,
                })
                .collect(),
            tags,
            relationships,
            sub_issues,
        })
    }

    async fn fetch_pull_requests(&self, issue_id: Uuid) -> ListPullRequestsResponse {
        let url = self.url(&format!("/api/board/pull-requests?issue_id={}", issue_id));
        match self
            .send_json::<ListPullRequestsResponse>(self.client.get(&url))
            .await
        {
            Ok(response) => response,
            Err(_) => ListPullRequestsResponse {
                pull_requests: vec![],
            },
        }
    }

    /// Fetches tags for an issue, resolving tag_ids to names via project tags.
    async fn fetch_issue_tags_resolved(
        &self,
        project_id: Uuid,
        issue_id: Uuid,
    ) -> Vec<McpTagSummary> {
        let tags_url = self.url(&format!("/api/board/tags?project_id={}", project_id));
        let project_tags: ListTagsResponse = match self.send_json(self.client.get(&tags_url)).await
        {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        let tag_map: HashMap<Uuid, &api_types::Tag> =
            project_tags.tags.iter().map(|t| (t.id, t)).collect();

        let url = self.url(&format!("/api/board/issue-tags?issue_id={}", issue_id));
        let response: ListIssueTagsResponse = match self.send_json(self.client.get(&url)).await {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };

        response
            .issue_tags
            .iter()
            .filter_map(|it| {
                tag_map.get(&it.tag_id).map(|tag| McpTagSummary {
                    id: tag.id.to_string(),
                    name: tag.name.clone(),
                    color: tag.color.clone(),
                })
            })
            .collect()
    }

    /// Resolve both endpoints without hiding transport failures or partial lists.
    async fn fetch_issue_relationships_resolved(
        &self,
        _project_id: Uuid,
        issue_id: Uuid,
    ) -> Result<Vec<McpRelationshipSummary>, ToolError> {
        let rel_url = self.url(&format!(
            "/api/board/issue-relationships?issue_id={}",
            issue_id
        ));
        let response: ListIssueRelationshipsResponse =
            self.send_read_json(self.client.get(&rel_url)).await?;
        let mut result = Vec::new();
        for r in response.issue_relationships {
            let source = r.issue_id == issue_id;
            let other = if source {
                r.related_issue_id
            } else {
                r.issue_id
            };
            let url = self.url(&format!("/api/board/issues/{}", other));
            let other_issue: Issue = self.send_read_json(self.client.get(&url)).await?;
            result.push(McpRelationshipSummary {
                id: r.id.to_string(),
                related_issue_id: other.to_string(),
                related_simple_id: other_issue.simple_id,
                relationship_type: match r.relationship_type {
                    IssueRelationshipType::Blocking => "blocking",
                    IssueRelationshipType::Related => "related",
                    IssueRelationshipType::HasDuplicate => "has_duplicate",
                }
                .into(),
                direction: if source { "source" } else { "target" }.into(),
            });
        }
        Ok(result)
    }

    /// Fetches sub-issues for a given parent issue.
    async fn fetch_sub_issues(
        &self,
        project_id: Uuid,
        parent_issue_id: Uuid,
    ) -> Vec<McpSubIssueSummary> {
        let url = self.url(&format!("/api/board/issues?project_id={}", project_id));
        let response: api_types::ListIssuesResponse =
            match self.send_json(self.client.get(&url)).await {
                Ok(r) => r,
                Err(_) => return Vec::new(),
            };

        let status_names = self
            .fetch_project_statuses(project_id)
            .await
            .ok()
            .map(|statuses| {
                statuses
                    .into_iter()
                    .map(|s| (s.id, s.name))
                    .collect::<HashMap<_, _>>()
            });

        response
            .issues
            .iter()
            .filter(|i| i.parent_issue_id == Some(parent_issue_id))
            .map(|i| {
                let status = status_names
                    .as_ref()
                    .and_then(|m| m.get(&i.status_id).cloned())
                    .unwrap_or_else(|| i.status_id.to_string());
                McpSubIssueSummary {
                    id: i.id.to_string(),
                    simple_id: i.simple_id.clone(),
                    title: i.title.clone(),
                    archived: i.archived,
                    status,
                }
            })
            .collect()
    }

    fn issue_priority_label(priority: IssuePriority) -> &'static str {
        match priority {
            IssuePriority::Urgent => "urgent",
            IssuePriority::High => "high",
            IssuePriority::Medium => "medium",
            IssuePriority::Low => "low",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn completed_legacy_stdio_update_keeps_receipt_when_readback_fails() {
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
            for (expected, status, body) in [
                (
                    "POST /api/mcp-stdio/issues/update_issue HTTP/1.1".to_owned(),
                    "200 OK",
                    response_body,
                ),
                (
                    format!("GET /api/board/issues/{issue} HTTP/1.1"),
                    "404 Not Found",
                    "{}".to_owned(),
                ),
            ] {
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
                    if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:")
                    {
                        length = value.trim().parse::<usize>().unwrap();
                    }
                }
                socket.read_exact(&mut vec![0; length]).await.unwrap();
                socket.get_mut().write_all(format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ).as_bytes()).await.unwrap();
            }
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
    async fn stdio_relationship_reads_resolve_incoming_and_propagate_failure() {
        use serde_json::json;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        super::super::tests::install_rustls_provider();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let project = Uuid::new_v4();
        let source = Uuid::new_v4();
        let target = Uuid::new_v4();
        let relationship = Uuid::new_v4();
        let backend = tokio::spawn(async move {
            let issue = json!({"id":source,"project_id":project,"issue_number":1,"simple_id":"TEST-1","status_id":Uuid::new_v4(),"title":"blocker","description":null,"priority":null,"start_date":null,"target_date":null,"completed_at":null,"sort_order":0.0,"parent_issue_id":null,"parent_issue_sort_order":null,"extension_metadata":{},"creator_user_id":null,"created_at":"2026-11-06T00:00:00Z","updated_at":"2026-11-06T00:00:00Z"});
            for (path, status, data) in [
                (
                    format!("/api/board/issue-relationships?issue_id={target}"),
                    200,
                    json!({"issue_relationships":[{"id":relationship,"issue_id":source,"related_issue_id":target,"relationship_type":"blocking","created_at":"2026-11-06T00:00:00Z"}]}),
                ),
                (format!("/api/board/issues/{source}"), 200, issue),
                (
                    format!("/api/board/issue-relationships?issue_id={target}"),
                    503,
                    json!(null),
                ),
                (
                    format!("/api/board/issue-relationships?issue_id={target}"),
                    200,
                    json!({"issue_relationships":[]}),
                ),
            ] {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut first = String::new();
                socket.read_line(&mut first).await.unwrap();
                assert!(first.starts_with(&format!("GET {path} HTTP/")), "{first}");
                loop {
                    let mut header = String::new();
                    socket.read_line(&mut header).await.unwrap();
                    if header == "\r\n" {
                        break;
                    }
                }
                let body = json!({"success":true,"data":data}).to_string();
                socket.write_all(format!("HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            }
        });
        let server = McpServer::new_global(&format!("http://{address}"));
        let rows = server
            .fetch_issue_relationships_resolved(project, target)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].related_issue_id, source.to_string());
        assert_eq!(rows[0].related_simple_id, "TEST-1");
        assert_eq!(rows[0].direction, "target");
        assert_eq!(rows[0].id, relationship.to_string());
        assert!(
            server
                .fetch_issue_relationships_resolved(project, target)
                .await
                .is_err()
        );
        assert!(
            server
                .fetch_issue_relationships_resolved(project, target)
                .await
                .unwrap()
                .is_empty()
        );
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
