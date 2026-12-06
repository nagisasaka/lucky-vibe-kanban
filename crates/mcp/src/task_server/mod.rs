mod handler;
mod tools;

use std::path::Path;

use anyhow::Context;
use db::models::{requests::ContainerQuery, workspace::WorkspaceContext};
use rmcp::handler::server::tool::ToolRouter;
use uuid::Uuid;

pub(crate) use crate::ApiResponseEnvelope;

#[derive(Debug, Clone)]
struct McpContext {
    project_id: Option<Uuid>,
    workspace_id: Uuid,
}

#[derive(Debug, Clone)]
pub struct McpServer {
    client: reqwest::Client,
    base_url: String,
    tool_router: ToolRouter<McpServer>,
    context: Option<McpContext>,
}

impl McpServer {
    pub fn new_global(base_url: &str) -> Self {
        Self {
            client: internal_client(base_url),
            base_url: base_url.to_string(),
            tool_router: Self::global_mode_router(),
            context: None,
        }
    }

    fn url(&self, path: &str) -> String {
        format!(
            "{}/{}",
            self.base_url.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }

    pub async fn init(mut self) -> anyhow::Result<Self> {
        self.context = self.fetch_context_at_startup().await?;
        Ok(self)
    }

    async fn fetch_context_at_startup(&self) -> anyhow::Result<Option<McpContext>> {
        let current_dir = std::env::current_dir().context("Failed to resolve current directory")?;
        let canonical_path = current_dir.canonicalize().unwrap_or(current_dir);
        let normalized_path = utils::path::normalize_macos_private_alias(&canonical_path);

        let Ok(Some(ctx)) = self.try_fetch_attempt_context(&normalized_path).await else {
            return Ok(None);
        };
        let workspace_id = ctx.workspace.id;
        let project_id = self
            .fetch_remote_workspace_context(workspace_id)
            .await
            .and_then(|context| context.0);
        Ok(Some(McpContext {
            workspace_id,
            project_id,
        }))
    }

    async fn try_fetch_attempt_context(
        &self,
        path: &Path,
    ) -> anyhow::Result<Option<WorkspaceContext>> {
        let url = self.url("/api/containers/attempt-context");
        let query = ContainerQuery {
            container_ref: path.to_string_lossy().to_string(),
        };

        let response = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            self.client.get(&url).query(&query).send(),
        )
        .await
        .context("Timed out fetching /api/containers/attempt-context")?
        .context("Failed to fetch /api/containers/attempt-context")?;

        if !response.status().is_success() {
            return Ok(None);
        }

        let api_response: ApiResponseEnvelope<WorkspaceContext> = response
            .json()
            .await
            .context("Failed to parse /api/containers/attempt-context response")?;

        if !api_response.success {
            return Ok(None);
        }

        Ok(api_response.data)
    }

    async fn fetch_remote_workspace_context(
        &self,
        local_workspace_id: Uuid,
    ) -> Option<(Option<Uuid>, Option<Uuid>)> {
        let url = self.url(&format!(
            "/api/board/workspaces/by-local-id/{}",
            local_workspace_id
        ));

        let response = tokio::time::timeout(
            std::time::Duration::from_millis(2000),
            self.client.get(&url).send(),
        )
        .await
        .ok()?
        .ok()?;

        if !response.status().is_success() {
            return None;
        }

        let api_response: ApiResponseEnvelope<api_types::Workspace> = response.json().await.ok()?;

        if !api_response.success {
            return None;
        }

        let remote_ws = api_response.data?;
        Some((Some(remote_ws.project_id), remote_ws.issue_id))
    }
}

// Authenticate local stdio calls explicitly. Keep the Workspace capability
// bound to its managed endpoint even when native MCP settings select another.
fn internal_client(base_url: &str) -> reqwest::Client {
    internal_client_builder(base_url)
        .build()
        .expect("MCP HTTP client")
}

pub fn internal_client_builder(base_url: &str) -> reqwest::ClientBuilder {
    use utils::mcp_connection::{BACKEND_URL_ENV, INTERNAL_TOKEN_FILE, TOKEN_FILE_ENV};

    let mut client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
    if let Ok(target) = reqwest::Url::parse(base_url)
        && target.scheme() == "http"
        && matches!(target.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
        && target.username().is_empty()
        && target.password().is_none()
    {
        let managed = std::env::var(BACKEND_URL_ENV)
            .ok()
            .and_then(|url| reqwest::Url::parse(&url).ok());
        let mut managed_target = managed
            .as_ref()
            .is_some_and(|url| url.origin() == target.origin());
        // Match a saved "localhost" URL to the bound loopback listener, without
        // passing the credential to another address returned by DNS.
        if target.host_str() == Some("localhost")
            && std::env::var_os("LVK_INSTANCE_DIR").is_none()
            && let Some(url) = &managed
            && url.scheme() == "http"
            && url.port_or_known_default() == target.port_or_known_default()
            && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))
            && let Some(address) = url
                .socket_addrs(|| None)
                .ok()
                .and_then(|mut addresses| addresses.pop())
        {
            client = client.resolve("localhost", address);
            managed_target = true;
        }
        let token_file = if managed_target {
            std::env::var_os(TOKEN_FILE_ENV)
                .map(std::path::PathBuf::from)
                .filter(|path| path.is_absolute())
        } else if std::env::var_os("LVK_INSTANCE_DIR").is_some()
            || std::env::var_os(BACKEND_URL_ENV).is_none()
        {
            utils::instance::instance_dir_for_stdio()
                .ok()
                .map(|root| root.join("data").join(INTERNAL_TOKEN_FILE))
        } else {
            None
        };

        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(path) = token_file
            && let Ok(token) = std::fs::read_to_string(path)
            && let Ok(mut value) = reqwest::header::HeaderValue::from_str(&token)
        {
            value.set_sensitive(true);
            headers.insert("x-lvk-internal-token", value);
        }
        headers.insert(
            "x-lvk-csrf",
            reqwest::header::HeaderValue::from_static("local"),
        );
        client = client.no_proxy().default_headers(headers);
    }
    client
}
