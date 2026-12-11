#[cfg(all(debug_assertions, not(feature = "developer-runtime")))]
use std::path::Path;

use axum::{
    Router,
    body::Body,
    http::HeaderValue,
    response::{IntoResponse, Response},
    routing::get,
};
use reqwest::{StatusCode, header};
#[cfg(any(not(debug_assertions), feature = "developer-runtime"))]
use rust_embed::RustEmbed;

#[cfg(all(debug_assertions, not(feature = "developer-runtime")))]
const DEBUG_FRONTEND_DIST: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/local-web/dist");

pub(super) fn check_debug_frontend_dist(
    _workspace_path: Option<&str>,
) -> Result<(), crate::error::ApiError> {
    #[cfg(all(debug_assertions, not(feature = "developer-runtime")))]
    if let Some(workspace_path) = _workspace_path {
        return check_frontend_dist(Path::new(workspace_path), Path::new(DEBUG_FRONTEND_DIST));
    }
    Ok(())
}

#[cfg(all(debug_assertions, not(feature = "developer-runtime")))]
fn check_frontend_dist(root: &Path, dist: &Path) -> Result<(), crate::error::ApiError> {
    // Debug requests read dist directly from the checkout.
    if let (Ok(root), Ok(dist)) = (root.canonicalize(), dist.canonicalize())
        && dist.starts_with(root)
    {
        return Err(crate::error::ApiError::Conflict(
            "このサーバーが配信中のフロントエンドを含むWorkspaceは削除できません。".into(),
        ));
    }
    Ok(())
}

#[cfg(any(not(debug_assertions), feature = "developer-runtime"))]
#[derive(RustEmbed)]
#[folder = "../../packages/local-web/dist"]
pub struct Assets;

#[cfg(any(not(debug_assertions), feature = "developer-runtime"))]
fn frontend_bytes(path: &str) -> Option<Vec<u8>> {
    Assets::get(path).map(|asset| asset.data.into_owned())
}

#[cfg(all(debug_assertions, not(feature = "developer-runtime")))]
fn frontend_bytes(path: &str) -> Option<Vec<u8>> {
    // Staging can compile the binary before building the Vite files. Read
    // dist from its checkout on demand, independent of the embedded catalogs.
    read_frontend_dist(Path::new(DEBUG_FRONTEND_DIST), path)
}

#[cfg(all(debug_assertions, not(feature = "developer-runtime")))]
fn read_frontend_dist(root: &Path, path: &str) -> Option<Vec<u8>> {
    let root = root.canonicalize().ok()?;
    let path = root.join(path.replace('\\', "/")).canonicalize().ok()?;
    if !path.starts_with(&root) || !path.is_file() {
        return None;
    }
    std::fs::read(path).ok()
}

pub(super) fn router(api_routes: Router) -> Router {
    Router::new()
        .route("/", get(serve_frontend_root))
        .route("/{*path}", get(serve_frontend))
        .nest("/api", api_routes)
}

