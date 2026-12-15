//! Apalis owns job persistence, claims, retries, recovery and terminal cleanup.
use std::{
    fs::OpenOptions,
    io,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use apalis::{layers::retry::HasherRng, prelude::*};
use apalis_core::backend::Vacuum;
use apalis_sqlite::{Config, SqliteStorage};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use db::domain_events::{self, DomainEventPublisher};
use executors::runtime::AgentRunStatus;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};
use tokio::{sync::Semaphore, task::JoinHandle};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tower::retry::backoff::{ExponentialBackoffMaker, MakeBackoff};
use uuid::Uuid;
use web_push::{ContentEncoding, SubscriptionInfo, Urgency, WebPushMessage, WebPushMessageBuilder};

use super::{
    PushService,
    events::{DomainEvent, DomainEventKind},
    payload, valid_subscription,
};
use crate::outbound::worker as outbound;

const MAX_ATTEMPTS: usize = 3;
const EXPIRY: chrono::TimeDelta = chrono::TimeDelta::hours(1);
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(20);
const QUEUE_POLL_INTERVAL: Duration = Duration::from_secs(1);
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(60 * 60);
const SUBSCRIPTION_MAX_AGE: i64 = 90 * 24 * 60 * 60;

pub struct WebPushRuntime {
    pub(super) service: Arc<PushService>,
    monitor: JoinHandle<()>,
    registration: Option<Arc<domain_events::Registration>>,
    admissions: TaskTracker,
    stop: CancellationToken,
}

impl WebPushRuntime {
    pub async fn start(
        pool: SqlitePool,
        access: server_access::Access,
        data_dir: PathBuf,
        shutdown: CancellationToken,
    ) -> Self {
        let stop = shutdown.child_token();
        let service = Arc::new(PushService {
            pool,
            access,
            data_dir,
            key: tokio::sync::OnceCell::new(),
            available: false.into(),
        });
        let client = reqwest::Client::builder()
            .retry(reqwest::retry::never())
            .redirect(reqwest::redirect::Policy::none())
            .timeout(HTTP_TIMEOUT)
            .build();
        // SQLite serializes all writers in one file. Use the same Apalis setup
        // with independent files so an outbound lock cannot delay a Push.
        let push = match (
            open_storage(&service.data_dir.join("jobs.sqlite")).await,
            client,
        ) {
            (Ok(storage), Ok(client)) => {
                service.available.store(true, Ordering::Relaxed);
                Some((storage, client))
            }
            _ => {
                tracing::warn!("Web Push queue unavailable during startup");
                None
            }
        };
        let jobs = open_jobs(&service.data_dir.join(outbound::JOBS_FILE))
            .await
            .map_err(|_| tracing::warn!("Webhook and MCP Events queues unavailable during startup"))
            .ok();
        let admissions = TaskTracker::new();
        let registration = (push.is_some() || jobs.is_some()).then(|| {
            domain_events::register(
                &service.pool,
                publisher(
                    service.clone(),
                    push.as_ref().map(|(storage, _)| storage.clone()),
                    jobs.clone(),
                    admissions.clone(),
                ),
            )
        });
        let worker = service.clone();
        let shutdown = stop.clone();
        let monitor = tokio::spawn(async move {
            tokio::join!(
                async {
                    if let Some(jobs) = jobs {
                        outbound::run(
                            worker.pool.clone(),
                            jobs,
                            worker.access.clone(),
                            shutdown.clone(),
                        )
                        .await;
                    }
                },
                async {
                    if let Some((storage, client)) = push {
                        run(worker.clone(), storage, client, shutdown.clone()).await;
                    }
                }
            );
        });
        Self {
            service,
            monitor,
            registration,
            admissions,
            stop,
        }
    }

    pub async fn join(mut self) {
        self.registration.take();
        self.admissions.close();
        self.admissions.wait().await;
        self.stop.cancel();
        if tokio::time::timeout(SHUTDOWN_TIMEOUT, &mut self.monitor)
            .await
            .is_err()
        {
            self.monitor.abort();
            let _ = (&mut self.monitor).await;
        }
    }
}

