use std::{
    fs,
    path::{Path, PathBuf},
};

use db::models::{
    file::{AttachmentOwner, File},
    workspace_assignment::{Assignment, Intent},
};
use mime_guess::MimeGuess;
use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("File too large: {0} bytes (max: {1} bytes)")]
    TooLarge(u64, u64),

    #[error("Workspace is no longer active and linked to this Issue")]
    WorkspaceSourceChanged,

    #[error("Issue attachment commit could not be confirmed")]
    IssueCommitUncertain(#[source] sqlx::Error),

    #[error("Attachment placement could not be verified")]
    Placement,

    #[error("The attachment original was deleted")]
    Deleted,

    #[error("File not found")]
    NotFound,

    #[error("Failed to build response: {0}")]
    ResponseBuildError(String),
}

pub fn valid_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\'))
}

/// Sanitize filename for filesystem safety:
/// - Lowercase
/// - Spaces → underscores
/// - Remove special characters (keep alphanumeric and underscores)
/// - Truncate if too long
fn sanitize_filename(name: &str) -> String {
    let stem = Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");

    let clean: String = stem
        .to_lowercase()
        .chars()
        .map(|c| if c.is_whitespace() { '_' } else { c })
        .filter(|c| c.is_alphanumeric() || *c == '_')
        .collect();

    // Truncate to reasonable length to avoid filesystem limits
    let max_len = 50;
    if clean.len() > max_len {
        clean
            .chars()
            .scan(0, |bytes, c| {
                *bytes += c.len_utf8();
                (*bytes <= max_len).then_some(c)
            })
            .collect()
    } else if clean.is_empty() {
        "file".to_string()
    } else {
        clean
    }
}

pub const MAX_SIZE: u64 = execution_host::MAX_ATTACHMENT_BYTES;

#[derive(Clone)]
pub struct FileService {
    originals: PathBuf,
    pool: SqlitePool,
}

#[derive(sqlx::FromRow)]
struct CleanupFile {
    id: Uuid,
    issue_id: Option<Uuid>,
    workspace_id: Option<Uuid>,
    file_path: String,
}

impl FileService {
    pub fn new(pool: SqlitePool) -> Self {
        Self {
            originals: utils::assets::asset_dir().join("attachments"),
            pool,
        }
    }

    pub async fn store_issue_file(
        &self,
        data: &[u8],
        name: &str,
        project: Uuid,
        issue: Uuid,
    ) -> Result<File, FileError> {
        self.store_issue_file_with_source(data, name, project, issue, None)
            .await
    }

