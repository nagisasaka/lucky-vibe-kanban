//! MCP reads and writes the same Issue originals as the attachment UI.
use std::path::{Component, Path};

use anyhow::Result;
use api_types::issue_attachments_mcp::{
    GET_DESCRIPTION, Get, LIST_DESCRIPTION, List, STDIO_UPLOAD_DESCRIPTION, StdioUpload,
    UPLOAD_DESCRIPTION, Upload, host_file_schema,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use db::models::{file::File, workspace::Workspace};
use rmcp::model::{Content, ResourceContents, Tool};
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

pub(super) enum PathContext<'a> {
    Local(Option<super::native_issue::Binding>, &'a str),
    Worker(super::native_issue::Binding, execution_host::Target),
}

pub(super) async fn call(
    remote: &Remote,
    principal: &Principal,
    lease: Option<server_access::Lease>,
    path_context: Option<PathContext<'_>>,
    name: &str,
    input: Value,
) -> Result<(Value, Option<Content>)> {
    let project_id = input["project_id"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .ok_or_else(|| invalid("project_id is required"))?;
    remote.require_project(project_id).await?;
    match name {
        UPLOAD => {
            let (args, source) = if input.get("path").is_some() {
                let args: StdioUpload = arguments(input)?;
                let path = args
                    .path
                    .ok_or_else(|| invalid("Supply a Workspace-relative path"))?;
                let filename = workspace_filename(&path)?;
                let (binding, workspace_id, worker) =
                    match path_context.ok_or_else(|| errors::rejection(Category::Permission))? {
                        PathContext::Local(binding, cwd) => {
                            let workspace_id =
                                Workspace::resolve_container_ref_by_prefix(&remote.pool, cwd)
                                    .await
                                    .map_err(|_| errors::rejection(Category::Permission))?
                                    .workspace_id;
                            let ws = Workspace::find_by_id(&remote.pool, workspace_id)
                                .await?
                                .ok_or_else(|| errors::rejection(Category::NotFound))?;
                            let root = inspection_root(&ws)
                                .map_err(|_| errors::rejection(Category::Unavailable))?;
                            anyhow::ensure!(
                                Path::new(cwd).is_absolute() && Path::new(cwd).starts_with(&root),
                                errors::rejection(Category::Permission)
                            );

                            (binding, workspace_id, None)
                        }
                        PathContext::Worker(binding, target) => {
                            (Some(binding), target.workspace_id, Some(target))
                        }
                    };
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
                    Some(WorkspacePath {
                        workspace_id,
                        path,
                        worker,
                    }),
                )
            } else {
                (arguments::<Upload>(input)?, None)
            };
            let result = upload(remote, principal, args, source, lease).await?;
            Ok((result, None))
        }
        LIST => Ok((list(&remote.pool, arguments(input)?).await?, None)),
        GET => {
            let (metadata, content) = get(&remote.pool, arguments(input)?).await?;
            Ok((metadata, Some(content)))
        }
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
    worker: Option<execution_host::Target>,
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
) -> Result<(Vec<u8>, Option<String>)> {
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
    if let Some(target) = source.worker {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("upload");
        services::services::remote_workspace::transport::call(
            pool,
            &target,
            "mcp",
            json!({"path":source.path}),
            None,
            Some(&path),
        )
        .await
        .map_err(|_| errors::rejection(Category::Unavailable))?;
        let bytes = tokio::fs::read(path)
            .await
            .map_err(|_| invalid("Worker attachment was not received"))?;
        return Ok((bytes, None));
    }
    // Use the existing read-only root for both managed and external Workspaces.
    let root =
        inspection_root(&workspace).map_err(|_| invalid("Workspace files are unavailable"))?;
    let bytes = tokio::task::spawn_blocking(move || {
        super::environment_files::read_workspace_upload(&root, &source.path, MAX_SIZE)
    })
    .await
    .map_err(|_| errors::rejection(Category::Internal))??;
    Ok((bytes, workspace.container_ref))
}

async fn upload(
    remote: &Remote,
    principal: &Principal,
    args: Upload,
    source: Option<WorkspacePath>,
    lease: Option<server_access::Lease>,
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

    let worker = source.as_ref().and_then(|s| s.worker);
    let mut workspace_source = None;
    let bytes = if let Some(source) = source {
        let workspace = source.workspace_id;
        let (bytes, root) = workspace_bytes(pool, project, issue, source).await?;
        workspace_source = root.map(|root| (workspace, root));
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
    let receipt = store.submit_and_wait(
        remote.principal_key(principal),
        args.request_id,
        project,
        UPLOAD.into(),
        json!({"project_id":project,"issue_id":issue,"original_name":args.original_name,"sha256":hash}),
        json!({"project_id":project,"issue_id":issue}),
        move |id| async move {
            if let Some(lease) = lease && !lease.is_valid().await {
                return save_failure(Category::Permission, "Upload authorization expired or was revoked");
            }
            let source = workspace_source.as_ref().map(|(workspace, root)| (*workspace, root.as_str()));
            let saved = async {
                let mut tx = owned.pool.begin_with("BEGIN IMMEDIATE").await?;
                if let Some(target) = worker {
                    let current:bool = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT 1 FROM workspace_assignments a JOIN workspaces w ON w.id=a.workspace_id
                         JOIN local_workspace_links l ON l.workspace_id=w.id
                         WHERE w.id=? AND a.worker_id=? AND a.generation=? AND a.revoked=0 AND w.archived=0
                         AND w.worktree_deleted=0 AND l.project_id=? AND l.issue_id=?)"
                    ).bind(target.workspace_id).bind(target.worker_id).bind(target.generation)
                        .bind(project).bind(issue).fetch_one(&mut *tx).await?;
                    if !current {return Err(FileError::WorkspaceSourceChanged)}
                }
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

async fn list(pool: &SqlitePool, args: List) -> Result<Value> {
    let limit = args.limit.unwrap_or(25).min(50) as i64;
    anyhow::ensure!(limit > 0, invalid("limit must be positive"));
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
    Ok(json!({"items":items,"has_more":has_more,"next_cursor":next}))
}

async fn get(pool: &SqlitePool, args: Get) -> Result<(Value, Content)> {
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

fn attachment_content(file: File, bytes: Vec<u8>, uri: &str) -> (Value, Content) {
    let image_mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    };
    let content = if let Some(mime) = image_mime {
        Content::image(STANDARD.encode(bytes), mime)
    } else {
        let pdf = bytes.starts_with(b"%PDF-");
        let text = if pdf || bytes.contains(&0) {
            Err(bytes)
        } else {
            String::from_utf8(bytes).map_err(|error| error.into_bytes())
        };
        match text {
            Ok(text) => Content::text(text),
            Err(bytes) => {
                let mime = if pdf {
                    "application/pdf"
                } else {
                    file.mime_type
                        .as_deref()
                        .filter(|mime| {
                            *mime != "application/pdf"
                                && !mime.starts_with("image/")
                                && !mime.starts_with("text/")
                        })
                        .unwrap_or("application/octet-stream")
                };
                Content::resource(
                    ResourceContents::blob(STANDARD.encode(bytes), format!("urn:uuid:{}", file.id))
                        .with_mime_type(mime),
                )
            }
        }
    };
    let metadata = json!({
        "attachment":AttachmentResponse::from_file(file),
        "download_path":uri,
    });
    (metadata, content)
}
