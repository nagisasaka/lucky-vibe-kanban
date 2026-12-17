use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, OnceLock},
};

static WORKSPACE_DIR_OVERRIDE: OnceLock<PathBuf> = OnceLock::new();

use git::{GitCli, GitService, GitServiceError};
use thiserror::Error;
use tracing::{debug, info, trace};
use utils::path::normalize_macos_private_alias;

// Global synchronization for worktree creation to prevent race conditions
static WORKTREE_CREATION_LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(feature = "test-support")]
static CLEANUP_WAITERS: LazyLock<Mutex<HashMap<PathBuf, tokio::sync::oneshot::Sender<()>>>> =
    LazyLock::new(Mutex::default);

#[cfg(feature = "test-support")]
impl WorktreeManager {
    /// Hold the real creation/cleanup mutex and observe cleanup reaching it.
    pub async fn hold_cleanup_lock(
        path: &Path,
    ) -> (
        tokio::sync::OwnedMutexGuard<()>,
        tokio::sync::oneshot::Receiver<()>,
    ) {
        let lock = WORKTREE_CREATION_LOCKS
            .lock()
            .unwrap()
            .entry(path.to_string_lossy().into_owned())
            .or_default()
            .clone();
        let guard = lock.lock_owned().await;
        let (tx, rx) = tokio::sync::oneshot::channel();
        CLEANUP_WAITERS.lock().unwrap().insert(path.to_owned(), tx);
        (guard, rx)
    }
}

#[derive(Debug, Clone)]
pub struct WorktreeCleanup {
    pub worktree_path: PathBuf,
    pub git_repo_path: Option<PathBuf>,
}

impl WorktreeCleanup {
    pub fn new(worktree_path: PathBuf, git_repo_path: Option<PathBuf>) -> Self {
        Self {
            worktree_path,
            git_repo_path,
        }
    }
}

#[derive(Debug, Error)]
pub enum WorktreeError {
    #[error(transparent)]
    GitService(#[from] GitServiceError),
    #[error("Git CLI error: {0}")]
    GitCli(String),
    #[error("Task join error: {0}")]
    TaskJoin(String),
    #[error("Invalid path: {0}")]
    InvalidPath(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Branch not found: {0}")]
    BranchNotFound(String),
    #[error("Preserved existing path with unverified worktree ownership: {0}")]
    UnownedPath(PathBuf),
    #[error("Repository error: {0}")]
    Repository(String),
}

pub struct WorktreeManager;

#[tokio::test]
async fn detached_preview_preserves_source_refs_and_survives_outside_workspace_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    fs::create_dir(&root).unwrap();
    let git = |root: &Path, args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&root, &["init", "-b", "main"]);
    fs::write(root.join("source.txt"), "base").unwrap();
    git(&root, &["add", "source.txt"]);
    git(
        &root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "base",
        ],
    );
    let base = git(&root, &["rev-parse", "HEAD"]);
    git(&root, &["branch", "peer"]);
    let preview_root = temp.path().join("worktrees-previews");
    let trial = WorktreeManager::create_detached_preview_at(&root, &base, &preview_root)
        .await
        .unwrap();
    assert!(!trial.starts_with(temp.path().join("worktrees")));
    assert_eq!(git(&trial, &["rev-parse", "--abbrev-ref", "HEAD"]), "HEAD");
    fs::write(trial.join("source.txt"), "trial-only").unwrap();
    assert_eq!(fs::read_to_string(root.join("source.txt")).unwrap(), "base");
    assert_eq!(git(&root, &["rev-parse", "main"]), base);
    assert_eq!(git(&root, &["rev-parse", "peer"]), base);
    assert!(git(&root, &["status", "--porcelain"]).is_empty());
    assert!(
        WorktreeManager::create_detached_preview_at(&root, "main", &preview_root)
            .await
            .is_err()
    );
}

