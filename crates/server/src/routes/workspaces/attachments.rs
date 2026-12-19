use std::path::Path;

use axum::{
    Extension, Router,
    extract::{DefaultBodyLimit, Multipart, Path as AxumPath, Query, State},
    middleware::from_fn_with_state,
    response::{Json, Response},
    routing::{get, post},
};
use db::models::{file::File, session::Session, workspace::Workspace};
use deployment::Deployment;
use serde::Deserialize;
use services::services::{container::ContainerService, file::FileError};
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{
    DeploymentImpl,
    error::ApiError,
    middleware::load_workspace_middleware,
    routes::attachments::{AttachmentMetadata, AttachmentResponse, read_upload, serve_file_record},
};

#[derive(Debug, Deserialize)]
struct AttachmentMetadataQuery {
    path: String,
    session_id: Uuid,
}

#[derive(Debug, Deserialize)]
struct SessionScopedQuery {
    session_id: Uuid,
}

#[derive(Debug, Deserialize)]
struct UploadQuery {
    session_id: Option<Uuid>,
}

async fn get_workspace_files(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
) -> Result<Json<ApiResponse<Vec<AttachmentResponse>>>, ApiError> {
    let files =
        File::find_by_workspace_id(&mut *deployment.db().pool.acquire().await?, workspace.id)
            .await?
            .into_iter()
            .map(AttachmentResponse::from_file)
            .collect();
    Ok(Json(ApiResponse::success(files)))
}

async fn upload_file(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<UploadQuery>,
    multipart: Multipart,
) -> Result<Json<ApiResponse<AttachmentResponse>>, ApiError> {
    workspace.require_interactive()?;
    if workspace.archived {
        return Err(ApiError::Conflict(
            "Restore the Workspace before uploading attachments.".into(),
        ));
    }
    let (name, bytes) = read_upload(multipart).await?;
    if let Some(session_id) = query.session_id {
        check_session(&deployment, workspace.id, session_id).await?;
    }
    let file = if let Some(assignment) =
        db::models::workspace_assignment::Assignment::find(&deployment.db().pool, workspace.id)
            .await?
    {
        if !services::services::remote_workspace::transport::online(
            &deployment.db().pool,
            assignment.worker_id,
        )
        .await
        {
            return Err(ApiError::Conflict("Worker disconnected".into()));
        }
        deployment
            .file()
            .store_remote_workspace_file(&bytes, &name, &assignment)
            .await?
    } else {
        let root = resolve_session_base_path(&deployment, &workspace).await?;
        deployment
            .file()
            .store_workspace_file(&bytes, &name, workspace.id, &root)
            .await?
    };
    Ok(Json(ApiResponse::success(AttachmentResponse::from_file(
        file,
    ))))
}

async fn get_attachment_metadata(
    AxumPath(workspace_id): AxumPath<Uuid>,
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<AttachmentMetadataQuery>,
) -> Result<Json<ApiResponse<AttachmentMetadata>>, ApiError> {
    check_session(&deployment, workspace_id, query.session_id).await?;
    let mut metadata = AttachmentMetadata {
        exists: false,
        file_name: None,
        path: Some(query.path.clone()),
        size_bytes: None,
        format: None,
        proxy_url: None,
    };
    let prefix = format!("{}/", utils::path::LVK_ATTACHMENTS_DIR);
    if let Some(name) = query.path.strip_prefix(&prefix)
        && let Some(file) = deployment.file().history_file(workspace_id, name).await?
    {
        metadata.file_name = Some(file.original_name.clone());
        metadata.size_bytes = Some(file.size_bytes);
        metadata.format = Path::new(name)
            .extension()
            .map(|ext| ext.to_string_lossy().to_lowercase());
        match deployment.file().read_original(&file) {
            Ok(_) => {
                metadata.exists = true;
                metadata.proxy_url = Some(format!(
                    "/api/workspaces/{workspace_id}/attachments/file/{name}?session_id={}",
                    query.session_id
                ));
            }
            Err(FileError::Deleted | FileError::NotFound) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(Json(ApiResponse::success(metadata)))
}

async fn serve_file(
    AxumPath((workspace_id, name)): AxumPath<(Uuid, String)>,
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<SessionScopedQuery>,
) -> Result<Response, ApiError> {
    check_session(&deployment, workspace_id, query.session_id).await?;
    let file = deployment
        .file()
        .history_file(workspace_id, &name)
        .await?
        .ok_or(FileError::NotFound)?;
    serve_file_record(&deployment, file)
}

async fn check_session(
    deployment: &DeploymentImpl,
    workspace_id: Uuid,
    session_id: Uuid,
) -> Result<(), ApiError> {
    if Session::find_by_id(&deployment.db().pool, session_id)
        .await?
        .is_none_or(|session| session.workspace_id != workspace_id)
    {
        return Err(FileError::NotFound.into());
    }
    Ok(())
}

async fn resolve_session_base_path(
    deployment: &DeploymentImpl,
    workspace: &Workspace,
) -> Result<std::path::PathBuf, ApiError> {
    let container_ref = match workspace
        .container_ref
        .as_ref()
        .filter(|p| std::path::Path::new(p).is_dir())
    {
        Some(path) => path.clone(),
        None => {
            deployment
                .container()
                .container_for_inspection(workspace)
                .await?
        }
    };
    let workspace_path = std::path::PathBuf::from(container_ref);
    // Cwd is the Workspace root for both worktrees and direct folders. Saved
    // legacy session paths and files are retained; cache copies are placed here.
    let base_path = tokio::fs::canonicalize(&workspace_path).await?;
    Ok(base_path)
}

pub fn router(deployment: &DeploymentImpl) -> Router<DeploymentImpl> {
    Router::new()
        .route("/", get(get_workspace_files))
        .route(
            "/upload",
            post(upload_file).layer(DefaultBodyLimit::max(20 * 1024 * 1024)),
        )
        .layer(from_fn_with_state(
            deployment.clone(),
            load_workspace_middleware,
        ))
        .route("/metadata", get(get_attachment_metadata))
        .route("/file/{name}", get(serve_file))
}
