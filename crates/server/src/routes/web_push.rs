//! Device consent and settings for optional browser Web Push.
use std::{path::PathBuf, sync::Arc};

use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post, put},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use uuid::Uuid;
use web_push::SubscriptionInfo;

use crate::DeploymentImpl;

type ApiResult<T> = Result<Json<T>, StatusCode>;

mod events;
mod payload;
mod vapid;
mod worker;

use vapid::PushConfig;
pub use worker::WebPushRuntime;

const ALL_EVENTS: i64 = 127;
struct PushService {
    access: server_access::Access,
    pool: SqlitePool,
    data_dir: PathBuf,
    key: tokio::sync::OnceCell<Arc<PushConfig>>,
    available: std::sync::atomic::AtomicBool,
}

impl PushService {
    async fn saved_subject(&self) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar("SELECT subject FROM web_push_settings WHERE singleton=1")
            .fetch_optional(&self.pool)
            .await
            .map(Option::flatten)
    }

    fn effective_subject(&self, saved: Option<String>) -> Option<String> {
        saved.or_else(|| {
            self.access
                .public_url()
                .filter(|origin| server_access::validate_public_url(origin).is_ok())
                .map(str::to_owned)
        })
    }

    async fn key(&self) -> Result<Arc<PushConfig>, vapid::ConfigError> {
        self.key
            .get_or_try_init(|| async {
                vapid::load(&self.pool, &self.data_dir).await.map(Arc::new)
            })
            .await
            .cloned()
    }

    fn ready(&self) -> bool {
        self.available.load(std::sync::atomic::Ordering::Relaxed)
    }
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

pub(super) fn router(runtime: &WebPushRuntime) -> Router<DeploymentImpl> {
    subscription_router(runtime.service.clone()).with_state(runtime.service.pool.clone())
}

fn subscription_router(service: Arc<PushService>) -> Router<SqlitePool> {
    Router::new()
        .route("/web-push", get(status).post(subscribe))
        .route("/web-push/vapid-subject", put(update_subject))
        .route("/web-push/{id}", post(unsubscribe))
        .route("/web-push/{id}/events", post(update_events))
        .route("/web-push/{id}/locale", post(update_locale))
        .layer(Extension(service))
}

fn browser_admin() -> Result<Uuid, StatusCode> {
    let id = actor()?;
    if server_access::actor_is_admin() {
        Ok(id)
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubjectUpdate {
    subject: Option<String>,
}

async fn update_subject(
    State(pool): State<SqlitePool>,
    Json(update): Json<SubjectUpdate>,
) -> Result<StatusCode, StatusCode> {
    let owner = browser_admin()?;
    let subject = update
        .subject
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if subject.is_some_and(|s| s.len() > 512 || !vapid::valid_subject(s)) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let local = server_access::ACTOR.with(|p| p.channel == "local");
    if !local {
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM access_members WHERE id=? AND state='active' AND role='admin')"
        ).bind(owner.to_string()).fetch_one(&mut *tx).await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        if !active {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    sqlx::query("INSERT INTO web_push_settings(singleton,subject) VALUES(1,?) ON CONFLICT(singleton) DO UPDATE SET subject=excluded.subject")
        .bind(subject).execute(&mut *tx).await.map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    tx.commit()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(StatusCode::NO_CONTENT)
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
    Extension(s): Extension<Arc<PushService>>,
) -> ApiResult<Value> {
    let owner = actor()?;
    let registrations = sqlx::query_as::<_, Registration>(
        "SELECT id,project_id,endpoint_hash,event_mask FROM web_push_subscriptions WHERE owner=?",
    )
    .bind(owner)
    .fetch_all(&pool)
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    // Same shared local Board access policy as the local Project API.
    let projects: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id,name FROM projects ORDER BY name")
            .fetch_all(&pool)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let saved = s
        .saved_subject()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let (public_key, configuration_error) = if s.effective_subject(saved.clone()).is_none() {
        (None, Some("subject_required"))
    } else if !s.ready() {
        (None, Some("delivery_unavailable"))
    } else {
        match s.key().await {
            Ok(key) => (Some(key.public_key.clone()), None),
            Err(_) => (None, Some("managed_key_unavailable")),
        }
    };
    let mut status = json!({
        "public_key": public_key,
        "configuration_error": configuration_error,
        "registrations": registrations,
        "projects": projects.into_iter().map(|(id, name)| json!({"id": id, "name": name})).collect::<Vec<_>>()
    });
    if server_access::actor_is_admin() {
        status["vapid_subject"] = json!(saved);
    }
    Ok(Json(status))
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
    Extension(s): Extension<Arc<PushService>>,
    Json(r): Json<Subscribe>,
) -> ApiResult<Registration> {
    let owner = actor()?;
    let saved = s
        .saved_subject()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if !s.ready() || s.effective_subject(saved).is_none() || s.key().await.is_err() {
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
    registration["lvk_locale"] = json!(
        r.locale
            .as_deref()
            .filter(|locale| valid_locale(locale))
            .unwrap_or("en")
    );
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
    Path(id): Path<Uuid>,
    Json(preferences): Json<EventPreferences>,
) -> Result<StatusCode, StatusCode> {
    let owner = actor()?;
    if !(0..=ALL_EVENTS).contains(&preferences.event_mask) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let changed =
        sqlx::query("UPDATE web_push_subscriptions SET event_mask=? WHERE id=? AND owner=?")
            .bind(preferences.event_mask)
            .bind(id)
            .bind(owner)
            .execute(&pool)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .rows_affected();
    if changed == 0 {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalePreference {
    locale: String,
}

async fn update_locale(
    State(pool): State<SqlitePool>,
    Extension(service): Extension<Arc<PushService>>,
    Path(id): Path<Uuid>,
    Json(preference): Json<LocalePreference>,
) -> Result<StatusCode, StatusCode> {
    let owner = actor()?;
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
    let locale = preference.locale.as_str();
    if !valid_locale(locale) {
        return Err(StatusCode::BAD_REQUEST);
    }
    if registration.get("lvk_locale").and_then(Value::as_str) == Some(locale) {
        return Ok(StatusCode::NO_CONTENT);
    }
    registration["lvk_locale"] = json!(locale);
    let updated = service
        .access
        .seal_push_registration(registration)
        .map_err(|_| StatusCode::FORBIDDEN)?;
    let changed = sqlx::query(
        "UPDATE web_push_subscriptions SET sealed=? WHERE id=? AND owner=? AND sealed=?",
    )
    .bind(updated)
    .bind(id)
    .bind(owner)
    .bind(sealed)
    .execute(&pool)
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .rows_affected();
    if changed == 0 {
        return Err(StatusCode::CONFLICT);
    }
    Ok(StatusCode::NO_CONTENT)
}

fn valid_locale(locale: &str) -> bool {
    !locale.is_empty()
        && locale.len() <= 64
        && locale.split('-').all(|subtag| {
            (1..=8).contains(&subtag.len())
                && subtag.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
}

async fn unsubscribe(
    State(pool): State<SqlitePool>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, StatusCode> {
    let owner = actor()?;
    sqlx::query("DELETE FROM web_push_subscriptions WHERE id=? AND owner=?")
        .bind(id)
        .bind(owner)
        .execute(&pool)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests;
