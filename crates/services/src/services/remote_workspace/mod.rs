//! Main-side handoff and publication. No transport is assumed here: transfer
//! files always belong to the receiving host. An authenticated command must
//! identify the same assignment and operation at admission and publication.
use std::path::PathBuf;

use db::models::workspace_assignment::Assignment;
use sqlx::SqlitePool;
use uuid::Uuid;

#[cfg(target_os = "linux")]
mod publication;
#[cfg(target_os = "linux")]
pub use publication::*;
#[cfg(target_os = "linux")]
pub mod schedule;

fn workspace_stores(workspace: Uuid) -> PathBuf {
    utils::path::get_vibe_kanban_temp_dir_uninitialized()
        .join("workspace-snapshots")
        .join(workspace.to_string())
}

pub fn store_path(assignment: &Assignment) -> PathBuf {
    workspace_stores(assignment.workspace_id).join(assignment.generation.to_string())
}

async fn remove_store(path: PathBuf) {
    if let Err(error) = tokio::fs::remove_dir_all(&path).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(path=%path.display(), %error, "Failed to remove Workspace snapshots");
    }
}

pub async fn remove_generation(assignment: &Assignment) {
    remove_store(store_path(assignment)).await;
}

/// Only after permanent deletion commits, including generations without an assignment.
pub async fn remove_workspace_stores(workspace: Uuid) {
    remove_store(workspace_stores(workspace)).await;
}

pub async fn snapshot_store(
    pool: &SqlitePool,
    workspace: Uuid,
) -> Result<Option<PathBuf>, sqlx::Error> {
    Ok(Assignment::find(pool, workspace)
        .await?
        .as_ref()
        .map(store_path))
}

#[cfg(all(test, target_os = "linux"))]
mod tests;

#[cfg(target_os = "linux")]
pub mod placement;
pub mod transport;

use anyhow::{Context, Result, ensure};
use db::models::workspace_assignment::Intent;
use transport::Target;

pub fn target(a: &Assignment) -> Target {
    Target {
        workspace_id: a.workspace_id,
        worker_id: a.worker_id,
        generation: a.generation,
        run_id: None,
        attempt_id: None,
    }
}

pub async fn active(pool: &SqlitePool, workspace: Uuid) -> Result<Assignment> {
    let a = Assignment::find(pool, workspace)
        .await?
        .context("No remote assignment")?;
    a.check(pool).await?;
    ensure!(a.pending.is_none(), "Workspace operation incomplete");
    ensure!(
        transport::online(pool, a.worker_id).await,
        "Worker disconnected"
    );
    Ok(a)
}

pub async fn remote_path(pool: &SqlitePool, workspace: Uuid) -> Result<String> {
    let a = active(pool, workspace).await?;
    let path = transport::call(
        pool,
        &target(&a),
        "path",
        serde_json::Value::Null,
        None,
        None,
    )
    .await?;
    a.check(pool).await?;
    Ok(serde_json::from_value(path)?)
}

pub async fn check_command(pool: &SqlitePool, run: Uuid) -> Result<()> {
    let row:Option<(Uuid,Option<i64>,Option<i64>)>=sqlx::query_as(
        "SELECT r.workspace_id,s.assignment_generation,a.generation FROM agent_runs r JOIN sessions s ON s.id=r.session_id
         LEFT JOIN workspace_assignments a ON a.workspace_id=r.workspace_id WHERE r.id=?"
    ).bind(run).fetch_optional(pool).await?;
    if let Some((workspace, session, generation)) = row {
        ensure!(
            session == generation,
            "Run belongs to a previous Workspace location"
        );
        if generation.is_some() {
            active(pool, workspace).await?;
        }
    }
    Ok(())
}

/// Validate a one-shot HTTPS request or an inbound Agent MCP request.
pub async fn authorize_transfer(pool: &SqlitePool, t: &Target, method: &str) -> Result<()> {
    let mut conn = pool.acquire().await?;
    let a = Assignment::find(&mut *conn, t.workspace_id)
        .await?
        .context("Unknown assignment")?;
    if let Some(Intent::Move {
        destination: Some(id),
        generation,
        ..
    }) = a.pending
        && (id, generation) == (t.worker_id, t.generation)
        && matches!(method, "incoming" | "place" | "snapshot" | "base")
        && t.attempt_id.is_none()
        && t.run_id.is_none()
    {
        return Ok(());
    }
    ensure!(
        a.worker_id == t.worker_id && a.generation == t.generation,
        "Stale Worker assignment"
    );
    ensure!(
        method != "attachments.copy" || a.pending.is_none(),
        "Workspace changing location"
    );
    match (t.run_id, t.attempt_id) {
        (Some(run), Some(attempt)) => {
            a.check_attempt(&mut conn, run, attempt, method != "mcp")
                .await?
        }
        (None, None) if method != "mcp" => a.require_current(&mut conn).await?,
        _ => anyhow::bail!("Missing or partial Attempt identity"),
    }
    Ok(())
}
