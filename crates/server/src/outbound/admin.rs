//! Outgoing Webhooks configured by instance administrators. Only sealed
//! configuration contains URL paths, query strings or authentication details.
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, Request, State, rejection::JsonRejection},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode},
    middleware::{Next, from_fn},
    response::Response,
    routing::{get, put},
};
use db::domain_events::{EVENT_NAMES, Event};
use serde::{Deserialize, Serialize};
use server_access::{Access, Lease, Principal};
use sqlx::{SqlitePool, types::Json as DbJson};
use ts_rs::TS;
use uuid::Uuid;

use super::{Job, Post, Target, http_client};

#[derive(Serialize, TS, sqlx::FromRow)]
pub struct WebhookDestination {
    id: Uuid,
    revision: Uuid,
    name: String,
    enabled: bool,
    #[sqlx(json(nullable))]
    project_ids: Option<Vec<Uuid>>,
    #[sqlx(json)]
    events: Vec<String>,
    origin: String,
    has_auth: bool,
}

#[derive(Serialize, TS)]
pub struct WebhookSettings {
    destinations: Vec<WebhookDestination>,
    projects: Vec<(Uuid, String)>,
    events: Vec<String>,
}

#[derive(Deserialize, TS)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum WebhookAuth {
    Keep,
    Remove,
    Replace { name: String, value: String },
}

#[derive(Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct SaveWebhook {
    revision: Option<Uuid>,
    name: String,
    enabled: bool,
    // Require an explicit null for all Projects, including future ones.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    project_ids: Option<Vec<Uuid>>,
    events: Vec<String>,
    url: Option<String>,
    auth: WebhookAuth,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Secrets {
    url: String,
    header: Option<(String, String)>,
}

impl Secrets {
    fn headers(&self) -> Option<HeaderMap> {
        let mut headers = HeaderMap::new();
        if let Some((name, value)) = &self.header {
            let key = HeaderName::from_bytes(name.as_bytes()).ok()?;
            // Keep routing, HTTP framing and JSON representation under the
            // client's control, regardless of header casing.
            if matches!(
                key.as_str(),
                "host"
                    | "connection"
                    | "keep-alive"
                    | "te"
                    | "trailer"
                    | "transfer-encoding"
                    | "upgrade"
                    | "expect"
                    | "http2-settings"
            ) || key.as_str().starts_with("content-")
                || key.as_str().starts_with("proxy-")
                || value.is_empty()
                || value.trim() != value
                || value.len() > 8192
                || name.len() > 256
            {
                return None;
            }
            let mut value = HeaderValue::from_str(value).ok()?;
            value.set_sensitive(true);
            headers.insert(key, value);
        }
        Some(headers)
    }

    async fn load(access: &Access, id: Uuid, sealed: &[u8]) -> Option<Self> {
        serde_json::from_value(access.open_outbound("webhook", id, sealed).await?).ok()
    }
}

#[derive(Clone)]
struct Admin {
    pool: SqlitePool,
    access: Access,
}

async fn authorize(
    Extension(p): Extension<Principal>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    if !p.admin || !matches!(p.channel, "local" | "basic" | "web") {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(next.run(request).await)
}

pub(crate) fn router<S: Clone + Send + Sync + 'static>(
    pool: SqlitePool,
    access: Access,
) -> Router<S> {
    Router::new()
        .route("/webhooks", get(list).post(create))
        .route("/webhooks/{id}", put(update).delete(remove))
        .route_layer(from_fn(authorize))
        .layer(DefaultBodyLimit::max(65536))
        .with_state(Admin { pool, access })
}

fn unavailable(_: sqlx::Error) -> StatusCode {
    StatusCode::SERVICE_UNAVAILABLE
}

async fn list(State(admin): State<Admin>) -> Result<Json<WebhookSettings>, StatusCode> {
    let destinations = sqlx::query_as(
        "SELECT id,revision,name,enabled,project_ids,events,origin,has_auth
         FROM webhook_destinations ORDER BY name, id",
    )
    .fetch_all(&admin.pool)
    .await
    .map_err(unavailable)?;
    let projects = sqlx::query_as("SELECT id,name FROM projects ORDER BY name,id")
        .fetch_all(&admin.pool)
        .await
        .map_err(unavailable)?;
    Ok(Json(WebhookSettings {
        destinations,
        projects,
        events: EVENT_NAMES.into_iter().map(str::to_string).collect(),
    }))
}

