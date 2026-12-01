use axum::{
    body::Body,
    extract::Multipart,
    http::{StatusCode, header},
    response::Response,
};
use chrono::{DateTime, Utc};
use db::models::file::File;
use deployment::Deployment;
use serde::{Deserialize, Serialize};
use services::services::file::FileError;
use ts_rs::TS;
use uuid::Uuid;

use crate::{DeploymentImpl, error::ApiError};

pub(crate) fn content_type_and_disposition_for_attachment(
    mime_type: &str,
) -> (&str, Option<&'static str>) {
    if is_safe_inline_attachment_mime_type(mime_type) {
        (mime_type, None)
    } else {
        ("application/octet-stream", Some("attachment"))
    }
}

fn is_safe_inline_attachment_mime_type(mime_type: &str) -> bool {
    matches!(
        mime_type,
        "image/png"
            | "image/jpeg"
            | "image/gif"
            | "image/webp"
            | "image/bmp"
            | "image/x-icon"
            | "image/tiff"
    )
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AttachmentResponse {
    pub id: Uuid,
    pub file_path: String, // relative path to display in markdown
    pub original_name: String,
    pub mime_type: Option<String>,
    pub size_bytes: i64,
    pub hash: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub issue_id: Option<Uuid>,
    pub deleted_at: Option<DateTime<Utc>>,
    pub deletion_pending: bool,
}

impl AttachmentResponse {
    pub fn from_file(file: File) -> Self {
        let markdown_path = format!("{}/{}", utils::path::LVK_ATTACHMENTS_DIR, file.file_path);
        Self {
            id: file.id,
            file_path: markdown_path,
            original_name: file.original_name,
            mime_type: file.mime_type,
            size_bytes: file.size_bytes,
            hash: file.hash,
            created_at: file.created_at,
            updated_at: file.updated_at,
            issue_id: file.issue_id,
            deleted_at: file.deleted_at,
            deletion_pending: file.deletion_pending,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, TS)]
pub struct AttachmentMetadata {
    pub exists: bool,
    pub file_name: Option<String>,
    pub path: Option<String>,
    pub size_bytes: Option<i64>,
    pub format: Option<String>,
    pub proxy_url: Option<String>,
}

pub(crate) async fn read_upload(
    mut multipart: Multipart,
) -> Result<(String, axum::body::Bytes), ApiError> {
    while let Some(field) = multipart.next_field().await? {
        if field.name() == Some("image") {
            let filename = field.file_name().unwrap_or("file.bin").to_owned();
            return Ok((filename, field.bytes().await?));
        }
    }
    Err(ApiError::BadRequest("Missing attachment".into()))
}

pub(crate) fn serve_file_record(
    deployment: &DeploymentImpl,
    file: File,
) -> Result<Response, ApiError> {
    let bytes = deployment.file().read_original(&file)?;
    let (content_type, content_disposition) = content_type_and_disposition_for_attachment(
        file.mime_type
            .as_deref()
            .unwrap_or("application/octet-stream"),
    );
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, bytes.len())
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    if let Some(disposition) = content_disposition {
        response = response.header(header::CONTENT_DISPOSITION, disposition);
    }
    response
        .body(Body::from(bytes))
        .map_err(|e| ApiError::File(FileError::ResponseBuildError(e.to_string())))
}

#[cfg(test)]
mod tests {
    use axum::http::header;

    use super::content_type_and_disposition_for_attachment;

    #[test]
    fn allows_safe_images_inline() {
        let (content_type, disposition) = content_type_and_disposition_for_attachment("image/png");
        assert_eq!(content_type, "image/png");
        assert_eq!(disposition, None);
    }

    #[test]
    fn forces_html_to_download() {
        let (content_type, disposition) = content_type_and_disposition_for_attachment("text/html");
        assert_eq!(content_type, "application/octet-stream");
        assert_eq!(disposition, Some("attachment"));
    }

    #[test]
    fn forces_svg_to_download() {
        let (content_type, disposition) =
            content_type_and_disposition_for_attachment("image/svg+xml");
        assert_eq!(content_type, "application/octet-stream");
        assert_eq!(disposition, Some("attachment"));
    }

    #[test]
    fn forces_pdf_to_download() {
        let (content_type, disposition) =
            content_type_and_disposition_for_attachment("application/pdf");
        assert_eq!(content_type, "application/octet-stream");
        assert_eq!(disposition, Some("attachment"));
    }

    #[test]
    fn forces_unknown_types_to_download() {
        let (content_type, disposition) =
            content_type_and_disposition_for_attachment("application/octet-stream");
        assert_eq!(content_type, "application/octet-stream");
        assert_eq!(disposition, Some("attachment"));
    }

    #[test]
    fn nosniff_header_name_matches_expected() {
        assert_eq!(
            header::X_CONTENT_TYPE_OPTIONS.as_str(),
            "x-content-type-options"
        );
    }
}
