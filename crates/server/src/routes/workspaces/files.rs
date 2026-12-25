use std::{
    cmp::Ordering,
    path::{Path, PathBuf},
};

use axum::{
    Extension, Router,
    body::Body,
    extract::{Query, State},
    http::{StatusCode, header},
    response::{Json as ResponseJson, Response},
    routing::get,
};
use chrono::{DateTime, Utc};
use db::models::{
    repo::{Repo, RepoError},
    workspace::Workspace,
    workspace_repo::WorkspaceRepo,
};
use deployment::Deployment;
use mime_guess::MimeGuess;
use serde::{Deserialize, Serialize};
use services::services::{
    container::ContainerService, file::FileError, remote_workspace::snapshot_store,
};
use tokio::{
    fs,
    io::{AsyncRead, AsyncReadExt},
};
use tokio_util::io::ReaderStream;
use ts_rs::TS;
use url::form_urlencoded::Serializer;
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{DeploymentImpl, error::ApiError};

const DIRECTORY_ENTRY_LIMIT: usize = 2_000;
const TEXT_CONTENT_LIMIT_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum WorkspaceFileKind {
    File,
    Directory,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct WorkspaceFileEntry {
    pub workspace_id: Uuid,
    pub path: String,
    pub name: String,
    pub kind: WorkspaceFileKind,
    pub size_bytes: Option<i64>,
    pub modified_at: Option<DateTime<Utc>>,
    pub mime_type: Option<String>,
    pub is_binary: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct WorkspaceFileDirectoryResponse {
    pub workspace_id: Uuid,
    pub path: String,
    pub entries: Vec<WorkspaceFileEntry>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum WorkspaceFileContentKind {
    Text,
    Image,
    Binary,
    Unsupported,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct WorkspaceFileContent {
    pub workspace_id: Uuid,
    pub path: String,
    pub name: String,
    pub kind: WorkspaceFileContentKind,
    pub mime_type: Option<String>,
    pub language: Option<String>,
    pub content: Option<String>,
    pub raw_url: Option<String>,
    pub size_bytes: i64,
    pub truncated: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceFileQuery {
    pub path: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct NormalizedWorkspacePath {
    fs_path: PathBuf,
    pub(crate) display_path: String,
}

pub(super) struct ResolvedWorkspaceRepo {
    pub(super) repo: Repo,
    pub(super) canonical_repo_root: PathBuf,
}

pub fn router() -> Router<DeploymentImpl> {
    Router::new()
        .route("/directory", get(get_workspace_file_directory))
        .route("/content", get(get_workspace_file_content))
        .route("/raw", get(serve_workspace_file_raw))
}

pub async fn get_workspace_file_directory(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<WorkspaceFileQuery>,
) -> Result<ResponseJson<ApiResponse<WorkspaceFileDirectoryResponse>>, ApiError> {
    let target = normalize_relative_path(query.path.as_deref())?;
    let source = Source::for_workspace(&deployment, &workspace).await?;
    let (entries, truncated) = source.list(workspace.id, &target).await?;
    Ok(ResponseJson(ApiResponse::success(
        WorkspaceFileDirectoryResponse {
            workspace_id: workspace.id,
            path: target.display_path,
            entries,
            truncated,
        },
    )))
}

pub async fn get_workspace_file_content(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<WorkspaceFileQuery>,
) -> Result<ResponseJson<ApiResponse<WorkspaceFileContent>>, ApiError> {
    let target = normalize_relative_path(query.path.as_deref())?;
    if target.display_path.is_empty() {
        return Err(ApiError::BadRequest(
            "Path must point to a file".to_string(),
        ));
    }

    let source = Source::for_workspace(&deployment, &workspace).await?;
    let (file, size) = source.open(&target).await?;
    let content = preview(workspace.id, &target.display_path, file, size).await?;
    Ok(ResponseJson(ApiResponse::success(content)))
}

pub async fn serve_workspace_file_raw(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<WorkspaceFileQuery>,
) -> Result<Response, ApiError> {
    let target = normalize_relative_path(query.path.as_deref())?;
    if target.display_path.is_empty() {
        return Err(ApiError::BadRequest(
            "Path must point to a file".to_string(),
        ));
    }

    let source = Source::for_workspace(&deployment, &workspace).await?;
    let (file, size) = source.open(&target).await?;
    raw_response(file, &target.display_path, size)
}

pub(crate) fn workspace_file_raw_response(
    file: tokio::fs::File,
    display_path: &str,
    metadata: &std::fs::Metadata,
) -> Result<Response, ApiError> {
    raw_response(file, display_path, metadata.len())
}

fn raw_response(
    file: impl AsyncRead + Send + 'static,
    display_path: &str,
    size: u64,
) -> Result<Response, ApiError> {
    let mime_type =
        mime_type_for_path(display_path).unwrap_or_else(|| "application/octet-stream".to_string());
    let (content_type, content_disposition) =
        workspace_raw_content_type_and_disposition(&mime_type);
    let filename = file_name_from_display_path(display_path, "download");
    let disposition =
        workspace_raw_content_disposition(content_disposition.unwrap_or("inline"), &filename);

    let stream = ReaderStream::new(file);
    let body = Body::from_stream(stream);
    let response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, size)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_DISPOSITION, disposition);

    response
        .body(body)
        .map_err(|e| ApiError::File(FileError::ResponseBuildError(e.to_string())))
}

async fn resolve_repo(
    deployment: &DeploymentImpl,
    workspace: &Workspace,
    repo_id: Uuid,
) -> Result<Repo, ApiError> {
    WorkspaceRepo::find_repo_for_workspace(&deployment.db().pool, workspace.id, repo_id)
        .await?
        .ok_or(RepoError::NotFound.into())
}

enum Source {
    Local(LocalFiles),
    Published(PathBuf),
}

fn missing(_: impl std::fmt::Debug) -> ApiError {
    ApiError::File(FileError::NotFound)
}

impl Source {
    async fn for_workspace(
        deployment: &DeploymentImpl,
        workspace: &Workspace,
    ) -> Result<Self, ApiError> {
        if let Some(store) = snapshot_store(&deployment.db().pool, workspace.id).await? {
            return Ok(Self::Published(store));
        }
        let repos =
            WorkspaceRepo::find_repos_for_workspace(&deployment.db().pool, workspace.id).await?;
        let root = deployment
            .container()
            .container_for_inspection(workspace)
            .await?;
        let root = fs::canonicalize(root).await.map_err(missing)?;
        Ok(Self::Local(LocalFiles::new(root, workspace, &repos)))
    }

    async fn list(
        &self,
        workspace: Uuid,
        target: &NormalizedWorkspacePath,
    ) -> Result<(Vec<WorkspaceFileEntry>, bool), ApiError> {
        if !visible_path(&target.display_path) {
            return Err(missing(()));
        }
        match self {
            Self::Local(local) => {
                if local.direct_folder && target.display_path.is_empty() {
                    return Ok((vec![], false));
                }
                let (path, metadata) = local.resolve(target).await?;
                if !metadata.is_dir() {
                    return Err(ApiError::BadRequest("Path is not a directory".into()));
                }
                list_directory_entries(
                    workspace,
                    Some(local),
                    &local.root,
                    &path,
                    &target.display_path,
                )
                .await
            }
            Self::Published(store) => {
                let store = store.clone();
                let target = target.clone();
                tokio::task::spawn_blocking(move || {
                    let git = git2::Repository::open_bare(store).map_err(missing)?;
                    let tree = git
                        .find_reference("refs/lvk/published")
                        .and_then(|r| r.peel_to_tree())
                        .map_err(missing)?;
                    let subtree = if target.display_path.is_empty() {
                        tree
                    } else {
                        let entry = tree.get_path(&target.fs_path).map_err(missing)?;
                        git.find_tree(entry.id()).map_err(missing)?
                    };
                    let odb = git.odb().map_err(missing)?;
                    let mut entries = Vec::new();
                    let mut truncated = false;
                    for entry in subtree.iter() {
                        let Some(name) = entry.name() else { continue };
                        let path = join_display_path(&target.display_path, name);
                        if !visible_path(&path) {
                            continue;
                        }
                        if entries.len() == DIRECTORY_ENTRY_LIMIT {
                            truncated = true;
                            break;
                        }
                        let (kind, size) = match entry.kind() {
                            Some(git2::ObjectType::Tree) => (WorkspaceFileKind::Directory, None),
                            Some(git2::ObjectType::Blob) => (
                                WorkspaceFileKind::File,
                                Some(odb.read_header(entry.id()).map_err(missing)?.0 as u64),
                            ),
                            _ => continue,
                        };
                        entries.push(workspace_file_entry(
                            workspace, &path, name, kind, size, None,
                        ));
                    }
                    sort_file_entries(&mut entries);
                    Ok((entries, truncated))
                })
                .await
                .map_err(std::io::Error::other)?
            }
        }
    }

    async fn open(
        &self,
        target: &NormalizedWorkspacePath,
    ) -> Result<(Box<dyn AsyncRead + Send + Unpin>, u64), ApiError> {
        if !visible_path(&target.display_path) {
            return Err(missing(()));
        }
        match self {
            Self::Local(local) => {
                let (path, metadata) = local.resolve(target).await?;
                if !metadata.is_file() {
                    return Err(ApiError::BadRequest("Path is not a file".into()));
                }
                #[cfg(target_os = "linux")]
                let file = {
                    let root = local.root.clone();
                    let relative = path.strip_prefix(&root).map_err(missing)?.to_owned();
                    let file = tokio::task::spawn_blocking(move || {
                        git::confined::open_file(&root, &relative)
                    })
                    .await
                    .map_err(std::io::Error::other)?
                    .map_err(missing)?;
                    fs::File::from_std(file)
                };
                #[cfg(not(target_os = "linux"))]
                let file = fs::File::open(path).await.map_err(missing)?;
                let metadata = file.metadata().await.map_err(missing)?;
                Ok((Box::new(file), metadata.len()))
            }
            Self::Published(store) => {
                // Read the published blob by OID. Links yield their literal text.
                let path = target.fs_path.clone();
                let root = store.clone();
                let (id, size) = tokio::task::spawn_blocking(move || {
                    let git = git2::Repository::open_bare(root)?;
                    let tree = git.find_reference("refs/lvk/published")?.peel_to_tree()?;
                    let id = tree.get_path(&path)?.id();
                    let (size, kind) = git.odb()?.read_header(id)?;
                    if kind != git2::ObjectType::Blob {
                        return Err(git2::Error::from_str("Not a blob"));
                    }
                    Ok((id, size))
                })
                .await
                .map_err(std::io::Error::other)?
                .map_err(missing)?;
                let git = git::GitCli::executable_path().ok_or(FileError::NotFound)?;
                let child = tokio::process::Command::new(git)
                    .current_dir(store)
                    .args(["--no-replace-objects", "cat-file", "blob", &id.to_string()])
                    .stdout(std::process::Stdio::piped())
                    .spawn()?;
                Ok((
                    Box::new(child.stdout.ok_or(FileError::NotFound)?),
                    size as u64,
                ))
            }
        }
    }
}

pub(super) async fn resolve_workspace_repo_root(
    deployment: &DeploymentImpl,
    workspace: &Workspace,
    repo_id: Uuid,
) -> Result<ResolvedWorkspaceRepo, ApiError> {
    let repo = resolve_repo(deployment, workspace, repo_id).await?;
    let container_ref = deployment
        .container()
        .container_for_inspection(workspace)
        .await?;
    let repo_root = PathBuf::from(container_ref).join(repo.worktree_name());
    let canonical_repo_root = fs::canonicalize(&repo_root)
        .await
        .map_err(|_| ApiError::File(FileError::NotFound))?;

    Ok(ResolvedWorkspaceRepo {
        repo,
        canonical_repo_root,
    })
}

pub(crate) fn normalize_relative_path(
    path: Option<&str>,
) -> Result<NormalizedWorkspacePath, ApiError> {
    let raw = path.unwrap_or("");
    if raw.contains('\0') {
        return Err(ApiError::BadRequest("Path is invalid".to_string()));
    }

    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/')
        || normalized.starts_with("//")
        || has_windows_drive_prefix(&normalized)
    {
        return Err(ApiError::BadRequest("Path must be relative".to_string()));
    }

    let mut fs_path = PathBuf::new();
    let mut display_parts = Vec::new();

    for part in normalized.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || has_windows_drive_prefix(part) {
            return Err(ApiError::BadRequest(
                "Path must stay inside the root".to_string(),
            ));
        }

        fs_path.push(part);
        display_parts.push(part.to_string());
    }

    Ok(NormalizedWorkspacePath {
        fs_path,
        display_path: display_parts.join("/"),
    })
}

fn has_windows_drive_prefix(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic()
}

pub(crate) async fn canonical_target_under_root(
    canonical_repo_root: &Path,
    target: &NormalizedWorkspacePath,
) -> Result<PathBuf, ApiError> {
    let full_path = if target.fs_path.as_os_str().is_empty() {
        canonical_repo_root.to_path_buf()
    } else {
        canonical_repo_root.join(&target.fs_path)
    };
    let canonical_target = fs::canonicalize(full_path)
        .await
        .map_err(|_| ApiError::File(FileError::NotFound))?;

    if !canonical_target.starts_with(canonical_repo_root) {
        return Err(ApiError::File(FileError::NotFound));
    }

    Ok(canonical_target)
}

// Published trees are already restricted to registered worktrees and .lvk/local
// at publication. Apply the same private-file exclusions to newly visible files.
fn visible_path(path: &str) -> bool {
    if path.contains('\\') || path.split('/').any(|p| p.eq_ignore_ascii_case(".git")) {
        return false;
    }
    if let Some(rest) = path.strip_prefix(".lvk/") {
        return rest == "local"
            || rest
                .strip_prefix("local/")
                .is_some_and(git::reference::allowed_path);
    }
    true
}

pub(crate) struct LocalFiles {
    root: PathBuf,
    worktrees: Vec<String>,
    managed: bool,
    direct_folder: bool,
}

impl LocalFiles {
    pub(super) fn new(root: PathBuf, workspace: &Workspace, repos: &[Repo]) -> Self {
        Self {
            root,
            worktrees: repos
                .iter()
                .map(|repo| repo.worktree_name().to_owned())
                .collect(),
            managed: workspace.is_managed_container(),
            direct_folder: workspace.is_direct_folder(),
        }
    }

    // Check both the path supplied by the viewer and the actual destination.
    // A link inside one checkout must never grant access to a sibling.
    fn allows(&self, path: &str, canonical: &Path, metadata: &std::fs::Metadata) -> bool {
        if self.direct_folder || !visible_path(path) {
            return false;
        }
        if path.is_empty() {
            return canonical == self.root;
        }
        let first = path.split('/').next().unwrap();
        if self.worktrees.iter().any(|name| name == first) {
            let Ok(relative) = canonical.strip_prefix(&self.root) else {
                return false;
            };
            return relative.starts_with(first)
                && visible_path(&relative.to_string_lossy().replace('\\', "/"))
                && (path != first || (metadata.is_dir() && relative == Path::new(first)));
        }
        if !self.managed || canonical != self.root.join(path) {
            return false;
        }
        match path {
            ".lvk" | ".lvk/local" => metadata.is_dir(),
            _ if first == ".lvk" => true,
            _ => !path.contains('/') && metadata.is_file() && git::reference::allowed_path(path),
        }
    }

    pub(super) async fn resolve(
        &self,
        target: &NormalizedWorkspacePath,
    ) -> Result<(PathBuf, std::fs::Metadata), ApiError> {
        let path = canonical_target_under_root(&self.root, target).await?;
        let metadata = fs::metadata(&path).await.map_err(missing)?;
        if !self.allows(&target.display_path, &path, &metadata) {
            return Err(missing(()));
        }
        Ok((path, metadata))
    }
}

pub(crate) async fn list_directory_entries(
    workspace_id: Uuid,
    local: Option<&LocalFiles>,
    canonical_repo_root: &Path,
    directory_path: &Path,
    parent_display_path: &str,
) -> Result<(Vec<WorkspaceFileEntry>, bool), ApiError> {
    let mut read_dir = fs::read_dir(directory_path)
        .await
        .map_err(|_| ApiError::File(FileError::NotFound))?;
    let mut entries = Vec::new();
    let mut truncated = false;

    while let Some(entry) = read_dir.next_entry().await? {
        if entries.len() >= DIRECTORY_ENTRY_LIMIT {
            truncated = true;
            break;
        }

        let name = match entry.file_name().into_string() {
            Ok(name) => name,
            Err(name) if local.is_none() => name.to_string_lossy().into_owned(),
            Err(_) => continue,
        };
        let display_path = join_display_path(parent_display_path, &name);
        let entry_path = entry.path();
        let Ok(canonical_entry_path) = fs::canonicalize(&entry_path).await else {
            continue;
        };
        if !canonical_entry_path.starts_with(canonical_repo_root) {
            continue;
        }

        let Ok(metadata) = fs::metadata(&canonical_entry_path).await else {
            continue;
        };
        if local.is_some_and(|local| !local.allows(&display_path, &canonical_entry_path, &metadata))
        {
            continue;
        }
        let kind = if metadata.is_dir() {
            WorkspaceFileKind::Directory
        } else if metadata.is_file() {
            WorkspaceFileKind::File
        } else {
            continue;
        };

        entries.push(workspace_file_entry(
            workspace_id,
            &display_path,
            &name,
            kind,
            metadata.is_file().then_some(metadata.len()),
            metadata.modified().ok().map(DateTime::<Utc>::from),
        ));
    }

    sort_file_entries(&mut entries);
    Ok((entries, truncated))
}

fn workspace_file_entry(
    workspace_id: Uuid,
    display_path: &str,
    name: &str,
    kind: WorkspaceFileKind,
    size: Option<u64>,
    modified_at: Option<DateTime<Utc>>,
) -> WorkspaceFileEntry {
    let mime_type = if kind == WorkspaceFileKind::File {
        mime_type_for_path(display_path)
    } else {
        None
    };
    let is_binary = if kind == WorkspaceFileKind::File {
        Some(is_likely_binary_path(display_path, mime_type.as_deref()))
    } else {
        None
    };

    WorkspaceFileEntry {
        workspace_id,
        path: display_path.to_string(),
        name: name.to_string(),
        kind,
        size_bytes: size.map(size_to_i64),
        modified_at,
        mime_type,
        is_binary,
    }
}

pub(crate) async fn workspace_file_content_from_path(
    workspace_id: Uuid,
    display_path: &str,
    file_path: &Path,
    metadata: &std::fs::Metadata,
) -> Result<WorkspaceFileContent, ApiError> {
    let file = tokio::fs::File::open(file_path)
        .await
        .map_err(|_| ApiError::File(FileError::NotFound))?;
    preview(workspace_id, display_path, file, metadata.len()).await
}

async fn preview(
    workspace_id: Uuid,
    display_path: &str,
    file: impl AsyncRead,
    size: u64,
) -> Result<WorkspaceFileContent, ApiError> {
    let mime_type = mime_type_for_path(display_path);
    let mut result = WorkspaceFileContent {
        workspace_id,
        path: display_path.to_owned(),
        name: file_name_from_display_path(display_path, "download"),
        kind: WorkspaceFileContentKind::Binary,
        mime_type,
        language: None,
        content: None,
        raw_url: Some(workspace_file_raw_url(workspace_id, display_path)),
        size_bytes: size_to_i64(size),
        truncated: false,
    };
    match result.mime_type.as_deref() {
        Some(mime) if is_safe_inline_workspace_image_mime_type(mime) => {
            result.kind = WorkspaceFileContentKind::Image
        }
        Some(mime) if is_always_unsupported_preview_mime_type(mime) => {
            result.kind = WorkspaceFileContentKind::Unsupported
        }
        _ => {
            let (bytes, truncated) = read_preview_bytes(file).await?;
            if !bytes.contains(&0)
                && let Some(content) = utf8_preview_string(&bytes)
            {
                result.kind = WorkspaceFileContentKind::Text;
                result.language = language_from_path(display_path);
                result.content = Some(content);
                result.truncated = truncated;
            }
        }
    }
    Ok(result)
}

async fn read_preview_bytes(file: impl AsyncRead) -> Result<(Vec<u8>, bool), ApiError> {
    let limited = file.take((TEXT_CONTENT_LIMIT_BYTES + 1) as u64);
    tokio::pin!(limited);
    let mut bytes = Vec::new();
    limited.read_to_end(&mut bytes).await?;

    let truncated = bytes.len() > TEXT_CONTENT_LIMIT_BYTES;
    if truncated {
        bytes.truncate(TEXT_CONTENT_LIMIT_BYTES);
    }

    Ok((bytes, truncated))
}

fn utf8_preview_string(bytes: &[u8]) -> Option<String> {
    match std::str::from_utf8(bytes) {
        Ok(content) => Some(content.to_string()),
        Err(err) if err.error_len().is_none() && err.valid_up_to() > 0 => {
            Some(String::from_utf8_lossy(&bytes[..err.valid_up_to()]).to_string())
        }
        Err(_) => None,
    }
}

fn sort_file_entries(entries: &mut [WorkspaceFileEntry]) {
    entries.sort_by(|a, b| match (a.kind, b.kind) {
        (WorkspaceFileKind::Directory, WorkspaceFileKind::File) => Ordering::Less,
        (WorkspaceFileKind::File, WorkspaceFileKind::Directory) => Ordering::Greater,
        _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
    });
}

fn join_display_path(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

fn file_name_from_display_path(display_path: &str, fallback: &str) -> String {
    display_path
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(fallback)
        .to_string()
}

fn mime_type_for_path(path: &str) -> Option<String> {
    MimeGuess::from_path(path).first_raw().map(str::to_string)
}

fn workspace_file_raw_url(workspace_id: Uuid, path: &str) -> String {
    let query = Serializer::new(String::new())
        .append_pair("path", path)
        .finish();
    format!("/api/workspaces/{workspace_id}/files/raw?{query}")
}

fn workspace_raw_content_type_and_disposition(mime_type: &str) -> (&str, Option<&'static str>) {
    if is_safe_inline_workspace_image_mime_type(mime_type) {
        (mime_type, None)
    } else {
        ("application/octet-stream", Some("attachment"))
    }
}

// Keep the fallback ASCII and quoted-string safe. filename* carries the exact UTF-8
// name (RFC 8187); form encoding's space and asterisk need explicit escaping.
fn workspace_raw_content_disposition(disposition: &str, filename: &str) -> String {
    let fallback: String = filename
        .chars()
        .map(|c| match c {
            ' '..='~' if !matches!(c, '"' | '\\' | '%') => c,
            _ => '_',
        })
        .collect();
    let encoded = url::form_urlencoded::byte_serialize(filename.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
        .replace('*', "%2A");
    format!("{disposition}; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

fn is_safe_inline_workspace_image_mime_type(mime_type: &str) -> bool {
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

fn is_always_unsupported_preview_mime_type(mime_type: &str) -> bool {
    matches!(
        mime_type,
        "application/pdf"
            | "application/zip"
            | "application/x-zip-compressed"
            | "application/x-tar"
            | "application/gzip"
            | "application/x-7z-compressed"
            | "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            | "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            | "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
            | "application/msword"
            | "application/vnd.ms-excel"
            | "application/vnd.ms-powerpoint"
    )
}

fn is_likely_binary_path(path: &str, mime_type: Option<&str>) -> bool {
    if let Some(mime_type) = mime_type {
        if is_textual_mime_type(mime_type) {
            return false;
        }
        if mime_type.starts_with("image/") || is_always_unsupported_preview_mime_type(mime_type) {
            return true;
        }
    }

    !is_likely_text_extension(path)
}

fn is_textual_mime_type(mime_type: &str) -> bool {
    mime_type.starts_with("text/")
        || matches!(
            mime_type,
            "application/json"
                | "application/javascript"
                | "application/typescript"
                | "application/xml"
                | "application/x-sh"
                | "application/x-yaml"
                | "image/svg+xml"
        )
}

fn is_likely_text_extension(path: &str) -> bool {
    extension_lower(path).is_some_and(|ext| language_from_extension(&ext).is_some())
}

fn language_from_path(path: &str) -> Option<String> {
    extension_lower(path).and_then(|ext| language_from_extension(&ext).map(str::to_string))
}

fn extension_lower(path: &str) -> Option<String> {
    Path::new(path)
        .extension()
        .map(|ext| ext.to_string_lossy().to_lowercase())
}

fn language_from_extension(extension: &str) -> Option<&'static str> {
    match extension {
        "bat" => Some("batch"),
        "c" => Some("c"),
        "cpp" | "cc" | "cxx" | "hpp" | "hxx" => Some("cpp"),
        "cs" => Some("csharp"),
        "css" => Some("css"),
        "diff" | "patch" => Some("diff"),
        "go" => Some("go"),
        "h" => Some("c"),
        "html" | "htm" => Some("html"),
        "java" => Some("java"),
        "js" | "mjs" | "cjs" | "jsx" => Some("javascript"),
        "json" | "jsonc" => Some("json"),
        "kt" | "kts" => Some("kotlin"),
        "lua" => Some("lua"),
        "md" | "mdx" | "markdown" => Some("markdown"),
        "php" => Some("php"),
        "ps1" => Some("powershell"),
        "py" | "pyw" => Some("python"),
        "rb" => Some("ruby"),
        "rs" => Some("rust"),
        "scss" | "sass" => Some("scss"),
        "sh" | "bash" | "zsh" => Some("shell"),
        "sql" => Some("sql"),
        "svelte" => Some("svelte"),
        "swift" => Some("swift"),
        "toml" => Some("toml"),
        "ts" | "tsx" => Some("typescript"),
        "txt" | "log" => Some("text"),
        "vue" => Some("vue"),
        "xml" => Some("xml"),
        "yaml" | "yml" => Some("yaml"),
        _ => None,
    }
}

fn size_to_i64(size: u64) -> i64 {
    i64::try_from(size).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn published_files_need_no_checkout_and_follow_no_links() -> anyhow::Result<()> {
        use git::workspace_snapshot::{self, Layout};
        let dir = tempfile::tempdir()?;
        let worker = Layout {
            root: dir.path().join("worker"),
            store: dir.path().join("worker.git"),
            repos: vec!["placed".into()],
        };
        let checkout = worker.root.join("placed");
        fs::create_dir_all(checkout.join("dir"))?;
        git2::Repository::init(&checkout)?;
        fs::write(checkout.join("dir/note.md"), "raw\r\n")?;
        fs::write(checkout.join(".gitignore"), "secret\n")?;
        fs::write(checkout.join("secret"), "hidden")?;
        std::os::unix::fs::symlink("/etc", checkout.join("link"))?;
        fs::create_dir_all(worker.root.join(".lvk/local"))?;
        fs::write(worker.root.join(".lvk/local/note.md"), "local")?;
        fs::write(worker.root.join(".lvk/local/.env"), "private")?;
        fs::write(worker.root.join("AGENTS.md"), "not synced")?;
        let main = Layout {
            root: PathBuf::new(),
            store: dir.path().join("main.git"),
            repos: worker.repos.clone(),
        };
        let (tip, _) = workspace_snapshot::capture(&worker, false)?;
        let file = dir.path().join("snapshot.bundle");
        workspace_snapshot::progress_bundle(&worker.store, &tip, None, &file)?;
        workspace_snapshot::publish(&main, &tip, Some(&file), false)?;
        fs::remove_dir_all(worker.root)?;
        fs::remove_dir_all(worker.store)?;
        let source = Source::Published(main.store);
        let ws = Uuid::new_v4();
        let target = normalize_relative_path(Some("placed/dir/note.md"))?;
        let (roots, _) = source.list(ws, &normalize_relative_path(None)?).await?;
        assert_eq!(
            roots
                .iter()
                .map(|item| item.path.as_str())
                .collect::<Vec<_>>(),
            [".lvk", "placed"]
        );
        let (notes, _) = source
            .list(ws, &normalize_relative_path(Some(".lvk/local"))?)
            .await?;
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].path, ".lvk/local/note.md");
        let (mut file, _) = source
            .open(&normalize_relative_path(Some(&notes[0].path))?)
            .await?;
        let mut data = String::new();
        file.read_to_string(&mut data).await?;
        assert_eq!(data, "local");
        let (items, cut) = source
            .list(ws, &normalize_relative_path(Some("placed"))?)
            .await?;
        assert!(!cut);
        assert_eq!(
            items
                .iter()
                .map(|item| item.name.as_str())
                .collect::<Vec<_>>(),
            ["dir", ".gitignore", "link"]
        );
        let (items, _) = source
            .list(ws, &normalize_relative_path(Some("placed/dir"))?)
            .await?;
        assert_eq!(items[0].size_bytes, Some(5));
        let (reader, size) = source.open(&target).await?;
        let content = preview(ws, &target.display_path, reader, size).await?;
        assert_eq!(content.content.as_deref(), Some("raw\r\n"));
        let (reader, size) = source.open(&target).await?;
        let raw = raw_response(reader, &target.display_path, size)?;
        assert_eq!(
            &axum::body::to_bytes(raw.into_body(), 16).await?[..],
            b"raw\r\n"
        );
        for path in [
            "placed/secret",
            "placed/link/passwd",
            "placed/.git/config",
            "AGENTS.md",
            ".lvk/local/.env",
            ".lvk/shared/key",
        ] {
            assert!(
                source
                    .open(&normalize_relative_path(Some(path))?)
                    .await
                    .is_err()
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn local_files_enforce_the_same_boundaries_for_listing_and_reading() -> anyhow::Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        for dir in [
            "a",
            "a--second",
            "foreign",
            "a/.lvk/shared",
            "a/.lvk/attachments",
            ".lvk/local",
            ".lvk/shared",
            ".lvk/attachments",
        ] {
            fs::create_dir_all(root.join(dir))?;
            fs::write(root.join(dir).join("AGENTS.md"), dir)?;
        }
        fs::write(root.join("AGENTS.md"), "common")?;
        fs::write(root.join("notes.md"), "notes")?;
        fs::write(root.join(".env"), "private")?;
        fs::write(root.join("private.pem"), "private")?;
        fs::write(root.join(".lvk/local/credentials"), "private")?;
        fs::write(root.join("a/.git"), "private")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink("../a--second", root.join("a/sibling"))?;
            symlink("../shared", root.join(".lvk/local/alias"))?;
            symlink("a/AGENTS.md", root.join("alias"))?;
            symlink(".git", root.join("a/git-link"))?;
        }
        let ws = Uuid::new_v4();
        let source = Source::Local(LocalFiles {
            root,
            worktrees: vec!["a".into(), "a--second".into()],
            managed: true,
            direct_folder: false,
        });
        for (dir, expected) in [
            ("", vec![".lvk", "a", "a--second", "AGENTS.md", "notes.md"]),
            (".lvk", vec!["local"]),
            (".lvk/local", vec!["AGENTS.md"]),
            ("a", vec![".lvk", "AGENTS.md"]),
            ("a/.lvk", vec!["attachments", "shared"]),
        ] {
            let (entries, cut) = source
                .list(ws, &normalize_relative_path(Some(dir))?)
                .await?;
            assert!(!cut);
            assert_eq!(
                entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
                expected
            );
        }
        for dir in [
            "",
            "a",
            "a--second",
            ".lvk/local",
            "a/.lvk/shared",
            "a/.lvk/attachments",
        ] {
            let path = join_display_path(dir, "AGENTS.md");
            let (file, size) = source.open(&normalize_relative_path(Some(&path))?).await?;
            let content = preview(ws, &path, file, size).await?;
            assert_eq!(
                content.content.as_deref(),
                Some(if dir.is_empty() { "common" } else { dir })
            );
            let url = content.raw_url.unwrap();
            let query = url::form_urlencoded::parse(url.split_once('?').unwrap().1.as_bytes())
                .collect::<Vec<_>>();
            assert_eq!(query, [("path".into(), path.into())]);
        }
        for path in [
            "foreign",
            "foreign/AGENTS.md",
            ".lvk/shared/AGENTS.md",
            ".lvk/attachments/AGENTS.md",
            ".lvk/local/credentials",
            ".env",
            "private.pem",
            "a/.git",
            "a/git-link",
            "alias",
            "a/sibling",
            "a/sibling/AGENTS.md",
            ".lvk/local/alias/AGENTS.md",
        ] {
            let target = normalize_relative_path(Some(path))?;
            assert!(source.list(ws, &target).await.is_err(), "{path}");
            assert!(source.open(&target).await.is_err(), "{path}");
        }
        let Source::Local(mut local) = source else {
            unreachable!()
        };
        local.managed = false;
        assert!(
            local
                .resolve(&normalize_relative_path(Some("AGENTS.md"))?)
                .await
                .is_err()
        );
        assert!(
            local
                .resolve(&normalize_relative_path(Some("a/AGENTS.md"))?)
                .await
                .is_ok()
        );
        local.direct_folder = true;
        assert!(
            Source::Local(local)
                .list(ws, &normalize_relative_path(None)?)
                .await?
                .0
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn normalizes_repo_relative_paths() {
        let normalized = normalize_relative_path(Some("src//lib/./main.rs")).unwrap();
        assert_eq!(normalized.display_path, "src/lib/main.rs");
        assert_eq!(
            normalized.fs_path,
            PathBuf::from("src").join("lib").join("main.rs")
        );
    }

    #[test]
    fn rejects_parent_traversal() {
        assert!(normalize_relative_path(Some("../secret.txt")).is_err());
        assert!(normalize_relative_path(Some("src/../../secret.txt")).is_err());
    }

    #[test]
    fn rejects_absolute_paths() {
        assert!(normalize_relative_path(Some("/etc/passwd")).is_err());
        assert!(normalize_relative_path(Some("\\windows\\system.ini")).is_err());
    }

    #[test]
    fn rejects_windows_drive_paths() {
        assert!(normalize_relative_path(Some("C:\\Users\\me\\secret.txt")).is_err());
        assert!(normalize_relative_path(Some("C:secret.txt")).is_err());
    }

    #[tokio::test]
    async fn canonical_target_rejects_symlink_escape_on_unix() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let temp = tempfile::tempdir().unwrap();
            let repo_root = temp.path().join("repo");
            let outside = temp.path().join("outside");
            fs::create_dir_all(&repo_root).unwrap();
            fs::write(&outside, "secret").unwrap();
            symlink(&outside, repo_root.join("link")).unwrap();

            let canonical_repo_root = tokio::fs::canonicalize(&repo_root).await.unwrap();
            let target = normalize_relative_path(Some("link")).unwrap();
            assert!(
                canonical_target_under_root(&canonical_repo_root, &target)
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn content_truncates_large_text() {
        let temp = tempfile::tempdir().unwrap();
        let file_path = temp.path().join("large.txt");
        fs::write(&file_path, "a".repeat(TEXT_CONTENT_LIMIT_BYTES + 10)).unwrap();
        let metadata = fs::metadata(&file_path).unwrap();

        let content =
            workspace_file_content_from_path(Uuid::new_v4(), "large.txt", &file_path, &metadata)
                .await
                .unwrap();

        assert_eq!(content.kind, WorkspaceFileContentKind::Text);
        assert!(content.truncated);
        assert_eq!(content.content.unwrap().len(), TEXT_CONTENT_LIMIT_BYTES);
    }

    #[tokio::test]
    async fn binary_content_is_not_inlined() {
        let temp = tempfile::tempdir().unwrap();
        let file_path = temp.path().join("data.bin");
        fs::write(&file_path, [0_u8, 159, 146, 150]).unwrap();
        let metadata = fs::metadata(&file_path).unwrap();

        let content =
            workspace_file_content_from_path(Uuid::new_v4(), "data.bin", &file_path, &metadata)
                .await
                .unwrap();

        assert_eq!(content.kind, WorkspaceFileContentKind::Binary);
        assert_eq!(content.content, None);
        assert!(content.raw_url.is_some());
    }

    #[tokio::test]
    async fn image_content_uses_raw_url_without_inline_body() {
        let temp = tempfile::tempdir().unwrap();
        let file_path = temp.path().join("image.png");
        fs::write(&file_path, b"not a real png but metadata only").unwrap();
        let metadata = fs::metadata(&file_path).unwrap();

        let content =
            workspace_file_content_from_path(Uuid::new_v4(), "image.png", &file_path, &metadata)
                .await
                .unwrap();

        assert_eq!(content.kind, WorkspaceFileContentKind::Image);
        assert_eq!(content.mime_type.as_deref(), Some("image/png"));
        assert_eq!(content.content, None);
        assert!(content.raw_url.is_some());
    }

    #[test]
    fn raw_filename_headers_preserve_names_and_prevent_injection() {
        for (name, encoded) in [
            ("readme.txt", "readme.txt"),
            ("SKILL.md", "SKILL.md"),
            ("my file.md", "my%20file.md"),
            ("日本語.md", "%E6%97%A5%E6%9C%AC%E8%AA%9E.md"),
            ("100%+'*\"\r\n.md", "100%25%2B%27%2A%22%0D%0A.md"),
        ] {
            let value = workspace_raw_content_disposition("attachment", name);
            assert!(
                value.ends_with(&format!("filename*=UTF-8''{encoded}")),
                "{value}"
            );
            assert!(value.is_ascii());
            assert!(!value.contains(['\r', '\n']));
            assert!(axum::http::HeaderValue::from_str(&value).is_ok());
            if name.is_ascii() && !name.contains(['%', '"', '\r', '\n']) {
                assert!(value.contains(&format!("filename=\"{name}\"")));
            }
        }
    }

    #[tokio::test]
    async fn raw_download_requires_authenticated_web_session() {
        use axum::{http::Request, routing::get};
        use tower::ServiceExt;

        let temp = tempfile::tempdir().unwrap();
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let access = server_access::test_support::access(
            pool,
            temp.path().to_path_buf(),
            serde_json::json!({"keys": []}),
        )
        .await;
        let cookie = server_access::test_support::web_session(&access).await;
        // The production router applies the same Access layer outside /api.
        let path = temp.path().join("SKILL.md");
        fs::write(&path, b"protected file bytes\r\n").unwrap();
        let app = access.layer(Router::new().route(
            "/api/workspaces/{id}/files/raw",
            get(move || {
                let path = path.clone();
                async move {
                    let file = tokio::fs::File::open(path).await.unwrap();
                    let metadata = file.metadata().await.unwrap();
                    workspace_file_raw_response(file, "SKILL.md", &metadata)
                }
            }),
        ));
        for (cookie, expected) in [
            (None, StatusCode::UNAUTHORIZED),
            (Some("lvk_session=invalid"), StatusCode::UNAUTHORIZED),
            (Some(cookie.as_str()), StatusCode::OK),
        ] {
            let mut request = Request::builder()
                .uri(format!(
                    "/api/workspaces/{}/files/raw?path=SKILL.md",
                    Uuid::new_v4()
                ))
                .header("host", "203.0.113.7:8443");
            if let Some(cookie) = cookie {
                request = request.header("cookie", cookie);
            }
            let response = app
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
            if expected == StatusCode::OK {
                assert_eq!(
                    response.headers()[header::CONTENT_DISPOSITION],
                    "attachment; filename=\"SKILL.md\"; filename*=UTF-8''SKILL.md"
                );
                let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                assert_eq!(bytes.as_ref(), b"protected file bytes\r\n");
            } else {
                let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                assert!(!String::from_utf8_lossy(&bytes).contains("protected file bytes"));
            }
        }
    }

    #[test]
    fn raw_filename_uses_normalized_basename_without_changing_case() {
        let target = normalize_relative_path(Some("dir\\nested//./SKILL.md")).unwrap();
        assert_eq!(
            file_name_from_display_path(&target.display_path, "download"),
            "SKILL.md"
        );
        assert!(normalize_relative_path(Some("bad\0name.md")).is_err());
    }

    #[tokio::test]
    async fn raw_response_preserves_all_bytes_and_names() {
        let temp = tempfile::tempdir().unwrap();
        // Include invalid UTF-8, NUL, CRLF and more than the preview limit.
        let bytes: Vec<u8> = (0..TEXT_CONTENT_LIMIT_BYTES + 1024)
            .map(|i| (i % 256) as u8)
            .collect();
        for name in [
            "readme.txt",
            "SKILL.md",
            "日本語 空白.md",
            "my file.bin",
            "image.png",
            "unsafe.svg",
            "page.html",
        ] {
            let path = temp.path().join(name);
            fs::write(&path, &bytes).unwrap();
            let file = tokio::fs::File::open(&path).await.unwrap();
            let metadata = file.metadata().await.unwrap();
            let response = workspace_file_raw_response(file, name, &metadata).unwrap();
            let disposition = response.headers()[header::CONTENT_DISPOSITION]
                .to_str()
                .unwrap();
            let expected = if name == "image.png" {
                "inline"
            } else {
                "attachment"
            };
            assert_eq!(
                disposition,
                workspace_raw_content_disposition(expected, name)
            );
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                if name == "image.png" {
                    "image/png"
                } else {
                    "application/octet-stream"
                }
            );
            assert_eq!(
                response.headers()[header::CONTENT_LENGTH],
                bytes.len().to_string()
            );
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            assert_eq!(
                response.headers()[header::X_CONTENT_TYPE_OPTIONS],
                "nosniff"
            );
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(body.as_ref(), bytes);
        }
    }

    #[test]
    fn raw_headers_allow_safe_images_inline() {
        let (content_type, disposition) = workspace_raw_content_type_and_disposition("image/png");
        assert_eq!(content_type, "image/png");
        assert_eq!(disposition, None);
    }

    #[test]
    fn raw_headers_force_html_svg_and_unknown_to_attachment() {
        for mime_type in [
            "text/html",
            "image/svg+xml",
            "application/pdf",
            "application/octet-stream",
        ] {
            let (content_type, disposition) = workspace_raw_content_type_and_disposition(mime_type);
            assert_eq!(content_type, "application/octet-stream");
            assert_eq!(disposition, Some("attachment"));
        }
    }
}
