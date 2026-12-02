use api_types::{
    CreateBoardTagRequest, CreateBoardTagResult, CreateIssueTagRequest, IssueTag,
    ListIssueTagsResponse, ListTagsResponse, MutationResponse, TagDefinitionRejection,
};
use rmcp::{
    ErrorData,
    handler::server::wrapper::Parameters,
    model::{CallToolResult, Content},
    schemars, tool, tool_router,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{ApiResponseEnvelope, Category, Diagnostic, McpServer, Outcome, ToolError};

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct McpListTagsRequest {
    #[schemars(
        description = "The project ID to list tags from. Optional if running inside a workspace linked to a remote project."
    )]
    project_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct McpCreateTagRequest {
    project_id: Option<Uuid>,
    name: String,
}

#[derive(Deserialize)]
struct CreateTagErrorEnvelope {
    error_data: TagDefinitionRejection,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct TagSummary {
    #[schemars(description = "Tag ID")]
    id: String,
    #[schemars(description = "Project ID")]
    project_id: String,
    #[schemars(description = "Tag name")]
    name: String,
    #[schemars(description = "Tag color value")]
    color: String,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct McpListTagsResponse {
    project_id: String,
    tags: Vec<TagSummary>,
    count: usize,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct McpListIssueTagsRequest {
    #[schemars(description = "Issue ID to list tags for")]
    issue_id: Uuid,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct IssueTagSummary {
    #[schemars(description = "Issue-tag relation ID")]
    id: String,
    #[schemars(description = "Issue ID")]
    issue_id: String,
    #[schemars(description = "Tag ID")]
    tag_id: String,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct McpListIssueTagsResponse {
    issue_id: String,
    issue_tags: Vec<IssueTagSummary>,
    count: usize,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct McpAddIssueTagRequest {
    #[schemars(description = "Issue ID to attach the tag to")]
    issue_id: Uuid,
    #[schemars(description = "Tag ID to attach")]
    tag_id: Uuid,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct McpAddIssueTagResponse {
    issue_tag_id: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct McpRemoveIssueTagRequest {
    #[schemars(description = "Issue-tag relation ID to remove")]
    issue_tag_id: Uuid,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
struct McpRemoveIssueTagResponse {
    success: bool,
    issue_tag_id: String,
}

#[tool_router(router = issue_tags_tools_router, vis = "pub")]
impl McpServer {
    #[tool(
        description = "Define one normal Project tag with the default color. First list the Project's tags and prefer existing vocabulary. If a new definition is needed, present the name and classification purpose and obtain explicit human approval. A direct human request to create a specific named tag counts as approval. An unclear classification request or permission to implement a parent Goal does not. Defining a tag does not attach it. project_id may come from the workspace context. After a lost response, the same name returns the existing tag with created:false if it still exists under that name. There is no request receipt.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn create_tag(
        &self,
        Parameters(McpCreateTagRequest { project_id, name }): Parameters<McpCreateTagRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let project_id = match self.resolve_project_id(project_id) {
            Ok(id) => id,
            Err(error) => return Ok(Self::tool_error(error)),
        };
        let response = match self
            .client
            .post(self.url("/api/board/tags"))
            .json(&CreateBoardTagRequest { project_id, name })
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                return Ok(Self::tool_error(ToolError::classified(
                    Category::Unavailable,
                    if error.is_connect() {
                        Outcome::Failed
                    } else {
                        Outcome::Unknown
                    },
                )));
            }
        };
        let status = response.status();
        if status.is_success() {
            if let Ok(result) = response
                .json::<ApiResponseEnvelope<CreateBoardTagResult>>()
                .await
                && result.success
                && let Some(data) = result.data
            {
                return Self::success(&data);
            }
            return Ok(Self::tool_error(ToolError::classified(
                Category::Internal,
                Outcome::Unknown,
            )));
        }
        // Only forward the typed rejection from this endpoint. Other bodies may
        // contain backend details and cannot prove that a write did not commit.
        if status == reqwest::StatusCode::BAD_REQUEST
            && let Ok(CreateTagErrorEnvelope { error_data }) = response.json().await
        {
            let diagnostic = Diagnostic::new(Category::Validation, Outcome::Failed);
            let value = serde_json::json!({
                "success": false, "error": error_data.message(),
                "diagnostic": diagnostic, "rejection": error_data,
            });
            let mut result = CallToolResult::error(vec![Content::text(value.to_string())]);
            result.structured_content = Some(value);
            return Ok(result);
        }
        Ok(Self::tool_error(ToolError::classified(
            utils::mcp_error::http_category(status.as_u16()),
            if matches!(status.as_u16(), 401 | 403) {
                Outcome::Failed
            } else {
                Outcome::Unknown
            },
        )))
    }

    #[tool(
        description = "List tags for a project. `project_id` is optional if running inside a workspace linked to a remote project."
    )]
    async fn list_tags(
        &self,
        Parameters(McpListTagsRequest { project_id }): Parameters<McpListTagsRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let project_id = match self.resolve_project_id(project_id) {
            Ok(id) => id,
            Err(e) => return Ok(Self::tool_error(e)),
        };

        let url = self.url(&format!("/api/board/tags?project_id={}", project_id));
        let response: ListTagsResponse = match self.send_json(self.client.get(&url)).await {
            Ok(r) => r,
            Err(e) => return Ok(Self::tool_error(e)),
        };

        let tags = response
            .tags
            .into_iter()
            .map(|tag| TagSummary {
                id: tag.id.to_string(),
                project_id: tag.project_id.to_string(),
                name: tag.name,
                color: tag.color,
            })
            .collect::<Vec<_>>();

        McpServer::success(&McpListTagsResponse {
            project_id: project_id.to_string(),
            count: tags.len(),
            tags,
        })
    }

    #[tool(description = "List tags attached to an issue.")]
    async fn list_issue_tags(
        &self,
        Parameters(McpListIssueTagsRequest { issue_id }): Parameters<McpListIssueTagsRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let url = self.url(&format!("/api/board/issue-tags?issue_id={}", issue_id));
        let response: ListIssueTagsResponse = match self.send_json(self.client.get(&url)).await {
            Ok(r) => r,
            Err(e) => return Ok(Self::tool_error(e)),
        };

        let issue_tags = response
            .issue_tags
            .into_iter()
            .map(|issue_tag| IssueTagSummary {
                id: issue_tag.id.to_string(),
                issue_id: issue_tag.issue_id.to_string(),
                tag_id: issue_tag.tag_id.to_string(),
            })
            .collect::<Vec<_>>();

        McpServer::success(&McpListIssueTagsResponse {
            issue_id: issue_id.to_string(),
            count: issue_tags.len(),
            issue_tags,
        })
    }

    #[tool(description = "Attach a tag to an issue.")]
    async fn add_issue_tag(
        &self,
        Parameters(McpAddIssueTagRequest { issue_id, tag_id }): Parameters<McpAddIssueTagRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let payload = CreateIssueTagRequest {
            id: None,
            issue_id,
            tag_id,
        };

        let url = self.url("/api/board/issue-tags");
        let response: MutationResponse<IssueTag> =
            match self.send_json(self.client.post(&url).json(&payload)).await {
                Ok(r) => r,
                Err(e) => return Ok(Self::tool_error(e)),
            };

        McpServer::success(&McpAddIssueTagResponse {
            issue_tag_id: response.data.id.to_string(),
        })
    }

    #[tool(description = "Remove a tag from an issue using issue_tag_id.")]
    async fn remove_issue_tag(
        &self,
        Parameters(McpRemoveIssueTagRequest { issue_tag_id }): Parameters<McpRemoveIssueTagRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let url = self.url(&format!("/api/board/issue-tags/{}", issue_tag_id));
        if let Err(e) = self.send_empty_json(self.client.delete(&url)).await {
            return Ok(Self::tool_error(e));
        }

        McpServer::success(&McpRemoveIssueTagResponse {
            success: true,
            issue_tag_id: issue_tag_id.to_string(),
        })
    }
}