impl Drop for WebPushRuntime {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

// Bound outstanding producer tasks independently of HTTP worker limits.
// Saturation is an admission failure, never backpressure on a committed write.
const ADMISSION_BATCHES: usize = 8;

fn admit(
    tasks: &TaskTracker,
    slots: &Arc<Semaphore>,
    queue: &'static str,
    enqueue: impl Future<Output = ()> + Send + 'static,
) {
    let Ok(slot) = slots.clone().try_acquire_owned() else {
        tracing::warn!(queue, "Event admission saturated");
        return;
    };
    tasks.spawn(async move {
        let _slot = slot;
        if tokio::time::timeout(Duration::from_secs(1), enqueue)
            .await
            .is_err()
        {
            tracing::warn!(queue, "Event admission timed out");
        }
    });
}

fn publisher(
    service: Arc<PushService>,
    push: Option<SqliteStorage<Job>>,
    jobs: Option<SqlitePool>,
    admissions: TaskTracker,
) -> DomainEventPublisher {
    let push_slots = Arc::new(Semaphore::new(ADMISSION_BATCHES));
    let outbound_slots = Arc::new(Semaphore::new(ADMISSION_BATCHES));
    Arc::new(move |events| {
        if let Some(storage) = &push {
            let selected: Vec<_> = events
                .iter()
                .filter_map(DomainEvent::from_committed)
                .collect();
            if !selected.is_empty() {
                let service = service.clone();
                let storage = storage.clone();
                admit(&admissions, &push_slots, "web_push", async move {
                    for event in selected {
                        if publish(event, &service, storage.clone()).await.is_err() {
                            tracing::warn!("Web Push event could not be enqueued");
                        }
                    }
                });
            }
        }
        if let Some(jobs) = &jobs {
            admit(
                &admissions,
                &outbound_slots,
                "webhook/mcp_events",
                outbound::enqueue(service.pool.clone(), jobs.clone(), events),
            );
        }
    })
}

fn private_queue_file(path: &Path) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let metadata = options.open(path)?.metadata()?;
    if !metadata.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    Ok(())
}

async fn open_jobs(path: &Path) -> anyhow::Result<SqlitePool> {
    private_queue_file(path)?;
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .journal_mode(SqliteJournalMode::Wal)
                .synchronous(SqliteSynchronous::Full)
                .busy_timeout(Duration::from_secs(2)),
        )
        .await?;
    SqliteStorage::migrations().run(&pool).await?;
    Ok(pool)
}

async fn open_storage(path: &Path) -> anyhow::Result<SqliteStorage<Job>> {
    let pool = open_jobs(path).await?;
    Ok(SqliteStorage::new(&pool).with_config(Config::default().queue("web_push_v1").batch_size(8)))
}

async fn run(
    service: Arc<PushService>,
    storage: SqliteStorage<Job>,
    client: reqwest::Client,
    shutdown: CancellationToken,
) {
    let mut maintenance_storage = storage.clone();
    let worker_service = service.clone();
    let worker_shutdown = shutdown.clone();
    let monitor = Monitor::new()
        .shutdown_timeout(SHUTDOWN_TIMEOUT)
        .register(move |_| {
            let worker_name = format!("lvk-web-push-{}", Uuid::new_v4());
            WorkerBuilder::new(worker_name)
                // Wake an idle SQLite backend for enqueue and ACK processing.
                .backend(storage.clone().poll_with_interval(QUEUE_POLL_INTERVAL))
                .data(worker_service.clone())
                .data(client.clone())
                .data(worker_shutdown.clone())
                .concurrency(8)
                .retry(
                    RetryPolicy::retries(MAX_ATTEMPTS - 1).with_backoff(
                        ExponentialBackoffMaker::new(
                            Duration::from_secs(15),
                            Duration::from_secs(30),
                            0.0,
                            HasherRng::default(),
                        )
                        .expect("fixed Web Push backoff")
                        .make_backoff(),
                    ),
                )
                .concurrency(4)
                .build(deliver)
        });
    let maintenance = async {
        let mut tick = tokio::time::interval_at(
            tokio::time::Instant::now() + MAINTENANCE_INTERVAL,
            MAINTENANCE_INTERVAL,
        );
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = tick.tick() => {
                    if maintenance_storage.vacuum().await.is_err() {
                        tracing::warn!("Web Push terminal job cleanup failed");
                    }
                    if sqlx::query("DELETE FROM web_push_subscriptions WHERE created_at < unixepoch()-?")
                        .bind(SUBSCRIPTION_MAX_AGE).execute(&service.pool).await.is_err()
                    {
                        tracing::warn!("Web Push subscription expiry cleanup failed");
                    }
                }
            }
        }
    };
    let mut maintenance = std::pin::pin!(maintenance);
    let mut monitor = std::pin::pin!(monitor.run_with_signal(async {
        shutdown.cancelled().await;
        Ok(())
    }));
    tokio::select! {
        result = &mut monitor => if result.is_err() {
            tracing::warn!("Web Push worker stopped with an error");
        },
        _ = &mut maintenance => {
            let _ = monitor.await;
        }
    }
    service.available.store(false, Ordering::Relaxed);
}

