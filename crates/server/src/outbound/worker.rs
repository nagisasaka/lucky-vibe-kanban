//! Apalis queues share jobs.sqlite with Web Push. Each has its own workers and
//! concurrency budget. Network requests never run on the committing task.
use std::{sync::Arc, time::Duration};

use apalis::prelude::*;
use apalis_sqlite::{Config, SqliteStorage};
use chrono::Utc;
use db::domain_events::{self, Event, Registration};
use rand::Rng;
use server_access::Access;
use sqlx::SqlitePool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{Job, admin, http_client, mcp};

const LIMIT: i64 = 6;
const WINDOW: i64 = 3600;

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
        let work = async {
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
                    // Apalis counts orphaned claims as attempts. Keep its finite
                    // infrastructure ceiling separate from the six HTTP slots.
                    tasks.push(
                        TaskBuilder::new(Job {
                            event: event.clone(),
                            target,
                            delivery_id: Uuid::new_v4(),
                        })
                        .max_attempts(25)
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
        };
        if tokio::time::timeout(Duration::from_secs(1), work)
            .await
            .is_err()
        {
            tracing::warn!(queue = self.queue(), "Delivery admission timed out");
        }
    }
}

pub(crate) fn register(db: &SqlitePool, jobs: &SqlitePool) -> Arc<Registration> {
    let pool = db.clone();
    let jobs = jobs.clone();
    domain_events::register(
        db,
        Arc::new(move |events| {
            let pool = pool.clone();
            let jobs = jobs.clone();
            Box::pin(async move {
                tokio::join!(
                    Channel::Webhook.enqueue(&pool, &jobs, &events),
                    Channel::Mcp.enqueue(&pool, &jobs, &events)
                );
            })
        }),
    )
}

#[derive(Clone)]
struct Service {
    db: SqlitePool,
    jobs: SqlitePool,
    access: Access,
    channel: Channel,
    stop: CancellationToken,
}