impl WorktreeManager {
    /// Retained detached trial, never a source/target branch. No setup, cleanup
    /// scripts or normal Workspace finalizer run here. The caller owns the
    /// returned trial and can use the existing explicit worktree cleanup later.
    pub async fn create_detached_preview(
        repo_path: &Path,
        commit: &str,
    ) -> Result<PathBuf, WorktreeError> {
        // Ordinary orphan cleanup owns every directory immediately below the
        // configured Workspace root. Trials are deliberately not Workspaces;
        // keep them in its sibling preview root, retained for explicit cleanup.
        let workspace_base = Self::get_worktree_base_dir();
        let name = workspace_base
            .file_name()
            .ok_or_else(|| {
                WorktreeError::InvalidPath("Workspace base has no directory name".into())
            })?
            .to_string_lossy();
        let base = workspace_base.with_file_name(format!("{name}-previews"));
        Self::create_detached_preview_at(repo_path, commit, &base).await
    }

    async fn create_detached_preview_at(
        repo_path: &Path,
        commit: &str,
        base: &Path,
    ) -> Result<PathBuf, WorktreeError> {
        tokio::fs::create_dir_all(&base).await?;
        let path = base.join(format!("preview-{}", uuid::Uuid::new_v4()));
        let root = repo_path.to_owned();
        let oid = commit.to_owned();
        let target = path.clone();
        tokio::task::spawn_blocking(move || {
            // Validate a full object identity before invoking CLI, never a
            // user-controlled option or mutable branch as the trial base.
            GitService::new().snapshot(&root, &oid)?;
            git::GitCli::new()
                .worktree_add_detached(&root, &target, &oid)
                .map_err(|error| WorktreeError::GitCli(error.to_string()))
        })
        .await
        .map_err(|error| WorktreeError::TaskJoin(error.to_string()))??;
        Ok(path)
    }

    pub fn set_workspace_dir_override(path: PathBuf) {
        let _ = WORKSPACE_DIR_OVERRIDE.set(path);
    }

    /// Create a worktree with a new branch
    pub async fn create_worktree(
        repo_path: &Path,
        branch_name: &str,
        worktree_path: &Path,
        base_branch: &str,
        create_branch: bool,
    ) -> Result<(), WorktreeError> {
        if create_branch {
            let repo_path_owned = repo_path.to_path_buf();
            let branch_name_owned = branch_name.to_string();
            let base_branch_owned = base_branch.to_string();
            let worktree_path_owned = worktree_path.to_owned();

            tokio::task::spawn_blocking(move || {
                Self::owned_worktree_or_absent(&repo_path_owned, &worktree_path_owned)?;
                GitService::new()
                    .create_branch(&repo_path_owned, &branch_name_owned, &base_branch_owned)
                    .map_err(WorktreeError::from)
            })
            .await
            .map_err(|e| WorktreeError::TaskJoin(format!("Task join error: {e}")))??;
        }

        Self::ensure_worktree_exists(repo_path, branch_name, worktree_path).await
    }

