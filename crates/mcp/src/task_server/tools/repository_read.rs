use git::repository_read::QueryRequest;
use rmcp::{
    ErrorData, handler::server::wrapper::Parameters, model::CallToolResult, tool, tool_router,
};

use super::McpServer;

#[tool_router(router = repository_read_tools_router, vis = "pub")]
impl McpServer {
    #[tool(
        description = "Use source:\"lvk\" for bundled public LVK source (no Project/repository IDs, omit target for the distribution commit). Otherwise explore an authorised Project repository at a commit ref or a live Workspace. Read accepts a line range or 1–8 ranges (up to 200 lines each, with ends clipped to EOF). Inspect per-item status and pass the content revision as expected_revision for each range. List/glob, literal/regex grep (content/files/count), fixed-head log and direct/merge_base/parent/worktree diff. For a pathless diff, use stats:\"summary\" for a budgeted total or stats:\"files\" for pageable line counts. Check stats coverage, exclusions, stop_reason and budgets. Repeat original arguments with next_cursor; it expires on server restart. Workspace reads are non-atomic. Restart on revision mismatch.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn query_repository(
        &self,
        Parameters(request): Parameters<QueryRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Err(diagnostic) = request.validate_grep() {
            return Ok(Self::tool_error(super::ToolError {
                message: diagnostic.message,
                diagnostic,
            }));
        }
        match self
            .send_read_json::<serde_json::Value>(
                self.client
                    .post(self.url("/api/repository/read"))
                    .json(&request),
            )
            .await
        {
            Ok(value) => Self::success(&value),
            Err(e) => Ok(Self::tool_error(e)),
        }
    }
}

#[cfg(test)]
mod transport_tests {
    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    #[tokio::test]
    async fn stdio_returns_safe_grep_diagnostics_without_a_backend() {
        let mcp = McpServer::new_global("http://127.0.0.1:1");
        let request = serde_json::from_value(json!({"source":"lvk","operation":{"kind":"grep",
            "query":"fixture","syntax":"literal","case_sensitive":true,"output":"count",
            "filter":{"glob":"[private-text"}}
        }))
        .unwrap();
        let result = mcp.query_repository(Parameters(request)).await.unwrap();
        let payload = result.structured_content.unwrap();
        assert_eq!(result.is_error, Some(true));
        assert_eq!(payload["diagnostic"]["category"], "validation");
        assert_eq!(
            payload["diagnostic"]["message"],
            "filter.glob has invalid glob syntax"
        );
        assert!(!payload.to_string().contains("private-text"));
    }
    #[tokio::test]
    async fn stdio_forwards_typed_arguments_and_preserves_revision_failure() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for data in [
                json!({"success":true,"data":{"source_head":"fixed","revision":"observed","complete":true,"items":[]}}),
                json!({"success":false,"data":null,"message":"Revision mismatch; restart from first page"}),
            ] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                let mut buffer = [0u8; 4096];
                let header_end = loop {
                    let n = stream.read(&mut buffer).await.unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&buffer[..n]);
                    if let Some(pos) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                let headers = std::str::from_utf8(&bytes[..header_end]).unwrap();
                assert!(headers.starts_with("POST /api/repository/read "));
                let length = headers
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap())
                    })
                    .unwrap();
                while bytes.len() < header_end + length {
                    let n = stream.read(&mut buffer).await.unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&buffer[..n]);
                }
                requests.push(
                    serde_json::from_slice::<Value>(&bytes[header_end..header_end + length])
                        .unwrap(),
                );
                let body = data.to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
            requests
        });
        let mut mcp = McpServer::new_global(&format!("http://{address}"));
        mcp.client = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(3))
            .build()
            .unwrap();
        let args = json!({"project_id":uuid::Uuid::from_u128(1),"repository_id":uuid::Uuid::from_u128(2),"target":{"mode":"commit","ref":"main"},"operation":{"kind":"grep","query":"猫","syntax":"regex","case_sensitive":false,"output":"count","filter":{"glob":"src/**"}},"limit":3});
        let request: QueryRequest = serde_json::from_value(args).unwrap();
        let ok = mcp
            .query_repository(Parameters(request.clone()))
            .await
            .unwrap();
        assert_eq!(ok.is_error, Some(false));
        let failed = mcp
            .query_repository(Parameters(request.clone()))
            .await
            .unwrap();
        assert_eq!(failed.is_error, Some(true));
        let diagnostic = failed.structured_content.unwrap();
        assert_eq!(diagnostic["diagnostic"]["outcome"], "failed");
        assert_eq!(diagnostic["diagnostic"]["recovery"], "inspect_state");
        let received = tokio::time::timeout(std::time::Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received, vec![serde_json::to_value(&request).unwrap(); 2]);
    }
}
