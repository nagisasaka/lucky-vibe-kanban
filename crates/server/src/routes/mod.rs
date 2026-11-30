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
pub mod config;
pub mod containers;
pub mod filesystem;
mod provider_usage;
mod repository_read;
// pub mod github;
pub(crate) mod attachment_transfer;
pub mod attachments;
pub mod design_notes;
pub mod events;
pub mod execution_processes;
pub mod frontend;
mod graph_consultation;
pub mod health;
pub mod integration_validation;
pub mod integrations;
pub mod kanban_graph;
pub mod local_remote;
pub mod openwiki;
pub mod parallel_context;
mod project_transfer;
mod project_utilities;
pub mod releases;
pub mod repo;
mod resource_observation;
pub mod saved_filters;
pub mod scratch;
pub mod search;
pub mod sessions;
pub mod tags;
pub mod terminal;
pub mod todos;
mod vector_search;
mod web_push;
pub mod workflows;
pub mod workspaces;

pub fn router(
    deployment: DeploymentImpl,
    access: server_access::Access,
) -> IntoMakeService<Router> {
    use deployment::Deployment;

    let remote_mcp = crate::remote_mcp::configured_router(deployment.clone(), access.clone())
        .expect("Invalid remote MCP configuration; refusing to start");
    let local_routes = Router::new()
        .route("/health", get(health::health_check))
        .merge(config::router())
        .merge(vector_search::router(deployment.db().pool.clone()))
        .merge(web_push::router(&deployment, access.clone()))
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
        .merge(todos::router())
        .merge(design_notes::router())
        .merge(saved_filters::router())
        .merge(kanban_graph::router(deployment.db().pool.clone()))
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
        .merge(releases::router())
        .merge(sessions::router(&deployment))
        .merge(help::router())
        .merge(terminal::router())
        .nest("/local", local_remote::router(&deployment))
        .nest("/board", local_remote::board_api::router())
        .nest("/attachments", attachments::routes())
        .merge(attachment_transfer::router(&deployment))
        .merge(crate::remote_mcp::execution_router())
        .with_state(deployment.clone());

    let api_routes = Router::new()
        .merge(local_routes)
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
        .layer(CompressionLayer::new())
        .into_make_service()
}

pub mod workflow_presets;

pub mod repository_push;