#[derive(Clone, Serialize, Deserialize)]
struct Job {
    subscription_id: Uuid,
    owner: Uuid,
    project_id: Uuid,
    issue_id: Uuid,
    run_id: Uuid,
    attempt_id: Uuid,
    workspace_id: Uuid,
    session_id: Uuid,
    occurred_at: DateTime<Utc>,
    kind: DomainEventKind,
    logical_id: [u8; 32],
}

fn event_kind(kind: &DomainEventKind) -> (&'static str, i64) {
    match kind {
        DomainEventKind::Started => ("started", 32),
        DomainEventKind::Finished(AgentRunStatus::Succeeded) => ("succeeded", 4),
        DomainEventKind::Finished(AgentRunStatus::Cancelled) => ("cancelled", 16),
        DomainEventKind::Finished(_) => ("failed", 8),
        DomainEventKind::BlockingQuestion(_) => ("input_requested", 1),
        DomainEventKind::QuestionBatch(_) | DomainEventKind::NonBlockingQuestion(_) => {
            ("async_questions", 64)
        }
        DomainEventKind::Approval(_) => ("approval_requested", 2),
    }
}

fn control_reference(kind: &DomainEventKind) -> Option<(&'static str, &str)> {
    match kind {
        DomainEventKind::BlockingQuestion(id) | DomainEventKind::NonBlockingQuestion(id) => {
            Some(("input", id))
        }
        DomainEventKind::QuestionBatch(id) => Some(("async", id)),
        DomainEventKind::Approval(id) => Some(("approval", id)),
        _ => None,
    }
}

fn logical_id(event: &DomainEvent) -> [u8; 32] {
    let mut id = Sha256::new();
    id.update(b"lvk/web-push/event/v1\0");
    id.update(event.run_id.as_bytes());
    let (kind, _) = event_kind(&event.kind);
    id.update(kind.as_bytes());
    if !matches!(event.kind, DomainEventKind::Started) {
        id.update(event.attempt_id.as_bytes());
    }
    if let Some((source, reference)) = control_reference(&event.kind) {
        id.update(source.as_bytes());
        id.update([0]);
        id.update(reference.as_bytes());
    }
    id.finalize().into()
}

