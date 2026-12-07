use std::collections::HashMap;

use sqlx::{FromRow, QueryBuilder, Sqlite, SqlitePool};
use uuid::Uuid;

#[derive(Debug, Default, PartialEq, Eq, FromRow)]
pub struct WorkspaceDiffStats {
    pub files_changed: Option<i64>,
    pub lines_added: Option<i64>,
    pub lines_removed: Option<i64>,
}

pub const SAMPLE_PAGE_SIZE: usize = 64;

macro_rules! eligible_attempts {
    ($select:literal) => { concat!(r#"
    WITH eligible AS (
        SELECT r.workspace_id, p.run_attempt_id, p.registry_status = 'exited' AS final_due
        FROM agent_process_registry p INDEXED BY idx_agent_process_registry_workspace_diff_pending
        CROSS JOIN agent_run_attempts a ON a.id = p.run_attempt_id
        CROSS JOIN agent_runs r ON r.id = a.agent_run_id
        CROSS JOIN workspaces w ON w.id = r.workspace_id
        WHERE p.workspace_diff_pending = 1 AND p.process_started_at IS NOT NULL
          AND w.usage = 'interactive'
          AND ((p.registry_status = 'exited' AND p.observed_exited_at IS NOT NULL)
            OR (?1 AND p.registry_status IN ('spawned', 'running', 'unreachable')
              AND a.status IN ('running', 'awaiting_input', 'awaiting_approval', 'cancelling')
              AND NOT w.worktree_deleted AND w.container_ref IS NOT NULL))
    )
"#, $select) };
}

impl WorkspaceDiffStats {
    pub async fn candidates(
        pool: &SqlitePool,
        periodic: bool,
        after: Option<Uuid>,
    ) -> Result<Vec<Uuid>, sqlx::Error> {
        sqlx::query_scalar(eligible_attempts!(
            "SELECT DISTINCT workspace_id FROM eligible WHERE (?2 IS NULL OR workspace_id > ?2)
             ORDER BY workspace_id LIMIT ?3"
        ))
        .bind(periodic)
        .bind(after)
        .bind(SAMPLE_PAGE_SIZE as i64)
        .fetch_all(pool)
        .await
    }

    /// Capture only obligations visible before starting this sample.
    pub async fn pending_sample(
        pool: &SqlitePool,
        workspace: Uuid,
        periodic: bool,
    ) -> Result<Vec<(Uuid, bool)>, sqlx::Error> {
        sqlx::query_as(eligible_attempts!(
            "SELECT run_attempt_id, final_due FROM eligible WHERE workspace_id = ?2
             ORDER BY final_due DESC, run_attempt_id LIMIT ?3"
        ))
        .bind(periodic)
        .bind(workspace)
        .bind(SAMPLE_PAGE_SIZE as i64)
        .fetch_all(pool)
        .await
    }

    pub async fn save(
        pool: &SqlitePool,
        workspace: Uuid,
        stats: Option<Self>,
        completed: &[Uuid],
    ) -> Result<(), sqlx::Error> {
        if stats.is_none() && completed.is_empty() {
            return Ok(());
        }
        let mut tx = pool.begin().await?;
        if let Some(stats) = stats {
            sqlx::query(
                "INSERT INTO workspace_diff_stats(workspace_id, files_changed, lines_added, lines_removed)
                 SELECT id, ?, ?, ? FROM workspaces WHERE id = ? AND NOT worktree_deleted
                 ON CONFLICT(workspace_id) DO UPDATE SET files_changed=excluded.files_changed,
                   lines_added=excluded.lines_added, lines_removed=excluded.lines_removed
                 WHERE (files_changed, lines_added, lines_removed) IS NOT
                   (excluded.files_changed, excluded.lines_added, excluded.lines_removed)",
            )
            .bind(stats.files_changed)
            .bind(stats.lines_added)
            .bind(stats.lines_removed)
            .bind(workspace)
            .execute(&mut *tx)
            .await?;
        }
        if !completed.is_empty() {
            let mut query = QueryBuilder::<Sqlite>::new(
                "UPDATE agent_process_registry SET workspace_diff_pending = 0
                 WHERE workspace_diff_pending = 1 AND registry_status = 'exited' AND run_attempt_id IN (",
            );
            let mut ids = query.separated(", ");
            for id in completed {
                ids.push_bind(*id);
            }
            ids.push_unseparated(")");
            query.build().execute(&mut *tx).await?;
        }
        tx.commit().await
    }

    pub async fn for_archived_status(
        pool: &SqlitePool,
        archived: bool,
    ) -> Result<HashMap<Uuid, Self>, sqlx::Error> {
        let rows = sqlx::query_as::<_, (Uuid, Option<i64>, Option<i64>, Option<i64>)>(
            "SELECT d.workspace_id, d.files_changed, d.lines_added, d.lines_removed
             FROM workspace_diff_stats d JOIN workspaces w ON w.id = d.workspace_id
             WHERE w.archived = ?",
        )
        .bind(archived)
        .fetch_all(pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, files_changed, lines_added, lines_removed)| {
                (
                    id,
                    Self {
                        files_changed,
                        lines_added,
                        lines_removed,
                    },
                )
            })
            .collect())
    }
}
