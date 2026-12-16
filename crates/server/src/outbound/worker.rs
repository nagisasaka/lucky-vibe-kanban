//! Both outbound Apalis queues share a file separate from Web Push. Each has its own workers and
//! concurrency budget. Network requests never run on the committing task.
use std::time::Duration;

use apalis::{layers::retry::HasherRng, prelude::*};
use apalis_core::backend::Vacuum;
use apalis_sqlite::{Config, SqliteStorage};
use db::domain_events::Event;
use server_access::Access;
use sqlx::SqlitePool;
use tokio_util::sync::CancellationToken;
use tower::retry::backoff::{ExponentialBackoffMaker, MakeBackoff};
use uuid::Uuid;

use super::{Job, admin, http_client, mcp};

pub(crate) const JOBS_FILE: &str = "outbound-jobs.sqlite";
const MAX_ATTEMPTS: usize = 6;
#[cfg(not(test))]
const BACKOFF_SECONDS: (u64, u64) = (10, 180);
// Keep the real retry layer in integration tests, with shorter waits.
#[cfg(test)]
const BACKOFF_SECONDS: (u64, u64) = (1, 2);

#[derive(Clone, Copy)]
enum Channel {
    Webhook,
    Mcp,
}
impl Channel {
    fn queue(self) -> &'static str {
        match self {
            Self::Webhook => "webhook_v1",
            Self::Mcp => "mcp_events_v1",
        }
    }

    fn storage(self, jobs: &SqlitePool) -> SqliteStorage<Job> {
        SqliteStorage::new(jobs).with_config(Config::default().queue(self.queue()).batch_size(4))
    }

    async fn enqueue(self, db: &SqlitePool, jobs: &SqlitePool, events: &[Event]) {
        let mut storage = self.storage(jobs);
        // Flush one writer batch per channel. A flush per event makes
        // later events wait for earlier SQLite commits and worker claims.
        let mut tasks = Vec::new();
        for event in events {
            let targets = match self {
                Self::Webhook => admin::targets(db, event).await,
                Self::Mcp => mcp::targets(db, event).await,
            };
            let Ok(targets) = targets else {
                tracing::warn!(queue = self.queue(), event_id = %event.event_id, "Delivery target lookup failed");
                continue;
            };
            for target in targets {
                tasks.push(
                    TaskBuilder::new(Job {
                        event: event.clone(),
                        target,
                        delivery_id: Uuid::new_v4(),
                    })
                    .max_attempts(MAX_ATTEMPTS)
                    .build(),
                );
            }
        }
        if tasks.is_empty() {
            return;
        }
        if storage
            .push_all(futures_util::stream::iter(tasks))
            .await
            .is_err()
        {
            tracing::warn!(queue = self.queue(), "Delivery enqueue failed");
        }
    }
}

pub(crate) async fn enqueue(db: SqlitePool, jobs: SqlitePool, events: Vec<Event>) {
    tokio::join!(
        Channel::Webhook.enqueue(&db, &jobs, &events),
        Channel::Mcp.enqueue(&db, &jobs, &events)
    );
}

#[derive(Clone)]
struct Service {
    db: SqlitePool,
    access: Access,
    channel: Channel,
    stop: CancellationToken,
}

