use api_types::{
    CreateBoardTagRequest, CreateBoardTagResult, ListTagsResponse, Tag, TagDefinitionRejection,
};
use axum::{
    Router,
    extract::{Json, Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json as ResponseJson, Response},
    routing::get,
};
use serde::Deserialize;
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{DeploymentImpl, error::ApiError};

#[derive(Debug, Deserialize)]
pub(super) struct ListTagsQuery {
    pub project_id: Uuid,
}

pub(super) fn router() -> Router<DeploymentImpl> {
    Router::new()
        .route("/tags", get(list_tags).post(create_tag))
        .route("/tags/{tag_id}", get(get_tag))
}

async fn list_tags(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<ListTagsQuery>,
) -> Result<ResponseJson<ApiResponse<ListTagsResponse>>, ApiError> {
    let client = super::Store::new(&deployment);
    let response = client.list_tags(query.project_id).await?;
    Ok(ResponseJson(ApiResponse::success(response)))
}

async fn get_tag(
    State(deployment): State<DeploymentImpl>,
    Path(tag_id): Path<Uuid>,
) -> Result<ResponseJson<ApiResponse<Tag>>, ApiError> {
    let client = super::Store::new(&deployment);
    let response = client.get_tag(tag_id).await?;
    Ok(ResponseJson(ApiResponse::success(response)))
}

async fn create_tag(
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<CreateBoardTagRequest>,
) -> Result<Response, ApiError> {
    use db::models::board_tag::DefinitionError;

    let client = super::Store::new(&deployment);
    match client.create_tag(request).await {
        Ok(result) => Ok(ResponseJson(ApiResponse::<_, ()>::success(result)).into_response()),
        Err(DefinitionError::Validation(rejection)) => Ok((
            StatusCode::BAD_REQUEST,
            ResponseJson(
                ApiResponse::<CreateBoardTagResult, TagDefinitionRejection>::error_with_data(
                    rejection,
                ),
            ),
        )
            .into_response()),
        Err(error) => Err(super::super::tag_definition_error(error)),
    }
}
