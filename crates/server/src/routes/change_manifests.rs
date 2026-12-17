use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::header,
    routing::post,
};
use db::models::workspace::Workspace;
use serde::Deserialize;
use server_access::{Lease, Principal};
use sqlx::SqlitePool;
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{
    change_manifests::{
        ManifestItem, ManifestKey, ManifestPage, ManifestQuery, Selection, ready_snapshot, search,
    },
    error::ApiError,
};

pub(super) fn router<S: Clone + Send + Sync + 'static>(pool: SqlitePool) -> Router<S> {
    Router::new()
        .route("/projects/{project_id}/change-manifests/search", post(read))
        .with_state(pool)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    #[serde(flatten)]
    query: ManifestQuery,
    manifests: Option<Vec<ManifestKey>>,
    #[serde(default)]
    issues_only: bool,
}

async fn read(
    State(pool): State<SqlitePool>,
    Extension(actor): Extension<Principal>,
    Extension(lease): Extension<Lease>,
    Path(project): Path<Uuid>,
    Json(request): Json<Request>,
) -> Result<
    (
        [(header::HeaderName, &'static str); 1],
        Json<ApiResponse<ManifestPage>>,
    ),
    ApiError,
> {
    if !actor.scopes.contains("lvk:read") {
        return Err(ApiError::Forbidden(
            "Project read permission required".into(),
        ));
    }
    let mut tx = loop {
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT id FROM projects WHERE id=?")
            .bind(project)
            .fetch_one(&mut *tx)
            .await?;
        if let Some(tx) = ready_snapshot(&pool, tx, project).await? {
            break tx;
        }
        if !lease.is_valid().await {
            return Err(ApiError::Unauthorized);
        }
    };
    let selection = Selection {
        records: request.manifests,
        issues_only: request.issues_only,
        ..Default::default()
    };
    let mut q = request.query;
    if selection.issues_only {
        q.cursor = None;
    }
    let mut page = search(&mut tx, project, q, selection).await?;
    // Navigation is a separate, live permission check. Don't expose Session
    // metadata from a Workspace since moved to another Project.
    if let [ManifestItem::Detail { fields, .. }] = page.items.as_slice()
        && let Some((Some(owner), _)) = Workspace::membership(&mut tx, fields.workspace_id).await?
        && owner == project
    {
        page.run_session_id=sqlx::query_scalar(
            "SELECT r.session_id FROM agent_runs r JOIN sessions s ON s.id=r.session_id AND s.workspace_id=r.workspace_id
             WHERE r.id=? AND r.workspace_id=?")
            .bind(fields.event_id).bind(fields.workspace_id).fetch_optional(&mut *tx).await?;
    }
    tx.commit().await?;
    if !lease.is_valid().await {
        return Err(ApiError::Unauthorized);
    }
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(ApiResponse::success(page)),
    ))
}
