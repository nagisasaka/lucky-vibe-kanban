//! Main's durable authority for remote workspaces. The caller holds the
//! workspace lifecycle guard across changes to Git and the corresponding
//! database transitions. Never keep a write transaction open across a transfer.
use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use executors::runtime::AgentRunStatus;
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
    Run {
        run: Uuid,
        attempt: Uuid,
    },
    Relocate {
        request: Uuid,
        target: Option<(Uuid, Uuid)>,
    },
}

impl Intent {
    fn collection_target(self) -> Option<(Uuid, Uuid)> {
        match self {
            Self::Run { run, attempt } => Some((run, attempt)),
            Self::Relocate { target, .. } => target,
            Self::Place { .. } | Self::Archive { .. } => unreachable!("not a collection"),
        }
    }

    pub fn id(self) -> Uuid {
        match self {
            Self::Place { request }
            | Self::Archive { request }
            | Self::Relocate { request, .. } => request,
            Self::Run { attempt, .. } => attempt,
        }
    }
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
    #[sqlx(json)]
    pub intent: Intent,
    pub run_id: Option<Uuid>,
    pub attempt_id: Option<Uuid>,
    pub tree: String,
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

    /// Also reserve revoked workspaces until the user completes recovery.
    pub async fn is_mirror<'e>(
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

    /// Start handing a prepared Main checkout to a Worker. Reconnection to
    /// an existing assignment reads its pending intent instead of creating one.
    pub async fn assign(
        pool: &SqlitePool,
        workspace: Uuid,
        worker: Uuid,
        request: Uuid,
    ) -> Result<Self, Error> {
        sqlx::query_as(
            "INSERT INTO workspace_assignments(workspace_id,worker_id,generation,pending)
             SELECT id,?,1,? FROM workspaces WHERE id=? AND archived=0 AND worktree_deleted=0
                 AND workspace_kind='worktree' AND container_ownership='managed' AND usage='interactive'
             ON CONFLICT(workspace_id) DO UPDATE SET
                 worker_id=excluded.worker_id, generation=generation+1, pending=excluded.pending,
                 last_synced_at=NULL, revoked=0
             WHERE revoked=1 RETURNING *",
        )
        .bind(worker)
        .bind(Json(Intent::Place { request }))
        .bind(workspace)
        .fetch_one(pool)
        .await
    }

    async fn latest(
        &self,
        conn: &mut SqliteConnection,
        finished: bool,
    ) -> Result<Option<(Uuid, Uuid)>, Error> {
        // Do not filter out a newer reservation with an incomplete projection.
        // Only the latest attempt, confirmed by its state, may be collected.
        let current: Option<(Uuid, Option<Uuid>, AgentRunStatus, bool)> = sqlx::query_as(
            "SELECT r.id, s.last_run_attempt_id, r.status,
                    COALESCE(r.status=a.status AND r.status=s.status, 0)
             FROM agent_runs r
             LEFT JOIN agent_run_attempts a ON a.agent_run_id=r.id
             LEFT JOIN agent_run_state s ON s.agent_run_id=r.id AND s.last_run_attempt_id=a.id
                  AND s.last_run_attempt_number=a.attempt_number
             WHERE r.workspace_id=? ORDER BY r.created_at DESC,r.rowid DESC,a.attempt_number DESC LIMIT 1",
        )
        .bind(self.workspace_id)
        .fetch_optional(conn)
        .await?;
        match current {
            None => Ok(None),
            Some((run, Some(attempt), status, consistent)) => {
                require(
                    !finished || (consistent && status.is_terminal()),
                    "Run/Attempt has not finished",
                )?;
                Ok(Some((run, attempt)))
            }
            _ => Err(Error::Protocol(
                "Latest Run/Attempt is not confirmed".into(),
            )),
        }
    }

