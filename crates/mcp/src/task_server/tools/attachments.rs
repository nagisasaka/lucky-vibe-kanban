use rmcp::{
    ErrorData, handler::server::common::schema_for_input, model::CallToolResult, tool, tool_router,
};
use utils::mcp_error::Diagnostic;
use uuid::Uuid;

use super::{McpServer, ToolCallResult, ToolError};
#[derive(schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[allow(dead_code, reason = "Legacy catalog schema only")]
struct Upload {
    project_id: Uuid,
    request_id: Uuid,
    original_name: String,
    /// Standard base64, decoded size at most 2MiB. Never supply a local path or Library ID.
    #[schemars(length(max = 2796204))]
    data_base64: String,
    expected_sha256: Option<String>,
}
#[derive(schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[allow(dead_code, reason = "Legacy catalog schema only")]
struct Place {
    project_id: Uuid,
    workspace_id: Uuid,
    session_id: Uuid,
    request_id: Uuid,
    attachment_ids: Vec<Uuid>,
}
#[derive(schemars::JsonSchema)]
#[allow(dead_code, reason = "Legacy catalog schema only")]
struct Status {
    project_id: Uuid,
    request_id: Uuid,
}
impl McpServer {
    pub(super) fn attachments_unavailable() -> ToolCallResult {
        let diagnostic = Diagnostic::attachments_unavailable();
        Ok(Self::tool_error(ToolError {
            message: diagnostic.message,
            diagnostic,
        }))
    }
}

#[tool_router(router=attachment_tools_router,vis="pub")]
impl McpServer {
    #[tool(
        description = "Legacy attachment receipt tool. MCP attachments are unavailable pending redesign in LOCAL-526.",
        input_schema = schema_for_input::<Status>().expect("legacy attachment tool schema")
    )]
    async fn get_attachment_operation(&self) -> Result<CallToolResult, ErrorData> {
        Self::attachments_unavailable()
    }

    #[tool(
        description = "Legacy attachment upload tool. MCP attachments are unavailable pending redesign in LOCAL-526.",
        input_schema = schema_for_input::<Upload>().expect("legacy attachment tool schema")
    )]
    async fn upload_attachment(&self) -> Result<CallToolResult, ErrorData> {
        Self::attachments_unavailable()
    }

    #[tool(
        description = "Legacy attachment placement tool. MCP attachments are unavailable pending redesign in LOCAL-526.",
        input_schema = schema_for_input::<Place>().expect("legacy attachment tool schema")
    )]
    async fn place_attachments(&self) -> Result<CallToolResult, ErrorData> {
        Self::attachments_unavailable()
    }
}
