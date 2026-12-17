use std::time::Duration;

use deployment::DeploymentError;
use tokio_util::sync::CancellationToken;
use utils::assets::asset_dir;

use crate::{
    DeploymentImpl,
    routes::{
        sessions::setup_gate::{reconcile_setup_launch_gates, spawn_setup_launch_gate_watcher},
        web_push::WebPushRuntime,
    },
};

/// Call after cancellation: long-lived SSE/WebSocket connections must not keep
/// execution process cleanup waiting indefinitely. This bounds HTTP draining,
/// not the separate process cleanup. Runtime teardown closes remaining connections.
pub async fn finish_http_shutdown(handle: &mut tokio::task::JoinHandle<()>) {
    if !handle.is_finished()
        && tokio::time::timeout(Duration::from_secs(5), &mut *handle)
            .await
            .is_err()
    {
        tracing::warn!(
            "HTTP shutdown grace period elapsed; continuing with execution process cleanup"
        );
        handle.abort();
        let _ = handle.await;
    }
}

/// Retired settings are inert; old installations must still start safely.
pub fn warn_retired_preview_settings() {
    for key in [
        "PREVIEW_PROXY_PORT",
        "VK_PREVIEW_DOMAIN",
        "LVK_PREVIEW_DOMAIN",
        "VK_PREVIEW_DISABLE_NAV_SCRIPT",
    ] {
        if std::env::var_os(key).is_some_and(|value| !value.is_empty()) {
            tracing::warn!(
                "{} is retired and ignored; use an external browser or SSH tunnel. LVK_PREVIEW_ROUTES remains supported",
                key
            );
        }
    }
}

/// Initialize access and Web Push on the deployment’s migrated database.
pub async fn deployment_with_web_push(
    shutdown: CancellationToken,
    address: std::net::SocketAddr,
) -> Result<(DeploymentImpl, server_access::Access, WebPushRuntime), DeploymentError> {
    let (deployment, (access, push)) =
        DeploymentImpl::new_with_startup(shutdown.clone(), Some(address), |pool| async move {
            let data_dir = asset_dir();
            let access = server_access::Access::from_env(pool.clone(), data_dir.clone())
                .map_err(DeploymentError::Other)?;
            let push = WebPushRuntime::start(pool, access.clone(), data_dir, shutdown).await;
            Ok((access, push))
        })
        .await?;
    Ok((deployment, access, push))
}

/// The deployment registers Attempt observers before setup gate recovery.
pub async fn reconcile_agent_runs(deployment: &DeploymentImpl) -> Result<(), DeploymentError> {
    spawn_setup_launch_gate_watcher(deployment.clone());
    let setup_gate_count = reconcile_setup_launch_gates(deployment)
        .await
        .map_err(|err| DeploymentError::Other(anyhow::anyhow!(err.to_string())))?;
    tracing::info!(setup_gate_count, "Reconciled durable setup launch gates");
    crate::routes::openwiki::confirm_startup(deployment)
        .await
        .map_err(DeploymentError::Other)?;
    Ok(())
}