    /// Capture even the absence of a Run. begin() rechecks this selection
    /// when the serialized relocation actually starts.
    pub async fn relocation(&self, pool: &SqlitePool, request: Uuid) -> Result<Intent, Error> {
        let target = self.latest(&mut *pool.acquire().await?, true).await?;
        Ok(Intent::Relocate { request, target })
    }

    /// Use inside the transaction that reserves the next remote Run.
    /// A terminal Run without a receipt is still outstanding, even before
    /// its end notification has reached the synchronization queue.
    pub async fn check_next_run(&self, conn: &mut SqliteConnection) -> Result<(), Error> {
        self.require_current(conn, true).await?;
        require(self.pending.is_none(), "Workspace operation incomplete")?;
        if self.latest(conn, true).await?.is_some() {
            self.collection_on(conn).await?;
        }
        Ok(())
    }

    async fn current(&self, conn: &mut SqliteConnection, active: bool) -> Result<Self, Error> {
        // An archived assignment still identifies the receipt for offline review,
        // but can no longer authorize a new command.
        let current: Self = sqlx::query_as(
            "SELECT a.* FROM workspace_assignments a JOIN workspaces w ON w.id=a.workspace_id
             WHERE w.id=? AND (NOT ? OR (w.archived=0 AND w.worktree_deleted=0))",
        )
        .bind(self.workspace_id)
        .bind(active)
        .fetch_one(&mut *conn)
        .await?;
        require(
            !current.revoked
                && self.worker_id == current.worker_id
                && self.generation == current.generation,
            "Stale Workspace assignment",
        )?;
        Ok(current)
    }

    async fn require_current(
        &self,
        conn: &mut SqliteConnection,
        active: bool,
    ) -> Result<(), Error> {
        require(
            self.current(conn, active).await?.pending == self.pending,
            "Stale Workspace operation",
        )
    }

    async fn check_on(&self, conn: &mut SqliteConnection) -> Result<(), Error> {
        self.require_current(conn, true).await?;
        if let Some(intent @ (Intent::Run { .. } | Intent::Relocate { .. })) = self.pending {
            require(
                self.latest(conn, true).await? == intent.collection_target(),
                "Wrong Run/Attempt",
            )?;
        }
        Ok(())
    }

    pub async fn check(&self, pool: &SqlitePool) -> Result<(), Error> {
        let mut tx = pool.begin().await?;
        self.check_on(&mut tx).await?;
        tx.commit().await
    }

    /// Periodic progress does not create a pending final operation.
    pub async fn check_run(
        &self,
        pool: &SqlitePool,
        run: Uuid,
        attempt: Uuid,
    ) -> Result<(), Error> {
        let mut tx = pool.begin().await?;
        self.check_on(&mut tx).await?;
        require(
            self.pending
                .is_none_or(|i| i == Intent::Run { run, attempt })
                && self.latest(&mut tx, false).await? == Some((run, attempt)),
            "Wrong Run/Attempt",
        )?;
        tx.commit().await
    }

    pub async fn begin(&self, pool: &SqlitePool, intent: Intent) -> Result<Self, Error> {
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        let current = self.current(&mut tx, true).await?;
        // A retry may hold the original assignment from before begin().
        // Only the very same operation can resume from that handle.
        require(
            !matches!(intent, Intent::Place { .. })
                && (self.pending == current.pending
                    || (self.pending.is_none() && current.pending == Some(intent)))
                && current.pending.is_none_or(|i| {
                    i == intent
                        || matches!(
                            (i, intent),
                            (Intent::Archive { .. }, Intent::Archive { .. })
                        )
                }),
            "A different Workspace operation is pending",
        )?;
        let updated: Self = sqlx::query_as(
            "UPDATE workspace_assignments SET pending=? WHERE workspace_id=?
             AND NOT EXISTS(SELECT 1 FROM workspace_collections c WHERE c.workspace_id=workspace_assignments.workspace_id
                 AND c.generation=workspace_assignments.generation AND c.request_id=?)
             RETURNING *",
        )
        .bind(Json(intent))
        .bind(self.workspace_id)
        .bind(intent.id())
        .fetch_one(&mut *tx)
        .await?;
        updated.check_on(&mut tx).await?;
        tx.commit().await?;
        Ok(updated)
    }