    /// Ensure worktree exists, recreating if necessary with proper synchronization
    /// This is the main entry point for ensuring a worktree exists and prevents race conditions
    pub async fn ensure_worktree_exists(
        repo_path: &Path,
        branch_name: &str,
        worktree_path: &Path,
    ) -> Result<(), WorktreeError> {
        let path_str = worktree_path.to_string_lossy().to_string();

        // Get or create a lock for this specific worktree path
        let lock = {
            let mut locks = WORKTREE_CREATION_LOCKS.lock().unwrap();
            locks
                .entry(path_str.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };

        // Acquire the lock for this specific worktree path
        let _guard = lock.lock().await;

        // Check if worktree already exists and is properly set up
        if Self::is_worktree_properly_set_up(repo_path, worktree_path).await? {
            trace!("Worktree already properly set up at path: {}", path_str);
            return Ok(());
        }

        // If worktree doesn't exist or isn't properly set up, recreate it
        info!("Worktree needs recreation at path: {}", path_str);
        Self::recreate_worktree_internal(repo_path, branch_name, worktree_path).await
    }

    /// Internal worktree recreation function (always recreates)
    async fn recreate_worktree_internal(
        repo_path: &Path,
        branch_name: &str,
        worktree_path: &Path,
    ) -> Result<(), WorktreeError> {
        let path_str = worktree_path.to_string_lossy().to_string();
        let branch_name_owned = branch_name.to_string();
        let worktree_path_owned = worktree_path.to_path_buf();

        info!(
            "Creating worktree {} at path {}",
            branch_name_owned, path_str
        );

        // Step 1: Comprehensive cleanup of existing worktree and metadata (non-blocking)
        Self::comprehensive_worktree_cleanup_async(repo_path, &worktree_path_owned).await?;

        // Step 2: Ensure parent directory exists (non-blocking)
        if let Some(parent) = worktree_path_owned.parent() {
            let parent_path = parent.to_path_buf();
            tokio::task::spawn_blocking(move || std::fs::create_dir_all(&parent_path))
                .await
                .map_err(|e| WorktreeError::TaskJoin(format!("Task join error: {e}")))?
                .map_err(WorktreeError::Io)?;
        }

        // Step 3: Create the worktree with retry logic for metadata conflicts (non-blocking)
        Self::create_worktree_with_retry(
            repo_path,
            &branch_name_owned,
            &worktree_path_owned,
            &path_str,
        )
        .await
    }

    /// Check if a worktree is properly set up (filesystem + git metadata)
    async fn is_worktree_properly_set_up(
        repo_path: &Path,
        worktree_path: &Path,
    ) -> Result<bool, WorktreeError> {
        let repo_path = repo_path.to_path_buf();
        let worktree_path = worktree_path.to_path_buf();

        tokio::task::spawn_blocking(move || -> Result<bool, WorktreeError> {
            // A registration alone does not prove ownership of what is now
            // at its former path (including symlinks and replacement folders).
            if !Self::owned_worktree_or_absent(&repo_path, &worktree_path)? {
                return Ok(false);
            }

            // Check 2: Worktree must be registered in git metadata using find_worktree
            let git_service = GitService::new();
            let Some(worktree_name) =
                Self::find_worktree_git_internal_name(&repo_path, &worktree_path)?
            else {
                // Directory exists but not registered in git metadata - needs recreation
                return Ok(false);
            };

            // Try to find the worktree - if it exists and is valid, we're good
            Ok(git_service.validate_worktree(&repo_path, &worktree_name)?)
        })
        .await
        .map_err(|e| WorktreeError::TaskJoin(format!("{e}")))?
    }

    fn find_worktree_git_internal_name(
        git_repo_path: &Path,
        worktree_path: &Path,
    ) -> Result<Option<String>, WorktreeError> {
        fn canonicalize_for_compare(path: &Path) -> PathBuf {
            dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
        }

        let worktree_root = canonicalize_for_compare(&normalize_macos_private_alias(worktree_path));
        let worktree_metadata_path = Self::get_worktree_metadata_path(git_repo_path)?;
        let worktree_metadata_folders = match fs::read_dir(&worktree_metadata_path) {
            Ok(read_dir) => read_dir
                .filter_map(|entry| entry.ok())
                .collect::<Vec<fs::DirEntry>>(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(WorktreeError::Repository(format!(
                    "Failed to read worktree metadata directory at {}: {}",
                    worktree_metadata_path.display(),
                    e
                )));
            }
        };
        // read the worktrees/*/gitdir and see which one matches the worktree_path
        for entry in worktree_metadata_folders {
            let gitdir_path = entry.path().join("gitdir");
            if gitdir_path.exists()
                && let Ok(gitdir_content) = fs::read_to_string(&gitdir_path)
                && normalize_macos_private_alias(Path::new(gitdir_content.trim()))
                    .parent()
                    .map(canonicalize_for_compare)
                    .is_some_and(|p| p == worktree_root)
            {
                return Ok(Some(entry.file_name().to_string_lossy().to_string()));
            }
        }
        Ok(None)
    }

    fn get_worktree_metadata_path(git_repo_path: &Path) -> Result<PathBuf, WorktreeError> {
        let git_service = GitService::new();
        Ok(git_service.get_common_dir(git_repo_path)?.join("worktrees"))
    }

    /// Require reciprocal Git pointers, not only a stale admin registration.
    /// Missing worktrees can be recovered; unknown existing paths are preserved.
    pub fn owned_worktree_or_absent(repo: &Path, path: &Path) -> Result<bool, WorktreeError> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        let unknown = || WorktreeError::UnownedPath(path.to_owned());
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(unknown());
        }
        let dotgit = path.join(".git");
        let marker = fs::symlink_metadata(&dotgit).map_err(|_| unknown())?;
        if !marker.is_file() || marker.file_type().is_symlink() {
            return Err(unknown());
        }
        let gitdir = fs::read_to_string(&dotgit).map_err(|_| unknown())?;
        let admin = Path::new(gitdir.trim().strip_prefix("gitdir: ").ok_or_else(unknown)?);
        let admin = if admin.is_absolute() {
            admin.to_owned()
        } else {
            path.join(admin)
        };
        let admin = dunce::canonicalize(admin).map_err(|_| unknown())?;
        let expected =
            dunce::canonicalize(Self::get_worktree_metadata_path(repo)?).map_err(|_| unknown())?;
        if admin.parent() != Some(expected.as_path()) {
            return Err(unknown());
        }
        let backlink = fs::read_to_string(admin.join("gitdir")).map_err(|_| unknown())?;
        if dunce::canonicalize(backlink.trim()).map_err(|_| unknown())?
            != dunce::canonicalize(&dotgit).map_err(|_| unknown())?
            || dunce::canonicalize(GitService::new().get_common_dir(path)?)
                .map_err(|_| unknown())?
                != dunce::canonicalize(GitService::new().get_common_dir(repo)?)
                    .map_err(|_| unknown())?
        {
            return Err(unknown());
        }
        Ok(true)
    }

    /// Only Git removes a verified worktree. Never fall back to recursively
    /// deleting a path after Git refuses it: it may be a user's replacement.
    fn comprehensive_worktree_cleanup(
        git_repo_path: &Path,
        worktree_path: &Path,
    ) -> Result<(), WorktreeError> {
        let owned = Self::owned_worktree_or_absent(git_repo_path, worktree_path)?;
        let git = GitService::new();
        if owned {
            git.remove_worktree(git_repo_path, worktree_path, true)?;
            match fs::symlink_metadata(worktree_path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
                Ok(_) => return Err(WorktreeError::UnownedPath(worktree_path.to_owned())),
            }
        } else {
            // Only stale registration for an absent checkout can be discarded.
            Self::force_cleanup_worktree_metadata(git_repo_path, worktree_path)?;
        }
        Ok(())
    }

    /// Async version of comprehensive cleanup to avoid blocking the main runtime
    async fn comprehensive_worktree_cleanup_async(
        git_repo_path: &Path,
        worktree_path: &Path,
    ) -> Result<(), WorktreeError> {
        let git_repo_path_owned = git_repo_path.to_path_buf();
        let worktree_path_owned = worktree_path.to_path_buf();

        // Check if the repository can be opened
        let is_openable = tokio::task::spawn_blocking({
            let git_repo_path = git_repo_path_owned.clone();
            move || GitService::new().is_repo_openable(&git_repo_path)
        })
        .await
        .map_err(|e| WorktreeError::TaskJoin(format!("{e}")))?;

        if is_openable {
            // Repository exists, perform comprehensive cleanup
            tokio::task::spawn_blocking(move || {
                Self::comprehensive_worktree_cleanup(&git_repo_path_owned, &worktree_path_owned)
            })
            .await
            .map_err(|e| WorktreeError::TaskJoin(format!("Task join error: {e}")))?
        } else {
            // Repository unavailable: preserve paths whose ownership cannot be verified
            debug!(
                "Cannot verify repository {:?}; retaining any existing path at {}",
                git_repo_path_owned,
                worktree_path_owned.display()
            );
            Self::simple_worktree_cleanup(&worktree_path_owned).await?;
            Ok(())
        }
    }

    /// Create worktree with retry logic in non-blocking manner
    async fn create_worktree_with_retry(
        git_repo_path: &Path,
        branch_name: &str,
        worktree_path: &Path,
        path_str: &str,
    ) -> Result<(), WorktreeError> {
        let git_repo_path = git_repo_path.to_path_buf();
        let branch_name = branch_name.to_string();
        let worktree_path = worktree_path.to_path_buf();
        let path_str = path_str.to_string();

        tokio::task::spawn_blocking(move || -> Result<(), WorktreeError> {
            // Prefer git CLI for worktree add to inherit sparse-checkout semantics
            let git_service = GitService::new();
            fs::create_dir(&worktree_path).map_err(|error| {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    WorktreeError::UnownedPath(worktree_path.clone())
                } else {
                    WorktreeError::Io(error)
                }
            })?;
            match git_service.add_worktree(&git_repo_path, &worktree_path, &branch_name, false) {
                Ok(()) => {
                    if !worktree_path.exists() {
                        return Err(WorktreeError::Repository(format!(
                            "Worktree creation reported success but path {path_str} does not exist"
                        )));
                    }
                    info!(
                        "Successfully created worktree {} at {} (git CLI)",
                        branch_name, path_str
                    );
                    Ok(())
                }
                Err(e) => {
                    tracing::warn!(
                        "git worktree add failed; attempting metadata cleanup and retry: {}",
                        e
                    );
                    // An incomplete add without reciprocal pointers is not
                    // proof of ownership. Preserve it for explicit recovery.
                    Self::comprehensive_worktree_cleanup(&git_repo_path, &worktree_path)?;
                    fs::create_dir(&worktree_path)?;
                    if let Err(e2) = git_service.add_worktree(
                        &git_repo_path,
                        &worktree_path,
                        &branch_name,
                        false,
                    ) {
                        return Err(WorktreeError::GitService(e2));
                    }
                    if !worktree_path.exists() {
                        return Err(WorktreeError::Repository(format!(
                            "Worktree creation reported success but path {path_str} does not exist"
                        )));
                    }
                    info!(
                        "Successfully created worktree {} at {} after metadata cleanup (git CLI)",
                        branch_name, path_str
                    );
                    Ok(())
                }
            }
        })
        .await
        .map_err(|e| WorktreeError::TaskJoin(format!("{e}")))?
    }

    /// Force cleanup worktree metadata directory
    pub(crate) fn force_cleanup_worktree_metadata(
        git_repo_path: &Path,
        worktree_path: &Path,
    ) -> Result<(), WorktreeError> {
        if let Some(worktree_name) =
            Self::find_worktree_git_internal_name(git_repo_path, worktree_path)?
        {
            let git_worktree_metadata_path =
                Self::get_worktree_metadata_path(git_repo_path)?.join(worktree_name);

            if git_worktree_metadata_path.exists() {
                debug!(
                    "Force removing git worktree metadata: {}",
                    git_worktree_metadata_path.display()
                );
                std::fs::remove_dir_all(&git_worktree_metadata_path)?;
            }
        }

        Ok(())
    }

    /// Clean up multiple worktrees
    pub async fn batch_cleanup_worktrees(data: &[WorktreeCleanup]) -> Result<(), WorktreeError> {
        for cleanup_data in data {
            tracing::debug!("Cleaning up worktree: {:?}", cleanup_data.worktree_path);

            Self::cleanup_worktree(cleanup_data).await?;
        }
        Ok(())
    }

    /// Clean up a worktree path and its git metadata (non-blocking)
    /// If git_repo_path is None, attempts to infer it from the worktree itself
    pub async fn cleanup_worktree(worktree: &WorktreeCleanup) -> Result<(), WorktreeError> {
        let path_str = worktree.worktree_path.to_string_lossy().to_string();

        // Get the same lock to ensure we don't interfere with creation
        let lock = {
            let mut locks = WORKTREE_CREATION_LOCKS.lock().unwrap();
            locks
                .entry(path_str.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };

        #[cfg(feature = "test-support")]
        if let Some(waiter) = CLEANUP_WAITERS
            .lock()
            .unwrap()
            .remove(&worktree.worktree_path)
        {
            assert!(lock.try_lock().is_err());
            let _ = waiter.send(());
        }
        let _guard = lock.lock().await;

        // Try to determine the git repo path if not provided
        let resolved_repo_path = if let Some(repo_path) = &worktree.git_repo_path {
            Some(repo_path.to_path_buf())
        } else {
            Self::infer_git_repo_path(&worktree.worktree_path).await
        };

        if let Some(repo_path) = resolved_repo_path {
            Self::comprehensive_worktree_cleanup_async(&repo_path, &worktree.worktree_path).await?;
        } else {
            // Can't determine repo path, just clean up the worktree directory
            debug!(
                "Cannot determine git repo path for {}; retaining any existing path",
                path_str
            );
            Self::simple_worktree_cleanup(&worktree.worktree_path).await?;
        }

        Ok(())
    }

    /// Try to infer the git repository path from a worktree
    async fn infer_git_repo_path(worktree_path: &Path) -> Option<PathBuf> {
        // Try using git rev-parse --git-common-dir from within the worktree
        let worktree_path_owned = worktree_path.to_path_buf();

        let git_path = tokio::task::spawn_blocking(GitCli::executable_path)
            .await
            .ok()??;

        use utils::command_ext::NoWindowExt;
        let output = tokio::process::Command::new(git_path)
            .args(["rev-parse", "--git-common-dir"])
            .current_dir(&worktree_path_owned)
            .no_window()
            .output()
            .await
            .ok()?;

        if output.status.success() {
            let git_common_dir = String::from_utf8(output.stdout).ok()?.trim().to_string();

            // git-common-dir gives us the path to the .git directory
            // We need the working directory (parent of .git)
            let git_dir_path = Path::new(&git_common_dir);
            if git_dir_path.file_name() == Some(std::ffi::OsStr::new(".git")) {
                git_dir_path.parent()?.to_str().map(PathBuf::from)
            } else {
                // In case of bare repo or unusual setup, use the git-common-dir as is
                Some(PathBuf::from(git_common_dir))
            }
        } else {
            None
        }
    }

    /// Refuse deletion when we cannot verify the main repository
    async fn simple_worktree_cleanup(worktree_path: &Path) -> Result<(), WorktreeError> {
        let worktree_path_owned = worktree_path.to_path_buf();

        // A deleted/unavailable source does not authorize filesystem deletion.
        match tokio::fs::symlink_metadata(&worktree_path_owned).await {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
            Ok(_) => Err(WorktreeError::UnownedPath(worktree_path_owned)),
        }
    }

    /// Get the base directory for vibe-kanban worktrees
    pub fn get_worktree_base_dir() -> std::path::PathBuf {
        if let Some(override_path) = WORKSPACE_DIR_OVERRIDE.get() {
            // Always use app-owned subdirectory within custom path for safety.
            // Keep managed worktrees separate from the user's existing folders.
            return override_path.join(".vibe-kanban-workspaces");
        }
        Self::get_default_worktree_base_dir()
    }

    /// Resolve the same configured destination without creating instance state.
    pub fn get_worktree_base_dir_read_only() -> std::io::Result<std::path::PathBuf> {
        if let Some(override_path) = WORKSPACE_DIR_OVERRIDE.get() {
            return Ok(override_path.join(".vibe-kanban-workspaces"));
        }
        Ok(utils::path::get_vibe_kanban_temp_dir_read_only()?.join("worktrees"))
    }

    /// Get the default base directory (ignoring any override)
    pub fn get_default_worktree_base_dir() -> std::path::PathBuf {
        utils::path::get_vibe_kanban_temp_dir().join("worktrees")
    }
}