pub(super) async fn serve_frontend(
    axum::extract::OriginalUri(uri): axum::extract::OriginalUri,
    axum::extract::Path(path): axum::extract::Path<String>,
) -> Response {
    // Nested misses can reach this wildcard. API errors must never become a
    // successful SPA document (or loop through the Vite API proxy).
    if uri.path() == "/api" || uri.path().starts_with("/api/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = path.trim_start_matches('/');
    serve_file(path).await
}

pub(super) async fn serve_frontend_root() -> impl IntoResponse {
    serve_file("index.html").await
}

async fn serve_file(path: &str) -> Response {
    #[cfg(feature = "developer-runtime")]
    if let Some(result) = super::dev_frontend::get(path) {
        return match result {
            Ok(Some(file)) => Response::builder()
                .status(StatusCode::OK)
                .header(
                    header::CONTENT_TYPE,
                    mime_guess::from_path(&file.name)
                        .first_or_octet_stream()
                        .as_ref(),
                )
                .header(
                    header::CACHE_CONTROL,
                    if file.immutable {
                        "public, max-age=31536000, immutable"
                    } else {
                        "no-cache"
                    },
                )
                .header("x-lvk-frontend-revision", file.revision)
                .body(Body::from(file.bytes))
                .unwrap(),
            Ok(None) => StatusCode::NOT_FOUND.into_response(),
            Err(error) => {
                tracing::error!(%error, "Invalid developer frontend");
                StatusCode::SERVICE_UNAVAILABLE.into_response()
            }
        };
    }
    match frontend_bytes(path) {
        Some(content) => {
            let mime = mime_guess::from_path(path).first_or_octet_stream();

            Response::builder()
                .status(StatusCode::OK)
                .header(
                    header::CONTENT_TYPE,
                    HeaderValue::from_str(mime.as_ref()).unwrap(),
                )
                .body(Body::from(content))
                .unwrap()
        }
        None => {
            // For SPA routing, serve index.html for unknown routes
            if let Some(index) = frontend_bytes("index.html") {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, HeaderValue::from_static("text/html"))
                    .body(Body::from(index))
                    .unwrap()
            } else {
                Response::builder()
                    .status(StatusCode::NOT_FOUND)
                    .body(Body::from("404 Not Found"))
                    .unwrap()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(debug_assertions, not(feature = "developer-runtime")))]
    #[test]
    fn debug_frontend_dist_protects_checkout_and_allows_sibling() {
        let directory = tempfile::tempdir().unwrap();
        let checkout = directory.path().join("checkout");
        let dist = checkout.join("packages/local-web/dist");
        let sibling = directory.path().join("checkout-other");
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::create_dir(&sibling).unwrap();

        assert!(matches!(
            check_frontend_dist(&checkout, &dist),
            Err(crate::error::ApiError::Conflict(_))
        ));
        assert!(check_frontend_dist(&sibling, &dist).is_ok());
    }

    #[cfg(all(debug_assertions, not(feature = "developer-runtime")))]
    #[test]
    fn debug_frontend_reads_the_current_dist_and_rejects_escapes() {
        let directory = tempfile::tempdir().unwrap();
        let dist = directory.path().join("dist");
        std::fs::create_dir(&dist).unwrap();
        assert!(read_frontend_dist(&dist, "index.html").is_none());

        let index = dist.join("index.html");
        std::fs::write(&index, "built after Cargo").unwrap();
        assert_eq!(
            read_frontend_dist(&dist, "index.html").unwrap(),
            b"built after Cargo"
        );
        std::fs::write(&index, "replacement frontend").unwrap();
        assert_eq!(
            read_frontend_dist(&dist, "index.html").unwrap(),
            b"replacement frontend"
        );

        let private = directory.path().join("private");
        std::fs::write(&private, "outside dist").unwrap();
        assert!(read_frontend_dist(&dist, "../private").is_none());
        assert!(read_frontend_dist(&dist, "..\\private").is_none());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&private, dist.join("alias")).unwrap();
            assert!(read_frontend_dist(&dist, "alias").is_none());
        }
    }

    #[tokio::test]
    async fn production_fallback_keeps_api_misses_out_of_spa() {
        let app = router(
            Router::new()
                .route("/health", get(super::super::health::health_check))
                .route(
                    "/hosts/{host}/known",
                    get(|| async { axum::Json("host reply") }),
                ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        for path in [
            "/api",
            "/api/",
            "/api/no-such-route",
            "/api/hosts/unknown/missing",
        ] {
            let response = client.get(format!("{base}{path}")).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
            assert!(
                !response
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .is_some_and(|value| value.to_str().unwrap().contains("text/html"))
            );
            assert!(!response.headers().contains_key(header::LOCATION));
            assert!(
                !client
                    .post(format!("{base}{path}"))
                    .send()
                    .await
                    .unwrap()
                    .status()
                    .is_success()
            );
        }
        for path in ["/api/health", "/api/hosts/test/known"] {
            let response = client.get(format!("{base}{path}")).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert!(
                response.headers()[header::CONTENT_TYPE]
                    .to_str()
                    .unwrap()
                    .contains("application/json")
            );
        }
        let index = frontend_bytes("index.html").expect("frontend entry");
        for path in [
            "/",
            "/workspaces/example",
            "/apiculture",
            "/hosts/test/workspaces/example",
        ] {
            let response = client.get(format!("{base}{path}")).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(response.bytes().await.unwrap().as_ref(), index.as_slice());
        }
        let asset = "lvk-push-sw.js";
        let response = client.get(format!("{base}/{asset}")).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.bytes().await.unwrap().as_ref(),
            frontend_bytes(asset)
                .expect("built frontend asset")
                .as_slice()
        );
        server.abort();
    }
}