    /// The optional Workspace is only the source of the bytes. Its current
    /// link and root must still match inside the Issue original's write transaction.
    pub async fn store_issue_file_with_source(
        &self,
        data: &[u8],
        name: &str,
        project: Uuid,
        issue: Uuid,
        source: Option<(Uuid, &str)>,
    ) -> Result<File, FileError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let file = Self::insert_issue_file(&mut tx, data, name, project, issue, source).await?;
        self.commit_issue_original(tx, &file, data).await?;
        Ok(file)
    }

    pub async fn insert_issue_file(
        conn: &mut SqliteConnection,
        data: &[u8],
        name: &str,
        project: Uuid,
        issue: Uuid,
        source: Option<(Uuid, &str)>,
    ) -> Result<File, FileError> {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM local_issues WHERE id=? AND project_id=? AND archived=0)",
        )
        .bind(issue)
        .bind(project)
        .fetch_one(&mut *conn)
        .await?;
        if !exists {
            return Err(FileError::NotFound);
        }
        if let Some((workspace, root)) = source {
            let linked: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM workspaces w
                 JOIN local_workspace_links l ON l.workspace_id=w.id
                 WHERE w.id=? AND w.container_ref=? AND w.archived=0 AND w.worktree_deleted=0
                 AND l.project_id=? AND l.issue_id=?)",
            )
            .bind(workspace)
            .bind(root)
            .bind(project)
            .bind(issue)
            .fetch_one(&mut *conn)
            .await?;
            if !linked {
                return Err(FileError::WorkspaceSourceChanged);
            }
        }
        Self::insert(conn, data, name, AttachmentOwner::Issue(issue), None).await
    }

    /// Publish this unique original before committing its metadata and any caller receipt.
    /// On an ambiguous commit keep the bytes, since the DB row may be durable.
    pub async fn commit_issue_original(
        &self,
        tx: sqlx::Transaction<'_, sqlx::Sqlite>,
        file: &File,
        data: &[u8],
    ) -> Result<(), FileError> {
        let original = self.write_original(file, data)?;
        if let Err(error) = tx.commit().await {
            if db::commit_definitely_rejected(&error) {
                remove_failed_upload(file, &original);
                return Err(error.into());
            }
            return Err(FileError::IssueCommitUncertain(error));
        }
        Ok(())
    }

    pub async fn store_workspace_file(
        &self,
        data: &[u8],
        name: &str,
        workspace: Uuid,
        root: &Path,
    ) -> Result<File, FileError> {
        self.store_and_copy(data, name, workspace, root, None).await
    }

    pub async fn store_remote_workspace_file(
        &self,
        data: &[u8],
        name: &str,
        assignment: &Assignment,
    ) -> Result<File, FileError> {
        if assignment.pending.is_some() || assignment.revoked {
            return Err(FileError::Placement);
        }
        assignment.check(&self.pool).await?;
        let staging = tempfile::tempdir()?;
        let file = self
            .store_and_copy(
                data,
                name,
                assignment.workspace_id,
                staging.path(),
                Some(assignment),
            )
            .await?;
        // The original and its owner are now committed. A dropped response
        // must not cause the UI to upload it twice. Pre-launch recopy checks
        // the destination again and refuses launch on conflicting bytes.
        if self.send_copies(assignment, staging.path()).await.is_err() {
            tracing::warn!(attachment_id=%file.id,"Remote copy unconfirmed; verify again before launch");
        }
        Ok(file)
    }

    async fn store_and_copy(
        &self,
        data: &[u8],
        name: &str,
        workspace: Uuid,
        root: &Path,
        assignment: Option<&Assignment>,
    ) -> Result<File, FileError> {
        let mut tx = self
            .begin_workspace_placement(workspace, true, assignment)
            .await?;
        let archived: bool = sqlx::query_scalar("SELECT archived FROM workspaces WHERE id=?")
            .bind(workspace)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(FileError::NotFound)?;
        if archived {
            return Err(FileError::NotFound);
        }
        let link: Option<(Uuid, bool)> = sqlx::query_as(
            "SELECT i.id, i.archived FROM local_workspace_links l
             JOIN local_issues i ON i.id=l.issue_id AND i.project_id=l.project_id
             WHERE l.workspace_id=?",
        )
        .bind(workspace)
        .fetch_optional(&mut *tx)
        .await?;
        let owner = match link {
            Some((issue, false)) => AttachmentOwner::Issue(issue),
            Some((_, true)) => return Err(FileError::NotFound),
            None => AttachmentOwner::Workspace(workspace),
        };
        let chat_workspace = matches!(owner, AttachmentOwner::Issue(_)).then_some(workspace);
        let file = Self::insert(&mut tx, data, name, owner, chat_workspace).await?;
        if chat_workspace.is_some() {
            Self::record_issue_history(&mut tx, workspace, 0).await?;
        }
        let original = self.write_original(&file, data)?;
        if let Err(error) = self.copy_files(root, std::slice::from_ref(&file)) {
            self.discard_upload(root, &file, &original);
            return Err(error);
        }
        if let Err(error) = tx.commit().await {
            if db::commit_definitely_rejected(&error) {
                self.discard_upload(root, &file, &original);
            }
            return Err(error.into());
        }
        Ok(file)
    }

    fn discard_upload(&self, root: &Path, file: &File, original: &Path) {
        remove_failed_upload(file, original);
        let copy = root
            .join(utils::path::LVK_ATTACHMENTS_DIR)
            .join(&file.file_path);
        if copy.canonicalize().is_ok_and(|path| path == copy)
            && read_regular(&copy).is_ok_and(|bytes| verify_bytes(file, &bytes).is_ok())
        {
            remove_failed_upload(file, &copy);
        }
    }

    async fn insert(
        conn: &mut SqliteConnection,
        data: &[u8],
        name: &str,
        owner: AttachmentOwner,
        chat_workspace: Option<Uuid>,
    ) -> Result<File, FileError> {
        let size = data.len() as u64;
        if size > MAX_SIZE {
            return Err(FileError::TooLarge(size, MAX_SIZE));
        }
        if !valid_filename(name) {
            return Err(FileError::Placement);
        }
        let id = Uuid::new_v4();
        let extension = Path::new(name)
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("bin")
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(16)
            .collect::<String>();
        let file_path = format!("{id}_{}.{extension}", sanitize_filename(name));
        let (issue, workspace) = owner.ids();
        Ok(sqlx::query_as(
            "INSERT INTO attachments (id,issue_id,workspace_id,chat_workspace_id,file_path,original_name,mime_type,size_bytes,hash)
             VALUES (?,?,?,?,?,?,?,?,?) RETURNING *",
        )
        .bind(id)
        .bind(issue)
        .bind(workspace)
        .bind(chat_workspace)
        .bind(file_path)
        .bind(name)
        .bind(MimeGuess::from_path(name).first_raw())
        .bind(size as i64)
        .bind(format!("{:x}", Sha256::digest(data)))
        .fetch_one(conn)
        .await?)
    }

    fn owner_path(&self, owner: AttachmentOwner) -> PathBuf {
        match owner {
            AttachmentOwner::Issue(id) => self.originals.join(id.to_string()),
            AttachmentOwner::Workspace(id) => {
                self.originals.join("_workspace").join(id.to_string())
            }
        }
    }

    fn original_path(
        &self,
        owner: AttachmentOwner,
        name: &str,
        create: bool,
    ) -> Result<PathBuf, FileError> {
        if !matches!(
            Path::new(name).components().next(),
            Some(std::path::Component::Normal(_))
        ) || Path::new(name).components().count() != 1
            || name.contains(['/', '\\'])
        {
            return Err(FileError::Placement);
        }
        let dir = self.owner_path(owner);
        // The Instance data directory is configurable. Inside it, every
        // component of the application's original storage must be a real directory.
        let relative = dir
            .strip_prefix(self.originals.parent().expect("Instance data directory"))
            .expect("owner directory is inside Instance data");
        let mut parent = self
            .originals
            .parent()
            .expect("Instance data directory")
            .canonicalize()?;
        for component in relative.components() {
            parent.push(component);
            if create {
                match fs::create_dir(&parent) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error.into()),
                }
            }
            if !fs::symlink_metadata(&parent)?.is_dir() {
                return Err(FileError::Placement);
            }
        }
        Ok(parent.join(name))
    }

    fn write_original(&self, file: &File, data: &[u8]) -> Result<PathBuf, FileError> {
        use std::io::Write;
        let path = self.original_path(file.owner(), &file.file_path, true)?;
        let mut temp = tempfile::NamedTempFile::new_in(path.parent().expect("owner directory"))?;
        temp.write_all(data)?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(&path).map_err(|error| error.error)?;
        Ok(path)
    }

    pub fn read_original(&self, file: &File) -> Result<Vec<u8>, FileError> {
        if file.deleted_at.is_some() || file.deletion_pending {
            return Err(FileError::Deleted);
        }
        let read = || {
            let path = self.original_path(file.owner(), &file.file_path, false)?;
            read_regular(&path)
        };
        let data = match read() {
            Err(FileError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(FileError::NotFound);
            }
            result => result?,
        };
        verify_bytes(file, &data)?;
        Ok(data)
    }

    pub async fn copy_workspace_files(
        &self,
        root: &Path,
        workspace: Uuid,
    ) -> Result<(), FileError> {
        let Some(assignment) = Assignment::find(&self.pool, workspace).await? else {
            return self.copy_for_placement(root, workspace, None).await;
        };
        if assignment.pending.is_some() || assignment.revoked {
            return Err(FileError::Placement);
        }
        assignment.check(&self.pool).await?;
        // Never interpret a Worker path on Main. Freeze verified originals
        // and the Project boundary before releasing SQLite for network I/O.
        let staging = tempfile::tempdir()?;
        self.copy_for_placement(staging.path(), workspace, Some(&assignment))
            .await?;
        self.send_copies(&assignment, staging.path()).await
    }

    async fn send_copies(&self, assignment: &Assignment, staging: &Path) -> Result<(), FileError> {
        use crate::services::remote_workspace::{target, transport};
        let copies = staging.join(utils::path::LVK_ATTACHMENTS_DIR);
        if copies.try_exists()? {
            for entry in fs::read_dir(copies)? {
                let path = entry?.path();
                let hash = format!("{:x}", Sha256::digest(read_regular(&path)?));
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or(FileError::Placement)?;
                transport::call(
                    &self.pool,
                    &target(assignment),
                    "attachments.copy",
                    serde_json::json!({"name":name,"hash":hash}),
                    Some(&path),
                    None,
                )
                .await
                .map_err(|_| FileError::Placement)?;
            }
        }
        assignment.check(&self.pool).await?;
        Ok(())
    }

    pub(crate) async fn copy_for_placement(
        &self,
        root: &Path,
        workspace: Uuid,
        initial: Option<&Assignment>,
    ) -> Result<(), FileError> {
        // Serialize owner resolution, placement and history admission against
        // unlink, relink and deletion.
        let mut tx = self
            .begin_workspace_placement(workspace, false, initial)
            .await?;
        let files = File::find_by_workspace_id(&mut tx, workspace).await?;
        if let Some(last) = files.iter().rev().find(|file| file.issue_id.is_some()) {
            Self::record_issue_history(&mut tx, workspace, last.sequence).await?;
        }
        self.copy_files(root, &files)?;
        tx.commit().await?;
        Ok(())
    }

    async fn begin_workspace_placement(
        &self,
        workspace: Uuid,
        upload: bool,
        initial: Option<&Assignment>,
    ) -> Result<sqlx::Transaction<'static, sqlx::Sqlite>, FileError> {
        // Commit the Project boundary before publishing a copy. A failed or
        // interrupted placement can leave copies, so rollback must not reopen
        // this Workspace to another Project. A zero watermark grants no reads.
        loop {
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            // Local destinations require an unassigned Workspace. Remote
            // copies go only to staging for the exact observed assignment.
            // A final sync updates last_synced_at before the destination is
            // built. Compare authority only, never the observed sync time.
            let identity = |a: &Assignment| (a.worker_id, a.generation, a.pending, a.revoked);
            if Assignment::find(&mut *tx, workspace)
                .await?
                .as_ref()
                .map(identity)
                != initial.map(identity)
                || initial.is_some_and(|a| {
                    matches!(a.pending, Some(Intent::Archive { .. }))
                        || a.revoked && !matches!(a.pending, Some(Intent::Move { .. }))
                })
            {
                return Err(FileError::Placement);
            }
            let needs_boundary: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                    SELECT 1 FROM local_workspace_links l
                    JOIN local_issues i ON i.id=l.issue_id AND i.project_id=l.project_id
                    JOIN workspaces w ON w.id=l.workspace_id
                    WHERE w.id=?1
                    AND ((?2 AND i.archived=0 AND w.archived=0) OR (
                        NOT ?2 AND EXISTS (
                            SELECT 1 FROM attachments a WHERE a.issue_id=i.id AND a.deleted_at IS NULL
                        )
                    ))
                    AND NOT EXISTS (
                        SELECT 1 FROM workspace_attachment_history h
                        WHERE h.workspace_id=w.id AND h.project_id=l.project_id
                    )
                )",
            )
            .bind(workspace)
            .bind(upload)
            .fetch_one(&mut *tx)
            .await?;
            if !needs_boundary {
                return Ok(tx);
            }
            Self::record_issue_history(&mut tx, workspace, 0).await?;
            tx.commit().await?;
        }
    }

    async fn record_issue_history(
        conn: &mut SqliteConnection,
        workspace: Uuid,
        sequence: i64,
    ) -> Result<(), FileError> {
        sqlx::query(
                "INSERT INTO workspace_attachment_history (workspace_id,issue_id,project_id,through_sequence)
                 SELECT workspace_id,issue_id,project_id,?1 FROM local_workspace_links WHERE workspace_id=?2
                 ON CONFLICT(workspace_id,issue_id) DO UPDATE
                 SET through_sequence=max(through_sequence,excluded.through_sequence)",
            )
            .bind(sequence)
            .bind(workspace)
            .execute(conn)
            .await?;
        Ok(())
    }

    pub async fn history_file(
        &self,
        workspace: Uuid,
        name: &str,
    ) -> Result<Option<File>, FileError> {
        let Some(id) = name
            .split_once('_')
            .and_then(|(id, _)| Uuid::parse_str(id).ok())
        else {
            return Ok(None);
        };
        Ok(sqlx::query_as(
            "SELECT a.* FROM attachments a WHERE a.id=?1 AND a.file_path=?2 AND
             (a.workspace_id=?3 OR EXISTS (
                SELECT 1 FROM workspace_attachment_history h
                JOIN local_issues i ON i.id=h.issue_id AND i.project_id=h.project_id
                WHERE h.workspace_id=?3 AND h.issue_id=a.issue_id
                AND (a.chat_workspace_id=?3 OR a.sequence<=h.through_sequence)
                AND NOT EXISTS (
                    SELECT 1 FROM local_workspace_links l
                    WHERE l.workspace_id=h.workspace_id AND l.project_id<>h.project_id
                )
             ))",
        )
        .bind(id)
        .bind(name)
        .bind(workspace)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn cleanup_originals(&self, owner: Option<AttachmentOwner>) -> Result<(), FileError> {
        let (issue, workspace) = owner.map(AttachmentOwner::ids).unwrap_or_default();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let files: Vec<CleanupFile> = sqlx::query_as(
            "SELECT id,issue_id,workspace_id,file_path FROM attachment_cleanup
             WHERE (?1 IS NULL AND ?2 IS NULL) OR issue_id=?1 OR workspace_id=?2",
        )
        .bind(issue)
        .bind(workspace)
        .fetch_all(&mut *tx)
        .await?;
        let mut failure = None;
        for file in files {
            let owner = match (file.issue_id, file.workspace_id) {
                (Some(issue), None) => AttachmentOwner::Issue(issue),
                (None, Some(workspace)) => AttachmentOwner::Workspace(workspace),
                _ => unreachable!("cleanup owner is constrained by SQLite"),
            };
            let removed = self
                .original_path(owner, &file.file_path, false)
                .and_then(|path| {
                    fs::remove_file(&path)?;
                    Ok(())
                });
            match removed {
                Ok(()) => {}
                Err(FileError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    tracing::warn!(attachment_id = %file.id, %error, "Attachment original cleanup pending");
                    failure.get_or_insert(error);
                    continue;
                }
            }
            sqlx::query("DELETE FROM attachment_cleanup WHERE id=?")
                .bind(file.id)
                .execute(&mut *tx)
                .await?;
            // Only remove an empty, previously validated owner directory.
            let _ = fs::remove_dir(self.owner_path(owner));
        }
        tx.commit().await?;
        failure.map_or(Ok(()), Err)
    }

    /// Copies are verified even when a destination already exists. Never overwrite
    /// agent edits or follow symlinks inside the attachment directory.
    fn copy_files(&self, worktree_path: &Path, files: &[File]) -> Result<(), FileError> {
        if files.is_empty() {
            return Ok(());
        }
        let root = fs::canonicalize(worktree_path)?;
        let lvk = utils::lvk_directory::LvkDirectory::open(&root)?;
        // Workspace roots without a repository are valid (multi-repository workspaces).
        let tracked = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["ls-files", "-z", "--", ".lvk/attachments"])
            .output()?;
        if tracked.status.success() && !tracked.stdout.is_empty() {
            return Err(FileError::Placement);
        }
        let dir = lvk.anchored_path().join("attachments");
        if fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(FileError::Placement);
        }
        fs::create_dir_all(&dir)?;
        if fs::canonicalize(&dir)? != root.join(utils::path::LVK_ATTACHMENTS_DIR) {
            return Err(FileError::Placement);
        }
        // Hold the directory, so a concurrent Linux symlink replacement cannot
        // redirect writes between validation and publication.
        #[cfg(unix)]
        let directory = {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(&dir)?
        };
        #[cfg(target_os = "linux")]
        let anchored_dir = {
            use std::os::fd::AsRawFd;
            PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()))
        };
        #[cfg(not(target_os = "linux"))]
        let anchored_dir = dir.clone();
        lvk.ensure_runtime_ignores()?;
        for file in files {
            if Path::new(&file.file_path).components().count() != 1
                || file.file_path.contains(['/', '\\'])
            {
                return Err(FileError::Placement);
            }
            let dst = anchored_dir.join(&file.file_path);
            if let Ok(m) = fs::symlink_metadata(&dst) {
                if !m.is_file() || m.file_type().is_symlink() {
                    return Err(FileError::Placement);
                }
            } else {
                let data = self.read_original(file)?;
                // Publish a complete file atomically without clobbering concurrent writers.
                let mut temp = tempfile::NamedTempFile::new_in(&anchored_dir)?;
                use std::io::Write;
                temp.write_all(&data)?;
                temp.as_file().sync_all()?;
                if let Err(e) = temp.persist_noclobber(&dst)
                    && e.error.kind() != std::io::ErrorKind::AlreadyExists
                {
                    return Err(e.error.into());
                }
            }
            if fs::symlink_metadata(&dst)?.file_type().is_symlink() {
                return Err(FileError::Placement);
            }
            verify_bytes(file, &read_regular(&dst)?)?;
        }
        lvk.verify()?;
        let current = fs::symlink_metadata(&dir)?;
        if current.file_type().is_symlink() {
            return Err(FileError::Placement);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let held = directory.metadata()?;
            if current.dev() != held.dev() || current.ino() != held.ino() {
                return Err(FileError::Placement);
            }
        }
        Ok(())
    }
}

