use std::{ffi::OsStr, process::ExitCode, sync::Arc};

use anyhow::{self, Error as AnyhowError};
use deployment::{Deployment, DeploymentError};
use server::{
    DeploymentImpl, routes,
    routes::sessions::setup_gate::{reconcile_setup_launch_gates, spawn_setup_launch_gate_watcher},
    startup::finish_http_shutdown,
    workflow_runtime::runner::{
        DeploymentAgentRunReconciliationBoundary, recover_stale_workflow_runs_with_boundary,
        spawn_workflow_completion_watcher,
    },
};
use services::services::{
    agent_runtime::AgentRunCommandService, container::ContainerService,
    orchestration::OrchestrationService,
};
use sqlx::Error as SqlxError;
use strip_ansi_escapes::strip;
use thiserror::Error;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::{EnvFilter, prelude::*};
use utils::{assets::asset_dir, port_file::write_port_file};

#[derive(Debug, Error)]
pub enum VibeKanbanError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Sqlx(#[from] SqlxError),
    #[error(transparent)]
    Deployment(#[from] DeploymentError),
    #[error(transparent)]
    Other(#[from] AnyhowError),
}

const USAGE: &str = "Usage: server [--help | --version | embedding-smoke | runtime-payload | setup-token | recovery-token]";

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    let command = match (first.as_deref().and_then(OsStr::to_str), args.next()) {
        (None, None) if first.is_none() => None,
        (Some("--help"), None) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        (Some("--version"), None) => {
            print!("server {}", env!("CARGO_PKG_VERSION"));
            for (name, value) in [
                ("revision", env!("LVK_BUILD_REVISION")),
                ("kind", env!("LVK_BUILD_KIND")),
                ("release_tag", env!("LVK_BUILD_RELEASE_TAG")),
                ("dirty", env!("LVK_BUILD_DIRTY")),
            ] {
                if !value.is_empty() {
                    print!(" {name}={value}");
                }
            }
            println!();
            return ExitCode::SUCCESS;
        }
        (
            Some(
                command
                @ ("embedding-smoke" | "runtime-payload" | "setup-token" | "recovery-token"),
            ),
            None,
        ) => Some(command),
        _ => {
            eprintln!("Unknown or extra argument. {USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Option<&str>) -> Result<(), VibeKanbanError> {
    match command {
        Some("embedding-smoke") => {
            server::issue_embedding::verify_packaged_model()?;
            println!("Packaged vector inference verified");
            return Ok(());
        }
        Some("runtime-payload") => {
            println!("{}", server::runtime_payload::inspect()?);
            return Ok(());
        }
        _ => {}
    }
    utils::instance::instance_dir_read_only()?;
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run_with_instance(command))
}

async fn run_with_instance(command: Option<&str>) -> Result<(), VibeKanbanError> {
    // Install rustls crypto provider before any TLS operations
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("Failed to install rustls crypto provider");

    // Operator commands do not start agents, listeners or ordinary application logs.
    if let Some(command @ ("setup-token" | "recovery-token")) = command {
        let database = db::DBService::new().await?;
        let token = server_access::issue_key(
            &database.pool,
            &asset_dir().join("access.key"),
            command == "recovery-token",
        )
        .await?;
        println!("{token}");
        return Ok(());
    }

    let log_level = std::env::var("RUST_LOG").unwrap_or_else(|_| "info".to_string());
    // rmcp debug events include complete tool arguments and binary responses.
    let filter_string = format!(
        "warn,server={level},services={level},db={level},executors={level},deployment={level},local_deployment={level},utils={level},codex_core=off,rmcp=warn",
        level = log_level
    );
    let env_filter = EnvFilter::try_new(filter_string).expect("Failed to create tracing filter");
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_filter(env_filter))
        .init();

    if std::env::var_os("DO_NOT_TRACK").is_some() {
        tracing::info!(
            "[LVK] DO_NOT_TRACK detected.\n      Don't worry. There's nothing to turn off. 🐇"
        );
    }

    // Copy old database to new location for safe downgrades
    let data = asset_dir();
    let old_db = data.join("db.sqlite");
    let new_db = data.join("db.v2.sqlite");
    if !new_db.exists() && old_db.exists() {
        tracing::info!(
            "Copying database to new location: {:?} -> {:?}",
            old_db,
            new_db
        );
        std::fs::copy(&old_db, &new_db).expect("Failed to copy database file");
        tracing::info!("Database copy complete");
    }

    let shutdown_token = CancellationToken::new();

    let port = std::env::var("BACKEND_PORT")
        .or_else(|_| std::env::var("PORT"))
        .ok()
        .and_then(|s| {
            // Remove any ANSI codes, then turn into String
            let cleaned =
                String::from_utf8(strip(s.as_bytes())).expect("UTF-8 after stripping ANSI");
            cleaned.trim().parse::<u16>().ok()
        })
        .unwrap_or_else(|| {
            tracing::info!("No PORT environment variable set, using port 0 for auto-assignment");
            0
        }); // Use 0 to find free port if no specific port provided

    server::startup::warn_retired_preview_settings();

    let host = std::env::var("HOST").unwrap_or_else(|_| "127.0.0.1".to_string());

    let main_listener = tokio::net::TcpListener::bind(format!("{host}:{port}")).await?;
    let actual_main_port = main_listener.local_addr()?.port();

    let deployment = DeploymentImpl::new_with_server_address(
        shutdown_token.clone(),
        Some(main_listener.local_addr()?),
    )
    .await?;
    // Report the engine on the server's own pool, not the host's sqlite3 CLI.
    let (sqlite_version, fts5, preupdate_hook, unlock_notify): (String, bool, bool, bool) =
        sqlx::query_as(
            "SELECT sqlite_version(), sqlite_compileoption_used('ENABLE_FTS5'),
                    sqlite_compileoption_used('ENABLE_PREUPDATE_HOOK'),
                    sqlite_compileoption_used('ENABLE_UNLOCK_NOTIFY')",
        )
        .fetch_one(&deployment.db().pool)
        .await?;
    tracing::info!(%sqlite_version, fts5, preupdate_hook, unlock_notify, "SQLite engine initialized");
    let search_pool = deployment.db().pool.clone();
    let search_shutdown = shutdown_token.clone();
    tokio::spawn(async move {
        tokio::select! {
            () = db::issue_search::backfill(search_pool) => {},
            () = search_shutdown.cancelled() => {},
        }
    });
    server::issue_embedding::start(deployment.db().pool.clone(), shutdown_token.clone());
    // Deployment construction reconciles the durable process owner before
    // returning. Replay commands only after that attachment pass completes;
    // a missing in-memory watcher is not evidence that a provider exited.
    let command_reconciliation =
        AgentRunCommandService::new(&deployment.db().pool, deployment.agent_run_port())
            .reconcile_startup()
            .await
            .map_err(|err| DeploymentError::Other(anyhow::anyhow!(err.to_string())))?;
    tracing::info!(
        recovered_inflight = command_reconciliation.recovered_inflight,
        delivered = command_reconciliation.delivered,
        failed = command_reconciliation.failed,
        "Reconciled durable direct AgentRun commands"
    );
    spawn_setup_launch_gate_watcher(deployment.clone());
    let setup_gate_count = reconcile_setup_launch_gates(&deployment)
        .await
        .map_err(|err| DeploymentError::Other(anyhow::anyhow!(err.to_string())))?;
    tracing::info!(setup_gate_count, "Reconciled durable setup launch gates");
    let orchestration = OrchestrationService::new(
        deployment.db().pool.clone(),
        Arc::new(deployment.agent_run_port().clone()),
    );
    let reconciliation = orchestration
        .reconcile_startup()
        .await
        .map_err(|err| DeploymentError::Other(anyhow::anyhow!(err.to_string())))?;
    tracing::info!(
        recovered_outbox_deliveries = reconciliation.recovered_outbox_deliveries,
        recovered_inbox_claims = reconciliation.recovered_inbox_claims,
        recovered_leases = reconciliation.recovered_leases,
        reconciled_runs = reconciliation.reconciled_runs,
        unreachable_agent_runs = reconciliation.unreachable_agent_runs,
        delivery_failures = reconciliation.delivery_failures,
        "Reconciled durable AgentRun orchestration state"
    );
    let workflow_boundary = DeploymentAgentRunReconciliationBoundary::new(deployment.clone());
    recover_stale_workflow_runs_with_boundary(&deployment.db().pool, &workflow_boundary)
        .await
        .map_err(|err| DeploymentError::Other(anyhow::anyhow!(err.to_string())))?;
    // Start product recovery only after generic startup has fenced/reconciled
    // durable commands and leases, avoiding two concurrent recovery owners.
    routes::openwiki::spawn_recovery_monitor(deployment.clone());
    routes::integrations::spawn_monitor(deployment.clone());
    spawn_workflow_completion_watcher(deployment.clone());
    deployment
        .container()
        .backfill_repo_names()
        .await
        .map_err(DeploymentError::from)?;
    // Preload global executor options cache for all executors with DEFAULT presets
    tokio::spawn(async move {
        executors::executors::utils::preload_global_executor_options_cache().await;
    });
    if let Err(e) = write_port_file(actual_main_port).await {
        tracing::warn!("Failed to write port file: {}", e);
    }
    tracing::info!("Main server on :{}", actual_main_port);

    let access = server_access::Access::from_env(deployment.db().pool.clone(), asset_dir())?;
    let app_router = routes::router(deployment.clone(), access.clone()).await;

    // Production only: open browser
    if !cfg!(debug_assertions) {
        tracing::info!("Opening browser...");
        let browser_port = actual_main_port;
        tokio::spawn(async move {
            if let Err(e) =
                utils::browser::open_browser(&format!("http://127.0.0.1:{browser_port}")).await
            {
                tracing::warn!(
                    "Failed to open browser automatically: {}. Please open http://127.0.0.1:{} manually.",
                    e,
                    browser_port
                );
            }
        });
    }

    let main_shutdown = shutdown_token.clone();

    let main_server = axum::serve(main_listener, app_router)
        .with_graceful_shutdown(async move { main_shutdown.cancelled().await });

    let mut main_handle = tokio::spawn(async move {
        if let Err(e) = main_server.await {
            tracing::error!("Main server error: {}", e);
        }
    });

    tokio::select! {
        _ = shutdown_signal() => {
            tracing::info!("Shutdown signal received");
        }
        _ = &mut main_handle => {}
    }

    shutdown_token.cancel();
    finish_http_shutdown(&mut main_handle).await;

    perform_cleanup_actions(&deployment).await;

    Ok(())
}

pub async fn shutdown_signal() {
    // Always wait for Ctrl+C
    let ctrl_c = async {
        if let Err(e) = tokio::signal::ctrl_c().await {
            tracing::error!("Failed to install Ctrl+C handler: {e}");
        }
    };

    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        // Try to install SIGTERM handler, but don't panic if it fails
        let terminate = async {
            if let Ok(mut sigterm) = signal(SignalKind::terminate()) {
                sigterm.recv().await;
            } else {
                tracing::error!("Failed to install SIGTERM handler");
                // Fallback: never resolves
                std::future::pending::<()>().await;
            }
        };

        tokio::select! {
            _ = ctrl_c => {},
            _ = terminate => {},
        }
    }

    #[cfg(not(unix))]
    {
        // Only ctrl_c is available, so just await it
        ctrl_c.await;
    }
}

pub async fn perform_cleanup_actions(deployment: &DeploymentImpl) {
    deployment
        .container()
        .kill_all_running_processes()
        .await
        .expect("Failed to cleanly kill running execution processes");
}
