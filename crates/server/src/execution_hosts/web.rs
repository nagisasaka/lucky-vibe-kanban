use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, State, WebSocketUpgrade},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use execution_host::{Registered, fingerprint};
use serde::Deserialize;
use server_access::Principal;
use utils::response::ApiResponse;

use super::*;

pub(crate) fn router<S: Clone + Send + Sync + 'static>(hosts: Hosts) -> Router<S> {
    Router::new()
        .route("/execution-hosts", get(list))
        .route("/execution-hosts/tokens", post(issue))
        .route("/execution-hosts/{id}/revoke", post(revoke))
        .route("/execution-hosts/{id}/query", post(query))
        .route("/worker/register", post(register))
        .route("/worker/connect", get(connect))
        .route("/worker/transfer", get(rpc::transfer).post(rpc::transfer))
        .layer(DefaultBodyLimit::max(4096))
        .with_state(hosts)
}

async fn register(
    State(hosts): State<Hosts>,
    input: Result<Json<Register>, axum::extract::rejection::JsonRejection>,
) -> Response {
    if let Ok(Json(request)) = input
        && let Ok(host_id) = hosts.register(request).await
    {
        tracing::info!(%host_id,"Worker registered");
        return Json(Registered { host_id }).into_response();
    }
    tracing::warn!("Worker registration failed");
    StatusCode::UNAUTHORIZED.into_response()
}

async fn connect(State(hosts): State<Hosts>, upgrade: WebSocketUpgrade) -> Response {
    upgrade
        .max_message_size(execution_host::MAX_WORKER_MESSAGE_BYTES)
        .max_frame_size(execution_host::MAX_WORKER_MESSAGE_BYTES)
        .on_upgrade(move |ws| socket::serve(hosts, ws))
}

fn manage(p: &Principal) -> bool {
    p.admin && matches!(p.channel, "web" | "local" | "basic")
}

fn usage(p: &Principal) -> bool {
    crate::provider_usage::allows_server_context(p.admin, p.channel, p.scopes.contains("lvk:read"))
}

type WebResult = Result<Response, StatusCode>;
fn success(value: Value) -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(ApiResponse::<Value>::success(value)),
    )
        .into_response()
}

#[derive(Deserialize)]
struct Issue {
    display_name: String,
}

async fn issue(
    State(hosts): State<Hosts>,
    Extension(p): Extension<Principal>,
    Json(input): Json<Issue>,
) -> WebResult {
    if !manage(&p) {
        return Err(StatusCode::FORBIDDEN);
    }
    let name = crate::host_display_name::normalize(Some(input.display_name))
        .ok()
        .and_then(|v| v.host_display_name)
        .ok_or(StatusCode::BAD_REQUEST)?;
    hosts
        .issue(&name)
        .await
        .map(success)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

async fn revoke(
    State(hosts): State<Hosts>,
    Extension(p): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> WebResult {
    if !manage(&p) {
        return Err(StatusCode::FORBIDDEN);
    }
    match hosts.revoke(id).await {
        Ok(true) => Ok(success(Value::Null)),
        Ok(false) => Err(StatusCode::NOT_FOUND),
        Err(_) => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}

async fn list(State(hosts): State<Hosts>, Extension(p): Extension<Principal>) -> WebResult {
    if !p.scopes.contains("lvk:read") {
        return Err(StatusCode::FORBIDDEN);
    }
    let rows = hosts
        .list(None)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(success(
        json!({"hosts":rows,"can_manage":manage(&p),"can_read_usage":usage(&p)}),
    ))
}

async fn query(
    State(hosts): State<Hosts>,
    Extension(p): Extension<Principal>,
    Path(id): Path<String>,
    Json(input): Json<Query>,
) -> WebResult {
    if !p.scopes.contains("lvk:read") || matches!(input, Query::Usage { .. }) && !usage(&p) {
        return Err(StatusCode::FORBIDDEN);
    }
    if id == "main" {
        let value = if let Query::Usage {
            engine,
            include_usage,
        } = input
        {
            crate::provider_usage::read(
                &hosts.pool,
                crate::provider_usage::Request {
                    engine,
                    include_usage,
                    session_id: None,
                    workspace_id: None,
                    project_id: None,
                },
                true,
            )
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        } else {
            executors::host_query::query(input).await
        };
        return Ok(success(value));
    }
    hosts
        .query_worker(id.parse().map_err(|_| StatusCode::BAD_REQUEST)?, input)
        .await
        .map(success)
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)
}

#[derive(sqlx::FromRow)]
struct Registration {
    id: Uuid,
    display_name: String,
    public_key: Vec<u8>,
    registered_at: String,
    revoked_at: Option<String>,
}

impl Hosts {
    pub(crate) async fn list(&self, filter: Option<&str>) -> anyhow::Result<Vec<Value>> {
        let mut rows = Vec::new();
        if filter.is_none_or(|s| s == "main") {
            let basic = execution_host::basic().await;
            let name = if let Ok(path) = crate::host_display_name::path() {
                crate::host_display_name::load(&path)
                    .await
                    .ok()
                    .and_then(|v| v.host_display_name)
            } else {
                None
            };
            rows.push(json!({
                "execution_host_id":"main","display_name":name.unwrap_or_else(|| basic.hostname.clone()),
                "hostname":basic.hostname,"os":basic.os,"arch":basic.arch,"version":env!("CARGO_PKG_VERSION"),
                "registered_at":null,"revoked_at":null,"fingerprint":null,
                "online":true,"observation":execution_host::observation().await.ok(),"past":false
            }));
            if filter.is_some() {
                return Ok(rows);
            }
        }
        let requested = filter.map(Uuid::parse_str).transpose()?;
        let registrations = sqlx::query_as::<_,Registration>("SELECT id,display_name,public_key,registered_at,revoked_at FROM execution_hosts WHERE ? IS NULL OR id=? ORDER BY registered_at,id")
            .bind(requested).bind(requested).fetch_all(&self.pool).await?;
        for row in registrations {
            let key = VerifyingKey::try_from(row.public_key.as_slice())?;
            let slot = self.slot(row.id);
            let mut state = slot.lock().await;
            let online = state.live().map(|c| c.id);
            let basic = state.basic.as_ref();
            rows.push(json!({
                "execution_host_id":row.id,"display_name":row.display_name,
                "fingerprint":fingerprint(key.as_bytes()),"registered_at":row.registered_at,
                "revoked_at":row.revoked_at,"online":online.is_some(),
                "hostname":basic.map(|b|&b.hostname),"os":basic.map(|b|&b.os),
                "arch":basic.map(|b|&b.arch),"version":basic.map(|b|&b.version),
                "observation":state.observation,
                "past":state.observation.is_some() && online!=state.observed_on
            }));
        }
        Ok(rows)
    }
}
