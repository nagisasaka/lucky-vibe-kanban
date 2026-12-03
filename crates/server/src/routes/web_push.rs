//! Optional browser Web Push. The worker admits jobs from committed runtime
//! state and checks that each notification is still actionable before sending.
use std::{sync::Arc, time::Duration};

use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use deployment::Deployment;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use uuid::Uuid;
use web_push::{ContentEncoding, SubscriptionInfo, Urgency, WebPushMessage, WebPushMessageBuilder};

use crate::DeploymentImpl;

type ApiResult<T> = Result<Json<T>, StatusCode>;

mod gate;
mod vapid;

use gate::DeliveryGate;
use vapid::{ConfigError, PushConfig};

const ALL_EVENTS: i64 = 127;
#[derive(Clone)]
struct PushService {
    access: server_access::Access,
    config: Result<Arc<PushConfig>, ConfigError>,
    delivery_gate: Arc<DeliveryGate>,
}

// Only recognised public push services are destinations, never client-selected
// arbitrary URLs, credentials, ports or redirects. DNS/TLS remain platform-owned.
fn valid_endpoint(endpoint: &str) -> bool {
    let Ok(u) = url::Url::parse(endpoint) else {
        return false;
    };
    if endpoint.len() > 4096
        || u.scheme() != "https"
        || !u.username().is_empty()
        || u.password().is_some()
        || u.port().is_some()
        || u.fragment().is_some()
    {
        return false;
    }
    match u.host_str().unwrap_or("") {
        "fcm.googleapis.com" => u.path().starts_with("/fcm/send/") || u.path().starts_with("/wp/"),
        "updates.push.services.mozilla.com" => u.path().starts_with("/wpush/"),
        "web.push.apple.com" => u.path().starts_with('/'),
        host if host.ends_with(".notify.windows.com") => u.path().starts_with("/w/"),
        _ => false,
    }
}
fn valid_subscription(s: &SubscriptionInfo) -> bool {
    valid_endpoint(&s.endpoint)
        && URL_SAFE_NO_PAD
            .decode(&s.keys.p256dh)
            .is_ok_and(|k| k.len() == 65 && k[0] == 4)
        && URL_SAFE_NO_PAD
            .decode(&s.keys.auth)
            .is_ok_and(|k| k.len() == 16)
}
fn actor() -> Result<Uuid, StatusCode> {
    server_access::ACTOR
        .try_with(|p| {
            if matches!(p.channel, "local" | "basic" | "web") {
                Ok(p.user_id)
            } else {
                Err(StatusCode::FORBIDDEN)
            }
        })
        .unwrap_or(Err(StatusCode::UNAUTHORIZED))
}

pub(super) async fn router(
    deployment: &DeploymentImpl,
    access: server_access::Access,
) -> Router<DeploymentImpl> {
    let data_dir = utils::assets::asset_dir();
    let config = vapid::load(
        &deployment.db().pool,
        &data_dir,
        access.public_url(),
        std::env::var_os("LVK_WEB_PUSH_PRIVATE_KEY_FILE").as_deref(),
        std::env::var_os("LVK_WEB_PUSH_SUBJECT").as_deref(),
    )
    .await
    .map(Arc::new);
    if let Err(error) = &config {
        tracing::info!(?error, "Web Push registration and delivery unavailable");
    }
    let service = PushService {
        access,
        config,
        delivery_gate: Arc::new(DeliveryGate::new(&data_dir)),
    };
    {
        let pool = deployment.db().pool.clone();
        tokio::spawn(async move {
            loop {
                if project_deliveries(&pool).await.is_err() {
                    tracing::warn!("Web Push registration unavailable; retrying later");
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
    }
    {
        let worker = service.clone();
        let pool = deployment.db().pool.clone();
        tokio::spawn(async move {
            let client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(15))
                .build()
                .expect("Web Push HTTP client");
            loop {
                if dispatch(&pool, &worker, |request| send(&client, request))
                    .await
                    .is_err()
                {
                    // Never log HTTP errors: they can contain endpoint capabilities.
                    tracing::warn!("Web Push dispatch unavailable; retrying later");
                }
                tokio::time::sleep(Duration::from_secs(if worker.config.is_ok() {
                    5
                } else {
                    60
                }))
                .await;
            }
        });
    }
    subscription_router(service).with_state(deployment.db().pool.clone())
}

fn subscription_router(service: PushService) -> Router<SqlitePool> {
    Router::new()
        .route("/web-push", get(status).post(subscribe))
        .route("/web-push/{id}", post(unsubscribe))
        .route("/web-push/{id}/events", post(update_events))
        .route("/web-push/{id}/locale", post(update_locale))
        .layer(Extension(service))
}

#[derive(Serialize, sqlx::FromRow)]
struct Registration {
    id: Uuid,
    project_id: Uuid,
    endpoint_hash: String,
    event_mask: i64,
}
async fn status(
    State(pool): State<SqlitePool>,
    Extension(s): Extension<PushService>,
) -> ApiResult<Value> {
    let owner = actor()?;
    let registrations = sqlx::query_as::<_, Registration>(
        "SELECT id,project_id,endpoint_hash,event_mask FROM web_push_subscriptions WHERE owner=?",
    )
    .bind(owner)
    .fetch_all(&pool)
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    // Same shared local Board access policy as /api/board/projects.
    let projects: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id,name FROM projects ORDER BY name")
            .fetch_all(&pool)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(
        json!({"public_key":s.config.as_ref().ok().map(|c| &c.public_key), "configuration_error":s.config.as_ref().err(), "registrations":registrations,
        "projects":projects.into_iter().map(|(id,name)| json!({"id":id,"name":name})).collect::<Vec<_>>()}),
    ))
}
#[derive(Deserialize)]
struct Subscribe {
    project_id: Uuid,
    subscription: SubscriptionInfo,
    #[serde(default)]
    locale: Option<String>,
}
async fn subscribe(
    State(pool): State<SqlitePool>,
    Extension(s): Extension<PushService>,
    Json(r): Json<Subscribe>,
) -> ApiResult<Registration> {
    let owner = actor()?;
    let _guard = s
        .delivery_gate
        .lock()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if s.config.is_err() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if !valid_subscription(&r.subscription) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let pool = &pool;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id=?)")
        .bind(r.project_id)
        .fetch_one(pool)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if !exists {
        return Err(StatusCode::NOT_FOUND);
    }
    let hash = format!("{:x}", Sha256::digest(r.subscription.endpoint.as_bytes()));
    let mut registration =
        serde_json::to_value(r.subscription).map_err(|_| StatusCode::BAD_REQUEST)?;
    registration["lvk_locale"] = json!(push_locale(r.locale.as_deref()));
    let sealed = s
        .access
        .seal_push_registration(registration)
        .map_err(|_| StatusCode::FORBIDDEN)?;
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    // An endpoint may never be silently transferred between accounts, including
    // registration for a different Project on a shared browser.
    let foreign: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM web_push_subscriptions WHERE endpoint_hash=? AND owner<>?)",
    )
    .bind(&hash)
    .bind(owner)
    .fetch_one(&mut *tx)
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if foreign {
        return Err(StatusCode::CONFLICT);
    }
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM web_push_subscriptions WHERE owner=?")
            .bind(owner)
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let existing: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM web_push_subscriptions WHERE owner=? AND endpoint_hash=? AND project_id=?)")
        .bind(owner).bind(&hash).bind(r.project_id).fetch_one(&mut *tx).await.map_err(|_|StatusCode::INTERNAL_SERVER_ERROR)?;
    if count >= 64 && !existing {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    let (id, event_mask): (Uuid, i64) = sqlx::query_as("INSERT INTO web_push_subscriptions(id,owner,project_id,endpoint_hash,sealed) VALUES(?,?,?,?,?) ON CONFLICT(endpoint_hash,project_id) DO UPDATE SET sealed=excluded.sealed,created_at=unixepoch() RETURNING id,event_mask")
        .bind(Uuid::new_v4()).bind(owner).bind(r.project_id).bind(&hash).bind(sealed)
        .fetch_one(&mut *tx).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    tx.commit()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(Registration {
        id,
        project_id: r.project_id,
        endpoint_hash: hash,
        event_mask,
    }))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventPreferences {
    event_mask: i64,
}
async fn update_events(
    State(pool): State<SqlitePool>,
    Extension(s): Extension<PushService>,
    Path(id): Path<Uuid>,
    Json(preferences): Json<EventPreferences>,
) -> Result<StatusCode, StatusCode> {
    let owner = actor()?;
    if !(0..=ALL_EVENTS).contains(&preferences.event_mask) {
        return Err(StatusCode::BAD_REQUEST);
    }
    // Same gate as delivery and unsubscribe: completed saves govern the next send.
    let _guard = s
        .delivery_gate
        .lock()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let mut tx = pool
        .begin()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let changed =
        sqlx::query("UPDATE web_push_subscriptions SET event_mask=? WHERE id=? AND owner=?")
            .bind(preferences.event_mask)
            .bind(id)
            .bind(owner)
            .execute(&mut *tx)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .rows_affected();
    if changed == 0 {
        return Err(StatusCode::NOT_FOUND);
    }
    // Consume already queued disabled events, so enabling later never replays them.
    sqlx::query("UPDATE web_push_deliveries SET finished=1 WHERE subscription_id=? AND finished=0 AND (? & CASE kind WHEN 'input_requested' THEN 1 WHEN 'approval_requested' THEN 2 WHEN 'succeeded' THEN 4 WHEN 'cancelled' THEN 16 WHEN 'started' THEN 32 WHEN 'async_questions' THEN 64 WHEN 'async_input_requested' THEN 64 ELSE 8 END)=0")
        .bind(id).bind(preferences.event_mask).execute(&mut *tx).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    tx.commit()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalePreference {
    locale: String,
}

async fn update_locale(
    State(pool): State<SqlitePool>,
    Extension(service): Extension<PushService>,
    Path(id): Path<Uuid>,
    Json(preference): Json<LocalePreference>,
) -> Result<StatusCode, StatusCode> {
    let owner = actor()?;
    let _guard = service
        .delivery_gate
        .lock()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let sealed: Vec<u8> =
        sqlx::query_scalar("SELECT sealed FROM web_push_subscriptions WHERE id=? AND owner=?")
            .bind(id)
            .bind(owner)
            .fetch_optional(&pool)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .ok_or(StatusCode::NOT_FOUND)?;
    let mut registration = service
        .access
        .open_push_registration(&sealed, owner)
        .await
        .ok_or(StatusCode::CONFLICT)?;
    let locale = push_locale(Some(&preference.locale));
    if registration.get("lvk_locale").and_then(Value::as_str) == Some(locale) {
        return Ok(StatusCode::NO_CONTENT);
    }
    registration["lvk_locale"] = json!(locale);
    let updated = service
        .access
        .seal_push_registration(registration)
        .map_err(|_| StatusCode::FORBIDDEN)?;
    sqlx::query("UPDATE web_push_subscriptions SET sealed=? WHERE id=? AND owner=?")
        .bind(updated)
        .bind(id)
        .bind(owner)
        .execute(&pool)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(StatusCode::NO_CONTENT)
}

fn event_bit(kind: &str) -> i64 {
    match kind {
        "input_requested" => 1,
        "approval_requested" => 2,
        "succeeded" => 4,
        "failed" | "crashed" | "audit_failed" => 8,
        "cancelled" => 16,
        "started" => 32,
        "async_questions" | "async_input_requested" => 64,
        _ => 0,
    }
}

async fn unsubscribe(
    State(pool): State<SqlitePool>,
    Extension(s): Extension<PushService>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, StatusCode> {
    let owner = actor()?;
    let _guard = s
        .delivery_gate
        .lock()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    sqlx::query("DELETE FROM web_push_subscriptions WHERE id=? AND owner=?")
        .bind(id)
        .bind(owner)
        .execute(&pool)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(sqlx::FromRow)]
struct Delivery {
    id: i64,
    subscription_id: Uuid,
    owner: Uuid,
    sealed: Vec<u8>,
    agent_run_id: Uuid,
    attempt_id: Option<Uuid>,
    reference_id: Option<String>,
    kind: String,
    tries: i64,
    workspace_id: Uuid,
    session_id: Uuid,
    project_id: Uuid,
    issue_id: Uuid,
}

async fn actionable(pool: &SqlitePool, item: &Delivery) -> anyhow::Result<bool> {
    if item.kind == "started" {
        // The process really started even if the run ended before dispatch.
        Ok(true)
    } else if item.kind == "async_questions" {
        let (Some(attempt), Some(message)) = (item.attempt_id, &item.reference_id) else {
            return Ok(false);
        };
        // The Session question query owns answerability, including expiry at
        // Run termination. A Push service's TTL has no effect on it.
        Ok(super::sessions::questions::pending_batch(
            pool,
            item.session_id,
            item.agent_run_id,
            attempt,
            message,
        )
        .await?)
    } else if matches!(
        item.kind.as_str(),
        "input_requested" | "async_input_requested" | "approval_requested"
    ) {
        let kind = if item.kind == "async_input_requested" {
            "input_requested"
        } else {
            &item.kind
        };
        let pending = super::sessions::questions::pending_blocking(pool, item.workspace_id).await?;
        Ok(pending.iter().any(|e| {
            e["agent_run_id"].as_str() == Some(&item.agent_run_id.to_string())
                && e["run_attempt_id"].as_str()
                    == item.attempt_id.as_ref().map(Uuid::to_string).as_deref()
                && e["payload"]["type"] == kind
                && (e["payload"]["data"]["input_id"]
                    .as_str()
                    .or_else(|| e["payload"]["data"]["approval_id"].as_str()))
                    == item.reference_id.as_deref()
        }))
    } else {
        // A retry must not receive the previous attempt's completion notice.
        Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_runs r WHERE r.id=? AND r.status=? AND (SELECT id FROM agent_run_attempts WHERE agent_run_id=r.id ORDER BY attempt_number DESC LIMIT 1) IS ?)")
            .bind(item.agent_run_id).bind(&item.kind).bind(item.attempt_id).fetch_one(pool).await?)
    }
}
fn notification_url(item: &Delivery) -> String {
    let path = format!(
        "/projects/{}/issues/{}/workspaces/{}",
        item.project_id, item.issue_id, item.workspace_id
    );
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("session_id", &item.session_id.to_string());
    query.append_pair("agent_run_id", &item.agent_run_id.to_string());
    let question_kind = match item.kind.as_str() {
        "async_questions" => Some("async"),
        "input_requested" | "async_input_requested" => Some("input"),
        "approval_requested" => Some("approval"),
        _ => None,
    };
    if let (Some(kind), Some(attempt), Some(reference)) =
        (question_kind, item.attempt_id, item.reference_id.as_deref())
        && (1..=128).contains(&reference.len())
        && reference
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
    {
        query.append_pair("push_target", &format!("{kind}:{attempt}:{reference}"));
    }
    format!("{path}?{}", query.finish())
}