    pub async fn synced(&self, pool: &SqlitePool) -> Result<(), Error> {
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        self.check_on(&mut tx).await?;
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
        self.check_on(conn).await?;
        sqlx::query(
            "UPDATE workspace_assignments SET pending=NULL WHERE workspace_id=? AND revoked=0",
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

    /// Commit all verified HEADs together with the final tree and clear the
    /// pending operation atomically. A lost response can be retried exactly.
    pub async fn complete(
        &self,
        pool: &SqlitePool,
        tree: &str,
        heads: &BTreeMap<Uuid, String>,
    ) -> Result<(), Error> {
        let Some(intent @ (Intent::Run { .. } | Intent::Relocate { .. })) = self.pending else {
            return Err(Error::Protocol("No final collection requested".into()));
        };
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        let current = Self::find(&mut *tx, self.workspace_id)
            .await?
            .ok_or(Error::RowNotFound)?;
        if current.pending.is_none() {
            require(
                self.worker_id == current.worker_id && self.generation == current.generation,
                "Assignment changed",
            )?;
            let prior = current.collection_on(&mut tx).await?;
            require(
                prior.intent == intent && prior.tree == tree && prior.heads == *heads,
                "Collection changed",
            )?;
        } else {
            self.check_on(&mut tx).await?;
            self.check_repos(&mut tx, heads).await?;
            let (run, attempt) = intent.collection_target().unzip();
            sqlx::query(
                "INSERT INTO workspace_collections(workspace_id,generation,request_id,intent,
                         run_id,attempt_id,tree,heads) VALUES(?,?,?,?,?,?,?,?)",
            )
            .bind(self.workspace_id)
            .bind(self.generation)
            .bind(intent.id())
            .bind(Json(intent))
            .bind(run)
            .bind(attempt)
            .bind(tree)
            .bind(Json(heads))
            .execute(&mut *tx)
            .await?;
            sqlx::query("UPDATE workspace_assignments SET pending=NULL WHERE workspace_id=?")
                .bind(self.workspace_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await
    }

    async fn collection_on(&self, conn: &mut SqliteConnection) -> Result<Collection, Error> {
        self.require_current(conn, false).await?;
        require(self.pending.is_none(), "Workspace operation incomplete")?;
        let result: Collection = sqlx::query_as(
            "SELECT * FROM workspace_collections WHERE workspace_id=? AND generation=? ORDER BY id DESC LIMIT 1",
        )
        .bind(self.workspace_id)
        .bind(self.generation)
        .fetch_one(&mut *conn)
        .await?;
        require(
            self.latest(conn, true).await?.unzip() == (result.run_id, result.attempt_id),
            "Latest Run/Attempt has not been collected",
        )?;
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
        assert!(!Assignment::is_mirror(&pool, ws).await.unwrap());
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
        // A user may explicitly retry Archive after reconnecting. The earlier
        // response cannot complete the new operation.
        let retried = archive.begin(&pool, wrong.pending.unwrap()).await.unwrap();
        assert!(archive.check(&pool).await.is_err());
        retried.revoke(&pool).await.unwrap();
        let mut conn = pool.acquire().await.unwrap();
        assert!(retried.finish_archive(&mut conn).await.is_err());
        drop(conn);
        assert!(Assignment::is_mirror(&pool, a.workspace_id).await.unwrap());
        let next = Assignment::assign(&pool, a.workspace_id, a.worker_id, Uuid::new_v4())
            .await
            .unwrap();
        assert!(next.generation > a.generation);
        next.synced(&pool).await.unwrap();
        assert!(a.check(&pool).await.is_err());
        assert!(a.revoke(&pool).await.is_err());
    }

    async fn add_run(pool: &SqlitePool, ws: Uuid) -> (Uuid, Uuid, Uuid) {
        let [session, run, turn, attempt] = std::array::from_fn(|_| Uuid::new_v4());
        sqlx::query("INSERT INTO sessions(id,workspace_id) VALUES(?,?)")
            .bind(session)
            .bind(ws)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,
            schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,status,request_envelope)
            VALUES(?,?,?,?,?,?,1,1,'CODEX:default','codex','shared_workspace','/fixture','succeeded','{}')")
            .bind(run).bind(session).bind(ws).bind(Uuid::new_v4()).bind(run.to_string()).bind(Uuid::new_v4())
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
        new_attempt(pool, run, turn, attempt, 1).await;
        sqlx::query("INSERT INTO agent_run_state(agent_run_id,state_schema_version,reducer_version,last_run_attempt_id,
            last_run_attempt_number,last_event_sequence,state_json,status) VALUES(?,1,1,?,1,1,'{}','succeeded')")
            .bind(run).bind(attempt).execute(pool).await.unwrap();
        (run, turn, attempt)
    }

    async fn new_attempt(pool: &SqlitePool, run: Uuid, turn: Uuid, attempt: Uuid, n: i64) {
        sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,attempt_number,
                  mode,transport,schema_version,payload_version,capability_snapshot,request_envelope,status)
                  VALUES(?,?,?,?,?,?,'launch','stdio_rpc',1,1,'{}','{}','succeeded')")
            .bind(attempt).bind(run).bind(turn).bind(Uuid::new_v4()).bind(attempt.to_string()).bind(n)
            .execute(pool).await.unwrap();
    }

    #[tokio::test]
    async fn only_a_confirmed_end_can_be_collected_or_release_the_next_run() -> Result<(), Error> {
        let (pool, a, repo) = fixture().await;
        let allowed = async || a.check_next_run(&mut *pool.acquire().await?).await;
        allowed().await?;
        let (run, _, attempt) = add_run(&pool, a.workspace_id).await;
        let intent = Intent::Run { run, attempt };
        let heads = BTreeMap::from([(repo, "head".to_string())]);
        assert!(allowed().await.is_err());
        let updates = [
            "UPDATE agent_runs SET status=?",
            "UPDATE agent_run_attempts SET status=?",
            "UPDATE agent_run_state SET status=?",
        ];
        for update in updates {
            sqlx::query(update).bind("running").execute(&pool).await?;
            a.check_run(&pool, run, attempt).await?;
            assert!(a.begin(&pool, intent).await.is_err());
            assert!(a.relocation(&pool, Uuid::new_v4()).await.is_err());
            assert!(allowed().await.is_err());
        }
        for update in updates {
            assert!(a.begin(&pool, intent).await.is_err());
            sqlx::query(update).bind("failed").execute(&pool).await?;
        }
        let pending = a.begin(&pool, intent).await?;
        assert!(allowed().await.is_err());
        sqlx::query("UPDATE agent_run_state SET status='running'")
            .execute(&pool)
            .await?;
        assert!(pending.complete(&pool, "tree", &heads).await.is_err());
        sqlx::query("UPDATE agent_run_state SET status='failed'")
            .execute(&pool)
            .await?;
        pending.complete(&pool, "tree", &heads).await?;
        allowed().await?;
        sqlx::query("UPDATE agent_run_attempts SET status='running'")
            .execute(&pool)
            .await?;
        assert!(a.current_collection(&pool).await.is_err());
        assert!(allowed().await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn relocation_never_adopts_a_later_attempt() -> Result<(), Error> {
        let (pool, a, repo) = fixture().await;
        let (run, turn, attempt) = add_run(&pool, a.workspace_id).await;
        let heads = BTreeMap::from([(repo, "head".to_string())]);
        a.begin(&pool, Intent::Run { run, attempt })
            .await?
            .complete(&pool, "tree", &heads)
            .await?;
        let intent = a.relocation(&pool, Uuid::new_v4()).await?;
        let moving = a.begin(&pool, intent).await?;
        assert!(
            moving
                .check_next_run(&mut *pool.acquire().await?)
                .await
                .is_err()
        );
        let retry = Uuid::new_v4();
        new_attempt(&pool, run, turn, retry, 2).await;
        sqlx::query("UPDATE agent_run_state SET last_run_attempt_id=?,last_run_attempt_number=2")
            .bind(retry)
            .execute(&pool)
            .await?;
        assert!(moving.complete(&pool, "other", &heads).await.is_err());
        assert!(moving.check(&pool).await.is_err());
        assert!(a.current_collection(&pool).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn receipts_require_all_members_and_cannot_cover_later_attempts() {
        let (pool, a, repo) = fixture().await;
        let (run, turn, attempt) = add_run(&pool, a.workspace_id).await;
        assert!(
            a.begin(
                &pool,
                Intent::Run {
                    run,
                    attempt: Uuid::new_v4()
                }
            )
            .await
            .is_err()
        );
        let pending = a.begin(&pool, Intent::Run { run, attempt }).await.unwrap();
        pending.synced(&pool).await.unwrap();
        assert!(
            pending
                .complete(&pool, "tree", &BTreeMap::new())
                .await
                .is_err()
        );
        assert!(a.current_collection(&pool).await.is_err());
        let heads = BTreeMap::from([(repo, "head".to_string())]);
        pending.complete(&pool, "tree", &heads).await.unwrap();
        let first = a.current_collection(&pool).await.unwrap();
        assert_eq!(first.intent, Intent::Run { run, attempt });
        pending.complete(&pool, "tree", &heads).await.unwrap();
        assert!(pending.complete(&pool, "other", &heads).await.is_err());
        assert_eq!(a.current_collection(&pool).await.unwrap(), first);
        assert!(a.begin(&pool, first.intent).await.is_err());

        let relocation = a.relocation(&pool, Uuid::new_v4()).await.unwrap();
        let moving = a.begin(&pool, relocation).await.unwrap();
        assert!(a.current_collection(&pool).await.is_err());
        moving.complete(&pool, "moved", &heads).await.unwrap();
        assert_eq!(
            a.current_collection(&pool).await.unwrap().intent,
            relocation
        );
        assert!(pending.complete(&pool, "tree", &heads).await.is_err());

        let retry = Uuid::new_v4();
        new_attempt(&pool, run, turn, retry, 2).await;
        assert!(a.current_collection(&pool).await.is_err());
        sqlx::query("UPDATE agent_run_state SET last_run_attempt_id=?,last_run_attempt_number=2 WHERE agent_run_id=?")
            .bind(retry).bind(run).execute(&pool).await.unwrap();
        assert!(a.current_collection(&pool).await.is_err());
        let retrying = a
            .begin(
                &pool,
                Intent::Run {
                    run,
                    attempt: retry,
                },
            )
            .await
            .unwrap();
        retrying.complete(&pool, "retry", &heads).await.unwrap();
        assert_eq!(
            a.current_collection(&pool).await.unwrap().attempt_id,
            Some(retry)
        );
        sqlx::query("UPDATE workspaces SET archived=1, worktree_deleted=1 WHERE id=?")
            .bind(a.workspace_id)
            .execute(&pool)
            .await
            .unwrap();
        assert!(a.check(&pool).await.is_err());
        assert!(a.synced(&pool).await.is_err());
        assert!(a.current_collection(&pool).await.is_ok());
        assert!(a.revoke(&pool).await.is_err());
        add_run(&pool, a.workspace_id).await;
        assert!(a.current_collection(&pool).await.is_err());
    }
}
