//! A handle is retained for the duration of an assignment. Reconnection
//! uses the same queue; only the Peer adapter changes.
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, Weak},
    time::Duration,
};

use anyhow::{Result, ensure};
use db::models::workspace_assignment::{Assignment, Intent};
use sqlx::SqlitePool;
use tokio::{
    sync::{Mutex as AsyncMutex, mpsc, watch},
    time::Instant,
};
use uuid::Uuid;

use super::{Peer, exchange};
use crate::services::workspace_lifecycle;

const PERIOD: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Setup,
    Cleanup,
    Run { run: Uuid, attempt: Uuid },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    Periodic(Activity),
    Baseline,
    Explicit,
    RunFinished { run: Uuid, attempt: Uuid },
    BeforeRelocation { request: Uuid },
    Reconnect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Pending,
    Syncing,
    Synced,
    Failed,
}

#[derive(Debug, Clone, Copy)]
struct Clock {
    next: Instant,
    status: Status,
}

pub struct Schedule {
    workspace: Uuid,
    lane: AsyncMutex<()>,
    published: mpsc::UnboundedSender<Uuid>,
    clock: Mutex<Clock>,
}

static QUEUES: LazyLock<Mutex<HashMap<Uuid, Weak<Schedule>>>> = LazyLock::new(Default::default);

impl Schedule {
    pub fn for_workspace(workspace: Uuid, published: mpsc::UnboundedSender<Uuid>) -> Arc<Self> {
        let mut queues = QUEUES.lock().unwrap();
        if let Some(schedule) = queues.get(&workspace).and_then(Weak::upgrade) {
            return schedule;
        }
        queues.retain(|_, weak| weak.strong_count() > 0);
        let schedule = Arc::new(Self {
            workspace,
            published,
            lane: AsyncMutex::new(()),
            clock: Mutex::new(Clock {
                next: Instant::now() + PERIOD,
                status: Status::Pending,
            }),
        });
        queues.insert(workspace, Arc::downgrade(&schedule));
        schedule
    }

    pub fn status(&self) -> Status {
        self.clock.lock().unwrap().status
    }

    /// The Run/Setup/Cleanup owner signals idle by sending false or closing
    /// the channel. Stop waiting immediately, but let accepted transfers finish.
    /// Completion of a concurrent explicit request moves the deadline.
    pub async fn while_active(
        &self,
        pool: &SqlitePool,
        target: &Assignment,
        peer: &impl Peer,
        activity: Activity,
        mut active: watch::Receiver<bool>,
    ) -> Result<()> {
        loop {
            let next = self.clock.lock().unwrap().next;
            let _lane = tokio::select! {
                biased;
                _=active.wait_for(|active|!*active)=> return Ok(()),
                lane=async {tokio::time::sleep_until(next).await;self.lane.lock().await} => lane,
            };
            if self.clock.lock().unwrap().next > Instant::now() {
                continue;
            }
            target.check(pool).await?;
            self.perform(pool, target, peer, Trigger::Periodic(activity))
                .await?;
        }
    }

    pub async fn synchronize(
        &self,
        pool: &SqlitePool,
        target: &Assignment,
        peer: &impl Peer,
        trigger: Trigger,
    ) -> Result<()> {
        ensure!(
            target.workspace_id == self.workspace && peer.online(target.worker_id),
            "Worker offline or wrong Workspace"
        );
        // Persist the confirmed end before waiting behind a transfer. No
        // network or lane wait may hold the Workspace lifecycle guard.
        let mut admitted = target.clone();
        let relocation = match trigger {
            Trigger::RunFinished { run, attempt } => {
                let _guard = workspace_lifecycle::lock(self.workspace).await;
                admitted = target.begin(pool, Intent::Run { run, attempt }).await?;
                None
            }
            Trigger::BeforeRelocation { request } => Some(target.relocation(pool, request).await?),
            _ => {
                target.check(pool).await?;
                None
            }
        };
        let _lane = self.lane.lock().await;
        if let Some(intent) = relocation {
            let _guard = workspace_lifecycle::lock(self.workspace).await;
            admitted = target.begin(pool, intent).await?;
        }
        self.perform(pool, &admitted, peer, trigger).await
    }

    async fn perform(
        &self,
        pool: &SqlitePool,
        target: &Assignment,
        peer: &impl Peer,
        trigger: Trigger,
    ) -> Result<()> {
        {
            let _guard = workspace_lifecycle::lock(self.workspace).await;
            let authority = super::publication::authority(pool, target).await?;
            authority.check(pool).await?;
            match (trigger, target.pending) {
                (Trigger::Periodic(Activity::Run { run, attempt }), None) => {
                    authority.check_run(pool, run, attempt).await?;
                }
                (Trigger::Explicit | Trigger::Periodic(_), None)
                | (Trigger::Baseline, Some(Intent::Place { .. }))
                | (Trigger::RunFinished { .. }, Some(Intent::Run { .. }))
                | (Trigger::BeforeRelocation { .. }, Some(Intent::Relocate { .. }))
                | (Trigger::Reconnect, None | Some(Intent::Run { .. } | Intent::Relocate { .. })) =>
                    {}
                _ => anyhow::bail!("Unexpected synchronization request"),
            }
        }
        let recovery = trigger == Trigger::Reconnect || self.status() == Status::Failed;
        self.clock.lock().unwrap().status = Status::Syncing;
        // Also mark an interrupted future for full reconciliation on retry.
        let mut completion = Completion {
            queue: self,
            success: false,
        };
        ensure!(
            target.workspace_id == self.workspace && peer.online(target.worker_id),
            "Worker offline or wrong Workspace"
        );
        let changed = exchange(pool, target, peer, trigger, recovery).await?;
        if changed && self.published.send(self.workspace).is_err() {
            tracing::warn!(workspace_id=%self.workspace,"Workspace diff sampler stopped");
        }
        completion.success = true;
        Ok(())
    }
}

struct Completion<'a> {
    queue: &'a Schedule,
    success: bool,
}
impl Drop for Completion<'_> {
    fn drop(&mut self) {
        *self.queue.clock.lock().unwrap() = Clock {
            next: Instant::now() + PERIOD,
            status: if self.success {
                Status::Synced
            } else {
                Status::Failed
            },
        };
    }
}

#[cfg(test)]
impl Schedule {
    pub(super) fn make_due(&self) {
        self.clock.lock().unwrap().next = Instant::now();
    }

    pub(super) fn until_due(&self) -> Duration {
        self.clock
            .lock()
            .unwrap()
            .next
            .saturating_duration_since(Instant::now())
    }
}