async fn publish(
    event: DomainEvent,
    service: &PushService,
    mut storage: SqliteStorage<Job>,
) -> anyhow::Result<()> {
    if !service.ready() {
        anyhow::bail!("Web Push queue unavailable");
    }
    if Utc::now() - event.occurred_at >= EXPIRY
        || service
            .effective_subject(service.saved_subject().await?)
            .is_none()
    {
        return Ok(());
    }
    let (_, bit) = event_kind(&event.kind);
    let subscriptions: Vec<(Uuid, Uuid, Vec<u8>, Uuid, Uuid)> = sqlx::query_as(
        "SELECT s.id,s.owner,s.sealed,l.project_id,l.issue_id
         FROM local_workspace_links l JOIN web_push_subscriptions s ON s.project_id=l.project_id
         WHERE l.workspace_id=? AND (s.event_mask & ?)!=0 AND s.created_at>=unixepoch()-?",
    )
    .bind(event.workspace_id)
    .bind(bit)
    .bind(SUBSCRIPTION_MAX_AGE)
    .fetch_all(&service.pool)
    .await?;
    let logical_id = logical_id(&event);
    let mut jobs = Vec::new();
    for (subscription_id, owner, sealed, project_id, issue_id) in subscriptions {
        if service
            .access
            .open_push_registration(&sealed, owner)
            .await
            .is_none()
        {
            continue;
        }
        jobs.push(
            TaskBuilder::new(Job {
                subscription_id,
                owner,
                project_id,
                issue_id,
                run_id: event.run_id,
                attempt_id: event.attempt_id,
                workspace_id: event.workspace_id,
                session_id: event.session_id,
                occurred_at: event.occurred_at,
                kind: event.kind.clone(),
                logical_id,
            })
            .max_attempts(MAX_ATTEMPTS)
            .build(),
        );
    }
    storage.push_all(futures_util::stream::iter(jobs)).await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Target {
    sealed: Vec<u8>,
    simple_id: String,
    title: String,
}

async fn target(pool: &SqlitePool, job: &Job, bit: i64) -> Result<Option<Target>, sqlx::Error> {
    sqlx::query_as(
        "SELECT s.sealed,i.simple_id,i.title FROM web_push_subscriptions s
         JOIN local_workspace_links l ON l.project_id=s.project_id
         JOIN local_issues i ON i.id=l.issue_id AND i.project_id=l.project_id
         JOIN agent_runs r ON r.workspace_id=l.workspace_id
         WHERE s.id=? AND s.owner=? AND l.workspace_id=? AND l.project_id=? AND l.issue_id=?
           AND r.id=? AND r.session_id=? AND (s.event_mask & ?)!=0 AND s.created_at>=unixepoch()-?",
    )
    .bind(job.subscription_id)
    .bind(job.owner)
    .bind(job.workspace_id)
    .bind(job.project_id)
    .bind(job.issue_id)
    .bind(job.run_id)
    .bind(job.session_id)
    .bind(bit)
    .bind(SUBSCRIPTION_MAX_AGE)
    .fetch_optional(pool)
    .await
}

async fn actionable(pool: &SqlitePool, job: &Job) -> anyhow::Result<bool> {
    match &job.kind {
        DomainEventKind::Started => Ok(true),
        DomainEventKind::Finished(status) => {
            Ok(sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM agent_runs r WHERE r.id=? AND r.status=? AND
                    (SELECT id FROM agent_run_attempts WHERE agent_run_id=r.id ORDER BY attempt_number DESC LIMIT 1)=?)"
            ).bind(job.run_id).bind(status).bind(job.attempt_id).fetch_one(pool).await?)
        }
        DomainEventKind::QuestionBatch(message) => {
            Ok(crate::routes::sessions::questions::pending_batch(
                pool, job.session_id, job.run_id, job.attempt_id, message
            ).await?)
        }
        DomainEventKind::BlockingQuestion(reference) | DomainEventKind::NonBlockingQuestion(reference) | DomainEventKind::Approval(reference) => {
            let kind = if matches!(job.kind, DomainEventKind::Approval(_)) { "approval_requested" } else { "input_requested" };
            let run = job.run_id.to_string();
            let attempt = job.attempt_id.to_string();
            let pending = crate::routes::sessions::questions::pending_blocking(pool, job.workspace_id).await?;
            Ok(pending.iter().any(|event| {
                event["agent_run_id"].as_str() == Some(run.as_str())
                    && event["run_attempt_id"].as_str() == Some(attempt.as_str())
                    && event["payload"]["type"] == kind
                    && event["payload"]["data"]["input_id"].as_str().or_else(|| event["payload"]["data"]["approval_id"].as_str()) == Some(reference.as_str())
            }))
        }
    }
}

fn notification_url(job: &Job) -> String {
    let path = format!(
        "/projects/{}/issues/{}/workspaces/{}",
        job.project_id, job.issue_id, job.workspace_id
    );
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("session_id", &job.session_id.to_string());
    query.append_pair("agent_run_id", &job.run_id.to_string());
    if let Some((kind, reference)) = control_reference(&job.kind)
        && (1..=128).contains(&reference.len())
        && reference
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
    {
        query.append_pair(
            "push_target",
            &format!("{kind}:{}:{reference}", job.attempt_id),
        );
    }
    format!("{path}?{}", query.finish())
}

fn delivery_policy(kind: &DomainEventKind) -> (u32, Urgency) {
    match kind {
        DomainEventKind::Started => (30 * 60, Urgency::Normal),
        DomainEventKind::Finished(AgentRunStatus::Cancelled) => (60 * 60, Urgency::Normal),
        DomainEventKind::Finished(AgentRunStatus::Succeeded) => (12 * 60 * 60, Urgency::Normal),
        _ => (12 * 60 * 60, Urgency::High),
    }
}

#[derive(Debug, thiserror::Error)]
enum DeliveryError {
    #[error("local state unavailable")]
    LocalState,
    #[error("push registration changed while preparing delivery")]
    RegistrationChanged,
    #[error("invalid push message")]
    Message,
    #[error("VAPID signature unavailable")]
    Signature,
    #[error("push service HTTP {0}")]
    Http(u16),
    #[error("push transport failure")]
    Transport,
    #[error("worker shutting down")]
    Stopping,
}

async fn deliver(
    job: Job,
    attempt: Attempt,
    service: Data<Arc<PushService>>,
    client: Data<reqwest::Client>,
    stop: Data<CancellationToken>,
) -> Result<(), BoxDynError> {
    if stop.is_cancelled() {
        return Err(Box::new(DeliveryError::Stopping));
    }
    if attempt.current() > MAX_ATTEMPTS || Utc::now() - job.occurred_at >= EXPIRY {
        return Ok(());
    }
    match send_if_current(&job, &service, async |message| send(&client, message).await).await {
        Ok(()) => Ok(()),
        Err(error @ (DeliveryError::Message | DeliveryError::Http(300..=428 | 430..=499))) => {
            tracing::warn!(%error, "Web Push delivery permanently failed");
            Err(Box::new(AbortError::new(error)))
        }
        Err(error) => {
            if attempt.current() >= MAX_ATTEMPTS {
                tracing::warn!(%error, "Web Push delivery exhausted its attempts");
            }
            Err(Box::new(error))
        }
    }
}