#[tokio::test]
async fn create_worktree_when_repo_path_is_a_worktree() {
    use tempfile::TempDir;
    let td = TempDir::new().unwrap();

    let repo_path = td.path().join("repo");
    let git_service = GitService::new();
    std::fs::create_dir_all(&repo_path).unwrap();
    let fixture_git = git::GitCli::new();
    fixture_git.git(&repo_path, ["init"]).unwrap();
    fixture_git
        .git(&repo_path, ["config", "user.name", "Fixture"])
        .unwrap();
    fixture_git
        .git(
            &repo_path,
            ["config", "user.email", "fixture@example.invalid"],
        )
        .unwrap();
    git_service
        .initialize_repo_with_main_branch(&repo_path)
        .unwrap();

    let base_worktree_path = td.path().join("wt-base");
    WorktreeManager::create_worktree(
        &repo_path,
        "wt-base-branch",
        &base_worktree_path,
        "main",
        true,
    )
    .await
    .unwrap();
    assert!(base_worktree_path.join(".git").is_file());

    let child_worktree_path = td.path().join("wt-child");
    WorktreeManager::create_worktree(
        &base_worktree_path,
        "wt-child-branch",
        &child_worktree_path,
        "main",
        true,
    )
    .await
    .unwrap();
    assert!(child_worktree_path.join(".git").is_file());

    // Regression: repo_path itself is a worktree (so `.git` is a file), but metadata lookup still works.
    WorktreeManager::ensure_worktree_exists(
        &base_worktree_path,
        "wt-child-branch",
        &child_worktree_path,
    )
    .await
    .unwrap();
}

