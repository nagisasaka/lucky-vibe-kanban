use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Path, State},
    http::header,
    response::Response,
    routing::{get, post},
};
use deployment::Deployment;
use services::services::pet_images::{MAX_PET_IMAGE_BYTES, PetImages, pet_image_mime_type};
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{DeploymentImpl, error::ApiError};

pub(super) fn router() -> Router<DeploymentImpl> {
    Router::new()
        .route(
            "/upload",
            post(upload).layer(DefaultBodyLimit::max(MAX_PET_IMAGE_BYTES)),
        )
        .route("/{id}", get(image))
}

async fn upload(
    State(deployment): State<DeploymentImpl>,
    bytes: Bytes,
) -> Result<Json<ApiResponse<Uuid>>, ApiError> {
    if pet_image_mime_type(&bytes).is_none() {
        return Err(ApiError::BadRequest(
            "Expected a PNG or WebP Pet image".into(),
        ));
    }
    let id = PetImages::for_instance(&deployment.db().pool)
        .store(&bytes)
        .await?;
    Ok(Json(ApiResponse::success(id)))
}

async fn image(
    State(deployment): State<DeploymentImpl>,
    Path(id): Path<Uuid>,
) -> Result<Response, ApiError> {
    let (bytes, mime_type) = PetImages::for_instance(&deployment.db().pool)
        .load(id)
        .await?;
    Response::builder()
        .header(header::CONTENT_TYPE, mime_type)
        .header(header::CONTENT_LENGTH, bytes.len())
        .header(header::CACHE_CONTROL, "private, max-age=31536000")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Body::from(bytes))
        .map_err(|error| {
            services::services::file::FileError::ResponseBuildError(error.to_string()).into()
        })
}
