//! On-demand Project shared storage operations; no resource-monitor polling.
use axum::{
    Json,
    extract::{Path, State},
};
use deployment::Deployment;
use utils::{
    response::ApiResponse,
    shared_storage::{SharedStorageKind, SharedStorageUsage},
};
use uuid::Uuid;

use crate::{DeploymentImpl, error::ApiError};

// Bound recursive IO and serialize manual deletions against our own measurements.
static IO_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// This is a point-in-time check, not a lock against later launches or external tools.
// The settings UI asks the user to stop all consumers before confirming deletion.
async fn project_busy(pool: &sqlx::SqlitePool, project_id: Uuid) -> Result<bool, ApiError> {
    let busy = sqlx::query_scalar::<_, bool>(r#"
        WITH associations AS (
            SELECT workspace_id, project_id FROM local_workspace_links
            UNION SELECT workspace_id, project_id FROM integration_runs
        ), project_workspaces AS (
            SELECT workspace_id, project_id FROM associations
            GROUP BY workspace_id HAVING COUNT(*) = 1
        )
        SELECT EXISTS (
            SELECT 1 FROM project_workspaces wr
            JOIN agent_runs ar ON ar.workspace_id = wr.workspace_id
            LEFT JOIN agent_run_state state ON state.agent_run_id = ar.id
            WHERE wr.project_id = ? AND (
                state.agent_run_id IS NULL OR state.status IN ('pending','starting','running','awaiting_input','awaiting_approval','cancelling')
                OR EXISTS (SELECT 1 FROM agent_run_attempts a
                    JOIN agent_process_registry p ON p.run_attempt_id = a.id
                    WHERE a.agent_run_id = ar.id AND p.registry_status IN ('reserved','spawned','running','unreachable'))
            )
        ) OR EXISTS (
            SELECT 1 FROM project_workspaces wr
            JOIN sessions s ON s.workspace_id = wr.workspace_id
            JOIN execution_processes ep ON ep.session_id = s.id
            WHERE wr.project_id = ? AND ep.status = 'running'
        )
    "#).bind(project_id).bind(project_id).fetch_one(pool).await?;
    if busy {
        return Ok(true);
    }
    // Include maintenance preparation before any AgentRun exists, using only
    // its explicit Project association (never repository registration).
    let owners: Vec<Uuid> = sqlx::query_scalar(
        "WITH associations AS (
            SELECT workspace_id, project_id FROM local_workspace_links
            UNION SELECT workspace_id, project_id FROM integration_runs
        ), project_workspaces AS (
            SELECT workspace_id, project_id FROM associations
            GROUP BY workspace_id HAVING COUNT(*) = 1
        )
        SELECT w.id FROM workspaces w
         JOIN project_workspaces l ON l.workspace_id=w.id
         WHERE json_extract(w.execution_owner,'$.kind') = 'openwiki_sync'
           AND l.project_id=?",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?;
    for workspace_id in owners {
        if super::openwiki::preparation::is_active(workspace_id)
            || !services::services::workspace_usage::cleanup_allowed(pool, workspace_id)
                .await
                .map_err(|error| ApiError::Io(std::io::Error::other(error.to_string())))?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn require_project(pool: &sqlx::SqlitePool, project_id: Uuid) -> Result<(), ApiError> {
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id=?)")
        .bind(project_id)
        .fetch_one(pool)
        .await?;
    if !exists {
        return Err(ApiError::BadRequest("Project not found".into()));
    }
    Ok(())
}

pub async fn get(
    State(d): State<DeploymentImpl>,
    Path(project_id): Path<Uuid>,
) -> Result<Json<ApiResponse<SharedStorageUsage>>, ApiError> {
    require_project(&d.db().pool, project_id).await?;
    let root = utils::path::project_shared_resources_dir(project_id);
    let guard = IO_LOCK.lock().await;
    let usage = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        utils::shared_storage::usage(&root)
    })
    .await
    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    Ok(Json(ApiResponse::success(usage)))
}