fn push_locale(locale: Option<&str>) -> &'static str {
    match locale.and_then(|locale| locale.split(['-', '_']).next()) {
        Some(language) if language.eq_ignore_ascii_case("ja") => "ja",
        _ => "en",
    }
}

fn body(kind: &str, locale: Option<&str>) -> &'static str {
    if push_locale(locale) == "ja" {
        return match kind {
            "started" => "エージェントの実行を開始しました。",
            "async_questions" | "async_input_requested" => {
                "実行を止めずに回答できる質問が届きました。LVKで質問を確認してください。"
            }
            "input_requested" => "回答待ちの質問があります。LVKを開いて回答してください。",
            "approval_requested" => "実行の承認を待っています。LVKで内容を確認してください。",
            "succeeded" => {
                "エージェントの実行が正常に終了しました。テスト・自動マージ・公開は別途確認が必要です。"
            }
            "cancelled" => {
                "エージェントの実行がキャンセルされました。詳細はLVKで確認してください。"
            }
            _ => "エージェントの実行が失敗または異常終了しました。詳細はLVKで確認してください。",
        };
    }
    match kind {
        "started" => "An agent run started.",
        "async_questions" | "async_input_requested" => {
            "A question arrived without pausing the run. Open LVK to review it."
        }
        "input_requested" => "A question is waiting for an answer. Open LVK to respond.",
        "approval_requested" => "A run is waiting for approval. Review in LVK.",
        "succeeded" => {
            "An agent run ended successfully. Tests, Integration and publication are separate."
        }
        "cancelled" => "An agent run was cancelled. Open LVK for details.",
        _ => "An agent run failed or ended abnormally. Open LVK for details.",
    }
}
fn delivery_policy(kind: &str) -> (u32, Urgency) {
    match kind {
        "started" => (30 * 60, Urgency::Normal),
        "cancelled" => (60 * 60, Urgency::Normal),
        "succeeded" => (12 * 60 * 60, Urgency::Normal),
        _ => (12 * 60 * 60, Urgency::High),
    }
}

fn push_message(
    config: &PushConfig,
    sub: &SubscriptionInfo,
    payload: &[u8],
    kind: &str,
    delivery_id: i64,
) -> anyhow::Result<WebPushMessage> {
    anyhow::ensure!(valid_subscription(sub), "Invalid subscription");
    let mut builder = WebPushMessageBuilder::new(sub);
    builder.set_vapid_signature(config.sign(sub)?);
    builder.set_payload(ContentEncoding::Aes128Gcm, payload);
    let (ttl, urgency) = delivery_policy(kind);
    builder.set_ttl(ttl);
    builder.set_urgency(urgency);
    builder.set_topic(URL_SAFE_NO_PAD.encode(&Sha256::digest(delivery_id.to_be_bytes())[..24]));
    Ok(builder.build()?)
}

async fn send(client: &reqwest::Client, message: WebPushMessage) -> anyhow::Result<u16> {
    let request = web_push::request_builder::build_request::<reqwest::Body>(message);
    let (parts, bytes) = request.into_parts();
    let mut request = client.post(parts.uri.to_string()).body(bytes);
    for (key, value) in &parts.headers {
        request = request.header(key.as_str(), value.as_bytes());
    }
    Ok(request.send().await?.status().as_u16())
}
async fn delivery_enabled(pool: &SqlitePool, item: &Delivery) -> anyhow::Result<bool> {
    let current: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM web_push_subscriptions s JOIN web_push_deliveries d ON d.subscription_id=s.id WHERE s.id=? AND s.sealed=? AND d.id=? AND d.finished=0 AND (s.event_mask & ?)!=0)",
        )
    .bind(item.subscription_id)
    .bind(&item.sealed)
    .bind(item.id)
    .bind(event_bit(&item.kind))
    .fetch_one(pool)
    .await?;
    Ok(current)
}

async fn project_deliveries(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    #[derive(sqlx::FromRow)]
    struct Candidate {
        subscription_id: Uuid,
        event_key: String,
        run_id: Uuid,
        attempt_id: Uuid,
        reference_id: Option<String>,
        kind: String,
        created_at: i64,
    }

    // Read without holding SQLite's writer lock. If a concurrent commit
    // invalidates the snapshot before the insert (e.g. consent changes), WAL
    // rejects the upgrade and the worker starts from a fresh snapshot next pass.
    let mut tx = pool.begin().await?;
    let subscribed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM web_push_subscriptions WHERE event_mask!=0)",
    )
    .fetch_one(&mut *tx)
    .await?;
    if subscribed {
        let pending = sqlx::query_as::<_, Candidate>(include_str!("web_push/project.sql"))
            .fetch_all(&mut *tx)
            .await?;
        if !pending.is_empty() {
            let mut insert = sqlx::QueryBuilder::new(
                "INSERT INTO web_push_deliveries(subscription_id,event_key,agent_run_id,attempt_id,reference_id,kind,created_at) ",
            );
            insert.push_values(pending, |mut row, job| {
                row.push_bind(job.subscription_id)
                    .push_bind(job.event_key)
                    .push_bind(job.run_id)
                    .push_bind(job.attempt_id)
                    .push_bind(job.reference_id)
                    .push_bind(job.kind)
                    .push_bind(job.created_at);
            });
            insert.push(" ON CONFLICT(subscription_id,event_key) DO NOTHING");
            insert.build().execute(&mut *tx).await?;
        }
    }
    tx.commit().await
}

