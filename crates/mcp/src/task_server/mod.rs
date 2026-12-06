mod handler;
mod tools;

use std::path::Path;

use anyhow::Context;
use db::models::{requests::ContainerQuery, workspace::WorkspaceContext};
use rmcp::{handler::server::tool::ToolRouter, schemars};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(crate) use crate::ApiResponseEnvelope;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
pub struct McpRepoContext {
    #[schemars(description = "The unique identifier of the repository")]
    pub repo_id: Uuid,
    #[schemars(description = "The name of the repository")]
    pub repo_name: String,
    #[schemars(description = "The target branch for this repository in this workspace")]
    pub target_branch: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
pub struct McpContext {
    #[schemars(description = "The organization ID (if workspace is linked to remote)")]
    pub organization_id: Option<Uuid>,
    #[schemars(description = "The remote project ID (if workspace is linked to remote)")]
    pub project_id: Option<Uuid>,
    #[schemars(description = "The remote issue ID (if workspace is linked to a remote issue)")]
    pub issue_id: Option<Uuid>,
    pub workspace_id: Uuid,
    pub workspace_branch: String,
    #[schemars(
        description = "Repository info and target branches for each repo in this workspace"
    )]
    pub workspace_repos: Vec<McpRepoContext>,
}

#[derive(Debug, Clone)]
pub struct McpServer {
    client: reqwest::Client,
    base_url: String,
    tool_router: ToolRouter<McpServer>,
    context: Option<McpContext>,
    attachment_workspace_id: Option<Uuid>,
}

impl McpServer {
    pub fn new_global(base_url: &str) -> Self {
        Self {
            client: internal_client(base_url),
            base_url: base_url.to_string(),
            tool_router: Self::global_mode_router(),
            context: None,
            attachment_workspace_id: None,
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
        let (context, workspace_id) = self.fetch_context_at_startup().await?;

        if context.is_none() {
            self.tool_router.map.remove("get_context");
            tracing::debug!("VK context not available, get_context tool will not be registered");
        } else {
            tracing::info!("VK context loaded, get_context tool available");
        }

        self.context = context;
        self.attachment_workspace_id = workspace_id;
        Ok(self)
    }

    async fn fetch_context_at_startup(&self) -> anyhow::Result<(Option<McpContext>, Option<Uuid>)> {
        let current_dir = std::env::current_dir().context("Failed to resolve current directory")?;
        let canonical_path = current_dir.canonicalize().unwrap_or(current_dir);
        let normalized_path = utils::path::normalize_macos_private_alias(&canonical_path);

        match self.try_fetch_attempt_context(&normalized_path).await {
            Ok(Some(ctx)) => {
                // Attempt lookup also recognizes a parent of a workspace for
                // discovery. Only an actual in-Workspace cwd authorizes path input.
                let workspace_id = ctx
                    .workspace
                    .container_ref
                    .as_deref()
                    .filter(|root| {
                        Path::new(root).is_absolute() && normalized_path.starts_with(root)
                    })
                    .map(|_| ctx.workspace.id);
                Ok((
                    Some(self.build_mcp_context_from_workspace_context(&ctx).await),
                    workspace_id,
                ))
            }
            Ok(None) | Err(_) => Ok((None, None)),
        }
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

    async fn build_mcp_context_from_workspace_context(&self, ctx: &WorkspaceContext) -> McpContext {
        let workspace_repos: Vec<McpRepoContext> = ctx
            .workspace_repos
            .iter()
            .map(|rwb| McpRepoContext {
                repo_id: rwb.repo.id,
                repo_name: rwb.repo.name.clone(),
                target_branch: rwb.target_branch.clone(),
            })
            .collect();

        let workspace_id = ctx.workspace.id;
        let workspace_branch = ctx.workspace.branch.clone();
        let (project_id, issue_id, organization_id) = self
            .fetch_remote_workspace_context(workspace_id)
            .await
            .unwrap_or((None, None, None));

        McpContext {
            organization_id,
            project_id,
            issue_id,
            workspace_id,
            workspace_branch,
            workspace_repos,
        }
    }

    async fn fetch_remote_workspace_context(
        &self,
        local_workspace_id: Uuid,
    ) -> Option<(Option<Uuid>, Option<Uuid>, Option<Uuid>)> {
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
        let project_id = remote_ws.project_id;

        // Fetch the project to get organization_id
        let org_id = self.fetch_remote_organization_id(project_id).await;

        Some((Some(project_id), remote_ws.issue_id, org_id))
    }

    async fn fetch_remote_organization_id(&self, project_id: Uuid) -> Option<Uuid> {
        let url = self.url(&format!("/api/board/projects/{}", project_id));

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

        #[derive(Deserialize)]
        struct ProjectOrganization {
            organization_id: Uuid,
        }
        let api_response: ApiResponseEnvelope<ProjectOrganization> = response.json().await.ok()?;
        let project = api_response.data?;
        Some(project.organization_id)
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
