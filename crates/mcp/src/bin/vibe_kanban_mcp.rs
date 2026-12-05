use mcp::task_server::McpServer;
use rmcp::{ServiceExt, transport::stdio};
use tracing_subscriber::{EnvFilter, prelude::*};
use utils::{
    instance::instance_dir_for_stdio, mcp_connection::BACKEND_URL_ENV, port_file::read_port_info,
};

const HOST_ENV: &str = "MCP_HOST";
const PORT_ENV: &str = "MCP_PORT";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum McpLaunchMode {
    Global,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LaunchConfig {
    mode: McpLaunchMode,
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args_os().skip(1).peekable();
    if args.peek().is_some_and(|arg| arg == "runtime-payload") {
        args.next();
        anyhow::ensure!(
            args.next().is_none(),
            "Usage: vibe-kanban-mcp runtime-payload"
        );
        println!(
            "{}",
            serde_json::json!({"component": "vibe-kanban-mcp", "protocol": 1})
        );
        return Ok(());
    }
    let args = args
        .map(|arg| {
            arg.into_string()
                .map_err(|_| anyhow::anyhow!("Invalid argument encoding"))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let launch_config = resolve_launch_config_from_iter(args.into_iter())?;

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async move {
            let version = env!("CARGO_PKG_VERSION");
            init_process_logging("vibe-kanban-mcp", version);

            let base_url = resolve_base_url("vibe-kanban-mcp").await?;
            let LaunchConfig { mode } = launch_config;

            let server = match mode {
                McpLaunchMode::Global => McpServer::new_global(&base_url),
            };

            let service = server.init().await?.serve(stdio()).await.map_err(|error| {
                tracing::error!("serving error: {:?}", error);
                error
            })?;

            service.waiting().await?;
            Ok(())
        })
}

fn resolve_launch_config_from_iter<I>(mut args: I) -> anyhow::Result<LaunchConfig>
where
    I: Iterator<Item = String>,
{
    let mut mode = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--mode" => {
                anyhow::ensure!(mode.is_none(), "--mode may only be specified once");
                mode = Some(args.next().ok_or_else(|| {
                    anyhow::anyhow!("Missing value for --mode. Expected 'global'")
                })?);
                if mode
                    .as_deref()
                    .is_some_and(|value| value.trim().eq_ignore_ascii_case("orchestrator"))
                {
                    anyhow::bail!(
                        "orchestrator mode has been removed. Remove --mode orchestrator from your configuration; explicitly select --mode global if appropriate. Global does not provide the former Workspace restrictions."
                    );
                }
            }
            "-h" | "--help" => {
                anyhow::ensure!(
                    mode.is_none() && args.next().is_none(),
                    "--help must be used by itself"
                );
                println!("Usage: vibe-kanban-mcp --mode <global>");
                std::process::exit(0);
            }
            _ => {
                return Err(anyhow::anyhow!(
                    "Unknown argument '{arg}'. Usage: vibe-kanban-mcp --mode <global>"
                ));
            }
        }
    }

    let mode = match mode
        .as_deref()
        .unwrap_or("global")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "global" => McpLaunchMode::Global,
        "orchestrator" => anyhow::bail!(
            "orchestrator mode has been removed. Remove --mode orchestrator from your configuration; explicitly select --mode global if appropriate. Global does not provide the former Workspace restrictions."
        ),
        value => {
            return Err(anyhow::anyhow!(
                "Invalid MCP mode '{value}'. Expected 'global'"
            ));
        }
    };

    Ok(LaunchConfig { mode })
}

async fn resolve_base_url(log_prefix: &str) -> anyhow::Result<String> {
    if let Ok(url) = std::env::var("VIBE_BACKEND_URL") {
        tracing::info!(
            "[{}] Using backend URL from VIBE_BACKEND_URL: {}",
            log_prefix,
            url
        );
        return Ok(url);
    }

    if std::env::var_os(HOST_ENV).is_none()
        && std::env::var_os(PORT_ENV).is_none()
        && std::env::var_os("LVK_INSTANCE_DIR").is_none()
        && let Ok(url) = std::env::var(BACKEND_URL_ENV)
    {
        return Ok(url);
    }

    let host = std::env::var(HOST_ENV)
        .or_else(|_| std::env::var("HOST"))
        .unwrap_or_else(|_| "127.0.0.1".to_string());

    let port = match std::env::var(PORT_ENV)
        .or_else(|_| std::env::var("BACKEND_PORT"))
        .or_else(|_| std::env::var("PORT"))
    {
        Ok(port_str) => {
            tracing::info!("[{}] Using port from environment: {}", log_prefix, port_str);
            port_str
                .parse::<u16>()
                .map_err(|error| anyhow::anyhow!("Invalid port value '{}': {}", port_str, error))?
        }
        Err(_) => {
            let port = read_port_info(&instance_dir_for_stdio()?, "vibe-kanban")
                .await?
                .main_port;
            tracing::info!("[{}] Using port from port file: {}", log_prefix, port);
            port
        }
    };

    let url = format!("http://{}:{}", host, port);
    tracing::info!("[{}] Using backend URL: {}", log_prefix, url);
    Ok(url)
}

fn init_process_logging(log_prefix: &str, version: &str) {
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("Failed to install rustls crypto provider");

    // Keep signed URLs and inline file bytes out of rmcp protocol logs.
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_filter(EnvFilter::new("debug,rmcp=warn")),
        )
        .init();

    tracing::debug!(
        "[{}] Starting Vibe Kanban MCP server version {}...",
        log_prefix,
        version
    );
}

#[cfg(test)]
mod tests {
    use super::{McpLaunchMode, resolve_launch_config_from_iter};

    #[test]
    fn removed_orchestrator_is_an_explicit_error_and_default_is_global() {
        let error =
            resolve_launch_config_from_iter(["--mode".into(), "orchestrator".into()].into_iter())
                .unwrap_err();
        assert!(error.to_string().contains("has been removed"));
        assert_eq!(
            resolve_launch_config_from_iter(Vec::<String>::new().into_iter())
                .unwrap()
                .mode,
            McpLaunchMode::Global
        );
    }

    #[test]
    fn rejects_mixed_help_and_repeated_mode() {
        for args in [
            &["--help", "--typo"][..],
            &["--mode", "global", "--help"][..],
            &["--mode", "typo", "--mode", "global"][..],
        ] {
            assert!(resolve_launch_config_from_iter(args.iter().map(|arg| (*arg).into())).is_err());
        }
    }

    #[test]
    fn session_id_flag_is_rejected() {
        let error = resolve_launch_config_from_iter(
            [
                "--mode".to_string(),
                "global".to_string(),
                "--session-id".to_string(),
                "x".to_string(),
            ]
            .into_iter(),
        )
        .expect_err("session id flag should be rejected");

        assert!(
            error
                .to_string()
                .contains("Unknown argument '--session-id'")
        );
    }
}
