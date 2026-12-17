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

pub fn store_path(assignment: &Assignment) -> PathBuf {
    utils::path::get_vibe_kanban_temp_dir_uninitialized()
        .join("workspace-snapshots")
        .join(assignment.workspace_id.to_string())
        .join(assignment.generation.to_string())
}

pub async fn mirror_store(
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