#[cfg(test)]
mod ownership_tests {
    use super::*;

    fn git(root: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    fn source(root: &Path) -> PathBuf {
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        git(&source, &["init", "-b", "main"]);
        fs::write(source.join("original.txt"), "original").unwrap();
        git(&source, &["add", "."]);
        git(
            &source,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-m",
                "fixture",
            ],
        );
        git(&source, &["branch", "trial"]);
        source
    }

    #[tokio::test]
    async fn unowned_files_directories_and_symlinks_are_never_adopted_or_deleted() {
        let temp = tempfile::tempdir().unwrap();
        let source = source(temp.path());
        let directory = temp.path().join("output");
        fs::create_dir(&directory).unwrap();
        fs::write(directory.join("user-result.txt"), "keep").unwrap();
        let file = temp.path().join("file");
        fs::write(&file, "keep file").unwrap();
        let empty = temp.path().join("empty");
        fs::create_dir(&empty).unwrap();
        let mut paths = vec![directory.clone(), file.clone(), empty];
        #[cfg(unix)]
        {
            for (name, target) in [
                ("link", directory.clone()),
                ("dangling", temp.path().join("missing")),
            ] {
                let path = temp.path().join(name);
                std::os::unix::fs::symlink(target, &path).unwrap();
                paths.push(path);
            }
        }
        for path in &paths {
            assert!(matches!(
                WorktreeManager::ensure_worktree_exists(&source, "trial", path).await,
                Err(WorktreeError::UnownedPath(_))
            ));
            assert!(
                WorktreeManager::cleanup_worktree(&WorktreeCleanup::new(
                    path.clone(),
                    Some(source.clone())
                ))
                .await
                .is_err()
            );
            assert!(fs::symlink_metadata(path).is_ok());
        }
        assert!(
            WorktreeManager::batch_cleanup_worktrees(&[WorktreeCleanup::new(
                directory.clone(),
                Some(source.clone())
            )])
            .await
            .is_err()
        );
        assert_eq!(
            fs::read_to_string(directory.join("user-result.txt")).unwrap(),
            "keep"
        );
        assert_eq!(fs::read_to_string(file).unwrap(), "keep file");
        // An unavailable source never authorizes fallback recursive deletion.
        assert!(
            WorktreeManager::cleanup_worktree(&WorktreeCleanup::new(
                directory.clone(),
                Some(temp.path().join("missing-source"))
            ))
            .await
            .is_err()
        );
        assert_eq!(
            fs::read_to_string(directory.join("user-result.txt")).unwrap(),
            "keep"
        );
    }