async fn dispatch<F, Fut>(
    pool: &SqlitePool,
    service: &PushService,
    deliver: F,
) -> anyhow::Result<()>
where
    F: Fn(WebPushMessage) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<u16>>,
{
    {
        let _guard = service.delivery_gate.lock().await?;
        sqlx::query("DELETE FROM web_push_subscriptions WHERE created_at<unixepoch()-7776000")
            .execute(pool)
            .await?;
    }
    sqlx::query("UPDATE web_push_deliveries SET finished=1 WHERE finished=0 AND created_at<unixepoch()-3600").execute(pool).await?;
    // Expired jobs are not replayed after long outages; retained receipts bound
    // duplicate delivery. Canonical event replay is already idempotent.
    sqlx::query("DELETE FROM web_push_deliveries WHERE created_at<unixepoch()-604800")
        .execute(pool)
        .await?;
    let Ok(config) = service.config.as_ref() else {
        return Ok(());
    };
    let jobs = sqlx::query_as::<_, Delivery>("SELECT d.id,d.subscription_id,s.owner,s.sealed,d.agent_run_id,d.attempt_id,d.reference_id,d.kind,d.tries,r.workspace_id,r.session_id,l.project_id,l.issue_id FROM web_push_deliveries d JOIN web_push_subscriptions s ON s.id=d.subscription_id JOIN agent_runs r ON r.id=d.agent_run_id JOIN local_workspace_links l ON l.workspace_id=r.workspace_id AND l.project_id=s.project_id WHERE d.finished=0 AND d.next_at<=unixepoch() ORDER BY d.id LIMIT 32")
        .fetch_all(pool).await?;
    for item in jobs {
        // Serialise OFF/renewal with each bounded send, not with the whole batch.
        // Once OFF returns there is no in-flight sender for that subscription.
        let _guard = service.delivery_gate.lock().await?;
        let current = delivery_enabled(pool, &item).await?;
        if !current {
            continue;
        }
        let Some(value) = service
            .access
            .open_push_registration(&item.sealed, item.owner)
            .await
        else {
            sqlx::query("DELETE FROM web_push_subscriptions WHERE id=? AND sealed=?")
                .bind(item.subscription_id)
                .bind(&item.sealed)
                .execute(pool)
                .await?;
            continue;
        };
        if item.tries >= 5 {
            sqlx::query("UPDATE web_push_deliveries SET finished=1 WHERE id=?")
                .bind(item.id)
                .execute(pool)
                .await?;
            continue;
        }
        // Reserve before network I/O: restart can retry only after this lease.
        let claimed = sqlx::query("UPDATE web_push_deliveries SET tries=tries+1,next_at=unixepoch()+120 WHERE id=? AND tries=? AND finished=0 AND next_at<=unixepoch() AND created_at>unixepoch()-3600 AND EXISTS(SELECT 1 FROM web_push_subscriptions s WHERE s.id=web_push_deliveries.subscription_id AND s.sealed=? AND (s.event_mask & ?)!=0)")
            .bind(item.id).bind(item.tries).bind(&item.sealed).bind(event_bit(&item.kind)).execute(pool).await?.rows_affected();
        if claimed == 0 {
            continue;
        }
        let message = body(&item.kind, value.get("lvk_locale").and_then(Value::as_str));
        let sub = serde_json::from_value::<SubscriptionInfo>(value);
        let Ok(sub) = sub else {
            sqlx::query("DELETE FROM web_push_subscriptions WHERE id=? AND sealed=?")
                .bind(item.subscription_id)
                .bind(&item.sealed)
                .execute(pool)
                .await?;
            continue;
        };
        let url = notification_url(&item);
        let payload = serde_json::to_vec(
            &json!({"title":"LVK", "body":message, "tag":format!("lvk:{}",item.id), "url":url}),
        )?;
        let request = push_message(config, &sub, &payload, &item.kind, item.id);
        // Recheck the canonical state after reserving and preparing the push,
        // immediately before any request can leave the server.
        if !actionable(pool, &item).await? {
            sqlx::query("UPDATE web_push_deliveries SET finished=1 WHERE id=?")
                .bind(item.id)
                .execute(pool)
                .await?;
            continue;
        }
        let result = match request {
            Ok(request) => deliver(request).await,
            Err(e) => Err(e),
        };
        match result {
            Ok(404 | 410) => {
                sqlx::query("DELETE FROM web_push_subscriptions WHERE id=? AND sealed=?")
                    .bind(item.subscription_id)
                    .bind(&item.sealed)
                    .execute(pool)
                    .await?;
            }
            Ok(code) if (200..500).contains(&code) && code != 429 => {
                if code >= 300 {
                    tracing::warn!(
                        status = code,
                        "Web Push service rejected delivery; check VAPID subject and key"
                    );
                }
                sqlx::query("UPDATE web_push_deliveries SET finished=1 WHERE id=?")
                    .bind(item.id)
                    .execute(pool)
                    .await?;
            }
            _ => {
                sqlx::query("UPDATE web_push_deliveries SET next_at=unixepoch()+? WHERE id=?")
                    .bind(30_i64 * (1 << item.tries))
                    .bind(item.id)
                    .execute(pool)
                    .await?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
const CURRENT_MIGRATION: &str =
    include_str!("../../../db/migrations/20261202020000_web_push_current_events.sql");
#[cfg(test)]
const ISOLATION_MIGRATION: &str =
    include_str!("../../../db/migrations/20261202030000_web_push_isolate_registration.sql");

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn endpoint_allowlist_rejects_ssrf_and_redirect_tricks() {
        assert!(valid_endpoint("https://fcm.googleapis.com/fcm/send/token"));
        assert!(valid_endpoint("https://fcm.googleapis.com/wp/token"));
        assert!(valid_endpoint(
            "https://updates.push.services.mozilla.com/wpush/v2/token"
        ));
        assert!(valid_endpoint("https://web.push.apple.com/token"));
        for endpoint in [
            "http://fcm.googleapis.com/fcm/send/x",
            "https://127.0.0.1/fcm/send/x",
            "https://evil.example/x",
            "https://fcm.googleapis.com.evil.example/fcm/send/x",
            "https://user@fcm.googleapis.com/fcm/send/x",
            "https://fcm.googleapis.com:444/fcm/send/x",
            "https://fcm.googleapis.com/fcm/send/x#y",
            "https://fcm.googleapis.com/other",
        ] {
            assert!(!valid_endpoint(endpoint), "{endpoint}");
        }
    }
    #[test]
    fn notification_locales_normalize_and_fall_back_without_exposing_content() {
        for locale in ["ja", "ja-JP", "JA_jp"] {
            assert_eq!(push_locale(Some(locale)), "ja");
            assert_eq!(
                body("input_requested", Some(locale)),
                "回答待ちの質問があります。LVKを開いて回答してください。"
            );
        }
        for locale in [
            None,
            Some("en-US"),
            Some("fr"),
            Some("zh-TW"),
            Some("unsupported"),
        ] {
            assert_eq!(push_locale(locale), "en");
            assert_eq!(
                body("approval_requested", locale),
                body("approval_requested", Some("en"))
            );
        }
        assert!(body("succeeded", Some("ja")).contains("自動マージ・公開は別途"));
        assert!(body("cancelled", Some("ja")).contains("キャンセルされました"));
        assert!(!body("PRIVATE_RUN_CONTENT", Some("ja")).contains("PRIVATE"));
        assert!(body("crashed", Some("ja")).contains("失敗または異常終了"));
    }

    #[test]
    fn sealed_locale_metadata_keeps_legacy_subscription_shape_compatible() {
        let legacy = json!({"endpoint":"https://fcm.googleapis.com/fcm/send/fixture","keys":{"p256dh":"fixture","auth":"fixture"}});
        let mut localized = legacy.clone();
        localized["lvk_locale"] = json!("ja");
        let old: SubscriptionInfo = serde_json::from_value(legacy).unwrap();
        let new: SubscriptionInfo = serde_json::from_value(localized).unwrap();
        assert_eq!(
            serde_json::to_value(old).unwrap(),
            serde_json::to_value(new).unwrap()
        );
    }

    #[test]
    fn lock_screen_contains_no_project_or_question_content() {
        assert!(body("succeeded", None).contains("separate"));
        assert!(body("approval_requested", None).contains("Review in LVK"));
        assert!(body("crashed", None).contains("abnormally"));
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    async fn fixture() -> (SqlitePool, Uuid, Uuid, Uuid) {
        fixture_at("sqlite::memory:", true).await
    }
    async fn fixture_at(url: &str, migrate: bool) -> (SqlitePool, Uuid, Uuid, Uuid) {
        let pool = SqlitePool::connect(url).await.unwrap();
        sqlx::raw_sql("PRAGMA foreign_keys=ON;
            CREATE TABLE projects(id BLOB PRIMARY KEY);
            CREATE TABLE agent_runs(id BLOB PRIMARY KEY,workspace_id BLOB,session_id BLOB,status TEXT,provider_id TEXT,request_envelope TEXT,created_at TEXT);
            CREATE TABLE local_workspace_links(workspace_id BLOB,project_id BLOB,issue_id BLOB,updated_at TEXT DEFAULT (datetime('now','subsec')));
            CREATE TABLE local_issues(id BLOB,archive_link_revision INTEGER);
            CREATE TABLE generated_issue_workspaces(workspace_id BLOB,issue_id BLOB,eligibility_revision INTEGER,attempt_result TEXT);
            CREATE TABLE agent_run_attempts(id BLOB,agent_run_id BLOB,attempt_number INTEGER,status TEXT,finished_at TEXT);
            CREATE TABLE agent_run_state(agent_run_id BLOB,last_run_attempt_number INTEGER);
            CREATE TABLE agent_process_registry(run_attempt_id BLOB PRIMARY KEY,process_started_at TEXT);
            CREATE TABLE agent_question_answers(question_id TEXT PRIMARY KEY,session_id BLOB,request_id BLOB,result TEXT);
            CREATE TABLE agent_events(event_id BLOB PRIMARY KEY,agent_run_id BLOB,session_id BLOB,run_attempt_id BLOB,run_attempt_number INTEGER,sequence INTEGER,event_envelope TEXT,created_at TEXT);
            CREATE TABLE agent_run_commands(agent_run_id BLOB,created_at TEXT,command_envelope TEXT,command_id BLOB,delivery_status TEXT,idempotency_key TEXT);")
            .execute(&pool).await.unwrap();
        sqlx::raw_sql(include_str!(
            "../../../db/migrations/20261018180000_web_push.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        let project = Uuid::new_v4();
        let run = Uuid::new_v4();
        let attempt = Uuid::new_v4();
        sqlx::query("INSERT INTO projects VALUES(?)")
            .bind(project)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO agent_runs VALUES(?,?,?,'running','codex','{}',datetime('now'))")
            .bind(run)
            .bind(run)
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)",
        )
        .bind(run)
        .bind(project)
        .bind(Uuid::new_v4())
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,attempt_number,status) VALUES(?,?,1,'running')")
            .bind(attempt)
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO agent_run_state VALUES(?,1)")
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        for i in 0..2 {
            sqlx::query("INSERT INTO web_push_subscriptions(id,owner,project_id,endpoint_hash,sealed) VALUES(?,?,?,?,X'00')")
            .bind(Uuid::new_v4()).bind(Uuid::new_v4()).bind(project).bind(i.to_string()).execute(&pool).await.unwrap();
        }
        sqlx::raw_sql(include_str!(
            "../../../db/migrations/20261031180000_web_push_event_preferences.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        if migrate {
            sqlx::raw_sql(CURRENT_MIGRATION)
                .execute(&pool)
                .await
                .unwrap();
            isolate(&pool).await;
        }
        (pool, project, run, attempt)
    }
    async fn isolate(pool: &SqlitePool) {
        sqlx::raw_sql(ISOLATION_MIGRATION)
            .execute(pool)
            .await
            .unwrap();
    }

    async fn finish(pool: &SqlitePool, status: &str) {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("UPDATE agent_runs SET status=?")
            .bind(status)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("UPDATE agent_run_attempts SET status=?,finished_at=coalesce(finished_at,datetime('now','subsec'))")
            .bind(status).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn event(pool: &SqlitePool, run: Uuid, attempt: Uuid, sequence: i64, kind: &str) {
        let envelope = json!({"agent_run_id":run,"run_attempt_id":attempt,"payload":{"type":kind,"data":{"input_id":"question-1","approval_id":"approval-1","status":"succeeded"}}});
        canonical_event(pool, run, attempt, sequence, envelope).await;
    }
    async fn canonical_event(
        pool: &SqlitePool,
        run: Uuid,
        attempt: Uuid,
        sequence: i64,
        envelope: Value,
    ) {
        sqlx::query("INSERT INTO agent_events VALUES(?,?,?,?,1,?,?,datetime('now','subsec'))")
            .bind(Uuid::new_v4())
            .bind(run)
            .bind(run)
            .bind(attempt)
            .bind(sequence)
            .bind(envelope.to_string())
            .execute(pool)
            .await
            .unwrap();
    }

    async fn async_event(
        pool: &SqlitePool,
        run: Uuid,
        attempt: Uuid,
        sequence: i64,
        message: &str,
    ) {
        canonical_event(pool, run, attempt, sequence, json!({
            "payload":{"type":"provider_extension","data":{
                "provider_namespace":"codex","provider_event":"async_questions",
                "payload":{"schema_version":1,"message_id":message,"questions":[{"title":"private one"},{"title":"private two"}]}
            }}
        })).await;
    }

    async fn start_process(pool: &SqlitePool, attempt: Uuid) {
        sqlx::query("INSERT OR IGNORE INTO agent_process_registry VALUES(?,NULL)")
            .bind(attempt)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("UPDATE agent_process_registry SET process_started_at=coalesce(process_started_at,datetime('now','subsec')) WHERE run_attempt_id=?")
            .bind(attempt).execute(pool).await.unwrap();
    }
    async fn count(pool: &SqlitePool) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM web_push_deliveries")
            .fetch_one(pool)
            .await
            .unwrap()
    }
    async fn projected_count(pool: &SqlitePool) -> i64 {
        project_deliveries(pool).await.unwrap();
        count(pool).await
    }
    async fn job(pool: &SqlitePool) -> Delivery {
        project_deliveries(pool).await.unwrap();
        sqlx::query_as("SELECT d.*,s.owner,s.sealed,r.workspace_id,r.session_id,l.project_id,l.issue_id FROM web_push_deliveries d JOIN web_push_subscriptions s ON s.id=d.subscription_id JOIN agent_runs r ON r.id=d.agent_run_id JOIN local_workspace_links l ON l.workspace_id=r.workspace_id ORDER BY d.id LIMIT 1")
            .fetch_one(pool).await.unwrap()
    }
    #[tokio::test]
    async fn upgrade_preserves_consents_queued_jobs_and_tag_sequence_without_replay() {
        let (pool, _, run, attempt) = fixture_at("sqlite::memory:", false).await;
        sqlx::query("UPDATE web_push_subscriptions SET event_mask=7,created_at=1710000000 WHERE endpoint_hash='0'")
            .execute(&pool).await.unwrap();
        sqlx::query("UPDATE web_push_subscriptions SET event_mask=0 WHERE endpoint_hash='1'")
            .execute(&pool)
            .await
            .unwrap();
        event(&pool, run, attempt, 1, "input_requested").await;
        event(&pool, run, attempt, 2, "approval_requested").await;
        start_process(&pool, attempt).await; // Past starts and questions aren't backfilled.
        async_event(&pool, run, attempt, 3, "past-message").await;
        sqlx::query("UPDATE web_push_deliveries SET tries=2,next_at=1810000000,finished=1 WHERE kind='input_requested'")
            .execute(&pool)
            .await
            .unwrap();
        let before: Vec<(i64, Uuid, String, i64, i64, i64, i64)> = sqlx::query_as(
            "SELECT id,subscription_id,event_key,tries,next_at,created_at,finished FROM web_push_deliveries ORDER BY id",
        ).fetch_all(&pool).await.unwrap();
        sqlx::query("UPDATE sqlite_sequence SET seq=500 WHERE name='web_push_deliveries'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::raw_sql(CURRENT_MIGRATION)
            .execute(&pool)
            .await
            .unwrap();
        let after = sqlx::query_as(
            "SELECT id,subscription_id,event_key,tries,next_at,created_at,finished FROM web_push_deliveries ORDER BY id",
        ).fetch_all(&pool).await.unwrap();
        assert_eq!(before, after);
        let first: (Uuid, i64, i64, Vec<u8>) = sqlx::query_as(
            "SELECT id,event_mask,created_at,sealed FROM web_push_subscriptions WHERE endpoint_hash='0'",
        ).fetch_one(&pool).await.unwrap();
        assert_eq!(first, (before[0].1, 103, 1710000000, vec![0]));
        let off: i64 = sqlx::query_scalar(
            "SELECT event_mask FROM web_push_subscriptions WHERE endpoint_hash='1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(off, 96);
        assert_eq!(count(&pool).await, 2);
        assert!(
            sqlx::query("PRAGMA foreign_key_check")
                .fetch_all(&pool)
                .await
                .unwrap()
                .is_empty()
        );
        async_event(&pool, run, attempt, 4, "new-message").await;
        let newest: i64 = sqlx::query_scalar("SELECT max(id) FROM web_push_deliveries")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(newest, 502);
        sqlx::query("DELETE FROM web_push_subscriptions WHERE id=?")
            .bind(before[0].1)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(count(&pool).await, 1);
    }

    #[tokio::test]
    async fn migration_reclassifies_in_flight_native_nonblocking_questions_only() {
        let (pool, _, run, attempt) = fixture_at("sqlite::memory:", false).await;
        for (sequence, input_id, blocking) in
            [(1, "async", false), (2, "plan", true), (3, "sent", false)]
        {
            canonical_event(
                &pool,
                run,
                attempt,
                sequence,
                json!({
                    "agent_run_id": run, "run_attempt_id": attempt,
                    "payload":{"type":"input_requested","data":{
                        "input_id":input_id,"provider_metadata":{"params":{"isBlocking":blocking}}
                    }}
                }),
            )
            .await;
        }
        sqlx::query(
            "UPDATE web_push_deliveries SET tries=2,next_at=2400,finished=(reference_id='sent')",
        )
        .execute(&pool)
        .await
        .unwrap();
        type Receipt = (i64, Uuid, String, i64, i64, i64);
        let receipts = "SELECT id,subscription_id,event_key,tries,next_at,finished FROM web_push_deliveries ORDER BY id";
        let before = sqlx::query_as::<_, Receipt>(receipts)
            .fetch_all(&pool)
            .await
            .unwrap();
        sqlx::raw_sql(CURRENT_MIGRATION)
            .execute(&pool)
            .await
            .unwrap();
        let after = sqlx::query_as::<_, Receipt>(receipts)
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(before, after);
        let mut deliveries = sqlx::query_as::<_, Delivery>("SELECT d.*,s.owner,s.sealed,r.workspace_id,r.session_id,l.project_id,l.issue_id FROM web_push_deliveries d JOIN web_push_subscriptions s ON s.id=d.subscription_id JOIN agent_runs r ON r.id=d.agent_run_id JOIN local_workspace_links l ON l.workspace_id=r.workspace_id WHERE s.endpoint_hash='0' ORDER BY d.id")
            .fetch_all(&pool).await.unwrap();
        let sent = deliveries.pop().unwrap();
        let plan = deliveries.pop().unwrap();
        let nonblocking = deliveries.pop().unwrap();
        assert_eq!(sent.kind, "input_requested");
        assert_eq!(plan.kind, "input_requested");
        assert_eq!(nonblocking.kind, "async_input_requested");
        for (mask, blocking, asynchronous) in
            [(1, true, false), (64, false, true), (65, true, true)]
        {
            sqlx::query("UPDATE web_push_subscriptions SET event_mask=? WHERE endpoint_hash='0'")
                .bind(mask)
                .execute(&pool)
                .await
                .unwrap();
            assert_eq!(delivery_enabled(&pool, &plan).await.unwrap(), blocking);
            assert_eq!(
                delivery_enabled(&pool, &nonblocking).await.unwrap(),
                asynchronous
            );
            assert!(!delivery_enabled(&pool, &sent).await.unwrap());
        }
    }

    #[tokio::test]
    async fn isolation_cutover_preserves_outbox_and_never_backfills_preexisting_sources() {
        let (pool, _, run, attempt) = fixture_at("sqlite::memory:", false).await;
        sqlx::raw_sql(CURRENT_MIGRATION)
            .execute(&pool)
            .await
            .unwrap();
        event(&pool, run, attempt, 1, "approval_requested").await;
        start_process(&pool, attempt).await;
        // No row was admitted for these source events before the migration.
        sqlx::query("DELETE FROM web_push_deliveries WHERE kind='started'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE web_push_deliveries SET tries=2,next_at=1900000000,finished=1")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE sqlite_sequence SET seq=500 WHERE name='web_push_deliveries'")
            .execute(&pool)
            .await
            .unwrap();

        isolate(&pool).await;
        assert_eq!(projected_count(&pool).await, 2);
        async_event(&pool, run, attempt, 2, "after-migration").await;
        assert_eq!(projected_count(&pool).await, 4);
        let receipts: Vec<(i64, i64, i64, i64)> = sqlx::query_as(
            "SELECT id,tries,next_at,finished FROM web_push_deliveries WHERE kind='approval_requested' ORDER BY id",
        ).fetch_all(&pool).await.unwrap();
        assert_eq!(receipts, vec![(1, 2, 1900000000, 1), (2, 2, 1900000000, 1)]);
        let high: i64 = sqlx::query_scalar("SELECT max(id) FROM web_push_deliveries")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(high, 502);
    }

    #[tokio::test]
    async fn origin_writes_survive_outbox_full_and_worker_recovers_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!(
            "sqlite://{}?mode=rwc",
            dir.path().join("push.sqlite").display()
        );
        let (pool, _, run, attempt) = fixture_at(&url, true).await;
        // Sequence overflow is real SQLITE_FULL even though the source tables remain writable.
        let updated = sqlx::query(
            "UPDATE sqlite_sequence SET seq=9223372036854775807 WHERE name='web_push_deliveries'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(updated.rows_affected(), 1);
        start_process(&pool, attempt).await;
        event(&pool, run, attempt, 1, "input_requested").await;
        async_event(&pool, run, attempt, 2, "batch-during-failure").await;
        finish(&pool, "succeeded").await;
        let error = project_deliveries(&pool).await.unwrap_err();
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some("13")
        );
        assert_eq!(count(&pool).await, 0);
        pool.close().await;

        let reopened = SqlitePool::connect(&url).await.unwrap();
        assert!(project_deliveries(&reopened).await.is_err());
        sqlx::query("DELETE FROM sqlite_sequence WHERE name='web_push_deliveries'")
            .execute(&reopened)
            .await
            .unwrap();
        for _ in 0..2 {
            assert_eq!(projected_count(&reopened).await, 8);
        }
        let jobs: Vec<String> =
            sqlx::query_scalar("SELECT DISTINCT kind FROM web_push_deliveries ORDER BY kind")
                .fetch_all(&reopened)
                .await
                .unwrap();
        assert_eq!(
            jobs,
            ["async_questions", "input_requested", "started", "succeeded"]
        );
        let expired: Delivery = sqlx::query_as("SELECT d.*,s.owner,s.sealed,r.workspace_id,r.session_id,l.project_id,l.issue_id FROM web_push_deliveries d JOIN web_push_subscriptions s ON s.id=d.subscription_id JOIN agent_runs r ON r.id=d.agent_run_id JOIN local_workspace_links l ON l.workspace_id=r.workspace_id WHERE d.kind='async_questions' LIMIT 1")
            .fetch_one(&reopened).await.unwrap();
        assert!(!actionable(&reopened, &expired).await.unwrap());
    }

    #[tokio::test]
    async fn late_admission_respects_subscription_opt_in_and_backlog_age() {
        let (pool, project, run, attempt) = fixture().await;
        sqlx::query("UPDATE web_push_subscriptions SET event_mask=0")
            .execute(&pool)
            .await
            .unwrap();
        async_event(&pool, run, attempt, 1, "before-opt-in").await;
        sqlx::query("UPDATE web_push_subscriptions SET event_mask=64 WHERE endpoint_hash='0'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO web_push_subscriptions(id,owner,project_id,endpoint_hash,sealed) VALUES(?,?,?,'new',X'00')")
            .bind(Uuid::new_v4()).bind(Uuid::new_v4()).bind(project).execute(&pool).await.unwrap();
        async_event(&pool, run, attempt, 2, "stale").await;
        sqlx::query(
            "UPDATE agent_events SET created_at=datetime('now','-2 hours') WHERE sequence=2",
        )
        .execute(&pool)
        .await
        .unwrap();
        async_event(&pool, run, attempt, 3, "after-opt-in").await;
        assert_eq!(projected_count(&pool).await, 2);
        let references: Vec<String> =
            sqlx::query_scalar("SELECT DISTINCT reference_id FROM web_push_deliveries")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(references, ["after-opt-in"]);
    }

    #[tokio::test]
    async fn sources_in_one_clock_tick_respect_the_order_of_all_admission_boundaries() {
        for boundary in ["migration", "registration", "opt-in", "link", "relink"] {
            let (pool, _, old_run, old_attempt) = fixture().await;
            let new_run = Uuid::new_v4();
            let new_attempt = Uuid::new_v4();
            sqlx::query("INSERT INTO agent_runs SELECT ?,workspace_id,session_id,status,provider_id,request_envelope,created_at FROM agent_runs WHERE id=?")
                .bind(new_run).bind(old_run).execute(&pool).await.unwrap();
            sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,attempt_number,status) VALUES(?,?,1,'running')")
                .bind(new_attempt).bind(new_run).execute(&pool).await.unwrap();
            sqlx::query("DELETE FROM web_push_subscriptions WHERE endpoint_hash='1'")
                .execute(&pool)
                .await
                .unwrap();

            let after_old = match boundary {
                "migration" => "UPDATE web_push_projection SET boundary=(
                    SELECT json_array(unixepoch('subsec'),json_group_array(source_id))
                    FROM agent_runtime_current_tick_sources
                );",
                "registration" => "INSERT INTO web_push_subscriptions(id,owner,project_id,endpoint_hash,sealed)
                    SELECT randomblob(16),randomblob(16),project_id,'fresh',X'00' FROM fixture_links;",
                "opt-in" => "UPDATE web_push_subscriptions SET event_mask=127;",
                "link" => "INSERT INTO local_workspace_links(workspace_id,project_id,issue_id)
                    SELECT workspace_id,project_id,issue_id FROM fixture_links;",
                "relink" => "UPDATE local_workspace_links SET issue_id=randomblob(16);",
                _ => unreachable!(),
            };
            // SQLite keeps 'now' constant throughout a single statement. This
            // test trigger lets every source and the real boundary triggers use
            // the exact same millisecond, in observable write order.
            let persist = |run: &str, attempt: &str| {
                format!(
                    r#"
                    INSERT INTO agent_events VALUES(randomblob(16),NEW.{run},NEW.{run},NEW.{attempt},
                        1,1,'{{"payload":{{"type":"input_requested","data":{{"input_id":"question"}}}}}}',
                        datetime('now','subsec'));
                    INSERT INTO agent_process_registry VALUES(NEW.{attempt},datetime('now','subsec'));
                    UPDATE agent_run_attempts SET status='succeeded',finished_at=datetime('now','subsec')
                        WHERE id=NEW.{attempt};
                    UPDATE agent_runs SET status='succeeded' WHERE id=NEW.{run};"#
                )
            };
            // Only the fixed fixture statements above are interpolated.
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                "CREATE TABLE fixture_links AS SELECT workspace_id,project_id,issue_id FROM local_workspace_links;
                 CREATE TABLE fixture_tick(old_run,old_attempt,new_run,new_attempt);
                 CREATE TRIGGER fixture_record_in_one_tick AFTER INSERT ON fixture_tick BEGIN
                    {} {after_old} {}
                 END;",
                persist("old_run", "old_attempt"), persist("new_run", "new_attempt"),
            ))).execute(&pool).await.unwrap();
            if boundary == "registration" {
                sqlx::query("DELETE FROM web_push_subscriptions")
                    .execute(&pool)
                    .await
                    .unwrap();
            } else if boundary == "opt-in" {
                sqlx::query("UPDATE web_push_subscriptions SET event_mask=0")
                    .execute(&pool)
                    .await
                    .unwrap();
            } else if boundary == "link" {
                sqlx::query("DELETE FROM local_workspace_links")
                    .execute(&pool)
                    .await
                    .unwrap();
            }

            sqlx::query("INSERT INTO fixture_tick VALUES(?,?,?,?)")
                .bind(old_run)
                .bind(old_attempt)
                .bind(new_run)
                .bind(new_attempt)
                .execute(&pool)
                .await
                .unwrap();
            for _ in 0..2 {
                assert_eq!(projected_count(&pool).await, 3, "{boundary}");
            }
            let jobs: Vec<(Uuid, String)> =
                sqlx::query_as("SELECT agent_run_id,kind FROM web_push_deliveries ORDER BY id")
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            assert_eq!(
                jobs,
                vec![
                    (new_run, "started".into()),
                    (new_run, "input_requested".into()),
                    (new_run, "succeeded".into()),
                ],
                "{boundary}"
            );
        }
    }

    #[tokio::test]
    async fn process_start_is_distinct_from_queue_and_progress_and_occurs_once_per_run() {
        let (pool, _, run, attempt) = fixture().await;
        sqlx::query("UPDATE agent_runs SET provider_id='claude_code',status='starting'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO agent_process_registry VALUES(?,NULL)")
            .bind(attempt)
            .execute(&pool)
            .await
            .unwrap();
        event(&pool, run, attempt, 1, "lifecycle_changed").await;
        assert_eq!(projected_count(&pool).await, 0);
        start_process(&pool, attempt).await;
        start_process(&pool, attempt).await;
        let next = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,attempt_number,status) VALUES(?,?,2,'running')")
            .bind(next)
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        start_process(&pool, next).await;
        assert_eq!(projected_count(&pool).await, 2);
        let item = job(&pool).await;
        assert_eq!(item.kind, "started");
        assert_eq!(item.attempt_id, Some(attempt));
        finish(&pool, "succeeded").await;
        assert!(actionable(&pool, &item).await.unwrap());
        assert_eq!(projected_count(&pool).await, 4);
    }

    #[tokio::test]
    async fn async_delivers_one_batch_until_every_pending_question_is_answered() {
        let (pool, _, run, attempt) = fixture().await;
        async_event(&pool, run, attempt, 1, "message-1").await;
        async_event(&pool, run, attempt, 2, "message-1").await;
        assert_eq!(projected_count(&pool).await, 2);
        let item = job(&pool).await;
        assert_eq!(item.kind, "async_questions");
        assert!(actionable(&pool, &item).await.unwrap());
        let status: String = sqlx::query_scalar("SELECT status FROM agent_runs")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(status, "running");
        for index in 0..2 {
            sqlx::query("INSERT INTO agent_question_answers VALUES(?,?,?,'{}')")
                .bind(format!("{attempt}:message-1:{index}"))
                .bind(run)
                .bind(Uuid::new_v4())
                .execute(&pool)
                .await
                .unwrap();
            assert_eq!(actionable(&pool, &item).await.unwrap(), index == 0);
        }
        async_event(&pool, run, attempt, 3, "message-2").await;
        let item = Delivery {
            reference_id: Some("message-2".into()),
            ..item
        };
        assert!(actionable(&pool, &item).await.unwrap());
        finish(&pool, "succeeded").await;
        assert!(!actionable(&pool, &item).await.unwrap());
        sqlx::query("UPDATE agent_run_attempts SET status='running',finished_at=NULL")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE agent_runs SET status='running'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(actionable(&pool, &item).await.unwrap());
        sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,attempt_number,status) VALUES(?,?,2,'running')")
            .bind(Uuid::new_v4())
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        assert!(!actionable(&pool, &item).await.unwrap());
    }

    #[tokio::test]
    async fn identified_answer_never_suppresses_other_questions_with_the_same_title() {
        let (pool, _, run, attempt) = fixture().await;
        for (sequence, id) in [(1, "batch-1"), (2, "batch-2")] {
            canonical_event(
                &pool,
                run,
                attempt,
                sequence,
                json!({
                    "payload":{"type":"provider_extension","data":{
                        "provider_namespace":"codex","provider_event":"async_questions",
                        "payload":{"schema_version":1,"message_id":id,"questions":[
                            {"title":"Choose a port"},{"title":"Choose a port"}
                        ]}
                    }}
                }),
            )
            .await;
        }
        let modern = format!(
            "Question: Choose a port\nAnswer: 8443\n\nLVK question: {attempt}:batch-1:0\nLVK question answer: {}",
            Uuid::new_v4()
        );
        let message = |content: &str| {
            json!({
                "payload":{"type":"message","data":{"message":{"role":"user","content":content}}}
            })
        };
        canonical_event(&pool, run, attempt, 3, message(&modern)).await;
        let pending = super::super::sessions::questions::pending(&pool, run)
            .await
            .unwrap();
        assert_eq!(pending.len(), 3);
        assert!(
            !pending
                .iter()
                .any(|q| q.id == format!("{attempt}:batch-1:0"))
        );
        assert!(
            pending
                .iter()
                .any(|q| q.id == format!("{attempt}:batch-1:1"))
        );
        let first = job(&pool).await;
        assert!(actionable(&pool, &first).await.unwrap());
        let other = Delivery {
            reference_id: Some("batch-2".into()),
            ..first
        };
        assert!(actionable(&pool, &other).await.unwrap());
        // Old Workspace clients did not include IDs. Keep their title match.
        canonical_event(
            &pool,
            run,
            attempt,
            4,
            message("Question: Choose a port\nAnswer: 9443"),
        )
        .await;
        assert!(
            super::super::sessions::questions::pending(&pool, run)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(!actionable(&pool, &other).await.unwrap());
    }

    #[tokio::test]
    async fn notification_links_include_the_exact_batch_and_attempt() {
        let (pool, _, run, attempt) = fixture().await;
        async_event(&pool, run, attempt, 1, "z-first-batch").await;
        async_event(&pool, run, attempt, 2, "a-later-batch").await;
        sqlx::query(
            "UPDATE agent_events SET created_at=(SELECT min(created_at) FROM agent_events)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let first = job(&pool).await;
        let url =
            url::Url::parse(&format!("https://lvk.example{}", notification_url(&first))).unwrap();
        let params = url
            .query_pairs()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(params["agent_run_id"], run.to_string());
        assert_eq!(
            params["push_target"],
            format!("async:{attempt}:z-first-batch")
        );
        let invalid = Delivery {
            reference_id: Some("bad&session_id=foreign".into()),
            ..first
        };
        assert!(!notification_url(&invalid).contains("push_target"));
    }

    #[tokio::test]
    async fn codex_plan_waiter_and_native_nonblocking_waiter_use_separate_preferences() {
        use executors::{
            executors::provider_adapter::DirectProvider,
            runtime::{
                NativeAuditChannel, NativeAuditDirection, NativeAuditFrame, NativeAuditMetadata,
                NativeAuditWriter,
            },
        };

        let (pool, _, run, attempt) = fixture().await;
        sqlx::query("UPDATE web_push_subscriptions SET event_mask=1 WHERE endpoint_hash='0'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE web_push_subscriptions SET event_mask=64 WHERE endpoint_hash='1'")
            .execute(&pool)
            .await
            .unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let provider = DirectProvider::Codex;
        let writer = NativeAuditWriter::create_in(
            tmp.path(),
            NativeAuditMetadata {
                session_id: run,
                agent_run_id: run,
                turn_id: Uuid::new_v4(),
                run_attempt_id: attempt,
                run_attempt_number: 1,
                provider_id: provider.id().into(),
                runtime_profile_id: "fixture".into(),
                workspace_path: String::new(),
                runtime_version: None,
                protocol_version: None,
                adapter_version: provider.versions().adapter.into(),
                mapper_version: provider.versions().mapper.into(),
                created_at: chrono::Utc::now(),
            },
        )
        .unwrap();
        for (sequence, blocking, kind) in [
            (1, true, "input_requested"),
            (2, false, "async_input_requested"),
        ] {
            let native = json!({
                "type":"input_requested","input_id":format!("waiter-{sequence}"),"prompt":"Choice?",
                "provider_metadata": {"id":73,"method":"item/tool/requestUserInput","params":{
                    "threadId":"root","turnId":"turn","itemId":"item","isBlocking":blocking,
                    "questions":[{"id":"native-q","question":"Choice?"}]
                }}
            });
            let frame = NativeAuditFrame::from_bytes(
                sequence,
                chrono::Utc::now(),
                NativeAuditDirection::Output,
                NativeAuditChannel::Stdout,
                "application/json",
                Uuid::new_v4(),
                native.to_string().as_bytes(),
            );
            let decoded = provider.decode_native_frame(&frame).unwrap();
            let mapped = provider
                .project_provider_event(&decoded, writer.manifest())
                .unwrap();
            assert_eq!(mapped.durable_events.len(), 1);
            canonical_event(
                &pool,
                run,
                attempt,
                sequence as i64,
                json!(mapped.durable_events[0]),
            )
            .await;
            project_deliveries(&pool).await.unwrap();
            let row: (String, String) = sqlx::query_as("SELECT d.kind,s.endpoint_hash FROM web_push_deliveries d JOIN web_push_subscriptions s ON s.id=d.subscription_id ORDER BY d.id DESC LIMIT 1")
                .fetch_one(&pool).await.unwrap();
            assert_eq!(row, (kind.into(), (sequence - 1).to_string()));
            assert_eq!(projected_count(&pool).await, sequence as i64);
        }
        assert!(actionable(&pool, &job(&pool).await).await.unwrap());
    }

    async fn dispatch_fixture(pool: &SqlitePool) -> (tempfile::TempDir, PushService) {
        let dir = tempfile::tempdir().unwrap();
        let access = server_access::test_support::access(
            pool.clone(),
            dir.path().to_owned(),
            json!({"keys":[]}),
        )
        .await;
        let cookie = server_access::test_support::web_session(&access).await;
        sqlx::query("DELETE FROM web_push_subscriptions")
            .execute(pool)
            .await
            .unwrap();
        let service = PushService {
            access: access.clone(),
            config: vapid::load(pool, dir.path(), access.public_url(), None, None)
                .await
                .map(Arc::new),
            delivery_gate: Arc::new(DeliveryGate::new(dir.path())),
        };
        let browser = access.layer(Router::new().route("/api/fixture", get(
            |Extension(access): Extension<server_access::Access>, State(pool): State<SqlitePool>| async move {
                use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
                let subscriber = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap();
                let value = json!({
                    "endpoint":"https://fcm.googleapis.com/fcm/send/fixture",
                    "keys":{"p256dh":URL_SAFE_NO_PAD.encode(subscriber.public_key().as_ref()),"auth":URL_SAFE_NO_PAD.encode([0;16])}
                });
                let owner = actor().unwrap();
                let sealed = access.seal_push_registration(value).unwrap();
                sqlx::query("INSERT INTO web_push_subscriptions(id,owner,project_id,endpoint_hash,sealed) SELECT ?,?,id,'dispatch',? FROM projects")
                    .bind(Uuid::new_v4()).bind(owner).bind(sealed).execute(&pool).await.unwrap();
                StatusCode::NO_CONTENT
            }
        )).with_state(pool.clone()).layer(Extension(access.clone())));
        let response = tower::ServiceExt::oneshot(
            browser,
            axum::http::Request::builder()
                .uri("/api/fixture")
                .header("host", "203.0.113.7:8443")
                .header("cookie", cookie)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        (dir, service)
    }

    #[tokio::test]
    async fn dispatch_sends_live_async_question_and_suppresses_unanswered_expired_question() {
        let (pool, _, run, attempt) = fixture().await;
        let (_dir, service) = dispatch_fixture(&pool).await;
        sqlx::query("UPDATE web_push_subscriptions SET event_mask=64")
            .execute(&pool)
            .await
            .unwrap();
        async_event(&pool, run, attempt, 1, "live").await;
        let sends = std::cell::Cell::new(0);
        let transport = |message| {
            let request = web_push::request_builder::build_request::<reqwest::Body>(message);
            assert_eq!(request.headers()["TTL"], "43200");
            assert_eq!(request.headers()["Urgency"], "high");
            sends.set(sends.get() + 1);
            std::future::ready(Ok(201))
        };
        project_deliveries(&pool).await.unwrap();
        dispatch(&pool, &service, transport).await.unwrap();
        assert_eq!(sends.get(), 1);

        async_event(&pool, run, attempt, 2, "answered").await;
        for index in 0..2 {
            sqlx::query("INSERT INTO agent_question_answers VALUES(?,?,?,'{}')")
                .bind(format!("{attempt}:answered:{index}"))
                .bind(run)
                .bind(Uuid::new_v4())
                .execute(&pool)
                .await
                .unwrap();
        }
        project_deliveries(&pool).await.unwrap();
        dispatch(&pool, &service, transport).await.unwrap();
        assert_eq!(sends.get(), 1);

        async_event(&pool, run, attempt, 3, "before-finish").await;
        async_event(&pool, run, attempt, 4, "expired").await;
        let terminate_after_first_send = |message| {
            let pool = &pool;
            let sends = &sends;
            async move {
                let request = web_push::request_builder::build_request::<reqwest::Body>(message);
                assert_eq!(request.headers()["TTL"], "43200");
                sends.set(sends.get() + 1);
                assert_eq!(
                    sends.get(),
                    2,
                    "dispatch sent the question which expired in this batch"
                );
                // The dispatcher has already loaded both jobs. Finish the run
                // while processing the earlier push, before checking the next.
                let mut tx = pool.begin().await?;
                sqlx::query("UPDATE agent_runs SET status='succeeded'")
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("UPDATE agent_run_attempts SET status='succeeded'")
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
                Ok(201)
            }
        };
        project_deliveries(&pool).await.unwrap();
        dispatch(&pool, &service, terminate_after_first_send)
            .await
            .unwrap();
        assert_eq!(sends.get(), 2);
        let queued: Vec<(String, i64)> =
            sqlx::query_as("SELECT reference_id,finished FROM web_push_deliveries ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(
            queued,
            vec![
                ("live".into(), 1),
                ("answered".into(), 1),
                ("before-finish".into(), 1),
                ("expired".into(), 1)
            ]
        );
    }

    #[tokio::test]
    async fn dispatch_uses_event_headers_retries_transient_failure_and_removes_expired_device() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (pool, _, _, attempt) = fixture().await;
        let (dir, service) = dispatch_fixture(&pool).await;
        start_process(&pool, attempt).await;
        project_deliveries(&pool).await.unwrap();
        let sends = AtomicUsize::new(0);
        let transport = |message| {
            let request = web_push::request_builder::build_request::<reqwest::Body>(message);
            assert_eq!(request.headers()["TTL"], "1800");
            assert_eq!(request.headers()["Urgency"], "normal");
            let code = [503, 429, 410][sends.fetch_add(1, Ordering::SeqCst)];
            std::future::ready(Ok(code))
        };
        let separate_process_gate = DeliveryGate::new(dir.path());
        let in_transport = tokio::sync::Notify::new();
        let release_transport = tokio::sync::Notify::new();
        let (delivery, ()) = tokio::join!(
            dispatch(&pool, &service, |message| {
                let result = transport(message);
                async {
                    in_transport.notify_one();
                    release_transport.notified().await;
                    result.await
                }
            }),
            async {
                // A different service process has its own in-memory mutex.
                // The file lock must still prevent changing consent mid-send.
                in_transport.notified().await;
                assert!(
                    tokio::time::timeout(Duration::from_millis(100), separate_process_gate.lock())
                        .await
                        .is_err()
                );
                release_transport.notify_one();
            }
        );
        delivery.unwrap();
        drop(separate_process_gate.lock().await.unwrap());
        project_deliveries(&pool).await.unwrap();
        dispatch(&pool, &service, transport).await.unwrap();
        assert_eq!(sends.load(Ordering::SeqCst), 1);
        for expected_tries in 1..=2 {
            let (tries, finished, deferred): (i64, i64, bool) = sqlx::query_as(
                "SELECT tries,finished,next_at>unixepoch() FROM web_push_deliveries",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!((tries, finished, deferred), (expected_tries, 0, true));
            sqlx::query("UPDATE web_push_deliveries SET next_at=unixepoch()")
                .execute(&pool)
                .await
                .unwrap();
            project_deliveries(&pool).await.unwrap();
            dispatch(&pool, &service, transport).await.unwrap();
        }
        assert_eq!(sends.load(Ordering::SeqCst), 3);
        assert_eq!(projected_count(&pool).await, 0);
        let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM web_push_subscriptions")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(remaining, 0);
    }

    #[test]
    fn every_event_sets_ttl_and_urgency_headers() {
        use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};

        let dir = tempfile::tempdir().unwrap();
        let config = vapid::test_config(dir.path());
        let subscriber = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap();
        let subscription = SubscriptionInfo::new(
            "https://web.push.apple.com/fixture".into(),
            URL_SAFE_NO_PAD.encode(subscriber.public_key().as_ref()),
            URL_SAFE_NO_PAD.encode([0; 16]),
        );
        for (kind, ttl, urgency) in [
            ("started", "1800", "normal"),
            ("succeeded", "43200", "normal"),
            ("failed", "43200", "high"),
            ("crashed", "43200", "high"),
            ("audit_failed", "43200", "high"),
            ("cancelled", "3600", "normal"),
            ("input_requested", "43200", "high"),
            ("async_questions", "43200", "high"),
            ("async_input_requested", "43200", "high"),
            ("approval_requested", "43200", "high"),
        ] {
            let message = push_message(&config, &subscription, b"fixture", kind, 1).unwrap();
            let request = web_push::request_builder::build_request::<reqwest::Body>(message);
            assert_eq!(request.headers()["TTL"], ttl, "{kind}");
            assert_eq!(request.headers()["Urgency"], urgency, "{kind}");
        }
    }

    #[tokio::test]
    async fn persisted_preferences_survive_database_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!(
            "sqlite://{}?mode=rwc",
            dir.path().join("push.sqlite").display()
        );
        let (pool, _, run, attempt) = fixture_at(&url, true).await;
        let id: Uuid = sqlx::query_scalar("SELECT id FROM web_push_subscriptions LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE web_push_subscriptions SET event_mask=0 WHERE id=?")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
        let reopened = SqlitePool::connect(&url).await.unwrap();
        let mask: i64 =
            sqlx::query_scalar("SELECT event_mask FROM web_push_subscriptions WHERE id=?")
                .bind(id)
                .fetch_one(&reopened)
                .await
                .unwrap();
        assert_eq!(mask, 0);
        event(&reopened, run, attempt, 1, "input_requested").await;
        assert_eq!(projected_count(&reopened).await, 1);
        reopened.close().await;
    }

    #[tokio::test]
    async fn delivery_checks_latest_preferences_and_consumed_receipts() {
        let (pool, _, _, _) = fixture().await;
        finish(&pool, "succeeded").await;
        let item = job(&pool).await;
        assert!(delivery_enabled(&pool, &item).await.unwrap());
        sqlx::query("UPDATE web_push_subscriptions SET event_mask=0 WHERE id=?")
            .bind(item.subscription_id)
            .execute(&pool)
            .await
            .unwrap();
        assert!(!delivery_enabled(&pool, &item).await.unwrap());
        sqlx::query("UPDATE web_push_subscriptions SET event_mask=127 WHERE id=?")
            .bind(item.subscription_id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE web_push_deliveries SET finished=1 WHERE id=?")
            .bind(item.id)
            .execute(&pool)
            .await
            .unwrap();
        assert!(!delivery_enabled(&pool, &item).await.unwrap());
    }

    #[tokio::test]
    async fn preferences_migrate_filter_each_kind_and_do_not_replay() {
        for (kind, bit) in [
            ("input_requested", 1),
            ("approval_requested", 2),
            ("succeeded", 4),
            ("failed", 8),
            ("crashed", 8),
            ("audit_failed", 8),
            ("cancelled", 16),
            ("started", 32),
            ("async_questions", 64),
        ] {
            let (pool, _, run, attempt) = fixture().await;
            // Both old subscriptions migrated with the historical default.
            let masks: Vec<i64> =
                sqlx::query_scalar("SELECT event_mask FROM web_push_subscriptions")
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            assert_eq!(masks, vec![127, 127]);
            let id: Uuid = sqlx::query_scalar("SELECT id FROM web_push_subscriptions LIMIT 1")
                .fetch_one(&pool)
                .await
                .unwrap();
            sqlx::query("UPDATE web_push_subscriptions SET event_mask=? WHERE id=?")
                .bind(ALL_EVENTS ^ bit)
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
            match kind {
                "input_requested" | "approval_requested" => {
                    event(&pool, run, attempt, 1, kind).await
                }
                "started" => start_process(&pool, attempt).await,
                "async_questions" => async_event(&pool, run, attempt, 1, "message-1").await,
                _ => {
                    finish(&pool, kind).await;
                }
            }
            assert_eq!(projected_count(&pool).await, 1, "{kind}");
            sqlx::query("UPDATE web_push_subscriptions SET event_mask=127 WHERE id=?")
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
            assert_eq!(
                projected_count(&pool).await,
                1,
                "enabling must not replay {kind}"
            );
        }
    }

    #[tokio::test]
    async fn canonical_sources_scope_fanout_terminal_and_unsubscribe() {
        let (pool, project, run, attempt) = fixture().await;
        // A different Project never receives this run's notifications.
        let other = Uuid::new_v4();
        sqlx::query("INSERT INTO projects VALUES(?)")
            .bind(other)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO web_push_subscriptions(id,owner,project_id,endpoint_hash,sealed) VALUES(?,?,?,'other',X'00')")
            .bind(Uuid::new_v4()).bind(Uuid::new_v4()).bind(other).execute(&pool).await.unwrap();
        for (sequence, kind) in [
            "message",
            "tool_call_completed",
            "provider_extension",
            "lifecycle_changed",
        ]
        .iter()
        .enumerate()
        {
            event(&pool, run, attempt, sequence as i64 + 1, kind).await;
        }
        assert_eq!(projected_count(&pool).await, 0);
        event(&pool, run, attempt, 5, "input_requested").await;
        event(&pool, run, attempt, 6, "approval_requested").await;
        assert_eq!(projected_count(&pool).await, 4);
        // Projection updates that stay running and repeated terminal updates do
        // not create duplicates. Completion is not a provider message event.
        sqlx::query("UPDATE agent_runs SET status='running'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(projected_count(&pool).await, 4);
        finish(&pool, "succeeded").await;
        assert_eq!(projected_count(&pool).await, 6);
        finish(&pool, "succeeded").await;
        assert_eq!(projected_count(&pool).await, 6);
        sqlx::query("DELETE FROM web_push_subscriptions WHERE project_id=?")
            .bind(project)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(projected_count(&pool).await, 0);
    }
    #[tokio::test]
    async fn resolved_expired_and_retried_questions_are_not_actionable() {
        for resolution in ["resolved", "terminal", "retry", "submitted"] {
            let (pool, _, run, attempt) = fixture().await;
            event(&pool, run, attempt, 1, "input_requested").await;
            let item = job(&pool).await;
            assert!(actionable(&pool, &item).await.unwrap());
            match resolution {
                "resolved" => event(&pool, run, attempt, 2, "input_resolved").await,
                "terminal" => {
                    finish(&pool, "crashed").await;
                }
                "retry" => {
                    sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,attempt_number,status) VALUES(?,?,2,'running')")
                        .bind(Uuid::new_v4())
                        .bind(run)
                        .execute(&pool)
                        .await
                        .unwrap();
                }
                _ => {
                    sqlx::query("INSERT INTO agent_run_commands(agent_run_id,created_at,command_envelope) VALUES(?,datetime('now','subsec'),?)").bind(run)
                    .bind(json!({"command":{"type":"submit_input","data":{"input_id":"question-1"}}}).to_string()).execute(&pool).await.unwrap();
                }
            }
            assert!(!actionable(&pool, &item).await.unwrap(), "{resolution}");
        }
    }
    #[tokio::test]
    async fn terminal_variants_and_claude_common_events_are_precise() {
        for status in [
            "succeeded",
            "failed",
            "cancelled",
            "crashed",
            "audit_failed",
        ] {
            let (pool, _, run, _) = fixture().await;
            finish(&pool, status).await;
            let item = job(&pool).await;
            assert_eq!(item.kind, status);
            assert!(actionable(&pool, &item).await.unwrap());
            sqlx::query("UPDATE agent_runs SET status='running' WHERE id=?")
                .bind(run)
                .execute(&pool)
                .await
                .unwrap();
            assert!(!actionable(&pool, &item).await.unwrap());
        }
        let (pool, _, run, attempt) = fixture().await;
        sqlx::query("UPDATE agent_runs SET provider_id='claude_code'")
            .execute(&pool)
            .await
            .unwrap();
        event(&pool, run, attempt, 1, "input_requested").await;
        finish(&pool, "failed").await;
        assert_eq!(projected_count(&pool).await, 4);
    }
    #[tokio::test]
    async fn rolled_back_sources_are_never_admitted_and_replay_is_deduplicated() {
        let (pool, _, run, attempt) = fixture().await;
        event(&pool, run, attempt, 1, "approval_requested").await;
        sqlx::query("INSERT OR IGNORE INTO agent_events SELECT * FROM agent_events")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(projected_count(&pool).await, 2);
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("UPDATE agent_runs SET status='failed'")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.rollback().await.unwrap();
        assert_eq!(projected_count(&pool).await, 2);
    }
}

#[cfg(test)]
mod api_tests {
    use axum::body::Body;
    use tower::ServiceExt;

    use super::*;

    #[tokio::test]
    async fn authenticated_registration_is_owner_scoped_renewable_and_removable() {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql("CREATE TABLE projects(id BLOB PRIMARY KEY,name TEXT); CREATE TABLE agent_runs(id BLOB PRIMARY KEY,status TEXT,provider_id TEXT,workspace_id BLOB); CREATE TABLE agent_events(event_id BLOB,agent_run_id BLOB,run_attempt_id BLOB,sequence INTEGER,event_envelope TEXT,created_at TEXT); CREATE TABLE agent_run_attempts(id BLOB,agent_run_id BLOB,attempt_number INTEGER,finished_at TEXT); CREATE TABLE local_workspace_links(workspace_id BLOB,project_id BLOB,issue_id BLOB,updated_at TEXT DEFAULT (datetime('now','subsec'))); CREATE TABLE local_issues(id BLOB,archive_link_revision INTEGER); CREATE TABLE generated_issue_workspaces(workspace_id BLOB,issue_id BLOB,eligibility_revision INTEGER,attempt_result TEXT); CREATE TABLE agent_process_registry(run_attempt_id BLOB,process_started_at TEXT);").execute(&pool).await.unwrap();
        sqlx::raw_sql(include_str!(
            "../../../db/migrations/20261018180000_web_push.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let access = server_access::test_support::access(
            pool.clone(),
            dir.path().to_owned(),
            json!({"keys":[]}),
        )
        .await;
        let cookie = server_access::test_support::web_session(&access).await;
        let service = PushService {
            access: access.clone(),
            config: Ok(Arc::new(vapid::test_config(dir.path()))),
            delivery_gate: Arc::new(DeliveryGate::new(dir.path())),
        };
        let app = access.layer(
            Router::new()
                .nest(
                    "/api",
                    subscription_router(service).with_state(pool.clone()),
                )
                .merge(server_access::router(access.clone())),
        );
        let response = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/api/access/status")
                    .header("host", "203.0.113.7:8443")
                    .header("cookie", &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status: Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 10000)
                .await
                .unwrap(),
        )
        .unwrap();
        let csrf = status["csrf"].as_str().unwrap();
        sqlx::raw_sql(include_str!(
            "../../../db/migrations/20261031180000_web_push_event_preferences.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(CURRENT_MIGRATION)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::raw_sql(ISOLATION_MIGRATION)
            .execute(&pool)
            .await
            .unwrap();
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects VALUES(?,'Test')")
            .bind(project)
            .execute(&pool)
            .await
            .unwrap();
        let mut key = vec![0; 65];
        key[0] = 4;
        let mut payload = json!({"project_id":project,"subscription":{"endpoint":"https://fcm.googleapis.com/fcm/send/test","keys":{"p256dh":URL_SAFE_NO_PAD.encode(key),"auth":URL_SAFE_NO_PAD.encode([0;16])}}});
        let request = |method: &str, path: &str, value: &Value, authorized: bool| {
            let mut request = axum::http::Request::builder()
                .method(method)
                .uri(path)
                .header("host", "203.0.113.7:8443")
                .header("content-type", "application/json");
            if authorized {
                request = request.header("cookie", &cookie).header("x-lvk-csrf", csrf);
            }
            request.body(Body::from(value.to_string())).unwrap()
        };
        assert_eq!(
            app.clone()
                .oneshot(request("POST", "/api/web-push", &payload, false))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let no_csrf = axum::http::Request::builder()
            .method("POST")
            .uri("/api/web-push")
            .header("host", "203.0.113.7:8443")
            .header("cookie", &cookie)
            .header("content-type", "application/json")
            .body(Body::from(payload.to_string()))
            .unwrap();
        assert_eq!(
            app.clone().oneshot(no_csrf).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        let mut invalid = payload.clone();
        invalid["subscription"]["endpoint"] = json!("https://127.0.0.1/private");
        assert_eq!(
            app.clone()
                .oneshot(request("POST", "/api/web-push", &invalid, true))
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        invalid = payload.clone();
        invalid["project_id"] = json!(Uuid::new_v4());
        assert_eq!(
            app.clone()
                .oneshot(request("POST", "/api/web-push", &invalid, true))
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        let response = app
            .clone()
            .oneshot(request("POST", "/api/web-push", &payload, true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let saved: Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 10000)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(saved["event_mask"], ALL_EVENTS);
        let (owner, sealed): (Uuid, Vec<u8>) =
            sqlx::query_as("SELECT owner,sealed FROM web_push_subscriptions")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            access.open_push_registration(&sealed, owner).await.unwrap()["lvk_locale"],
            "en"
        );

        let locale_path = format!("/api/web-push/{}/locale", saved["id"].as_str().unwrap());
        assert_eq!(
            app.clone()
                .oneshot(request(
                    "POST",
                    &locale_path,
                    &json!({"locale":"ja-JP"}),
                    false
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            app.clone()
                .oneshot(request(
                    "POST",
                    &format!("/api/web-push/{}/locale", Uuid::new_v4()),
                    &json!({"locale":"ja"}),
                    true
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            app.clone()
                .oneshot(request(
                    "POST",
                    &locale_path,
                    &json!({"locale":"ja-JP"}),
                    true
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
        let (owner, sealed, mask): (Uuid, Vec<u8>, i64) =
            sqlx::query_as("SELECT owner,sealed,event_mask FROM web_push_subscriptions")
                .fetch_one(&pool)
                .await
                .unwrap();
        let localized = access.open_push_registration(&sealed, owner).await.unwrap();
        assert_eq!(localized["lvk_locale"], "ja");
        assert_eq!(localized["endpoint"], payload["subscription"]["endpoint"]);
        assert_eq!(mask, ALL_EVENTS);
        let events_path = format!("/api/web-push/{}/events", saved["id"].as_str().unwrap());
        let other_registration = Uuid::new_v4();
        sqlx::query("INSERT INTO web_push_subscriptions(id,owner,project_id,endpoint_hash,sealed) VALUES(?,?,?,'another-device',X'00')")
            .bind(other_registration).bind(Uuid::new_v4()).bind(project).execute(&pool).await.unwrap();
        // A pending retry must be consumed by OFF and remain consumed after ON.
        let run = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_runs(id,status,provider_id,workspace_id) VALUES(?,'succeeded','codex',?)")
            .bind(run).bind(run).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO web_push_deliveries(subscription_id,event_key,agent_run_id,kind) VALUES(?,'queued',?,'succeeded')")
            .bind(Uuid::parse_str(saved["id"].as_str().unwrap()).unwrap()).bind(run)
            .execute(&pool).await.unwrap();
        assert_eq!(
            app.clone()
                .oneshot(request(
                    "POST",
                    &locale_path,
                    &json!({"locale":"en-US"}),
                    true
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
        let pending: i64 =
            sqlx::query_scalar("SELECT count(*) FROM web_push_deliveries WHERE finished=0")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(pending, 1, "locale updates never consume pending events");
        for mask in [0, 1, 2, 4, 8, 16, 32, 64, ALL_EVENTS, 0] {
            assert_eq!(
                app.clone()
                    .oneshot(request(
                        "POST",
                        &events_path,
                        &json!({"event_mask":mask}),
                        true
                    ))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::NO_CONTENT
            );
            let stored: i64 =
                sqlx::query_scalar("SELECT event_mask FROM web_push_subscriptions WHERE id=?")
                    .bind(Uuid::parse_str(saved["id"].as_str().unwrap()).unwrap())
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(stored, mask);
        }
        let other_mask: i64 =
            sqlx::query_scalar("SELECT event_mask FROM web_push_subscriptions WHERE id=?")
                .bind(other_registration)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            other_mask, ALL_EVENTS,
            "other owner/device remains unchanged"
        );
        sqlx::query("DELETE FROM web_push_subscriptions WHERE id=?")
            .bind(other_registration)
            .execute(&pool)
            .await
            .unwrap();
        let finished: i64 = sqlx::query_scalar("SELECT finished FROM web_push_deliveries")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(finished, 1);
        assert_eq!(
            app.clone()
                .oneshot(request(
                    "POST",
                    &events_path,
                    &json!({"event_mask":128}),
                    true
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            app.clone()
                .oneshot(request(
                    "POST",
                    &events_path,
                    &json!({"event_mask":31}),
                    false
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        payload["locale"] = json!("ja-JP");
        let response = app
            .clone()
            .oneshot(request("POST", "/api/web-push", &payload, true))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM web_push_subscriptions")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
        let renewed: i64 = sqlx::query_scalar("SELECT event_mask FROM web_push_subscriptions")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(renewed, 0, "renewal preserves selection");
        let (owner, sealed): (Uuid, Vec<u8>) =
            sqlx::query_as("SELECT owner,sealed FROM web_push_subscriptions")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            access.open_push_registration(&sealed, owner).await.unwrap()["lvk_locale"],
            "ja"
        );

        // Tamper ownership to represent another member's registration; endpoint
        // transfer, list disclosure and deletion must all be refused/scoped.
        sqlx::query("UPDATE web_push_subscriptions SET owner=?")
            .bind(Uuid::new_v4())
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            app.clone()
                .oneshot(request("POST", &locale_path, &json!({"locale":"ja"}), true))
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            app.clone()
                .oneshot(request("POST", "/api/web-push", &payload, true))
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            app.clone()
                .oneshot(request(
                    "POST",
                    &events_path,
                    &json!({"event_mask":31}),
                    true
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        let unchanged: i64 = sqlx::query_scalar("SELECT event_mask FROM web_push_subscriptions")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(unchanged, 0);
        let response = app
            .clone()
            .oneshot(request("GET", "/api/web-push", &json!({}), true))
            .await
            .unwrap();
        let listed: Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 10000)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(listed["registrations"], json!([]));
        let path = format!("/api/web-push/{}", saved["id"].as_str().unwrap());
        assert_eq!(
            app.clone()
                .oneshot(request("POST", &path, &json!({}), true))
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM web_push_subscriptions")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
        let owner = Uuid::parse_str(status["user"]["id"].as_str().unwrap()).unwrap();
        sqlx::query("UPDATE web_push_subscriptions SET owner=?")
            .bind(owner)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            app.oneshot(request("POST", &path, &json!({}), true))
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM web_push_subscriptions")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
    }
}