pub(crate) async fn run(db: SqlitePool, jobs: SqlitePool, access: Access, stop: CancellationToken) {
    let mut monitor = Monitor::new().shutdown_timeout(Duration::from_secs(15));
    for channel in [Channel::Webhook, Channel::Mcp] {
        let service = Service {
            db: db.clone(),
            access: access.clone(),
            channel,
            stop: stop.clone(),
        };
        let storage = channel.storage(&jobs);
        monitor = monitor.register(move |_| {
            WorkerBuilder::new(format!("lvk-{}-{}", channel.queue(), Uuid::new_v4()))
                .backend(storage.clone().poll_with_interval(Duration::from_secs(1)))
                .data(service.clone())
                .concurrency(4)
                .retry(
                    RetryPolicy::retries(MAX_ATTEMPTS - 1).with_backoff(
                        ExponentialBackoffMaker::new(
                            Duration::from_secs(BACKOFF_SECONDS.0),
                            Duration::from_secs(BACKOFF_SECONDS.1),
                            0.2,
                            HasherRng::default(),
                        )
                        .expect("fixed outbound backoff")
                        .make_backoff(),
                    ),
                )
                .build(deliver)
        });
    }
    let maintenance = async {
        let mut tick = tokio::time::interval(Duration::from_secs(300));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Apalis vacuums terminal jobs across both queues in this file.
        let mut storage = Channel::Webhook.storage(&jobs);
        let mut vacuum = tokio::time::interval(Duration::from_secs(3600));
        vacuum.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        vacuum.tick().await;
        loop {
            tokio::select! {
                _ = tick.tick() => {},
                _ = vacuum.tick() => {
                    if storage.vacuum().await.is_err() {
                        tracing::warn!("Outbound terminal job cleanup failed");
                    }
                    continue;
                }
            }
            if mcp::cleanup(&db).await.is_err() {
                tracing::warn!("Expired MCP subscription cleanup failed");
            }
        }
    };
    tokio::select! {
        _=maintenance=>{},
        result=monitor.run_with_signal(async {stop.cancelled().await; Ok(())})=>{
            if result.is_err(){ tracing::warn!("Outbound workers stopped with an error"); }
        }
    }
}

// Only a successful POST returns Ok. Stale jobs stop silently and failures
// carry only static reasons, never response bodies, credentials or URLs.
#[derive(Debug)]
pub(crate) enum Outcome {
    Discard,
    Permanent(&'static str),
    Retry,
}

impl From<sqlx::Error> for Outcome {
    fn from(_: sqlx::Error) -> Self {
        Self::Retry
    }
}

impl Service {
    async fn send(&self, job: &Job) -> Result<(), Outcome> {
        let (client, mut post) = match self.channel {
            Channel::Webhook => {
                let post = admin::prepare(&self.db, &self.access, job)
                    .await
                    .map_err(|_| Outcome::Retry)?
                    .ok_or(Outcome::Discard)?;
                let client = http_client::client(&post.url, false)
                    .await
                    .map_err(|_| Outcome::Retry)?;
                (client, post)
            }
            Channel::Mcp => {
                let url = mcp::endpoint(&self.db, &self.access, job).await?;
                let client = http_client::client(&url, true).await.map_err(|error| {
                    if error.is::<http_client::Prohibited>() {
                        Outcome::Permanent("prohibited_endpoint")
                    } else {
                        Outcome::Retry
                    }
                })?;
                let post = mcp::prepare(&self.db, &self.access, job, url).await?;
                (client, post)
            }
        };
        post.headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("application/json"),
        );
        let status = client
            .post(&post.url)
            .headers(post.headers)
            .body(post.body)
            .send()
            .await
            .map_err(|_| Outcome::Retry)?
            .status()
            .as_u16();
        match (self.channel, status) {
            (_, 200..=299) => Ok(()),
            (Channel::Webhook, _) | (_, 408 | 429 | 500..=599) => Err(Outcome::Retry),
            _ => Err(Outcome::Permanent("http_rejection")),
        }
    }
}

async fn deliver(job: Job, attempt: Attempt, service: Data<Service>) -> Result<(), BoxDynError> {
    if service.stop.is_cancelled() {
        return Err("stopping".into());
    }
    match tokio::time::timeout(http_client::TIMEOUT, service.send(&job))
        .await
        .unwrap_or(Err(Outcome::Retry))
    {
        Ok(()) | Err(Outcome::Discard) => Ok(()),
        Err(Outcome::Permanent(reason)) => {
            tracing::warn!(delivery_id=%job.delivery_id,queue=service.channel.queue(),reason,"Outbound delivery permanently failed");
            Err(Box::new(AbortError::new(reason)))
        }
        Err(Outcome::Retry) => {
            tracing::warn!(delivery_id=%job.delivery_id,queue=service.channel.queue(),attempt=attempt.current(),"Outbound delivery failed");
            Err("temporary delivery failure".into())
        }
    }
}

#[cfg(test)]
mod tests;
