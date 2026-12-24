//! A single lane per Workspace serializes progress, collection and relocation.
//! Deadlines are in-memory only. The public Git ref is the sole transfer cursor.
use std::{
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use dashmap::DashMap;
use db::models::workspace_assignment::Assignment;
use sqlx::SqlitePool;
use tokio::{sync::Mutex as AsyncMutex, time::Instant};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Default)]
pub struct Lane {
    pub lock: AsyncMutex<()>,
    pub warning: Mutex<Option<String>>,
    clock: Mutex<Option<(Instant, &'static str)>>,
}
static LANES: LazyLock<DashMap<Uuid, Arc<Lane>>> = LazyLock::new(DashMap::new);
pub fn lane(id: Uuid) -> Arc<Lane> {
    LANES.entry(id).or_default().clone()
}

impl Lane {
    pub fn state(&self) -> Option<&'static str> {
        self.clock.lock().unwrap().map(|(_, s)| s)
    }
    pub fn mark(&self, status: &'static str) {
        *self.clock.lock().unwrap() = Some((Instant::now() + Duration::from_secs(60), status));
    }
    fn due(&self) -> bool {
        self.clock
            .lock()
            .unwrap()
            .get_or_insert_with(|| (Instant::now() + Duration::from_secs(60), "unsynced"))
            .0
            <= Instant::now()
    }
}

pub(super) async fn sync_candidates(
    pool: &SqlitePool,
    worker: Uuid,
) -> Result<Vec<Assignment>, sqlx::Error> {
    sqlx::query_as(
        "SELECT w.* FROM workspace_assignments w WHERE w.worker_id=? AND w.pending IS NULL AND w.revoked=0 AND (
         EXISTS (SELECT 1 FROM agent_runs r JOIN agent_run_attempts a ON a.agent_run_id=r.id WHERE r.workspace_id=w.workspace_id
          AND a.assignment_generation=w.generation AND a.remote_terminal IS NULL AND a.status IN ('starting','running','awaiting_input','awaiting_approval','cancelling'))
         OR EXISTS (SELECT 1 FROM execution_processes e JOIN sessions s ON e.session_id=s.id WHERE s.workspace_id=w.workspace_id
           AND s.assignment_generation=w.generation AND e.status='running' AND e.run_reason='setupscript'))"
    )
    .bind(worker)
    .fetch_all(pool)
    .await
}

pub fn start(
    pool: SqlitePool,
    worker: Uuid,
    published: impl Fn(Uuid) + Send + Sync + Clone + 'static,
    shutdown: CancellationToken,
) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(2));
        loop {
            tokio::select! {_=shutdown.cancelled()=>break,_=interval.tick()=>{}}
            let active = match sync_candidates(&pool, worker).await {
                Ok(a) => a,
                Err(error) => {
                    tracing::warn!(%error,"Cannot schedule Worker sync");
                    continue;
                }
            };
            for assignment in active {
                let id = assignment.workspace_id;
                let lane = lane(id);
                if !lane.due() {
                    continue;
                }
                let Ok(guard) = lane.lock.try_lock() else {
                    continue;
                };
                lane.mark("syncing");
                drop(guard);
                let pool = pool.clone();
                let published = published.clone();
                tokio::spawn(async move {
                    match super::progress(&pool, &assignment).await {
                        Ok(true) => {
                            published(id);
                        }
                        Ok(false) => {}
                        Err(error) => tracing::warn!(%id,%error,"Periodic Workspace sync failed"),
                    }
                });
            }
        }
    });
}