type Input = Result<Json<SaveWebhook>, JsonRejection>;

async fn create(
    State(admin): State<Admin>,
    Extension(lease): Extension<Lease>,
    body: Input,
) -> Result<Json<WebhookDestination>, StatusCode> {
    admin.save(None, lease, body).await
}

async fn update(
    State(admin): State<Admin>,
    Extension(lease): Extension<Lease>,
    Path(id): Path<Uuid>,
    body: Input,
) -> Result<Json<WebhookDestination>, StatusCode> {
    admin.save(Some(id), lease, body).await
}

#[derive(sqlx::FromRow)]
struct Existing {
    revision: Uuid,
    enabled: bool,
    project_ids: Option<DbJson<Vec<Uuid>>>,
    events: DbJson<Vec<String>>,
    sealed: Vec<u8>,
}

impl Admin {
    async fn save(
        self,
        target: Option<Uuid>,
        lease: Lease,
        body: Input,
    ) -> Result<Json<WebhookDestination>, StatusCode> {
        use StatusCode as Code;
        // Axum's default rejection may quote the supplied secret.
        let Json(mut input) = body.map_err(|_| Code::BAD_REQUEST)?;
        let id = target.unwrap_or_else(Uuid::new_v4);
        let previous = if target.is_some() {
            let row = sqlx::query_as::<_, Existing>(
                "SELECT revision,enabled,project_ids,events,sealed FROM webhook_destinations WHERE id=?",
            )
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(unavailable)?;
            Some(row.ok_or(Code::NOT_FOUND)?)
        } else {
            None
        };
        if input.revision != previous.as_ref().map(|p| p.revision) {
            return Err(Code::CONFLICT);
        }
        let name = input.name.trim();
        if name.is_empty()
            || name.len() > 256
            || name.chars().any(char::is_control)
            || input.events.is_empty()
            || !input
                .events
                .iter()
                .all(|e| EVENT_NAMES.contains(&e.as_str()))
        {
            return Err(Code::BAD_REQUEST);
        }
        input.events.sort_unstable();
        input.events.dedup();
        if let Some(ids) = input.project_ids.as_mut() {
            ids.sort_unstable();
            ids.dedup();
            let available: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM projects")
                .fetch_all(&self.pool)
                .await
                .map_err(unavailable)?;
            // A Project deleted since the last edit stays inert. Also allow
            // disabling a destination that only references deleted Projects.
            let configured = previous.as_ref().and_then(|row| row.project_ids.as_deref());
            if ids.is_empty()
                || ids.iter().any(|id| {
                    !available.contains(id) && !configured.is_some_and(|old| old.contains(id))
                })
            {
                return Err(Code::BAD_REQUEST);
            }
        }
        let stored = if let Some(row) = &previous {
            Some(
                Secrets::load(&self.access, id, &row.sealed)
                    .await
                    .ok_or(Code::SERVICE_UNAVAILABLE)?,
            )
        } else {
            None
        };
        let url = input
            .url
            .as_ref()
            .or_else(|| stored.as_ref().map(|s| &s.url))
            .ok_or(Code::BAD_REQUEST)?;
        let header = match input.auth {
            WebhookAuth::Keep => {
                let old = stored.as_ref().ok_or(Code::BAD_REQUEST)?;
                if old.header.is_some() && old.url != *url {
                    return Err(Code::BAD_REQUEST);
                }
                old.header.clone()
            }
            WebhookAuth::Replace { name, value } => Some((name.to_ascii_lowercase(), value)),
            WebhookAuth::Remove => None,
        };
        let secrets = Secrets {
            url: url.clone(),
            header,
        };
        secrets.headers().ok_or(Code::BAD_REQUEST)?;
        // Existing destinations may be offline when an admin disables them.
        if input.url.is_some() {
            http_client::client(url, false)
                .await
                .map_err(|_| Code::BAD_REQUEST)?;
        }
        let origin = url::Url::parse(url)
            .map_err(|_| Code::BAD_REQUEST)?
            .origin()
            .ascii_serialization();
        let sealed = self
            .access
            .seal_outbound("webhook", id, &serde_json::json!(secrets))
            .await
            .ok_or(Code::SERVICE_UNAVAILABLE)?;
        let revision = Uuid::new_v4();
        if !lease.is_valid().await {
            return Err(Code::FORBIDDEN);
        }
        if let Some(old) = previous {
            // Optimistic concurrency covers every admin edit. The delivery
            // generation only advances on material changes to this destination.
            let changed = stored.as_ref() != Some(&secrets)
                || old.enabled != input.enabled
                || old.project_ids.map(|ids| ids.0) != input.project_ids
                || old.events.0 != input.events;
            let updated = sqlx::query(
                "UPDATE webhook_destinations SET revision=?,generation=generation+?,
                 name=?,enabled=?,project_ids=?,events=?,origin=?,has_auth=?,sealed=?
                 WHERE id=? AND revision=?",
            )
            .bind(revision)
            .bind(changed)
            .bind(name)
            .bind(input.enabled)
            .bind(input.project_ids.as_ref().map(DbJson))
            .bind(DbJson(&input.events))
            .bind(&origin)
            .bind(secrets.header.is_some())
            .bind(sealed)
            .bind(id)
            .bind(old.revision)
            .execute(&self.pool)
            .await
            .map_err(unavailable)?;
            if updated.rows_affected() != 1 {
                return Err(Code::CONFLICT);
            }
        } else {
            sqlx::query(
                "INSERT INTO webhook_destinations (id,revision,generation,name,enabled,project_ids,events,origin,has_auth,sealed)
                 VALUES(?,?,1,?,?,?,?,?,?,?)",
            )
            .bind(id)
            .bind(revision)
            .bind(name)
            .bind(input.enabled)
            .bind(input.project_ids.as_ref().map(DbJson))
            .bind(DbJson(&input.events))
            .bind(&origin)
            .bind(secrets.header.is_some())
            .bind(sealed)
            .execute(&self.pool)
            .await
            .map_err(unavailable)?;
        }
        Ok(Json(WebhookDestination {
            id,
            revision,
            name: name.into(),
            enabled: input.enabled,
            project_ids: input.project_ids,
            events: input.events,
            origin,
            has_auth: secrets.header.is_some(),
        }))
    }
}

