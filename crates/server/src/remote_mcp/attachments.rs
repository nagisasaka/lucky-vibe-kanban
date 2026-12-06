//! MCP reads and writes the same Issue originals as the attachment UI.
use std::path::{Component, Path};

use anyhow::Result;
use api_types::issue_attachments_mcp::{
    DOCUMENT_LIMIT, GET_DESCRIPTION, Get, IMAGE_LIMIT, LIST_DESCRIPTION, List,
    STDIO_UPLOAD_DESCRIPTION, StdioUpload, UPLOAD_DESCRIPTION, Upload, host_file_schema,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use db::models::{file::File, workspace::Workspace};
use rmcp::model::{CallToolResult, Content, ResourceContents, Tool};
use serde_json::{Value, json};
use services::services::{
    file::{FileError, FileService, MAX_SIZE, valid_filename},
    workspace_usage::inspection_root,
};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use utils::mcp_error::{Category, Diagnostic, Outcome};
use uuid::Uuid;

use super::{
    Remote,
    auth::Principal,
    errors,
    read::{arguments, definition},
};
use crate::{
    error::ApiError,
    routes::{attachments::AttachmentResponse, local_remote::issue_attachments},
};

// A tagged raw fingerprint means the companion admission hash covers the resolved
// request. Older upload receipts used the file name and content digest instead.
pub(super) const REQUEST_HASH_PREFIX: &str = "upload-args-v1:";
pub(super) const UPLOAD: &str = "upload_issue_attachment";
pub(super) const LIST: &str = "list_issue_attachments";
pub(super) const GET: &str = "get_issue_attachment";

pub(super) fn tools() -> Vec<Tool> {
    let mut upload =
        serde_json::to_value(definition::<Upload>(UPLOAD, UPLOAD_DESCRIPTION)).unwrap();
    upload["inputSchema"]["properties"]["file"] = host_file_schema();
    upload["annotations"] = json!({"readOnlyHint":false,"destructiveHint":false,"idempotentHint":true,"openWorldHint":true});
    upload["_meta"] = json!({
        "securitySchemes":[{"type":"oauth2","scopes":["lvk:read","lvk:write"]}],
        "openai/fileParams":["file"],
    });
    vec![
        serde_json::from_value(upload).unwrap(),
        definition::<List>(LIST, LIST_DESCRIPTION),
        definition::<Get>(GET, GET_DESCRIPTION),
    ]
}

pub(super) fn native_tool(mut tool: Tool) -> Tool {
    if tool.name == UPLOAD {
        let mut schema = super::read::definition::<StdioUpload>(UPLOAD, STDIO_UPLOAD_DESCRIPTION);
        std::sync::Arc::make_mut(&mut schema.input_schema)["properties"]["file"] =
            host_file_schema();
        tool.input_schema = schema.input_schema;
        tool.description = schema.description;
        super::board_input::describe(&mut tool);
    }
    tool
}

pub(super) async fn call(
    remote: &Remote,
    principal: &Principal,
    lease: Option<server_access::Lease>,
    legacy_upload: bool,
    path_context: Option<(Option<super::native_issue::Binding>, &str)>,
    name: &str,
    input: Value,
) -> Result<CallToolResult> {
    let project_id = input["project_id"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .ok_or_else(|| invalid("project_id is required"))?;
    remote.require_project(project_id).await?;
    match name {
        UPLOAD => {
            let (args, source) = if input.get("path").is_some() {
                let (binding, cwd) =
                    path_context.ok_or_else(|| errors::rejection(Category::Permission))?;
                let args: StdioUpload = arguments(input.clone())?;
                let path = args
                    .path
                    .ok_or_else(|| invalid("Supply a Workspace-relative path"))?;
                let filename = workspace_filename(&path)?;
                let workspace_id = Workspace::resolve_container_ref_by_prefix(&remote.pool, cwd)
                    .await
                    .map_err(|_| errors::rejection(Category::Permission))?
                    .workspace_id;
                if let Some(binding) = binding {
                    anyhow::ensure!(
                        binding.workspace() == workspace_id
                            && binding
                                .linked_issue(&mut *remote.pool.acquire().await?)
                                .await?
                                == Some(args.issue_id),
                        errors::rejection(Category::Permission)
                    );
                }
                let ws = Workspace::find_by_id(&remote.pool, workspace_id)
                    .await?
                    .ok_or_else(|| errors::rejection(Category::NotFound))?;
                let root =
                    inspection_root(&ws).map_err(|_| errors::rejection(Category::Unavailable))?;
                anyhow::ensure!(
                    Path::new(cwd).is_absolute() && Path::new(cwd).starts_with(&root),
                    errors::rejection(Category::Permission)
                );
                (
                    Upload {
                        project_id,
                        issue_id: args.issue_id,
                        request_id: args.request_id,
                        original_name: args.original_name.unwrap_or_else(|| filename.to_owned()),
                        data_base64: args.data_base64,
                        file: args.file,
                        expected_sha256: args.expected_sha256,
                    },
                    Some(WorkspacePath { workspace_id, path }),
                )
            } else {
                (arguments::<Upload>(input.clone())?, None)
            };
            let result =
                upload(remote, principal, args, source, lease, input, legacy_upload).await?;
            Ok(CallToolResult::structured(result))
        }
        LIST => list(&remote.pool, arguments(input)?).await,
        GET => get(&remote.pool, arguments(input)?).await,
        _ => unreachable!("attachment dispatch uses the attachment tool names"),
    }
}

fn invalid(message: &'static str) -> anyhow::Error {
    errors::rejection_with_message(Category::Validation, message)
}

fn issue_lookup_error(error: ApiError) -> anyhow::Error {
    match error {
        ApiError::BadRequest(_) => errors::rejection_with_message(
            Category::NotFound,
            "Issue or attachment is unavailable in this Project",
        ),
        ApiError::Database(error) => errors::rejection(errors::database_category(&error)),
        _ => errors::rejection(Category::Internal),
    }
}

async fn require_writable_issue(pool: &SqlitePool, project: Uuid, issue: Uuid) -> Result<()> {
    let archived: Option<bool> =
        sqlx::query_scalar("SELECT archived FROM local_issues WHERE project_id=? AND id=?")
            .bind(project)
            .bind(issue)
            .fetch_optional(pool)
            .await
            .map_err(|e| errors::rejection(errors::database_category(&e)))?;
    match archived {
        Some(false) => Ok(()),
        Some(true) => Err(invalid("Cannot upload to an archived Issue")),
        None => Err(errors::rejection_with_message(
            Category::NotFound,
            "Issue not found in this Project",
        )),
    }
}

pub(super) struct WorkspacePath {
    pub workspace_id: Uuid,
    pub path: String,
}

pub(super) fn workspace_filename(path: &str) -> Result<&str> {
    let mut components = Path::new(path)
        .components()
        .filter(|component| *component != Component::CurDir)
        .peekable();
    let at_local = components.peek().is_some_and(|c| c.as_os_str() == ".lvk");
    if at_local {
        components.next();
        anyhow::ensure!(
            components.next() == Some(Component::Normal("local".as_ref())),
            invalid("Workspace .lvk paths are restricted to .lvk/local"),
        );
    }
    let mut filename = None;
    for component in components {
        let Component::Normal(name) = component else {
            return Err(invalid("Use a Workspace-relative path without traversal"));
        };
        let name = name
            .to_str()
            .ok_or_else(|| invalid("Invalid Workspace path"))?;
        anyhow::ensure!(
            !name.eq_ignore_ascii_case(".git") && !name.eq_ignore_ascii_case(".lvk"),
            invalid("Workspace path reaches a reserved .git or .lvk directory"),
        );
        anyhow::ensure!(!name.contains('\\'), invalid("Invalid Workspace path"));
        filename = Some(name);
    }
    filename.ok_or_else(|| invalid("Workspace path must identify a regular file"))
}

async fn workspace_bytes(
    pool: &SqlitePool,
    project: Uuid,
    issue: Uuid,
    source: WorkspacePath,
) -> Result<(Vec<u8>, String)> {
    let workspace = Workspace::find_by_id(pool, source.workspace_id)
        .await
        .map_err(|e| errors::rejection(errors::database_category(&e)))?
        .ok_or_else(|| {
            errors::rejection_with_message(Category::NotFound, "Workspace context is unavailable")
        })?;
    anyhow::ensure!(
        !workspace.archived,
        invalid("Cannot upload from an archived Workspace")
    );
    let link: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT project_id, issue_id FROM local_workspace_links WHERE workspace_id=?",
    )
    .bind(workspace.id)
    .fetch_optional(pool)
    .await
    .map_err(|e| errors::rejection(errors::database_category(&e)))?;
    let link = link.ok_or_else(|| invalid("Workspace is not linked to an Issue"))?;
    anyhow::ensure!(
        link == (project, issue),
        errors::rejection_with_message(
            Category::Permission,
            "Use the Workspace's current Project and Issue for path uploads"
        )
    );
    // Use the existing read-only root for both managed and external Workspaces.
    let root =
        inspection_root(&workspace).map_err(|_| invalid("Workspace files are unavailable"))?;
    let bytes = tokio::task::spawn_blocking(move || {
        super::environment_files::read_workspace_upload(&root, &source.path, MAX_SIZE)
    })
    .await
    .map_err(|_| errors::rejection(Category::Internal))??;
    Ok((
        bytes,
        workspace
            .container_ref
            .expect("inspection root was available"),
    ))
}

async fn upload(
    remote: &Remote,
    principal: &Principal,
    args: Upload,
    source: Option<WorkspacePath>,
    lease: Option<server_access::Lease>,
    input: Value,
    legacy_upload: bool,
) -> Result<Value> {
    let (project, issue) = (args.project_id, args.issue_id);
    let store = remote.operations();
    let pool = &store.pool;
    require_writable_issue(pool, project, issue).await?;
    anyhow::ensure!(
        args.file.is_some() as u8 + args.data_base64.is_some() as u8 + source.is_some() as u8 == 1,
        invalid("Supply exactly one attachment input"),
    );
    anyhow::ensure!(
        valid_filename(&args.original_name),
        invalid("Invalid attachment filename")
    );
    if let Some(hash) = &args.expected_sha256 {
        anyhow::ensure!(
            hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
            invalid("expected_sha256 must be a 64-digit hexadecimal SHA-256 digest"),
        );
    }

    let mut workspace_source = None;
    let bytes = if let Some(source) = source {
        let workspace = source.workspace_id;
        let (bytes, root) = workspace_bytes(pool, project, issue, source).await?;
        workspace_source = Some((workspace, root));
        bytes
    } else if let Some(file) = args.file {
        super::attachment_input::download(&file).await?
    } else {
        super::attachment_input::decode_inline(args.data_base64.as_deref().unwrap_or_default())?
    };
    let hash = format!("{:x}", Sha256::digest(&bytes));
    anyhow::ensure!(
        args.expected_sha256
            .as_ref()
            .is_none_or(|expected| expected.eq_ignore_ascii_case(&hash)),
        invalid("Attachment SHA-256 mismatch"),
    );

    let service = FileService::new(pool.clone());
    let owned = store.clone();
    // Older uploads used the content digest and original name for admission. Reuse
    // precisely that recorded identity when the authenticated owner already has one.
    let input = if legacy_upload {
        json!({"project_id":project,"issue_id":issue,"original_name":args.original_name,"sha256":hash})
    } else {
        input
    };
    let receipt = store.submit_and_wait(
        remote.principal_key(principal),
        args.request_id,
        project,
        UPLOAD.into(),
        input,
        json!({"project_id":project,"issue_id":issue}),
        move |id| async move {
            if let Some(lease) = lease && !lease.is_valid().await {
                return save_failure(Category::Permission, "Upload authorization expired or was revoked");
            }
            let source = workspace_source.as_ref().map(|(workspace, root)| (*workspace, root.as_str()));
            let saved = async {
                let mut tx = owned.pool.begin_with("BEGIN IMMEDIATE").await?;
                let file = FileService::insert_issue_file(&mut tx, &bytes, &args.original_name, project, issue, source).await?;
                let result = json!({"attachment_id":file.id, "attachment":AttachmentResponse::from_file(file.clone()),
                    "saved":true,"placed":false,"execution_started":false});
                owned.succeed_in(&mut tx, id, &result).await?;
                service.commit_issue_original(tx, &file, &bytes).await?;
                Ok::<_, FileError>(result)
            }.await;
            match saved {
                Ok(result) => ("succeeded", result),
                Err(FileError::WorkspaceSourceChanged) => save_failure(
                    Category::Conflict, "Workspace link, root, or archive state changed before saving",
                ),
                Err(FileError::NotFound) => save_failure(Category::NotFound, "Issue was archived or became unavailable before saving"),
                Err(FileError::IssueCommitUncertain(_)) => ("uncertain", json!({"code":"attachment_commit_unconfirmed","saved":null})),
                Err(_) => save_failure(Category::Internal, "Issue attachment could not be saved"),
            }
        },
    ).await?;
    Ok(remote.receipt_value(receipt))
}

fn save_failure(category: Category, message: &'static str) -> (&'static str, Value) {
    let mut error = Diagnostic::new(category, Outcome::Failed);
    error.message = message;
    (
        "failed",
        json!({"message":message,"error":error,"saved":false}),
    )
}

pub(super) async fn list(pool: &SqlitePool, args: List) -> Result<CallToolResult> {
    let limit = args.limit.unwrap_or(25);
    anyhow::ensure!(
        (1..=50).contains(&limit),
        invalid("limit must be between 1 and 50")
    );
    let mut files =
        issue_attachments::files(pool, args.project_id, args.issue_id, args.cursor, limit + 1)
            .await
            .map_err(issue_lookup_error)?;
    let has_more = files.len() > limit as usize;
    files.truncate(limit as usize);
    let next = if has_more {
        files.last().map(|file| file.id)
    } else {
        None
    };
    let items: Vec<_> = files
        .into_iter()
        .map(AttachmentResponse::from_file)
        .collect();
    Ok(CallToolResult::structured(
        json!({"items":items,"has_more":has_more,"next_cursor":next}),
    ))
}

fn content_error(file: &File, uri: &str, reason: &str, limit: Option<i64>) -> CallToolResult {
    let detail = format!(
        "{reason} Original size: {} bytes.{} Download the original from the LVK Issue attachments UI or its authenticated endpoint: {uri}",
        file.size_bytes,
        limit
            .map(|limit| format!(" MCP limit: {limit} bytes."))
            .unwrap_or_default(),
    );
    let mut result = CallToolResult::error(vec![Content::text(detail)]);
    let mut error = Diagnostic::new(Category::Validation, Outcome::Failed);
    error.message = "Attachment format or size cannot be returned by MCP";
    result.structured_content = Some(
        json!({"error":error,"size_bytes":file.size_bytes,"limit_bytes":limit,"download_path":uri}),
    );
    result
}

pub(super) async fn get(pool: &SqlitePool, args: Get) -> Result<CallToolResult> {
    let file = issue_attachments::find(pool, args.project_id, args.issue_id, args.attachment_id)
        .await
        .map_err(issue_lookup_error)?;
    let service = FileService::new(pool.clone());
    let (file, bytes) = tokio::task::spawn_blocking(move || {
        let bytes = service.read_original(&file).map_err(|error| {
            let (category, message) = match error {
                FileError::Deleted => (
                    Category::NotFound,
                    "The Issue attachment was deleted or is pending deletion",
                ),
                FileError::NotFound => (
                    Category::NotFound,
                    "The Issue attachment original is missing",
                ),
                _ => (
                    Category::Conflict,
                    "The Issue attachment original could not be verified",
                ),
            };
            errors::rejection_with_message(category, message)
        })?;
        Ok::<_, anyhow::Error>((file, bytes))
    })
    .await
    .map_err(|_| errors::rejection(Category::Internal))??;
    let uri = format!(
        "/api/local/projects/{}/issues/{}/attachments/{}/file",
        args.project_id, args.issue_id, args.attachment_id
    );
    Ok(attachment_content(file, bytes, &uri))
}

fn attachment_content(file: File, bytes: Vec<u8>, uri: &str) -> CallToolResult {
    // MIME in FileService is derived from the filename. Check signatures
    // before describing arbitrary bytes as an image or PDF to an MCP client.
    let mime = file.mime_type.as_deref().unwrap_or_default();
    let (limit, valid) = match mime {
        "image/png" => (IMAGE_LIMIT, bytes.starts_with(b"\x89PNG\r\n\x1a\n")),
        "image/jpeg" => (IMAGE_LIMIT, bytes.starts_with(b"\xff\xd8\xff")),
        "image/gif" => (
            IMAGE_LIMIT,
            bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        ),
        "image/webp" => (
            IMAGE_LIMIT,
            bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
        ),
        "application/pdf" => (DOCUMENT_LIMIT, bytes.starts_with(b"%PDF-")),
        "text/plain" => (DOCUMENT_LIMIT, std::str::from_utf8(&bytes).is_ok()),
        _ => {
            return content_error(
                &file,
                uri,
                "MCP does not support this attachment format.",
                mime.starts_with("image/").then_some(IMAGE_LIMIT),
            );
        }
    };
    if file.size_bytes > limit {
        return content_error(
            &file,
            uri,
            "The original exceeds the MCP content limit.",
            Some(limit),
        );
    }
    if !valid {
        return content_error(
            &file,
            uri,
            "The original bytes do not match the supported format.",
            Some(limit),
        );
    }
    let content = match mime {
        "application/pdf" => Content::resource(
            ResourceContents::blob(STANDARD.encode(bytes), format!("urn:uuid:{}", file.id))
                .with_mime_type(mime),
        ),
        "text/plain" => Content::text(String::from_utf8(bytes).expect("verified UTF-8")),
        _ => Content::image(STANDARD.encode(bytes), mime),
    };
    let mut result = CallToolResult::structured(json!({
        "attachment":AttachmentResponse::from_file(file),
        "download_path":uri,
    }));
    result.content.push(content);
    result
}
