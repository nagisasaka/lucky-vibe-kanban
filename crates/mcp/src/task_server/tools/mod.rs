use rmcp::{
    ErrorData,
    model::{CallToolResult, Content},
};
use serde::{Serialize, de::DeserializeOwned};
use thiserror::Error;
use utils::mcp_error::{Category, Diagnostic, Outcome};
use uuid::Uuid;

use super::{ApiResponseEnvelope, McpServer};

type ToolCallResult = Result<CallToolResult, ErrorData>;

#[derive(Debug, Error)]
#[error("{message}")]
struct ToolError {
    message: &'static str,
    diagnostic: Diagnostic,
}

impl ToolError {
    fn new(message: &'static str, _details: Option<impl Into<String>>) -> Self {
        Self {
            message,
            diagnostic: Diagnostic::new(Category::Validation, Outcome::Failed),
        }
    }

    fn classified(category: Category, outcome: Outcome) -> Self {
        let diagnostic = Diagnostic::new(category, outcome);
        Self {
            message: diagnostic.message,
            diagnostic,
        }
    }
}

mod design_notes;
#[cfg(test)]
mod error_contract_tests;
mod integration;
mod repos;
mod repository_read;
mod self_restart;
mod workflow;

impl McpServer {
    pub fn global_mode_router() -> rmcp::handler::server::tool::ToolRouter<Self> {
        Self::integration_tools_router()
            + Self::workflow_tools_router()
            + Self::repository_read_tools_router()
            + Self::self_restart_tools_router()
            + Self::repos_tools_router()
            + Self::design_note_tools_router()
    }
}

impl McpServer {
    fn scoped_workspace_id(&self) -> Option<Uuid> {
        self.context.as_ref().map(|ctx| ctx.workspace_id)
    }

    fn success<T: Serialize>(data: &T) -> ToolCallResult {
        match serde_json::to_string_pretty(data) {
            Ok(text) => Ok(CallToolResult::success(vec![Content::text(text)])),
            // A mutation may already have completed before response encoding.
            Err(_) => Ok(Self::tool_error(ToolError::classified(
                Category::Internal,
                Outcome::Unknown,
            ))),
        }
    }

    fn err(msg: &'static str, details: Option<&str>) -> ToolCallResult {
        Ok(Self::tool_error(ToolError::new(msg, details)))
    }

    fn tool_error(error: ToolError) -> CallToolResult {
        // Neither backend response bodies nor reqwest/serde diagnostics are
        // public data. They may include credentials, SQL, paths or input text.
        tracing::warn!(correlation_id=%error.diagnostic.correlation_id,
            category=?error.diagnostic.category, outcome=?error.diagnostic.outcome,
            "MCP tool failed");
        let value = serde_json::json!({
            "success": false,
            "error": error.message,
            "diagnostic": error.diagnostic,
        });
        let mut result = CallToolResult::error(vec![Content::text(value.to_string())]);
        result.structured_content = Some(value);
        result
    }

    async fn send_response(
        &self,
        rb: reqwest::RequestBuilder,
        read_only: bool,
    ) -> Result<(reqwest::Response, bool), ToolError> {
        let request = rb
            .build()
            .map_err(|_| ToolError::classified(Category::Validation, Outcome::Failed))?;
        let read = read_only
            || matches!(
                *request.method(),
                reqwest::Method::GET | reqwest::Method::HEAD
            );
        let response = self.client.execute(request).await.map_err(|error| {
            let outcome = if read || error.is_connect() {
                Outcome::Failed
            } else {
                Outcome::Unknown
            };
            ToolError::classified(Category::Unavailable, outcome)
        })?;
        let status = response.status();
        if !status.is_success() {
            let outcome = if read || matches!(status.as_u16(), 401 | 403) {
                Outcome::Failed
            } else {
                Outcome::Unknown
            };
            return Err(ToolError::classified(
                utils::mcp_error::http_category(status.as_u16()),
                outcome,
            ));
        }
        Ok((response, read))
    }

    async fn send_json<T: DeserializeOwned>(
        &self,
        rb: reqwest::RequestBuilder,
    ) -> Result<T, ToolError> {
        self.send_json_with_effects(rb, false).await
    }

    async fn send_read_json<T: DeserializeOwned>(
        &self,
        rb: reqwest::RequestBuilder,
    ) -> Result<T, ToolError> {
        self.send_json_with_effects(rb, true).await
    }

    async fn send_json_with_effects<T: DeserializeOwned>(
        &self,
        rb: reqwest::RequestBuilder,
        read_only: bool,
    ) -> Result<T, ToolError> {
        let (response, read) = self.send_response(rb, read_only).await?;
        let unavailable = || {
            ToolError::classified(
                Category::Internal,
                if read {
                    Outcome::Failed
                } else {
                    Outcome::Unknown
                },
            )
        };
        let api_response = response
            .json::<ApiResponseEnvelope<T>>()
            .await
            .map_err(|_| unavailable())?;
        if !api_response.success {
            return Err(unavailable());
        }
        api_response.data.ok_or_else(unavailable)
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, sync::Once};

    use super::McpServer;

    static RUSTLS_PROVIDER: Once = Once::new();

    pub(super) fn install_rustls_provider() {
        RUSTLS_PROVIDER.call_once(|| {
            rustls::crypto::aws_lc_rs::default_provider()
                .install_default()
                .expect("Failed to install rustls crypto provider");
        });
    }

    fn tool_names(router: rmcp::handler::server::tool::ToolRouter<McpServer>) -> BTreeSet<String> {
        let tools = router.list_all();
        let names: BTreeSet<_> = tools.iter().map(|tool| tool.name.to_string()).collect();
        assert_eq!(names.len(), tools.len(), "Tool names must be unique");
        names
    }

    #[test]
    fn global_mode_keeps_workspace_admin_and_discovery_tools() {
        let actual = tool_names(McpServer::global_mode_router());

        for migrated in [
            "read_provider_usage",
            "start_dev_server",
            "stop_dev_server",
            "get_dev_server_status",
            "list_workspaces",
            "delete_workspace",
            "start_workspace",
            "run_session_prompt",
        ] {
            assert!(!actual.contains(migrated));
        }
        assert!(!actual.contains("get_operation"));
        assert!(!actual.contains("output_markdown"));
    }
}

#[cfg(test)]
mod stdio_tests;