pub(crate) async fn run(db: SqlitePool, jobs: SqlitePool, access: Access, stop: CancellationToken) {
    let mut monitor = Monitor::new().shutdown_timeout(Duration::from_secs(15));
    for channel in [Channel::Webhook, Channel::Mcp] {
        let service = Service {
            db: db.clone(),
            jobs: jobs.clone(),
            access: access.clone(),
            channel,
            stop: stop.clone(),
        };
        monitor = monitor.register(move |_| {
            WorkerBuilder::new(format!("lvk-{}-{}", channel.queue(), Uuid::new_v4()))
                .backend(
                    channel
                        .storage(&service.jobs)
                        .poll_with_interval(Duration::from_secs(1)),
                )
                .data(service.clone())
                .concurrency(4)
                .build(deliver)
        });
    }
    let maintenance = async {
        let mut tick = tokio::time::interval(Duration::from_secs(300));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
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

enum Outcome {
    Done,
    Discard,
    Permanent,
    Retry,
}

impl Service {
    async fn send(&self, job: &Job, deadline: i64) -> anyhow::Result<Outcome> {
        let (client, mut post) = match self.channel {
            Channel::Webhook => {
                let Some(post) = admin::prepare(&self.db, &self.access, job).await? else {
                    return Ok(Outcome::Discard);
                };
                (http_client::client(&post.url, false).await?, post)
            }
            Channel::Mcp => {
                let Some(url) = mcp::endpoint(&self.db, &self.access, job).await? else {
                    return Ok(Outcome::Discard);
                };
                let client = http_client::client(&url, true).await?;
                // DNS can outlive a short grant. Recheck consent and visibility
                // after resolution, then sign exactly the bytes about to be sent.
                let Some(post) = mcp::prepare(&self.db, &self.access, job).await? else {
                    return Ok(Outcome::Discard);
                };
                if post.url != url {
                    return Ok(Outcome::Discard);
                }
                (client, post)
            }
        };
        if Utc::now().timestamp() >= deadline {
            return Ok(Outcome::Permanent);
        }
        post.headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("application/json"),
        );
        let status = client
            .post(&post.url)
            .headers(post.headers)
            .body(post.body)
            .send()
            .await?
            .status()
            .as_u16();
        Ok(match (self.channel, status) {
            (_, 200..=299) => Outcome::Done,
            (Channel::Webhook, _) | (_, 408 | 429 | 500..=599) => Outcome::Retry,
            (Channel::Mcp, 410) => {
                if mcp::gone(&self.db, &job.target).await.is_err() {
                    tracing::warn!("Could not retire gone callback");
                }
                Outcome::Permanent
            }
            _ => Outcome::Permanent,
        })
    }
}

fn backoff(attempt: i64) -> i64 {
    let base = 10 * 4_i64.pow((attempt - 1) as u32);
    rand::thread_rng().gen_range(base * 4 / 5..=base * 6 / 5)
}

// Only touch metadata and scheduling on the task currently claimed by this
// worker. apalis-sqlite 1.2's ACK writes status and attempts, preserving both.
// Before I/O reserve the attempt and a conservative recovery schedule. A crash
// while awaiting HTTP counts as a failure at the start of that attempt.
async fn deliver(
    job: Job,
    id: TaskId,
    worker: WorkerContext,
    metadata: MetadataStore,
    service: Data<Service>,
) -> Result<(), BoxDynError> {
    if service.stop.is_cancelled() {
        return Err("stopping".into());
    }
    let now = Utc::now().timestamp();
    let prior = metadata.get("sends").unwrap_or("0").parse::<i64>()?;
    let first = metadata
        .get("first")
        .map(str::parse::<i64>)
        .transpose()?
        .unwrap_or(now);
    if metadata.contains_key("terminal") {
        return Ok(());
    }
    if !(0..LIMIT).contains(&prior) || now >= first + WINDOW {
        tracing::warn!(delivery_id=%job.delivery_id, "Delivery stopped at limit or deadline");
        return Ok(());
    }
    let id = id.to_string();
    let attempt = prior + 1;
    let delay = backoff(attempt);
    let reserved = sqlx::query(
        "UPDATE Jobs SET metadata=json_set(metadata,'$.sends',?,'$.first',?),run_at=?
         WHERE id=? AND job_type=? AND lock_by=? AND status IN ('Queued','Running')
           AND COALESCE(json_extract(metadata,'$.sends'),'0')=?
           AND json_extract(metadata,'$.terminal') IS NULL",
    )
    .bind(attempt.to_string())
    .bind(first.to_string())
    .bind(now + delay)
    .bind(&id)
    .bind(service.channel.queue())
    .bind(worker.name())
    .bind(prior.to_string())
    .execute(&service.jobs)
    .await
    .map_err(|_| "delivery state unavailable")?;
    if reserved.rows_affected() != 1 {
        return Err("delivery claim changed".into());
    }
    let outcome = match tokio::time::timeout(
        http_client::TIMEOUT,
        service.send(&job, first + WINDOW),
    )
    .await
    {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(error))
            if matches!(service.channel, Channel::Mcp) && error.is::<http_client::Prohibited>() =>
        {
            Outcome::Permanent
        }
        _ => Outcome::Retry,
    };
    let now = Utc::now().timestamp();
    let first = if attempt == 1 { now } else { first };
    let next = now + delay;
    let retry = matches!(outcome, Outcome::Retry) && attempt < LIMIT && next < first + WINDOW;
    if !retry && matches!(outcome, Outcome::Retry | Outcome::Permanent) {
        tracing::warn!(delivery_id=%job.delivery_id,attempt,queue=service.channel.queue(),"Outbound delivery permanently failed");
    }
    let recorded = sqlx::query(
        "UPDATE Jobs SET run_at=?,metadata=json_patch(metadata,json_object('first',?,'terminal',?))
         WHERE id=? AND job_type=? AND lock_by=? AND status IN ('Queued','Running')",
    )
    .bind(next)
    .bind(first.to_string())
    .bind((!retry).then_some("1"))
    .bind(id)
    .bind(service.channel.queue())
    .bind(worker.name())
    .execute(&service.jobs)
    .await;
    if !matches!(recorded, Ok(ref r) if r.rows_affected() == 1) {
        tracing::warn!(delivery_id=%job.delivery_id, "Delivery schedule update failed");
    }
    if retry {
        Err("temporary delivery failure".into())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
