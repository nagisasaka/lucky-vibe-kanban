//! Native stdio to the authenticated, stateless MCP endpoint. No tool schema lives here.
use anyhow::{Context, Result, bail, ensure};
use futures::StreamExt;
use reqwest::{Client, StatusCode, Url, header};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncWriteExt, stdout},
    task::JoinSet,
};
use tokio_util::codec::{FramedRead, LinesCodec};
use utils::mcp_connection::{BACKEND_URL_ENV, STDIO_RESPONSE_LIMIT, TOKEN_FILE_ENV};

#[derive(Clone)]
struct Connection {
    url: Url,
    client: Client,
    context: header::HeaderMap,
    #[cfg(target_os = "linux")]
    _socket_dir: Option<std::sync::Arc<std::fs::File>>,
}

impl Connection {
    fn managed() -> Result<Self> {
        let url =
            Url::parse(&std::env::var(BACKEND_URL_ENV).context("Missing managed LVK endpoint")?)?;
        if let Some(path) = std::env::var_os("LVK_MCP_MEMBER_BEARER_FILE") {
            ensure!(
                std::env::var_os(TOKEN_FILE_ENV).is_none()
                    && std::path::Path::new(&path).is_absolute(),
                "Specify only the member credential file for operator stdio"
            );
            ensure!(
                (url.scheme() == "https"
                    || url.scheme() == "http"
                        && matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost")))
                    && url.host().is_some()
                    && url.path() == "/"
                    && url.query().is_none()
                    && url.fragment().is_none()
                    && url.username().is_empty()
                    && url.password().is_none(),
                "Invalid operator LVK origin"
            );
            let token =
                std::fs::read_to_string(path).context("Cannot read LVK member credential")?;
            ensure!(!token.trim().is_empty(), "Empty LVK member credential");
            let mut value = header::HeaderValue::from_str(&format!("Bearer {}", token.trim()))
                .context("Invalid LVK member credential")?;
            value.set_sensitive(true);
            let mut context = header::HeaderMap::new();
            context.insert(header::AUTHORIZATION, value);
            return Ok(Self {
                url: url.join("/mcp/stdio")?,
                #[cfg(target_os = "linux")]
                _socket_dir: None,
                context,
                client: Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .retry(reqwest::retry::never())
                    .build()?,
            });
        }
        let token_file = std::env::var_os(TOKEN_FILE_ENV)
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_absolute())
            .context("Missing managed LVK credential path")?;
        let mut url = url;
        #[cfg(target_os = "linux")]
        let mut socket_dir = None;
        let mut client = mcp::task_server::internal_client_builder(url.as_str());
        #[cfg(target_os = "linux")]
        if url.as_str() == "unix://localhost/" {
            use std::os::fd::AsRawFd;

            let dir = std::sync::Arc::new(std::fs::File::open(
                token_file
                    .parent()
                    .context("Missing Worker IPC directory")?,
            )?);
            let socket =
                std::path::PathBuf::from(format!("/proc/self/fd/{}/stdio.sock", dir.as_raw_fd()));
            let mut token = header::HeaderValue::from_bytes(&std::fs::read(&token_file)?)?;
            token.set_sensitive(true);
            let mut headers = header::HeaderMap::new();
            headers.insert("x-lvk-internal-token", token);
            client = client
                .unix_socket(socket)
                .no_proxy()
                .default_headers(headers);
            socket_dir = Some(dir);
            url = Url::parse("http://127.0.0.1/")?;
        }
        ensure!(
            url.scheme() == "http"
                && matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none()
                && url.username().is_empty()
                && url.password().is_none(),
            "Invalid managed loopback origin"
        );
        let client = client.retry(reqwest::retry::never()).build()?;
        let mut context = header::HeaderMap::new();
        for (variable, key) in [
            ("VK_WORKSPACE_ID", "x-lvk-workspace"),
            ("VK_AGENT_RUN_ID", "x-lvk-run"),
            ("VK_RUN_ATTEMPT_ID", "x-lvk-attempt"),
        ] {
            if let Ok(value) = std::env::var(variable) {
                let id = value
                    .parse::<uuid::Uuid>()
                    .context("Invalid launch context")?;
                context.insert(key, id.to_string().parse()?);
            }
        }
        ensure!(
            context.is_empty() || context.len() == 3,
            "Incomplete launch context"
        );
        // The former stdio file adapter only admitted path input from a cwd inside
        // its Workspace. Preserve that condition without inspecting tool messages.
        if let Ok(path) = std::env::current_dir().and_then(|cwd| cwd.canonicalize())
            && let Ok(url) =
                reqwest::Url::from_directory_path(utils::path::normalize_macos_private_alias(&path))
            && let Ok(value) = header::HeaderValue::from_str(url.as_str())
        {
            context.insert("x-lvk-stdio-cwd", value);
        }
        Ok(Self {
            url: url.join("/api/mcp/native")?,
            #[cfg(target_os = "linux")]
            _socket_dir: socket_dir,
            client,
            context,
        })
    }

