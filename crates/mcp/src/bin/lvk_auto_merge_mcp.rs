use mcp::task_server::McpServer;
use rmcp::{ServiceExt, transport::stdio};
use utils::mcp_connection::{BACKEND_URL_ENV, TOKEN_FILE_ENV};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    anyhow::ensure!(
        std::env::var("VK_AGENT_RUN_ID")
            .ok()
            .and_then(|s| s.parse::<uuid::Uuid>().ok())
            .is_some(),
        "Auto-merge worker Run required"
    );
    anyhow::ensure!(
        std::env::var_os(TOKEN_FILE_ENV).is_some_and(|p| std::path::Path::new(&p).is_absolute()),
        "Missing worker credential path"
    );
    let url = reqwest::Url::parse(&std::env::var(BACKEND_URL_ENV)?)?;
    anyhow::ensure!(
        url.scheme() == "http"
            && matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))
            && url.path() == "/"
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "Invalid managed worker origin"
    );
    McpServer::new_global(url.as_str())
        .init()
        .await?
        .serve(stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}
