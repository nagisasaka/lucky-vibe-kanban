//! Main's durable authority for remote workspaces. The caller holds the
//! workspace lifecycle guard across changes to Git and the corresponding
//! database transitions. Never keep a write transaction open across a transfer.
use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Error, SqliteConnection, SqliteExecutor, SqlitePool, types::Json};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Intent {
    Place {
        request: Uuid,
    },
    Archive {
        request: Uuid,
    },
    #[serde(rename = "relocation_placement")]
    Move {
        request: Uuid,
        destination: Option<Uuid>,
        generation: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Assignment {
    pub workspace_id: Uuid,
    pub worker_id: Uuid,
    pub generation: i64,
    #[sqlx(json(nullable))]
    pub pending: Option<Intent>,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub revoked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Collection {
    pub request_id: Uuid,
    #[sqlx(json)]
    pub heads: BTreeMap<Uuid, String>,
    pub completed_at: DateTime<Utc>,
}

fn require(valid: bool, message: &str) -> Result<(), Error> {
    if !valid {
        return Err(Error::Protocol(message.into()));
    }
    Ok(())
}

impl Assignment {
    pub async fn find<'e>(
        db: impl SqliteExecutor<'e>,
        workspace: Uuid,
    ) -> Result<Option<Self>, Error> {
        sqlx::query_as("SELECT * FROM workspace_assignments WHERE workspace_id=?")
            .bind(workspace)
            .fetch_optional(db)
            .await
    }

    /// An archived assignment still identifies the generation for formal review.
    pub async fn is_remote<'e>(
        db: impl SqliteExecutor<'e>,
        workspace: Uuid,
    ) -> Result<bool, Error> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM workspace_assignments WHERE workspace_id=?)",
        )
        .bind(workspace)
        .fetch_one(db)
        .await
    }

    /// Reserve before sending placement files. Reconnection to
    /// an existing assignment reads its pending intent instead of creating one.
    pub async fn assign(
        pool: impl SqliteExecutor<'_>,
        workspace: Uuid,
        worker: Uuid,
        request: Uuid,
    ) -> Result<Self, Error> {
        sqlx::query_as(
            "INSERT INTO workspace_assignments(workspace_id,worker_id,generation,pending)
             SELECT id,?,(abs(random() % 4503599627370495)+1),? FROM workspaces WHERE id=? AND archived=0 AND worktree_deleted=0
                 AND workspace_kind='worktree' AND container_ownership='managed' AND usage='interactive'
             RETURNING *",
        )
        .bind(worker)
        .bind(Json(Intent::Place { request }))
        .bind(workspace)
        .fetch_one(pool)
        .await
    }

    pub async fn has_outstanding_run(&self, conn: &mut SqliteConnection) -> Result<bool, Error> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agent_runs r JOIN agent_run_attempts a ON a.agent_run_id=r.id
             WHERE r.workspace_id=? AND a.assignment_generation=? AND
             (a.remote_terminal IS NOT NULL OR a.collecting OR r.status NOT IN ('succeeded','failed','cancelled','crashed','audit_failed')
             OR a.status NOT IN ('succeeded','failed','cancelled','crashed','audit_failed')))"
        ).bind(self.workspace_id).bind(self.generation).fetch_one(conn).await
    }

    async fn settled(&self, conn: &mut SqliteConnection) -> Result<(), Error> {
        require(
            !self.has_outstanding_run(conn).await?,
            "Workspace has an outstanding Run or collection",
        )
    }

    pub async fn latest(&self, conn: &mut SqliteConnection) -> Result<Option<Uuid>, Error> {
        sqlx::query_scalar("SELECT a.id FROM agent_run_attempts a JOIN agent_runs r ON r.id=a.agent_run_id
          WHERE r.workspace_id=? AND a.assignment_generation=? AND a.worker_id=? ORDER BY a.rowid DESC LIMIT 1")
          .bind(self.workspace_id).bind(self.generation).bind(self.worker_id).fetch_optional(conn).await
    }

    pub async fn uncollected(&self, conn: &mut SqliteConnection) -> Result<bool, Error> {
        let Some(id) = self.latest(conn).await? else {
            return Ok(false);
        };
        sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM workspace_collections WHERE workspace_id=? AND generation=? AND request_id=?)")
        .bind(self.workspace_id).bind(self.generation).bind(id).fetch_one(conn).await
    }

    pub async fn check_next_run(&self, conn: &mut SqliteConnection) -> Result<(), Error> {
        self.require_current(conn).await?;
        require(self.pending.is_none(), "Workspace operation incomplete")?;
        self.settled(conn).await
    }

    pub async fn check_attempt(
        &self,
        conn: &mut SqliteConnection,
        run: Uuid,
        attempt: Uuid,
        collecting: bool,
    ) -> Result<(), Error> {
        self.require_current(conn).await?;
        let matches:bool=sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agent_runs r JOIN agent_run_attempts a ON a.agent_run_id=r.id
            WHERE r.workspace_id=? AND r.id=? AND a.id=? AND a.worker_id=? AND a.assignment_generation=?
            AND a.collecting=? AND (? OR (a.remote_terminal IS NULL
                 AND a.status NOT IN ('succeeded','failed','cancelled','crashed','audit_failed')))
            AND NOT EXISTS (SELECT 1 FROM agent_run_attempts newer WHERE newer.agent_run_id=r.id AND newer.attempt_number>a.attempt_number))"
        ).bind(self.workspace_id).bind(run).bind(attempt).bind(self.worker_id).bind(self.generation).bind(collecting).bind(collecting).fetch_one(&mut *conn).await?;
        require(
            self.pending.is_none() && matches && self.latest(conn).await? == Some(attempt),
            "Wrong Run/Attempt or execution state",
        )
    }

    async fn current(&self, conn: &mut SqliteConnection, active: bool) -> Result<Self, Error> {
        // An archived assignment still identifies the receipt for offline review,
        // but can no longer authorize a new command.
        let current: Self = sqlx::query_as(
            "SELECT a.* FROM workspace_assignments a JOIN workspaces w ON w.id=a.workspace_id
             WHERE w.id=? AND ((NOT ? AND (w.archived OR NOT a.revoked)) OR (w.archived=0 AND w.worktree_deleted=0 AND NOT a.revoked))",
        )
        .bind(self.workspace_id)
        .bind(active)
        .fetch_one(&mut *conn)
        .await?;
        require(
            (!current.revoked || !active)
                && self.worker_id == current.worker_id
                && self.generation == current.generation,
            "Stale Workspace assignment",
        )?;
        Ok(current)
    }

    pub async fn require_current(&self, conn: &mut SqliteConnection) -> Result<(), Error> {
        require(
            self.current(conn, true).await?.pending == self.pending,
            "Stale Workspace operation",
        )
    }

    pub async fn check(&self, pool: &SqlitePool) -> Result<(), Error> {
        self.require_current(&mut *pool.acquire().await?).await
    }

    pub async fn begin(&self, pool: &SqlitePool, intent: Intent) -> Result<Self, Error> {
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        self.check_next_run(&mut tx).await?;
        let updated = sqlx::query_as(
            "UPDATE workspace_assignments SET pending=? WHERE workspace_id=? RETURNING *",
        )
        .bind(Json(intent))
        .bind(self.workspace_id)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(updated)
    }

    pub async fn synced(&self, pool: &SqlitePool) -> Result<(), Error> {
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        self.require_current(&mut tx).await?;
        sqlx::query(
            "UPDATE workspace_assignments SET last_synced_at=datetime('now','subsec'),
                     pending=CASE WHEN ? THEN NULL ELSE pending END WHERE workspace_id=?",
        )
        .bind(matches!(self.pending, Some(Intent::Place { .. })))
        .bind(self.workspace_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }

    pub async fn revoke(&self, pool: &SqlitePool) -> Result<(), Error> {
        let changed = sqlx::query(
            "UPDATE workspace_assignments SET revoked=1,pending=NULL
            WHERE workspace_id=? AND worker_id=? AND generation=? AND revoked=0
              AND EXISTS (SELECT 1 FROM workspaces WHERE id=workspace_id AND archived=0 AND worktree_deleted=0)",
        )
        .bind(self.workspace_id)
        .bind(self.worker_id)
        .bind(self.generation)
        .execute(pool)
        .await?;
        require(
            changed.rows_affected() == 1,
            "Workspace assignment already changed",
        )
    }

    /// Called inside the archive transaction only after checking Worker deletion.
    pub async fn finish_archive(&self, conn: &mut SqliteConnection) -> Result<(), Error> {
        require(
            matches!(self.pending, Some(Intent::Archive { .. })),
            "Archive was not requested",
        )?;
        self.require_current(conn).await?;
        sqlx::query(
            "UPDATE workspace_assignments SET pending=NULL,revoked=1 WHERE workspace_id=? AND revoked=0",
        )
        .bind(self.workspace_id)
        .execute(conn)
        .await?;
        Ok(())
    }

    async fn check_repos(
        &self,
        conn: &mut SqliteConnection,
        heads: &BTreeMap<Uuid, String>,
    ) -> Result<(), Error> {
        let repos: Vec<Uuid> =
            sqlx::query_scalar("SELECT repo_id FROM workspace_repos WHERE workspace_id=?")
                .bind(self.workspace_id)
                .fetch_all(conn)
                .await?;
        require(
            !heads.is_empty()
                && repos.len() == heads.len()
                && repos.iter().all(|repo| heads.contains_key(repo)),
            "Incomplete set of Workspace repositories",
        )
    }

    pub async fn record(
        &self,
        conn: &mut SqliteConnection,
        request: Uuid,
        heads: &BTreeMap<Uuid, String>,
    ) -> Result<(), Error> {
        self.require_current(conn).await?;
        self.check_repos(conn, heads).await?;
        sqlx::query("INSERT INTO workspace_collections(workspace_id,generation,request_id,heads) VALUES(?,?,?,?)")
            .bind(self.workspace_id).bind(self.generation).bind(request).bind(Json(heads)).execute(conn).await?;
        Ok(())
    }

    async fn collection_on(&self, conn: &mut SqliteConnection) -> Result<Collection, Error> {
        require(
            self.pending.is_none() && self.current(conn, false).await?.pending.is_none(),
            "Workspace operation incomplete",
        )?;
        self.settled(conn).await?;
        // Select the last successful Attempt before looking up its receipt.
        // A later cancellation does not replace it, and a missing receipt
        // must never fall back to an earlier successful collection.
        let result: Collection = sqlx::query_as(
            "SELECT * FROM workspace_collections
             WHERE workspace_id=?1 AND generation=?2 AND request_id=(
                 SELECT a.id FROM agent_run_attempts a JOIN agent_runs r ON r.id=a.agent_run_id
                 WHERE r.workspace_id=?1 AND a.assignment_generation=?2 AND a.worker_id=?3
                   AND a.status='succeeded' ORDER BY a.rowid DESC LIMIT 1
             ) AND NOT EXISTS(
                 SELECT 1 FROM execution_processes p JOIN sessions s ON s.id=p.session_id
                 WHERE s.workspace_id=?1 AND s.assignment_generation=?2 AND p.status='running'
             )",
        )
        .bind(self.workspace_id)
        .bind(self.generation)
        .bind(self.worker_id)
        .fetch_one(&mut *conn)
        .await?;
        self.check_repos(conn, &result.heads).await?;
        Ok(result)
    }

    pub async fn current_collection(&self, pool: &SqlitePool) -> Result<Collection, Error> {
        let mut tx = pool.begin().await?;
        let result = self.collection_on(&mut tx).await?;
        tx.commit().await?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn fixture() -> (SqlitePool, Assignment, Uuid) {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::run_migrations(&pool).await.unwrap();
        let [ws, repo, worker, req] = std::array::from_fn(|_| Uuid::new_v4());
        sqlx::query("INSERT INTO workspaces(id,branch) VALUES(?,'topic')")
            .bind(ws)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO repos(id,path,name,display_name) VALUES(?,'/fixture','repo','Repo')",
        )
        .bind(repo)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO workspace_repos(id,workspace_id,repo_id,target_branch) VALUES(?,?,?,'main')")
            .bind(Uuid::new_v4()).bind(ws).bind(repo).execute(&pool).await.unwrap();
        assert!(!Assignment::is_remote(&pool, ws).await.unwrap());
        let placing = Assignment::assign(&pool, ws, worker, req).await.unwrap();
        assert_eq!(placing.pending, Some(Intent::Place { request: req }));
        assert!(Assignment::assign(&pool, ws, worker, req).await.is_err());
        placing.synced(&pool).await.unwrap();
        assert!(placing.check(&pool).await.is_err());
        let active = Assignment::find(&pool, ws).await.unwrap().unwrap();
        assert!(active.pending.is_none() && active.last_synced_at.is_some());
        (pool, active, repo)
    }

    #[tokio::test]
    async fn archive_requires_matching_intent_and_revocation_is_not_a_local_handoff() {
        let (pool, a, _) = fixture().await;
        let mut other = a.clone();
        other.worker_id = Uuid::new_v4();
        assert!(other.check(&pool).await.is_err());
        let mut conn = pool.acquire().await.unwrap();
        assert!(a.finish_archive(&mut conn).await.is_err());
        drop(conn);
        let archive = a
            .begin(
                &pool,
                Intent::Archive {
                    request: Uuid::new_v4(),
                },
            )
            .await
            .unwrap();
        assert!(a.synced(&pool).await.is_err());
        let mut wrong = archive.clone();
        wrong.pending = Some(Intent::Archive {
            request: Uuid::new_v4(),
        });
        assert!(wrong.check(&pool).await.is_err());
        assert!(archive.begin(&pool, wrong.pending.unwrap()).await.is_err());
        let retried = archive;
        retried.revoke(&pool).await.unwrap();
        let mut conn = pool.acquire().await.unwrap();
        assert!(retried.finish_archive(&mut conn).await.is_err());
        drop(conn);
        assert!(Assignment::is_remote(&pool, a.workspace_id).await.unwrap());
        assert!(
            Assignment::assign(&pool, a.workspace_id, a.worker_id, Uuid::new_v4())
                .await
                .is_err()
        );
        assert!(a.check(&pool).await.is_err());
        assert!(a.revoke(&pool).await.is_err());
    }

    async fn add_run(pool: &SqlitePool, a: &Assignment, status: &str) -> (Uuid, Uuid) {
        let ws = a.workspace_id;
        let [session, run, turn, attempt] = std::array::from_fn(|_| Uuid::new_v4());
        sqlx::query("INSERT INTO sessions(id,workspace_id) VALUES(?,?)")
            .bind(session)
            .bind(ws)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,
            schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,status,request_envelope)
            VALUES(?,?,?,?,?,?,1,1,'CODEX:default','codex','shared_workspace','/fixture',?,'{}')")
            .bind(run).bind(session).bind(ws).bind(Uuid::new_v4()).bind(run.to_string()).bind(Uuid::new_v4()).bind(status)
            .execute(pool).await.unwrap();
        sqlx::query(
            "INSERT INTO agent_turns(id,agent_run_id,request_id,intent) VALUES(?,?,?,'initial')",
        )
        .bind(turn)
        .bind(run)
        .bind(Uuid::new_v4())
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,attempt_number,
                  mode,transport,schema_version,payload_version,capability_snapshot,request_envelope,status,worker_id,assignment_generation)
                  VALUES(?,?,?,?,?,1,'launch','stdio_rpc',1,1,'{}','{}',?,?,?)")
            .bind(attempt).bind(run).bind(turn).bind(Uuid::new_v4()).bind(attempt.to_string())
            .bind(status).bind(a.worker_id).bind(a.generation).execute(pool).await.unwrap();
        (run, attempt)
    }

    #[tokio::test]
    async fn integration_requires_the_last_successful_attempt_while_retry_requires_the_latest()
    -> Result<(), Error> {
        let (pool, a, repo) = fixture().await;
        let allowed = async || a.check_next_run(&mut *pool.acquire().await?).await;
        allowed().await?;
        add_run(&pool, &a, "cancelled").await;
        assert!(a.current_collection(&pool).await.is_err());
        let (run, attempt) = add_run(&pool, &a, "succeeded").await;
        allowed().await?;
        assert!(a.current_collection(&pool).await.is_err());
        let mut conn = pool.acquire().await?;
        assert!(
            a.check_attempt(&mut conn, run, attempt, true)
                .await
                .is_err()
        );
        sqlx::query("UPDATE agent_run_attempts SET remote_terminal='{}' WHERE id=?")
            .bind(attempt)
            .execute(&mut *conn)
            .await?;
        assert!(
            a.check_attempt(&mut conn, run, attempt, true)
                .await
                .is_err()
        );
        sqlx::query("UPDATE agent_run_attempts SET collecting=1 WHERE id=?")
            .bind(attempt)
            .execute(&mut *conn)
            .await?;
        a.check_attempt(&mut conn, run, attempt, true).await?;
        assert!(
            a.check_attempt(&mut conn, run, Uuid::new_v4(), true)
                .await
                .is_err()
        );
        assert!(a.check_next_run(&mut conn).await.is_err());
        a.record(&mut conn, attempt, &BTreeMap::from([(repo, "head".into())]))
            .await?;
        sqlx::query("UPDATE agent_run_attempts SET remote_terminal=NULL,collecting=0")
            .execute(&mut *conn)
            .await?;
        drop(conn);
        allowed().await?;
        assert_eq!(a.current_collection(&pool).await?.request_id, attempt);
        for status in ["cancelled", "failed", "crashed", "audit_failed"] {
            let (_, last) = add_run(&pool, &a, status).await;
            assert_eq!(a.current_collection(&pool).await?.request_id, attempt);
            let mut conn = pool.acquire().await?;
            assert_eq!(a.latest(&mut conn).await?, Some(last));
            assert!(a.uncollected(&mut conn).await?);
        }
        let (missing_run, missing) = add_run(&pool, &a, "succeeded").await;
        allowed().await?;
        assert!(a.current_collection(&pool).await.is_err());
        add_run(&pool, &a, "cancelled").await;
        assert!(a.current_collection(&pool).await.is_err());
        // Even a late transfer with the right Attempt and Run ids is stale.
        sqlx::query("UPDATE agent_run_attempts SET collecting=1 WHERE id=?")
            .bind(missing)
            .execute(&pool)
            .await?;
        assert!(
            a.check_attempt(&mut *pool.acquire().await?, missing_run, missing, true)
                .await
                .is_err()
        );
        sqlx::query("UPDATE agent_run_attempts SET collecting=0 WHERE id=?")
            .bind(missing)
            .execute(&pool)
            .await?;
        let (_, latest) = add_run(&pool, &a, "succeeded").await;
        sqlx::query("UPDATE agent_run_attempts SET sync_error='disk full' WHERE id=?")
            .bind(latest)
            .execute(&pool)
            .await?;
        let mut conn = pool.acquire().await?;
        a.record(&mut conn, latest, &BTreeMap::from([(repo, "head".into())]))
            .await?;
        drop(conn);
        assert_eq!(a.current_collection(&pool).await?.request_id, latest);
        let script = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO execution_processes(id, session_id, run_reason, status)
            SELECT ?, session_id, 'devserver', 'running' FROM agent_runs WHERE id=?",
        )
        .bind(script)
        .bind(run)
        .execute(&pool)
        .await?;
        assert!(a.current_collection(&pool).await.is_err());
        sqlx::query("UPDATE execution_processes SET status='completed' WHERE id=?")
            .bind(script)
            .execute(&pool)
            .await?;
        add_run(&pool, &a, "cancelled").await;
        a.revoke(&pool).await?;
        sqlx::query("UPDATE workspaces SET archived=1 WHERE id=?")
            .bind(a.workspace_id)
            .execute(&pool)
            .await?;
        assert!(allowed().await.is_err());
        assert_eq!(a.current_collection(&pool).await?.request_id, latest);
        sqlx::query("DELETE FROM workspace_collections WHERE request_id=?")
            .bind(latest)
            .execute(&pool)
            .await?;
        assert!(a.current_collection(&pool).await.is_err());
        Ok(())
    }
}
