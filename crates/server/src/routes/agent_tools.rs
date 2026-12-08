use std::path::Path;

use axum::{
    Json, Router,
    extract::{Query, State},
    response::Json as ResponseJson,
    routing::{get, post},
};
use executors::agent_tools::{
    AgentToolDefinition, AgentToolError, AgentToolLocator, AgentToolOperationError,
    AgentToolService, CopyAgentToolRequest, RemoveAgentToolRequest, ToggleAgentToolRequest,
    public_api::{
        AgentToolInventoryView, AgentToolView, CopyAgentToolView, CreateAgentToolWriteRequest,
        ReadAgentToolDefinitionRequest, UpdateAgentToolWriteRequest, public_tool_error,
    },
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use utils::response::ApiResponse;

use crate::DeploymentImpl;

pub fn router() -> Router<DeploymentImpl> {
    Router::new()
        .route("/agent-tools", get(discover).post(create).put(update))
        .route("/agent-tools/remove", post(remove))
        .route("/agent-tools/toggle", post(toggle))
        .route("/agent-tools/copy", post(copy))
        .route("/agent-tools/reveal", post(reveal))
        .route("/agent-tools/read-definition", post(read_definition))
}

#[derive(Debug, Clone, Deserialize, TS)]
pub struct AgentToolDiscoveryQuery {
    #[serde(default)]
    pub project_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, TS)]
pub struct AgentToolRevealResponse {
    pub native_path: String,
}

type Response<T> = ResponseJson<ApiResponse<T, AgentToolOperationError>>;

async fn respond<T: Send + 'static>(
    operation: impl FnOnce(AgentToolService) -> Result<T, AgentToolOperationError> + Send + 'static,
) -> Response<T> {
    let result = tokio::task::spawn_blocking(move || {
        AgentToolService::from_system()
            .map_err(|error| public_tool_error(error, None, None))
            .and_then(operation)
    })
    .await
    .map_err(|err| public_tool_error(AgentToolError::Io(std::io::Error::other(err)), None, None))
    .flatten();
    match result {
        Ok(item) => ResponseJson(ApiResponse::success(item)),
        Err(error) => ResponseJson(ApiResponse::error_with_data(error)),
    }
}

fn operation_error(error: AgentToolError, locator: &AgentToolLocator) -> AgentToolOperationError {
    public_tool_error(error, Some(locator.provider), Some(locator.name.clone()))
}

async fn discover(
    State(_deployment): State<DeploymentImpl>,
    Query(query): Query<AgentToolDiscoveryQuery>,
) -> Response<AgentToolInventoryView> {
    respond(move |service| {
        Ok(service
            .discover(query.project_path.as_deref().map(Path::new))
            .into())
    })
    .await
}

async fn create(
    State(_deployment): State<DeploymentImpl>,
    Json(request): Json<CreateAgentToolWriteRequest>,
) -> Response<AgentToolView> {
    let locator = request.target.clone();
    respond(move |service| {
        service
            .create_from_write(request)
            .map_err(|error| operation_error(error, &locator))
    })
    .await
}

async fn update(
    State(_deployment): State<DeploymentImpl>,
    Json(request): Json<UpdateAgentToolWriteRequest>,
) -> Response<AgentToolView> {
    let locator = request.target.clone();
    respond(move |service| {
        service
            .update_from_write(request)
            .map_err(|error| operation_error(error, &locator))
    })
    .await
}

async fn remove(
    State(_deployment): State<DeploymentImpl>,
    Json(request): Json<RemoveAgentToolRequest>,
) -> Response<()> {
    let locator = request.target.clone();
    respond(move |service| {
        service
            .remove(request)
            .map_err(|error| operation_error(error, &locator))
    })
    .await
}

async fn toggle(
    State(_deployment): State<DeploymentImpl>,
    Json(request): Json<ToggleAgentToolRequest>,
) -> Response<AgentToolView> {
    let locator = request.target.clone();
    respond(move |service| {
        service
            .set_enabled(request)
            .map(Into::into)
            .map_err(|error| operation_error(error, &locator))
    })
    .await
}

async fn copy(
    State(_deployment): State<DeploymentImpl>,
    Json(request): Json<CopyAgentToolRequest>,
) -> Response<CopyAgentToolView> {
    let locator = request.source.clone();
    respond(move |service| {
        service
            .copy(request)
            .map(Into::into)
            .map_err(|error| operation_error(error, &locator))
    })
    .await
}

async fn reveal(
    State(_deployment): State<DeploymentImpl>,
    Json(locator): Json<AgentToolLocator>,
) -> Response<AgentToolRevealResponse> {
    respond(move |service| {
        service
            .get(&locator)
            .map(|item| AgentToolRevealResponse {
                native_path: item.native_path,
            })
            .map_err(|error| operation_error(error, &locator))
    })
    .await
}

async fn read_definition(
    State(_deployment): State<DeploymentImpl>,
    Json(request): Json<ReadAgentToolDefinitionRequest>,
) -> Response<AgentToolDefinition> {
    let locator = request.target.clone();
    respond(move |service| {
        service
            .read_definition(request)
            .map_err(|error| operation_error(error, &locator))
    })
    .await
}
