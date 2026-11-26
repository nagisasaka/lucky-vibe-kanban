use axum::{
    Json, Router,
    extract::State,
    http::{StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use sqlx::SqlitePool;
use utils::response::ApiResponse;

use crate::issue_embedding::{self, EmbeddingStatus};

pub(super) fn router<S: Clone + Send + Sync + 'static>(pool: SqlitePool) -> Router<S> {
    Router::new()
        .route("/vector-search/status", get(status))
        .route("/vector-search/regenerate", post(regenerate))
        .with_state(pool)
}

async fn status(State(pool): State<SqlitePool>) -> impl IntoResponse {
    let result = async { issue_embedding::get()?.status(&pool).await }.await;
    let (status, body) = match result {
        Ok(status) => (
            StatusCode::OK,
            ApiResponse::<EmbeddingStatus>::success(status),
        ),
        Err(error) => {
            tracing::warn!(%error, "Could not read vector search status");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                ApiResponse::error("Vector search status is unavailable"),
            )
        }
    };
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body))
}

async fn regenerate() -> impl IntoResponse {
    let result = async { issue_embedding::get()?.regenerate().await }.await;
    match result {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => {
            tracing::warn!(%error, "Could not regenerate vector search index");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ApiResponse::<()>::error(
                    "Could not confirm vector index regeneration",
                )),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::{body::Body, http::Request};
    use serde_json::json;
    use tower::ServiceExt;

    use super::*;

    #[tokio::test]
    async fn vector_search_routes_require_the_system_settings_access_boundary() {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let access = server_access::test_support::access(
            pool.clone(),
            dir.path().to_owned(),
            json!({"keys": []}),
        )
        .await;
        let cookie = server_access::test_support::web_session(&access).await;
        let app = access.layer(Router::new().nest("/api", router(pool)));
        for (method, path) in [
            ("GET", "/api/vector-search/status"),
            ("POST", "/api/vector-search/regenerate"),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(path)
                        .header("host", "203.0.113.7:8443")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/vector-search/status")
                    .header("host", "203.0.113.7:8443")
                    .header("cookie", &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(matches!(
            response.status(),
            StatusCode::OK | StatusCode::SERVICE_UNAVAILABLE
        ));
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/vector-search/regenerate")
                    .header("host", "203.0.113.7:8443")
                    .header("cookie", &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
}