pub async fn clear(
    State(d): State<DeploymentImpl>,
    Path((project_id, kind)): Path<(Uuid, SharedStorageKind)>,
) -> Result<Json<ApiResponse<SharedStorageUsage>>, ApiError> {
    require_project(&d.db().pool, project_id).await?;
    let guard = IO_LOCK.lock().await;
    if project_busy(&d.db().pool, project_id).await? {
        return Err(ApiError::Conflict("Project has active or unsettled Runs / processes / Wiki maintenance. Finish them before clearing shared data.".into()));
    }
    let root = utils::path::project_shared_resources_dir(project_id);
    let usage = tokio::task::spawn_blocking(move || {
        let _guard = guard;
        utils::shared_storage::clear(&root, kind)?;
        Ok::<_, std::io::Error>(utils::shared_storage::usage(&root))
    })
    .await
    .map_err(|e| ApiError::BadRequest(e.to_string()))??;
    Ok(Json(ApiResponse::success(usage)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shared_storage_busy_checks_all_workspaces_and_unsettled_processes() {
        let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        // Minimal isolated schema for the activity query: no live LVK DB is opened.
        sqlx::raw_sql(
            "CREATE TABLE local_workspace_links (workspace_id BLOB, project_id BLOB);
            CREATE TABLE workspaces (id BLOB, execution_owner TEXT);
            CREATE TABLE integration_runs (workspace_id BLOB, project_id BLOB);
            CREATE TABLE agent_runs (id BLOB, workspace_id BLOB);
            CREATE TABLE agent_run_state (agent_run_id BLOB, status TEXT);
            CREATE TABLE agent_run_attempts (id BLOB, agent_run_id BLOB);
            CREATE TABLE agent_process_registry (run_attempt_id BLOB, registry_status TEXT);
            CREATE TABLE sessions (id BLOB, workspace_id BLOB);
            CREATE TABLE execution_processes (session_id BLOB, status TEXT);",
        )
        .execute(&pool)
        .await
        .unwrap();
        let project = Uuid::new_v4();
        let other = Uuid::new_v4();
        let workspace = Uuid::new_v4();
        let run = Uuid::new_v4();
        sqlx::query("INSERT INTO local_workspace_links VALUES (?, ?)")
            .bind(workspace)
            .bind(project)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO agent_runs VALUES (?, ?)")
            .bind(run)
            .bind(workspace)
            .execute(&pool)
            .await
            .unwrap();
        for status in [
            "pending",
            "starting",
            "running",
            "awaiting_input",
            "awaiting_approval",
            "cancelling",
            "succeeded",
        ] {
            sqlx::query("DELETE FROM agent_run_state")
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("INSERT INTO agent_run_state VALUES (?, ?)")
                .bind(run)
                .bind(status)
                .execute(&pool)
                .await
                .unwrap();
            assert_eq!(
                project_busy(&pool, project).await.unwrap(),
                status != "succeeded"
            );
            assert!(!project_busy(&pool, other).await.unwrap());
        }
        sqlx::query("INSERT INTO agent_run_attempts VALUES (?, ?)")
            .bind(run)
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO agent_process_registry VALUES (?, 'unreachable')")
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        assert!(project_busy(&pool, project).await.unwrap());
        sqlx::query("UPDATE agent_process_registry SET registry_status='released'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(!project_busy(&pool, project).await.unwrap());
        sqlx::query("INSERT INTO sessions VALUES (?, ?)")
            .bind(run)
            .bind(workspace)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO execution_processes VALUES (?, 'running')")
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        assert!(project_busy(&pool, project).await.unwrap());
        // An unassociated Workspace must not be assigned a Project by inference.
        sqlx::query("DELETE FROM local_workspace_links WHERE workspace_id=?")
            .bind(workspace)
            .execute(&pool)
            .await
            .unwrap();
        assert!(!project_busy(&pool, project).await.unwrap());
        assert!(!project_busy(&pool, other).await.unwrap());
        sqlx::query("INSERT INTO integration_runs VALUES (?, ?)")
            .bind(workspace)
            .bind(project)
            .execute(&pool)
            .await
            .unwrap();
        assert!(project_busy(&pool, project).await.unwrap());
        assert!(!project_busy(&pool, other).await.unwrap());
        // Conflicting explicit contexts are unresolved, just as shared_project_id is.
        sqlx::query("INSERT INTO local_workspace_links VALUES (?, ?)")
            .bind(workspace)
            .bind(other)
            .execute(&pool)
            .await
            .unwrap();
        assert!(!project_busy(&pool, project).await.unwrap());
        assert!(!project_busy(&pool, other).await.unwrap());
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "shared_storage_http_tests.rs"]
mod http_tests;