async fn remove(
    State(admin): State<Admin>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, StatusCode> {
    sqlx::query("DELETE FROM webhook_destinations WHERE id=?")
        .bind(id)
        .execute(&admin.pool)
        .await
        .map_err(unavailable)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn targets(pool: &SqlitePool, event: &Event) -> anyhow::Result<Vec<Target>> {
    let matches: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT id,generation FROM webhook_destinations WHERE enabled
         AND EXISTS(SELECT 1 FROM json_each(events) WHERE value=?)
         AND (project_ids IS NULL OR EXISTS(SELECT 1 FROM json_each(project_ids) WHERE value=?))",
    )
    .bind(event.name())
    .bind(event.project_id.to_string())
    .fetch_all(pool)
    .await?;
    Ok(matches
        .into_iter()
        .map(|(id, generation)| Target { id, generation })
        .collect())
}

pub(super) async fn prepare(
    pool: &SqlitePool,
    access: &Access,
    job: &Job,
) -> anyhow::Result<Option<Post>> {
    let sealed: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT sealed FROM webhook_destinations WHERE id=? AND generation=? AND enabled",
    )
    .bind(job.target.id)
    .bind(job.target.generation)
    .fetch_optional(pool)
    .await?;
    let Some(sealed) = sealed else {
        return Ok(None);
    };
    let secrets = Secrets::load(access, job.target.id, &sealed)
        .await
        .ok_or_else(|| anyhow::anyhow!("Unreadable Webhook configuration"))?;
    let headers = secrets
        .headers()
        .ok_or_else(|| anyhow::anyhow!("Invalid Webhook header"))?;
    Ok(Some(Post {
        url: secrets.url,
        headers,
        body: serde_json::to_vec(&job.event)?,
    }))
}

#[cfg(test)]
mod tests;