    #[tokio::test]
    async fn reservation_preserves_a_path_appearing_before_git_add() {
        let temp = tempfile::tempdir().unwrap();
        let source = source(temp.path());
        let path = temp.path().join("late");
        assert!(!path.exists());
        // Creation after the earlier placement/preflight check.
        fs::create_dir(&path).unwrap();
        fs::write(path.join("result.txt"), "late result").unwrap();
        assert!(matches!(
            WorktreeManager::create_worktree_with_retry(
                &source,
                "trial",
                &path,
                path.to_str().unwrap()
            )
            .await,
            Err(WorktreeError::UnownedPath(_))
        ));
        assert_eq!(
            fs::read_to_string(path.join("result.txt")).unwrap(),
            "late result"
        );
        assert!(!path.join(".git").exists());
    }

    #[tokio::test]
    async fn resume_recovery_and_cleanup_require_reciprocal_ownership() {
        let temp = tempfile::tempdir().unwrap();
        let source = source(temp.path());
        let checkout = temp.path().join("checkout");
        WorktreeManager::ensure_worktree_exists(&source, "trial", &checkout)
            .await
            .unwrap();
        fs::write(checkout.join("local.txt"), "uncommitted").unwrap();
        WorktreeManager::ensure_worktree_exists(&source, "trial", &checkout)
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(checkout.join("local.txt")).unwrap(),
            "uncommitted"
        );
        // Simulate replacement after placement/registration, only in this dummy repo.
        let saved = temp.path().join("saved");
        fs::rename(&checkout, &saved).unwrap();
        fs::create_dir(&checkout).unwrap();
        fs::write(checkout.join("user-result.txt"), "new owner").unwrap();
        assert!(
            WorktreeManager::ensure_worktree_exists(&source, "trial", &checkout)
                .await
                .is_err()
        );
        assert!(
            WorktreeManager::cleanup_worktree(&WorktreeCleanup::new(
                checkout.clone(),
                Some(source.clone())
            ))
            .await
            .is_err()
        );
        assert_eq!(
            fs::read_to_string(checkout.join("user-result.txt")).unwrap(),
            "new owner"
        );
        assert_eq!(
            fs::read_to_string(saved.join("local.txt")).unwrap(),
            "uncommitted"
        );
        fs::remove_file(checkout.join("user-result.txt")).unwrap();
        fs::remove_dir(&checkout).unwrap();
        fs::rename(saved, &checkout).unwrap();
        WorktreeManager::cleanup_worktree(&WorktreeCleanup::new(
            checkout.clone(),
            Some(source.clone()),
        ))
        .await
        .unwrap();
        assert!(!checkout.exists());
        WorktreeManager::ensure_worktree_exists(&source, "trial", &checkout)
            .await
            .unwrap();
        // Missing checkout with stale registration is recoverable without any unknown path deletion.
        fs::remove_dir_all(&checkout).unwrap();
        WorktreeManager::ensure_worktree_exists(&source, "trial", &checkout)
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(checkout.join("original.txt")).unwrap(),
            "original"
        );
        assert_eq!(
            fs::read_to_string(source.join("original.txt")).unwrap(),
            "original"
        );
        WorktreeManager::cleanup_worktree(&WorktreeCleanup::new(checkout, Some(source)))
            .await
            .unwrap();
    }
}
