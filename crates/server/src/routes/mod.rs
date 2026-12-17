#[cfg(feature = "developer-runtime")]
pub(crate) mod dev_frontend;
pub mod github_credentials;
pub mod help;
mod shared_storage;
use axum::{
    Router,
    routing::{IntoMakeService, get},
};
use tower_http::{compression::CompressionLayer, validate_request::ValidateRequestHeaderLayer};

use crate::{DeploymentImpl, middleware};

pub mod agent_runs;
pub mod agent_settings;
pub mod agent_tools;
pub mod approvals;
mod board_run_events;
mod change_manifests;
pub mod config;
pub mod containers;
pub mod filesystem;
mod provider_usage;
mod repository_read;
// pub mod github;
pub mod attachments;
pub mod design_notes;
pub mod events;
pub mod execution_processes;
pub mod frontend;
mod graph_consultation;
pub mod health;
pub mod integration_validation;
pub mod integrations;
pub(crate) mod issue_goal;
pub mod kanban_graph;
pub mod local_remote;
pub mod openwiki;
pub mod parallel_context;
mod pet_images;
mod project_transfer;
mod project_utilities;
pub mod repo;
mod resource_observation;
pub mod scratch;
pub mod search;
pub mod sessions;
pub mod tags;
pub mod terminal;
mod vector_search;
pub mod web_push;
pub mod workspaces;

pub async fn router(
    deployment: DeploymentImpl,
    access: server_access::Access,
    push: &web_push::WebPushRuntime,
) -> IntoMakeService<Router> {
    use deployment::Deployment;

    let hosts = crate::execution_hosts::Hosts::new(deployment.db().pool.clone());
    let remote_mcp =
        crate::remote_mcp::configured_router(deployment.clone(), access.clone(), hosts.clone())
            .expect("Invalid remote MCP configuration; refusing to start");
    let local_routes = Router::new()
        .route("/health", get(health::health_check))
        .merge(config::router())
        .merge(vector_search::router(deployment.db().pool.clone()))
        .merge(web_push::router(push))
        .merge(crate::outbound::admin::router(
            deployment.db().pool.clone(),
            access.clone(),
        ))
        .merge(agent_settings::router())
        .merge(provider_usage::router())
        .merge(repository_read::router(&deployment))
        .merge(agent_tools::router())
        .merge(containers::router(&deployment))
        .merge(workspaces::router(&deployment))
        .merge(agent_runs::router(&deployment))
        .merge(board_run_events::router())
        .merge(execution_processes::router(&deployment))
        .merge(tags::router(&deployment))
        .merge(design_notes::router())
        .merge(kanban_graph::router(deployment.db().pool.clone()))
        .merge(change_manifests::router(deployment.db().pool.clone()))
        .merge(graph_consultation::router())
        .merge(filesystem::router())
        .merge(repo::router())
        .merge(integrations::router())
        .merge(resource_observation::router())
        .merge(resource_observation::environment_router(&deployment))
        .merge(project_utilities::router())
        .merge(project_transfer::router(&deployment))
        .merge(events::router(&deployment))
        .merge(approvals::router())
        .merge(scratch::router(&deployment))
        .merge(search::router(&deployment))
        .merge(sessions::router(&deployment))
        .merge(help::router())
        .merge(terminal::router())
        .nest("/local", local_remote::router())
        .nest("/board", local_remote::board_api::router())
        .nest("/pets/images", pet_images::router())
        .with_state(deployment.clone());

    let api_routes = Router::new()
        .merge(local_routes)
        .merge(crate::execution_hosts::router(hosts))
        .layer(ValidateRequestHeaderLayer::custom(
            middleware::validate_origin,
        ))
        .layer(axum::middleware::from_fn(middleware::log_server_errors))
        .with_state(deployment);

    access
        .layer(middleware::maintenance::with_maintenance(
            frontend::router(api_routes)
                .merge(remote_mcp)
                .merge(server_access::router(access.clone())),
        ))
        .layer(response_compression())
        .into_make_service()
}

pub mod repository_push;

fn response_compression() -> CompressionLayer {
    CompressionLayer::new().no_br()
}

#[cfg(test)]
mod tests {
    use axum::{
        Json,
        body::{Body, to_bytes},
        http::{Request, StatusCode, header},
    };
    use tower::ServiceExt;

    use super::*;

    #[tokio::test]
    async fn mixed_accept_encoding_uses_gzip_for_json() {
        let app = Router::new()
            .route("/", get(|| async { Json(vec!["issue summary"; 128]) }))
            .layer(response_compression());

        let response = app
            .oneshot(
                Request::builder()
                    .header(header::ACCEPT_ENCODING, "gzip, deflate, br, zstd")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");
        let compressed = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(compressed.starts_with(&[0x1f, 0x8b]));
    }
}
