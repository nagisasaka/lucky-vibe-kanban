use rmcp::{handler::server::wrapper::Parameters, schemars, tool, tool_router};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::{Category, McpServer, Outcome, ToolCallResult, ToolError};

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Restart {
    project_id: Uuid,
    bundle: String,
}

#[tool_router(router = self_restart_tools_router, vis = "pub")]
impl McpServer {
    #[tool(
        description = "Apply an authorized backend bundle and restart the configured local developer instance. The response acknowledges launch. Verify through a normal connection after reconnecting.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn self_restart(&self, Parameters(args): Parameters<Restart>) -> ToolCallResult {
        if self
            .context
            .as_ref()
            .and_then(|c| c.project_id)
            .is_some_and(|id| id != args.project_id)
        {
            return Ok(Self::tool_error(ToolError::classified(
                Category::Permission,
                Outcome::Failed,
            )));
        }
        let request = self
            .client
            .post(self.url("/api/mcp-stdio/self-restart"))
            .json(&json!({"project_id":args.project_id,"bundle":args.bundle,"workspace_id":self.scoped_workspace_id()}));
        match self.send_json(request).await {
            Ok(result) => Ok(result),
            Err(error) => Ok(Self::tool_error(error)),
        }
    }
}
