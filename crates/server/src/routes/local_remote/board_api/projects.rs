use api_types::Project;
use axum::{
    Router,
    extract::{Path, Query, State},
    response::Json as ResponseJson,
    routing::get,
};
use deployment::Deployment;
use serde::{Deserialize, Serialize};
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{DeploymentImpl, error::ApiError};

#[derive(Debug, Deserialize)]
struct ListRemoteProjectsQuery {
    pub organization_id: Uuid,
}

#[derive(Serialize)]
struct BoardProject {
    #[serde(flatten)]
    project: Project,
    organization_id: Uuid,
}

pub(super) fn router() -> Router<DeploymentImpl> {
    Router::new()
        .route("/projects", get(list_remote_projects))
        .route("/projects/{project_id}", get(get_remote_project))
}

async fn list_remote_projects(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<ListRemoteProjectsQuery>,
) -> Result<ResponseJson<ApiResponse<serde_json::Value>>, ApiError> {
    let projects = if query.organization_id == super::local_org_id() {
        super::super::list_local_projects(&deployment.db().pool)
            .await?
            .into_iter()
            .map(|project| BoardProject {
                project,
                organization_id: query.organization_id,
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    Ok(ResponseJson(ApiResponse::success(
        serde_json::json!({ "projects": projects }),
    )))
}

async fn get_remote_project(
    State(deployment): State<DeploymentImpl>,
    Path(project_id): Path<Uuid>,
) -> Result<ResponseJson<ApiResponse<BoardProject>>, ApiError> {
    let project = super::super::get_local_project(&deployment.db().pool, project_id).await?;
    Ok(ResponseJson(ApiResponse::success(BoardProject {
        project,
        organization_id: super::local_org_id(),
    })))
}
