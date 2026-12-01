use std::sync::Arc;

use api_types::issue_attachments_mcp::{
    GET_DESCRIPTION, Get, LIST_DESCRIPTION, List, STDIO_UPLOAD_DESCRIPTION, STDIO_WORKSPACE_HEADER,
    StdioUpload, host_file_schema,
};
use rmcp::{
    handler::server::{tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, Meta, ToolAnnotations},
    tool, tool_router,
};
use serde_json::json;
use uuid::Uuid;

use super::{McpServer, ToolCallResult};

#[tool_router(router=attachment_routes)]
impl McpServer {
    #[tool]
    async fn upload_issue_attachment(
        &self,
        Parameters(mut args): Parameters<StdioUpload>,
    ) -> ToolCallResult {
        let mut request = self
            .client
            .post(self.url("/api/mcp-stdio/attachments/upload_issue_attachment"));
        if args.path.is_some() {
            let Some(workspace) = self.attachment_workspace_id else {
                return Self::err("path requires an active stdio Workspace context", None);
            };
            request = request.header(STDIO_WORKSPACE_HEADER, workspace.to_string());
        } else {
            args.project_id = args
                .project_id
                .or(self.context.as_ref().and_then(|c| c.project_id));
        }
        match self.send_json::<CallToolResult>(request.json(&args)).await {
            Ok(result) => Ok(result),
            Err(error) => Ok(Self::tool_error(error)),
        }
    }

    #[tool]
    async fn list_issue_attachments(
        &self,
        Parameters(mut args): Parameters<List<Option<Uuid>>>,
    ) -> ToolCallResult {
        args.project_id = args
            .project_id
            .or(self.context.as_ref().and_then(|c| c.project_id));
        let request = self
            .client
            .post(self.url("/api/mcp-stdio/attachments/list_issue_attachments"));
        match self
            .send_read_json::<CallToolResult>(request.json(&args))
            .await
        {
            Ok(result) => Ok(result),
            Err(error) => Ok(Self::tool_error(error)),
        }
    }

    #[tool]
    async fn get_issue_attachment(
        &self,
        Parameters(mut args): Parameters<Get<Option<Uuid>>>,
    ) -> ToolCallResult {
        args.project_id = args
            .project_id
            .or(self.context.as_ref().and_then(|c| c.project_id));
        let request = self
            .client
            .post(self.url("/api/mcp-stdio/attachments/get_issue_attachment"));
        match self
            .send_read_json::<CallToolResult>(request.json(&args))
            .await
        {
            Ok(result) => Ok(result),
            Err(error) => Ok(Self::tool_error(error)),
        }
    }
}

impl McpServer {
    pub(super) fn attachment_tools_router() -> ToolRouter<Self> {
        let mut router = Self::attachment_routes();
        for (name, description) in [
            ("upload_issue_attachment", STDIO_UPLOAD_DESCRIPTION),
            ("list_issue_attachments", LIST_DESCRIPTION),
            ("get_issue_attachment", GET_DESCRIPTION),
        ] {
            let tool = &mut router.map.get_mut(name).expect("attachment tool").attr;
            tool.description = Some(description.into());
            if name == "upload_issue_attachment" {
                Arc::make_mut(&mut tool.input_schema)
                    .get_mut("properties")
                    .expect("upload schema properties")["file"] = host_file_schema();
                tool.meta = Some(Meta(
                    json!({"openai/fileParams":["file"]})
                        .as_object()
                        .unwrap()
                        .clone(),
                ));
                tool.annotations = Some(
                    ToolAnnotations::new()
                        .read_only(false)
                        .destructive(false)
                        .idempotent(true)
                        .open_world(true),
                );
            } else {
                tool.annotations = Some(
                    ToolAnnotations::new()
                        .read_only(true)
                        .destructive(false)
                        .idempotent(true)
                        .open_world(false),
                );
            }
        }
        router
    }
}