    async fn post(&self, message: &Value, version: Option<&str>) -> Result<Option<Value>> {
        let mut request = self
            .client
            .post(self.url.clone())
            .headers(self.context.clone())
            .header(header::ACCEPT, "application/json, text/event-stream")
            .json(message);
        if let Some(version) = version {
            request = request.header("mcp-protocol-version", version);
        }
        let mut response = request
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("LVK MCP connection failed"))?;
        let status = response.status();
        let expects_reply = message.get("method").is_some() && message.get("id").is_some();
        if !expects_reply {
            ensure!(
                status == StatusCode::ACCEPTED && response.chunk().await?.is_none(),
                "Unexpected LVK MCP notification response ({status})"
            );
            return Ok(None);
        }
        let json = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            == Some("application/json");
        ensure!(
            json && (status == StatusCode::OK || status == StatusCode::BAD_REQUEST),
            "LVK MCP request failed (HTTP {status})"
        );
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .context("Incomplete LVK MCP response")?
        {
            ensure!(
                body.len() + chunk.len() <= STDIO_RESPONSE_LIMIT,
                "LVK MCP response exceeds transport budget"
            );
            body.extend_from_slice(&chunk);
        }
        let reply: Value = serde_json::from_slice(&body).context("Invalid LVK MCP response")?;
        ensure!(
            reply["jsonrpc"] == "2.0"
                && reply.get("id") == message.get("id")
                && (reply.get("result").is_some() ^ reply.get("error").is_some())
                && (status.is_success() || reply.get("error").is_some()),
            "Mismatched LVK MCP response"
        );
        Ok(Some(reply))
    }
}

async fn exchange(
    connection: Connection,
    message: Value,
    version: Option<String>,
) -> Option<Value> {
    match connection.post(&message, version.as_deref()).await {
        Ok(reply) => reply,
        Err(e) => {
            eprintln!("lvk-mcp: {e}");
            message.get("method")?;
            message.get("id").map(|id| {
                let outcome = if message["method"] == "tools/call" { utils::mcp_error::Outcome::Unknown } else { utils::mcp_error::Outcome::Failed };
                let diagnostic = utils::mcp_error::Diagnostic::new(utils::mcp_error::Category::Unavailable, outcome);
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":e.to_string(),
                    "data":{"error":diagnostic,"request_id":message.pointer("/params/arguments/request_id")}}})
            })
        }
    }
}

async fn write_reply(reply: Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(&reply)?;
    bytes.push(b'\n');
    let mut out = stdout();
    out.write_all(&bytes).await?;
    out.flush().await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    ensure!(std::env::args_os().len() == 1, "lvk-mcp takes no arguments");
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let connection = Connection::managed()?;
    let mut input = FramedRead::new(
        tokio::io::stdin(),
        LinesCodec::new_with_max_length(4 * 1024 * 1024),
    );
    let mut calls = JoinSet::new();
    let mut version = None;
    loop {
        tokio::select! {
            line = input.next(), if calls.len() < 32 => {
                let Some(line) = line else { break };
                let message: Value = match serde_json::from_str(&line?) {
                    Ok(value) => value,
                    Err(_) => {
                        write_reply(json!({"jsonrpc":"2.0","id":null,
                            "error":{"code":-32700,"message":"Invalid JSON"}})).await?;
                        continue;
                    }
                };
                if message["method"] == "initialize" {
                    let Some(reply) = exchange(connection.clone(), message, None).await else {
                        bail!("Missing initialize response");
                    };
                    version = reply.pointer("/result/protocolVersion")
                        .and_then(Value::as_str).map(str::to_owned);
                    write_reply(reply).await?;
                    ensure!(version.is_some(), "LVK MCP initialization failed");
                } else if version.is_some() {
                    calls.spawn(exchange(connection.clone(), message, version.clone()));
                } else if let Some(id) = message.get("id") {
                    write_reply(json!({"jsonrpc":"2.0","id":id,
                        "error":{"code":-32600,"message":"Initialize LVK MCP first"}})).await?;
                }
            }
            Some(result) = calls.join_next(), if !calls.is_empty() => {
                if let Some(reply) = result? {
                    write_reply(reply).await?;
                }
            }
        }
    }
    Ok(())
}
