//! Resolve a graph reference in the linked consultation Workspace only.
use std::path::Path;

use anyhow::{Result, ensure};
use executors::{
    executors::provider_adapter::resolve_execution_mode,
    profile::{ExecutionMode, ExecutorConfig},
};
use sqlx::SqlitePool;
use uuid::Uuid;

pub const DIRECTORY: &str = ".lvk/local/graph-consultation";

/// Check both at admission and on dispatch (including a delayed queue or retry).
pub async fn snapshot_path(
    pool: &SqlitePool,
    workspace_id: Uuid,
    config: &ExecutorConfig,
    id: &str,
) -> Result<String> {
    ensure!(
        resolve_execution_mode(config) == ExecutionMode::Review,
        "Graph consultations require REVIEW mode"
    );
    ensure!(
        id.len() == 64
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "Invalid graph snapshot ID"
    );
    let root: Option<String> = sqlx::query_scalar(
        "SELECT w.container_ref FROM workspaces w
         JOIN local_workspace_links l ON l.workspace_id=w.id
         JOIN local_issues i ON i.id=l.issue_id AND i.project_id=l.project_id
         WHERE w.id=? AND w.workspace_kind='worktree' AND w.container_ownership='managed'
           AND w.usage='interactive' AND w.container_ref IS NOT NULL
           AND NOT w.archived AND NOT w.worktree_deleted AND NOT i.archived
           AND json_extract(i.extension_metadata,'$.graph_consultation_workspace')=?",
    )
    .bind(workspace_id)
    .bind(workspace_id.to_string())
    .fetch_optional(pool)
    .await?;
    let root = root.ok_or_else(|| anyhow::anyhow!("Invalid graph consultation Workspace"))?;
    let relative = format!("{DIRECTORY}/{id}.json");
    let file = Path::new(&root).join(&relative);
    ensure!(
        file.is_file() && file.canonicalize()? == Path::new(&root).canonicalize()?.join(&relative),
        "Graph snapshot unavailable in this Workspace"
    );
    Ok(relative)
}