fn remove_failed_upload(file: &File, path: &Path) {
    if let Err(error) = fs::remove_file(path) {
        tracing::warn!(attachment_id = %file.id, %error, "Failed to remove an unsuccessful upload");
    }
}

pub(super) fn read_regular(path: &Path) -> Result<Vec<u8>, FileError> {
    use std::io::Read;
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_SIZE {
        return Err(FileError::Placement);
    }
    let mut bytes = Vec::new();
    file.take(MAX_SIZE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_SIZE {
        return Err(FileError::Placement);
    }
    Ok(bytes)
}

fn verify_bytes(file: &File, bytes: &[u8]) -> Result<(), FileError> {
    if bytes.len() as i64 != file.size_bytes || format!("{:x}", Sha256::digest(bytes)) != file.hash
    {
        return Err(FileError::Placement);
    }
    Ok(())
}

#[cfg(test)]
mod attachment_tests {
    use super::*;

    struct Fixture {
        root: tempfile::TempDir,
        files: FileService,
        project: Uuid,
        other_project: Uuid,
        a: Uuid,
        b: Uuid,
        c: Uuid,
        workspace: Uuid,
        other_workspace: Uuid,
    }

    impl Fixture {
        async fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
            db::run_migrations(&pool).await.unwrap();
            let project = Uuid::new_v4();
            let other_project = Uuid::new_v4();
            let a = Uuid::new_v4();
            let b = Uuid::new_v4();
            let c = Uuid::new_v4();
            let workspace = Uuid::new_v4();
            let other_workspace = Uuid::new_v4();
            for (id, key) in [(project, "ATT"), (other_project, "OTHER")] {
                sqlx::query("INSERT INTO projects(id,name,key) VALUES(?, 'Fixture', ?)")
                    .bind(id)
                    .bind(key)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            for (id, project, number, simple_id) in [
                (a, project, 1, "ATT-1"),
                (b, project, 2, "ATT-2"),
                (c, other_project, 1, "OTHER-1"),
            ] {
                let status = Uuid::new_v4();
                sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order) VALUES(?,?,'Todo','blue',0) ON CONFLICT DO NOTHING")
                    .bind(status).bind(project).execute(&pool).await.unwrap();
                sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order)
                             VALUES(?,?,?,?,(SELECT id FROM local_project_statuses WHERE project_id=? LIMIT 1),'Fixture',0)")
                    .bind(id).bind(project).bind(number).bind(simple_id).bind(project).execute(&pool).await.unwrap();
            }
            sqlx::query("INSERT INTO workspaces(id,branch) VALUES(?,'first'),(?,'second')")
                .bind(workspace)
                .bind(other_workspace)
                .execute(&pool)
                .await
                .unwrap();
            let originals = root.path().join("attachments");
            fs::create_dir(root.path().join("checkout")).unwrap();
            fs::create_dir(root.path().join("other-checkout")).unwrap();
            Self {
                root,
                files: FileService { originals, pool },
                project,
                other_project,
                a,
                b,
                c,
                workspace,
                other_workspace,
            }
        }

        fn workspace_root(&self) -> PathBuf {
            self.root.path().join("checkout")
        }

        fn copy(&self, file: &File) -> PathBuf {
            self.workspace_root()
                .join(utils::path::LVK_ATTACHMENTS_DIR)
                .join(&file.file_path)
        }

        async fn link(
            &self,
            workspace: Uuid,
            project: Uuid,
            issue: Uuid,
        ) -> Result<(), sqlx::Error> {
            sqlx::query(
                "INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)",
            )
            .bind(workspace)
            .bind(project)
            .bind(issue)
            .execute(&self.files.pool)
            .await?;
            Ok(())
        }

        async fn unlink(&self) {
            sqlx::query("DELETE FROM local_workspace_links WHERE workspace_id=?")
                .bind(self.workspace)
                .execute(&self.files.pool)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn pending_assignment_blocks_local_attachment_upload_and_recopy() {
        let f = Fixture::new().await;
        let root = f.workspace_root();
        let file = f
            .files
            .store_workspace_file(b"original", "test.txt", f.workspace, &root)
            .await
            .unwrap();
        fs::remove_file(f.copy(&file)).unwrap();
        db::models::workspace_assignment::Assignment::assign(
            &f.files.pool,
            f.workspace,
            Uuid::new_v4(),
            Uuid::new_v4(),
        )
        .await
        .unwrap();
        assert!(matches!(
            f.files.copy_workspace_files(&root, f.workspace).await,
            Err(FileError::Placement)
        ));
        assert!(matches!(
            f.files
                .store_workspace_file(b"new", "new.txt", f.workspace, &root)
                .await,
            Err(FileError::Placement)
        ));
        assert!(!f.copy(&file).exists());
        assert_eq!(f.files.read_original(&file).unwrap(), b"original");
    }

    #[tokio::test]
    async fn attachment_ownership_placement_and_history_follow_their_own_lifetimes() {
        let f = Fixture::new().await;
        let files = &f.files;
        let orphan = files
            .store_workspace_file(b"local", "notes.txt", f.workspace, &f.workspace_root())
            .await
            .unwrap();
        assert_eq!(orphan.workspace_id, Some(f.workspace));
        assert_eq!(fs::read(f.copy(&orphan)).unwrap(), b"local");
        assert!(
            files
                .owner_path(orphan.owner())
                .starts_with(files.originals.join("_workspace"))
        );

        f.link(f.workspace, f.project, f.a).await.unwrap();
        f.link(f.other_workspace, f.project, f.a).await.unwrap();
        let issue = files
            .store_issue_file(b"same bytes", "design.txt", f.project, f.a)
            .await
            .unwrap();
        let chat = files
            .store_workspace_file(
                b"same bytes",
                "design.txt",
                f.workspace,
                &f.workspace_root(),
            )
            .await
            .unwrap();
        assert_ne!(issue.id, chat.id);
        assert_eq!(chat.issue_id, Some(f.a));
        assert_eq!(fs::read(f.copy(&chat)).unwrap(), b"same bytes");
        assert!(
            !f.copy(&issue).exists(),
            "Issue upload stores only the original"
        );
        assert!(
            files
                .history_file(f.workspace, &issue.file_path)
                .await
                .unwrap()
                .is_none()
        );
        assert!(!f.root.path().join("other-checkout/.lvk").exists());
        assert!(
            files
                .history_file(f.other_workspace, &chat.file_path)
                .await
                .unwrap()
                .is_none()
        );

        files
            .copy_workspace_files(&f.workspace_root(), f.workspace)
            .await
            .unwrap();
        assert!(f.copy(&issue).is_file());
        assert!(f.copy(&orphan).is_file());
        let other_root = f.root.path().join("other-checkout");
        files
            .copy_workspace_files(&other_root, f.other_workspace)
            .await
            .unwrap();
        assert!(
            other_root
                .join(utils::path::LVK_ATTACHMENTS_DIR)
                .join(&chat.file_path)
                .is_file()
        );
        assert!(
            !other_root
                .join(utils::path::LVK_ATTACHMENTS_DIR)
                .join(&orphan.file_path)
                .exists()
        );

        f.unlink().await;
        assert!(f.link(f.workspace, f.other_project, f.c).await.is_err());
        f.link(f.workspace, f.project, f.b).await.unwrap();
        let late_a = files
            .store_issue_file(b"old Issue later", "old.txt", f.project, f.a)
            .await
            .unwrap();
        let current = files
            .store_workspace_file(b"new Issue", "new.txt", f.workspace, &f.workspace_root())
            .await
            .unwrap();
        assert_eq!(current.issue_id, Some(f.b));
        fs::remove_file(f.copy(&issue)).unwrap();
        files
            .copy_workspace_files(&f.workspace_root(), f.workspace)
            .await
            .unwrap();
        assert!(!f.copy(&late_a).exists());
        assert!(
            !f.copy(&issue).exists(),
            "old Issue originals are never supplied again"
        );
        assert!(
            f.copy(&chat).is_file(),
            "relink preserves existing work copies"
        );
        assert!(f.copy(&orphan).is_file());
        assert!(
            files
                .history_file(f.workspace, &late_a.file_path)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            files
                .history_file(f.workspace, &issue.file_path)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(files.read_original(&orphan).unwrap(), b"local");

        for (issue, workspace) in [(None, None), (Some(f.a), Some(f.workspace))] {
            assert!(
                sqlx::query("UPDATE attachments SET issue_id=?,workspace_id=? WHERE id=?")
                    .bind(issue)
                    .bind(workspace)
                    .bind(orphan.id)
                    .execute(&files.pool)
                    .await
                    .is_err()
            );
        }
        assert!(
            sqlx::query("UPDATE attachments SET issue_id=? WHERE id=?")
                .bind(f.a)
                .bind(current.id)
                .execute(&files.pool)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn attachment_cleanup_retries_failures_and_preserves_other_owners() {
        let f = Fixture::new().await;
        let files = &f.files;
        let issue = files
            .store_issue_file(b"remove", "issue.txt", f.project, f.a)
            .await
            .unwrap();
        let issue_second = files
            .store_issue_file(b"remove too", "second.txt", f.project, f.a)
            .await
            .unwrap();
        let other = files
            .store_issue_file(b"retain", "other.txt", f.project, f.b)
            .await
            .unwrap();
        let orphan = files
            .store_workspace_file(b"retain", "local.txt", f.workspace, &f.workspace_root())
            .await
            .unwrap();
        f.link(f.workspace, f.project, f.a).await.unwrap();
        files
            .copy_workspace_files(&f.workspace_root(), f.workspace)
            .await
            .unwrap();

        let blocked = files.owner_path(issue.owner()).join(&issue.file_path);
        fs::remove_file(&blocked).unwrap();
        fs::create_dir(&blocked).unwrap();
        sqlx::query("UPDATE attachments SET deleted_at=datetime('now','subsec') WHERE issue_id=?")
            .bind(f.a)
            .execute(&files.pool)
            .await
            .unwrap();
        assert!(files.cleanup_originals(Some(issue.owner())).await.is_err());
        assert_eq!(files.read_original(&other).unwrap(), b"retain");
        assert_eq!(files.read_original(&orphan).unwrap(), b"retain");
        assert!(
            !files
                .owner_path(issue_second.owner())
                .join(&issue_second.file_path)
                .exists()
        );
        let history = files
            .history_file(f.workspace, &issue_second.file_path)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            files.read_original(&history),
            Err(FileError::Deleted)
        ));
        fs::remove_file(f.copy(&issue_second)).unwrap();
        files
            .copy_workspace_files(&f.workspace_root(), f.workspace)
            .await
            .unwrap();
        assert!(!f.copy(&issue_second).exists());

        fs::remove_dir(&blocked).unwrap();
        fs::write(&blocked, b"remove").unwrap();
        files.cleanup_originals(Some(issue.owner())).await.unwrap();
        assert!(!blocked.exists());
        let repeated: i64 = sqlx::query_scalar("SELECT count(*) FROM attachment_cleanup")
            .fetch_one(&files.pool)
            .await
            .unwrap();
        assert_eq!(repeated, 0);

        sqlx::query("DELETE FROM local_issues WHERE id=?")
            .bind(f.a)
            .execute(&files.pool)
            .await
            .unwrap();
        assert!(
            files
                .history_file(f.workspace, &issue.file_path)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(files.read_original(&orphan).unwrap(), b"retain");
        sqlx::query("DELETE FROM workspaces WHERE id=?")
            .bind(f.workspace)
            .execute(&files.pool)
            .await
            .unwrap();
        files.cleanup_originals(Some(orphan.owner())).await.unwrap();
        assert!(matches!(
            files.read_original(&orphan),
            Err(FileError::NotFound)
        ));
        assert_eq!(files.read_original(&other).unwrap(), b"retain");
    }

    #[tokio::test]
    async fn attachment_placement_verifies_copies_and_rolls_back_failed_uploads() {
        let f = Fixture::new().await;
        let root = f.workspace_root();
        let files = &f.files;
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .current_dir(&root)
                .args(args)
                .output()
                .unwrap()
                .status
        };
        assert!(git(&["init", "-q"]).success());
        let orphan = files
            .store_workspace_file(b"bytes", "copy.txt", f.workspace, &root)
            .await
            .unwrap();
        assert!(git(&["check-ignore", f.copy(&orphan).to_str().unwrap()]).success());
        fs::write(f.copy(&orphan), b"user edits").unwrap();
        assert!(matches!(
            files.copy_workspace_files(&root, f.workspace).await,
            Err(FileError::Placement)
        ));
        assert_eq!(fs::read(f.copy(&orphan)).unwrap(), b"user edits");
        assert_eq!(files.read_original(&orphan).unwrap(), b"bytes");
        assert!(git(&["add", "-f", f.copy(&orphan).to_str().unwrap()]).success());
        assert!(
            files
                .store_workspace_file(b"failed", "failed.txt", f.workspace, &root)
                .await
                .is_err()
        );
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM attachments")
            .fetch_one(&files.pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(
            fs::read_dir(files.owner_path(orphan.owner()))
                .unwrap()
                .count(),
            1
        );

        #[cfg(unix)]
        {
            let other_root = f.root.path().join("other-checkout");
            let outside = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(outside.path(), other_root.join(".lvk")).unwrap();
            assert!(
                files
                    .store_workspace_file(b"failed", "symlink.txt", f.other_workspace, &other_root)
                    .await
                    .is_err()
            );
            assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
        }
    }
}