async fn send_if_current(
    job: &Job,
    service: &PushService,
    send: impl AsyncFnOnce(WebPushMessage) -> Result<u16, DeliveryError>,
) -> Result<(), DeliveryError> {
    let (event, bit) = event_kind(&job.kind);
    let Some(delivery_target) = target(&service.pool, job, bit)
        .await
        .map_err(|_| DeliveryError::LocalState)?
    else {
        return Ok(());
    };
    let Some(sealed) = service
        .access
        .open_push_registration(&delivery_target.sealed, job.owner)
        .await
    else {
        return Ok(());
    };
    let locale = sealed.get("lvk_locale").and_then(Value::as_str);
    let payload = payload::encode(
        event,
        locale,
        &delivery_target.simple_id,
        &delivery_target.title,
        &notification_url(job),
        &job.logical_id,
    )
    .map_err(|_| DeliveryError::Message)?;
    let sub: SubscriptionInfo =
        serde_json::from_value(sealed).map_err(|_| DeliveryError::Message)?;
    if !valid_subscription(&sub) {
        return Err(DeliveryError::Message);
    }
    let saved = service
        .saved_subject()
        .await
        .map_err(|_| DeliveryError::LocalState)?;
    let Some(subject) = service.effective_subject(saved) else {
        return Ok(());
    };
    let key = service.key().await.map_err(|_| DeliveryError::Signature)?;
    let (ttl, urgency) = delivery_policy(&job.kind);
    let topic = URL_SAFE_NO_PAD.encode(&job.logical_id[..24]);
    let message = tokio::task::spawn_blocking(move || {
        let mut builder = WebPushMessageBuilder::new(&sub);
        builder.set_vapid_signature(
            key.sign(&sub, &subject)
                .map_err(|_| DeliveryError::Signature)?,
        );
        builder.set_payload(ContentEncoding::Aes128Gcm, &payload);
        builder.set_ttl(ttl);
        builder.set_urgency(urgency);
        builder.set_topic(topic);
        builder.build().map_err(|_| DeliveryError::Message)
    })
    .await
    .map_err(|_| DeliveryError::Signature)??;

    if !registration_is_current(job, service, bit, &delivery_target.sealed).await? {
        return Ok(());
    }
    match send(message).await? {
        200..=299 => Ok(()),
        404 | 410 => {
            sqlx::query("DELETE FROM web_push_subscriptions WHERE id=? AND owner=? AND sealed=?")
                .bind(job.subscription_id)
                .bind(job.owner)
                .bind(&delivery_target.sealed)
                .execute(&service.pool)
                .await
                .map_err(|_| DeliveryError::LocalState)?;
            Ok(())
        }
        code => Err(DeliveryError::Http(code)),
    }
}

async fn registration_is_current(
    job: &Job,
    service: &PushService,
    bit: i64,
    prepared: &[u8],
) -> Result<bool, DeliveryError> {
    if Utc::now() - job.occurred_at >= EXPIRY
        || !actionable(&service.pool, job)
            .await
            .map_err(|_| DeliveryError::LocalState)?
    {
        return Ok(false);
    }
    let Some(current) = target(&service.pool, job, bit)
        .await
        .map_err(|_| DeliveryError::LocalState)?
    else {
        return Ok(false);
    };
    if service
        .access
        .open_push_registration(&current.sealed, job.owner)
        .await
        .is_none()
    {
        return Ok(false);
    }
    if current.sealed != prepared {
        return Err(DeliveryError::RegistrationChanged);
    }
    Ok(Utc::now() - job.occurred_at < EXPIRY)
}

async fn send(client: &reqwest::Client, message: WebPushMessage) -> Result<u16, DeliveryError> {
    let request = web_push::request_builder::build_request::<reqwest::Body>(message);
    let (parts, body) = request.into_parts();
    let mut request = client.post(parts.uri.to_string()).body(body);
    for (key, value) in &parts.headers {
        request = request.header(key.as_str(), value.as_bytes());
    }
    Ok(request
        .send()
        .await
        .map_err(|_| DeliveryError::Transport)?
        .status()
        .as_u16())
}

#[cfg(test)]
#[path = "worker_tests.rs"]
mod tests;
