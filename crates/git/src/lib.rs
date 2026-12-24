use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use chrono::{DateTime, Utc};
use git2::{BranchType, DiffOptions, Error as GitError, Reference, Remote, Repository, Sort};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use ts_rs::TS;
use utils::diff::{Diff, DiffChangeKind};

#[cfg(target_os = "linux")]
pub mod bundle;
pub mod change_history;
mod cli;
#[cfg(target_os = "linux")]
pub mod confined;
mod identity;
pub mod publication;
pub mod reference;
pub mod repository_push;
pub mod repository_read;
pub mod snapshot;
mod validation;
mod wiki_projection;
#[cfg(target_os = "linux")]
pub mod workspace_snapshot;

use cli::{ChangeType, StatusDiffEntry, StatusDiffOptions};
pub use cli::{GitCli, GitCliError, StatusEntry, WorktreeStatus};
pub use identity::GitIdentity;
pub use utils::path::ALWAYS_SKIP_DIRS;
pub use validation::is_valid_branch_prefix;

/// Statistics for a single file based on git history
#[derive(Clone, Debug)]
pub struct FileStat {
    /// Index in the commit history (0 = HEAD, 1 = parent of HEAD, ...)
    pub last_index: usize,
    /// Number of times this file was changed in recent commits
    pub commit_count: u32,
    /// Timestamp of the most recent change
    pub last_time: DateTime<Utc>,
}

#[derive(Debug, Error)]
pub enum GitServiceError {
    #[error("{0}")]
    CommitIdentity(String),
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    GitCLI(#[from] GitCliError),
    #[error(transparent)]
    IoError(#[from] std::io::Error),
    #[error("Invalid repository: {0}")]
    InvalidRepository(String),
    #[error("Branch not found: {0}")]
    BranchNotFound(String),
    #[error("Merge conflicts: {message}")]
    MergeConflicts {
        message: String,
        conflicted_files: Vec<String>,
    },
    #[error("Branches diverged: {0}")]
    BranchesDiverged(String),
    #[error("{0} has uncommitted changes: {1}")]
    WorktreeDirty(String, String),
    #[error("Rebase in progress; resolve or abort it before retrying")]
    RebaseInProgress,
}

/// Service for managing Git operations in task execution workflows
#[derive(Clone)]
pub struct GitService {}

// Max inline diff size for UI (in bytes). Files larger than this will have
// their contents omitted from the diff stream to avoid UI crashes.
const MAX_INLINE_DIFF_BYTES: usize = 2 * 1024 * 1024; // ~2MB

#[derive(Debug, Clone, Serialize, Deserialize, TS, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum ConflictOp {
    Rebase,
    Merge,
    CherryPick,
    Revert,
}

#[derive(Debug, Serialize, TS)]
pub struct GitBranch {
    pub name: String,
    pub is_current: bool,
    pub is_remote: bool,
    #[ts(type = "Date")]
    pub last_commit_date: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, TS)]
pub struct GitRemote {
    pub name: String,
    pub url: String,
}

#[derive(Debug, Clone)]
pub struct HeadInfo {
    pub branch: String,
    pub oid: String,
}

#[derive(Debug, Clone)]
pub struct Commit(git2::Oid);

impl Commit {
    pub fn new(id: git2::Oid) -> Self {
        Self(id)
    }
    pub fn as_oid(&self) -> git2::Oid {
        self.0
    }
}

impl std::fmt::Display for Commit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::str::FromStr for Commit {
    type Err = git2::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        git2::Oid::from_str(value).map(Self::new)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct WorktreeResetOptions {
    pub perform_reset: bool,
    pub force_when_dirty: bool,
    pub is_dirty: bool,
    pub log_skip_when_dirty: bool,
}

impl WorktreeResetOptions {
    pub fn new(
        perform_reset: bool,
        force_when_dirty: bool,
        is_dirty: bool,
        log_skip_when_dirty: bool,
    ) -> Self {
        Self {
            perform_reset,
            force_when_dirty,
            is_dirty,
            log_skip_when_dirty,
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct WorktreeResetOutcome {
    pub needed: bool,
    pub applied: bool,
}

impl Default for GitService {
    fn default() -> Self {
        Self::new()
    }
}

impl GitService {
    /// Create a new GitService for the given repository path
    pub fn new() -> Self {
        Self {}
    }

    pub fn is_branch_name_valid(&self, name: &str) -> bool {
        git2::Branch::name_is_valid(name).unwrap_or(false)
    }

    /// Open the repository
    pub(crate) fn open_repo(&self, repo_path: &Path) -> Result<Repository, GitServiceError> {
        Repository::open(repo_path).map_err(GitServiceError::from)
    }

    /// Returns whether a path can be opened as a git repository.
    /// Check only this directory and its ancestors, never repositories below it.
    pub fn is_inside_repository(&self, path: &Path) -> bool {
        git2::Repository::discover(path).is_ok()
    }

    pub fn is_repo_openable(&self, repo_path: &Path) -> bool {
        Repository::open(repo_path).is_ok()
    }

    /// Returns the `.git` directory (or worktree gitdir) for the given repo path.
    pub fn get_git_dir(&self, repo_path: &Path) -> Result<PathBuf, GitServiceError> {
        let repo = self.open_repo(repo_path)?;
        Ok(repo.path().to_path_buf())
    }

    /// Returns the common directory (shared `.git` dir across worktrees).
    pub fn get_common_dir(&self, repo_path: &Path) -> Result<PathBuf, GitServiceError> {
        let repo = self.open_repo(repo_path)?;
        Ok(repo.commondir().to_path_buf())
    }

    /// Checks if a named worktree is valid/registered in the repository.
    pub fn validate_worktree(
        &self,
        repo_path: &Path,
        worktree_name: &str,
    ) -> Result<bool, GitServiceError> {
        let repo = self.open_repo(repo_path)?;
        Ok(repo.find_worktree(worktree_name).is_ok())
    }

    /// Create a new local branch pointing at the tip of `base_branch_name`.
    pub fn create_branch(
        &self,
        repo_path: &Path,
        new_branch_name: &str,
        base_branch_name: &str,
    ) -> Result<(), GitServiceError> {
        let repo = self.open_repo(repo_path)?;
        let base_ref = Self::find_branch(&repo, base_branch_name)?.into_reference();
        let commit = base_ref.peel_to_commit()?;
        repo.branch(new_branch_name, &commit, false)?;
        Ok(())
    }

    fn default_remote(
        &self,
        repo: &Repository,
        repo_path: &Path,
    ) -> Result<GitRemote, GitServiceError> {
        let mut remotes = GitCli::new().list_remotes(repo_path)?;

        // Check for pushDefault config
        if let Ok(config) = repo.config()
            && let Ok(default_name) = config.get_string("remote.pushDefault")
            && let Some(idx) = remotes.iter().position(|(name, _)| name == &default_name)
        {
            let (name, url) = remotes.swap_remove(idx);
            return Ok(GitRemote { name, url });
        }

        // Fall back to first remote
        remotes
            .into_iter()
            .next()
            .map(|(name, url)| GitRemote { name, url })
            .ok_or_else(|| GitServiceError::InvalidRepository("No remotes configured".to_string()))
    }

    /// Initialize a new git repository with a main branch and initial commit
    pub fn initialize_repo_with_main_branch(
        &self,
        repo_path: &Path,
    ) -> Result<(), GitServiceError> {
        // Create directory if it doesn't exist
        if !repo_path.exists() {
            std::fs::create_dir_all(repo_path)?;
        }

        // Initialize git repository with main branch
        let repo = Repository::init_opts(
            repo_path,
            git2::RepositoryInitOptions::new()
                .initial_head("main")
                .mkdir(true),
        )?;

        // Create initial commit
        let result = self.create_initial_commit(&repo);
        if matches!(result, Err(GitServiceError::CommitIdentity(_))) {
            // Preserve the existing empty-repository retry path only for initialization.
            let path = repo.commondir().join("lvk-identity-guidance");
            if let Err(error) = std::fs::File::create_new(path)
                && error.kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(error.into());
            }
        }
        result
    }

    fn create_initial_commit(&self, repo: &Repository) -> Result<(), GitServiceError> {
        let root = repo.workdir().unwrap_or_else(|| repo.path());
        let (author, committer) = self.commit_signatures(root, false)?;
        let author = author.expect("new commits require an author");

        let tree_id = {
            let tree_builder = repo.treebuilder(None)?;
            tree_builder.write()?
        };
        let tree = repo.find_tree(tree_id)?;

        // Create initial commit on main branch
        let _commit_id = repo.commit(
            Some("refs/heads/main"),
            &author,
            &committer,
            "Initial commit",
            &tree,
            &[],
        )?;

        // Set HEAD to point to main branch
        repo.set_head("refs/heads/main")?;

        Ok(())
    }

    pub fn commit(&self, path: &Path, message: &str) -> Result<bool, GitServiceError> {
        // Use Git CLI to respect sparse-checkout semantics for staging and commit
        let git = GitCli::new();
        let has_changes = git
            .has_changes(path)
            .map_err(|e| GitServiceError::InvalidRepository(format!("git status failed: {e}")))?;
        if !has_changes {
            tracing::debug!("No changes to commit!");
            return Ok(false);
        }

        self.require_commit_identity(path, false)?;
        git.add_all(path)
            .map_err(|e| GitServiceError::InvalidRepository(format!("git add failed: {e}")))?;
        git.commit(path, message)
            .map_err(|e| GitServiceError::InvalidRepository(format!("git commit failed: {e}")))?;
        Ok(true)
    }

    /// Stage the same source set as normal automatic completion and freeze its
    /// tree before writing the durable semantic-publication intent.
    pub fn stage_source_snapshot(&self, path: &Path) -> Result<String, GitServiceError> {
        let git = GitCli::new();
        git.add_all(path)?;
        Ok(git.write_tree(path)?)
    }

    /// Commit only the previously staged snapshot, never restage a later task's
    /// changes during recovery. Callers verify the resulting parent and tree.
    pub fn commit_staged_snapshot(
        &self,
        path: &Path,
        message: &str,
        expected_head: &str,
        expected_tree: &str,
    ) -> Result<(), GitServiceError> {
        let git = GitCli::new();
        if self.get_head_info(path)?.oid != expected_head || git.write_tree(path)? != expected_tree
        {
            return Err(GitServiceError::InvalidRepository(
                "Source publication snapshot changed; no commit was made".into(),
            ));
        }
        self.require_commit_identity(path, false)?;
        git.commit(path, message)?;
        Ok(())
    }

    /// Commit an explicitly validated artifact set without sweeping other
    /// generated/untracked files into the commit. Used by Wiki maintenance.
    pub fn commit_paths(
        &self,
        path: &Path,
        message: &str,
        paths: &[String],
    ) -> Result<bool, GitServiceError> {
        if paths.is_empty() {
            return Ok(false);
        }
        if paths.iter().any(|path| {
            path.is_empty()
                || std::path::Path::new(path).is_absolute()
                || path.split('/').any(|part| part == "..")
        }) {
            return Err(GitServiceError::InvalidRepository(
                "Invalid commit path".into(),
            ));
        }
        self.require_commit_identity(path, false)?;
        for args in [
            vec!["add", "--"],
            vec!["commit", "--only", "-m", message, "--"],
        ] {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(path)
                .args(args)
                .args(paths)
                .output()
                .map_err(|error| GitServiceError::InvalidRepository(error.to_string()))?;
            if !output.status.success() {
                return Err(GitServiceError::InvalidRepository(
                    String::from_utf8_lossy(&output.stderr).into_owned(),
                ));
            }
        }
        Ok(true)
    }

    /// Get worktree diffs against a base commit
    pub fn get_diffs(
        &self,
        worktree_path: &Path,
        base_commit: &Commit,
        path_filter: Option<&[&str]>,
    ) -> Result<Vec<Diff>, GitServiceError> {
        Ok(self
            .get_diffs_with_binary_flags(worktree_path, base_commit, path_filter)?
            .into_iter()
            .map(|(diff, _)| diff)
            .collect())
    }

    /// Diff entries with an explicit binary classification for text-only totals.
    /// Missing counts alone do not imply binary: text may be unreadable or omitted.
    pub fn get_diffs_with_binary_flags(
        &self,
        worktree_path: &Path,
        base_commit: &Commit,
        path_filter: Option<&[&str]>,
    ) -> Result<Vec<(Diff, bool)>, GitServiceError> {
        let mut diffs = Vec::new();
        self.visit_diffs_with_binary_flags(
            worktree_path,
            base_commit,
            path_filter,
            |diff, binary| {
                diffs.push((diff, binary));
            },
        )?;
        Ok(diffs)
    }

    /// Visit one file at a time so callers that only need counts can drop its contents immediately.
    pub fn visit_diffs_with_binary_flags(
        &self,
        worktree_path: &Path,
        base_commit: &Commit,
        path_filter: Option<&[&str]>,
        mut visit: impl FnMut(Diff, bool),
    ) -> Result<(), GitServiceError> {
        // Use Git CLI to compute diff vs base to avoid sparse false deletions
        let repo = Repository::open(worktree_path)?;
        let base_tree = repo
            .find_commit(base_commit.as_oid())?
            .tree()
            .map_err(|e| {
                GitServiceError::InvalidRepository(format!("Failed to find base commit tree: {e}"))
            })?;

        let git = GitCli::new();
        let cli_opts = StatusDiffOptions {
            path_filter: path_filter.map(|fs| fs.iter().map(|s| s.to_string()).collect()),
        };
        let entries = git
            .diff_status(worktree_path, base_commit, cli_opts)
            .map_err(|e| GitServiceError::InvalidRepository(format!("git diff failed: {e}")))?;
        for entry in entries {
            let diff = Self::status_entry_to_diff(&repo, &base_tree, entry);
            let binary = (diff.additions.is_none() || diff.deletions.is_none())
                && Self::diff_is_binary(&repo, &base_tree, &diff);
            visit(diff, binary);
        }
        Ok(())
    }

    fn diff_is_binary(repo: &Repository, base_tree: &git2::Tree, diff: &Diff) -> bool {
        use std::io::Read;

        let old_binary = diff.old_path.as_ref().is_some_and(|path| {
            base_tree
                .get_path(Path::new(path))
                .ok()
                .and_then(|entry| repo.find_blob(entry.id()).ok())
                .is_some_and(|blob| blob.is_binary())
        });
        let new_binary = diff.new_path.as_ref().is_some_and(|path| {
            let Some(workdir) = repo.workdir() else {
                return false;
            };
            // Match Git's binary probe without loading large omitted text files.
            let Ok(file) = std::fs::File::open(workdir.join(path)) else {
                return false;
            };
            let mut prefix = Vec::new();
            file.take(8000).read_to_end(&mut prefix).is_ok() && prefix.contains(&0)
        });
        old_binary || new_binary
    }

    /// Read committed branch differences without checking out a worktree.
    pub fn get_branch_diffs(
        &self,
        repo_path: &Path,
        base_commit: &Commit,
        branch: &str,
    ) -> Result<Vec<Diff>, GitServiceError> {
        let repo = Repository::open(repo_path)?;
        let base = repo.find_commit(base_commit.as_oid())?.tree()?;
        let head = repo
            .find_branch(branch, git2::BranchType::Local)?
            .get()
            .peel_to_tree()?;
        Ok(Self::tree_diffs(&repo, base, Some(head), false)?
            .into_iter()
            .map(|(diff, _)| diff)
            .collect())
    }

    /// Compare the public subtree directly to its development base.
    pub fn snapshot_diffs(
        &self,
        repo_path: &Path,
        base_commit: &Commit,
        store: &Path,
        placement: &str,
    ) -> Result<Vec<(Diff, bool)>, GitServiceError> {
        let snapshot = Repository::open_bare(store)?;
        let published = snapshot
            .find_reference("refs/lvk/published")?
            .peel_to_tree()?;
        let head = published
            .get_name(placement)
            .map(|entry| snapshot.find_tree(entry.id()))
            .transpose()?;
        // The alternate is in-memory for this reader only. Never import
        // Snapshot objects into the development repository (or vice versa).
        let development = Repository::open(repo_path)?;
        let objects = development.commondir().join("objects");
        snapshot
            .odb()?
            .add_disk_alternate(objects.to_str().ok_or_else(|| {
                GitServiceError::InvalidRepository("Invalid objects directory".into())
            })?)?;
        let base = snapshot.find_commit(base_commit.as_oid())?.tree()?;
        Self::tree_diffs(&snapshot, base, head, true)
    }

    fn tree_diffs(
        repo: &Repository,
        base: git2::Tree<'_>,
        head: Option<git2::Tree<'_>>,
        snapshot: bool,
    ) -> Result<Vec<(Diff, bool)>, GitServiceError> {
        let mut delta = repo.diff_tree_to_tree(Some(&base), head.as_ref(), None)?;
        if snapshot {
            delta.find_similar(Some(git2::DiffFindOptions::new().renames(true)))?;
        }
        let mut result = Vec::new();
        for (index, entry) in delta.deltas().enumerate() {
            let added = entry.status() == git2::Delta::Added;
            let deleted = entry.status() == git2::Delta::Deleted;
            let old_path = (!added)
                .then(|| {
                    entry
                        .old_file()
                        .path()
                        .map(|p| p.to_string_lossy().into_owned())
                })
                .flatten();
            let new_path = (!deleted)
                .then(|| {
                    entry
                        .new_file()
                        .path()
                        .map(|p| p.to_string_lossy().into_owned())
                })
                .flatten();
            let old_blob = (!added)
                .then(|| repo.find_blob(entry.old_file().id()).ok())
                .flatten();
            let new_blob = (!deleted)
                .then(|| repo.find_blob(entry.new_file().id()).ok())
                .flatten();
            let blobs = || old_blob.iter().chain(new_blob.iter());
            let binary = blobs().any(|blob| blob.is_binary());
            let content_omitted = binary || blobs().any(|blob| blob.size() > MAX_INLINE_DIFF_BYTES);
            let old_content = if content_omitted {
                None
            } else {
                old_blob.as_ref().and_then(Self::blob_to_string)
            };
            let new_content = if content_omitted {
                None
            } else {
                new_blob.as_ref().and_then(Self::blob_to_string)
            };
            let counts = match (binary, old_content.as_deref(), new_content.as_deref()) {
                (true, _, _) => Some((0, 0)),
                // Count the exact bytes even for omitted content or a change
                // only to the final newline. Local archived diffs are unchanged.
                _ if snapshot => {
                    let (_, added, deleted) = git2::Patch::from_diff(&delta, index)?
                        .map(|patch| patch.line_stats())
                        .transpose()?
                        .unwrap_or_default();
                    Some((added, deleted))
                }
                (_, Some(old), Some(new)) => Some(compute_line_change_counts(old, new)),
                (_, None, Some(new)) if added => Some((new.lines().count(), 0)),
                (_, Some(old), None) if deleted => Some((0, old.lines().count())),
                _ => None,
            };
            result.push((
                Diff {
                    change: if added {
                        DiffChangeKind::Added
                    } else if deleted {
                        DiffChangeKind::Deleted
                    } else if entry.status() == git2::Delta::Renamed {
                        DiffChangeKind::Renamed
                    } else if snapshot && entry.old_file().id() == entry.new_file().id() {
                        DiffChangeKind::PermissionChange
                    } else {
                        DiffChangeKind::Modified
                    },
                    old_path,
                    new_path,
                    old_content,
                    new_content,
                    content_omitted,
                    additions: counts.map(|c| c.0),
                    deletions: counts.map(|c| c.1),
                    repo_id: None,
                },
                binary,
            ));
        }
        Ok(result)
    }

    /// Returns file paths that differ from base commit, without loading content.
    /// Much cheaper than `get_diffs` — skips content loading (`status_entry_to_diff`),
    /// only runs git name-status commands to get the file list.
    pub fn get_diff_file_paths(
        &self,
        worktree_path: &Path,
        base_commit: &Commit,
    ) -> Result<HashSet<String>, GitServiceError> {
        let git = GitCli::new();
        let entries = git
            .diff_status(
                worktree_path,
                base_commit,
                cli::StatusDiffOptions { path_filter: None },
            )
            .map_err(|e| GitServiceError::InvalidRepository(format!("git diff failed: {e}")))?;
        // A rename changes both paths. Safety consumers (including Wiki-only
        // publication) must not overlook a source deletion merely because the
        // destination is inside their allowed artifact directory.
        Ok(entries
            .into_iter()
            .flat_map(|entry| std::iter::once(entry.path).chain(entry.old_path))
            .collect())
    }

    /// Return a raw binary-safe patch for all worktree changes against a base commit.
    pub fn get_diff_patch(
        &self,
        worktree_path: &Path,
        base_commit: &Commit,
    ) -> Result<Vec<u8>, GitServiceError> {
        GitCli::new()
            .diff_patch(worktree_path, base_commit)
            .map_err(|e| GitServiceError::InvalidRepository(format!("git diff failed: {e}")))
    }

    /// Apply a raw patch to a worktree without staging the result.
    pub fn apply_patch(&self, worktree_path: &Path, patch: &[u8]) -> Result<(), GitServiceError> {
        GitCli::new()
            .apply_patch(worktree_path, patch)
            .map_err(|e| GitServiceError::InvalidRepository(format!("git apply failed: {e}")))
    }

    /// Extract file path from a Diff (for indexing and ConversationPatch)
    pub fn diff_path(diff: &Diff) -> String {
        diff.new_path
            .clone()
            .or_else(|| diff.old_path.clone())
            .unwrap_or_default()
    }

    /// Helper function to convert blob to string content
    fn blob_to_string(blob: &git2::Blob) -> Option<String> {
        if blob.is_binary() {
            None // Skip binary files
        } else {
            std::str::from_utf8(blob.content())
                .ok()
                .map(|s| s.to_string())
        }
    }

    /// Helper function to read file content from filesystem with safety guards
    fn read_file_to_string(repo: &Repository, rel_path: &Path) -> Option<String> {
        let workdir = repo.workdir()?;
        let abs_path = workdir.join(rel_path);

        // Read file from filesystem
        let bytes = match std::fs::read(&abs_path) {
            Ok(bytes) => bytes,
            Err(e) => {
                tracing::debug!("Failed to read file from filesystem: {:?}: {}", abs_path, e);
                return None;
            }
        };

        // Size guard - skip files larger than UI inline threshold
        if bytes.len() > MAX_INLINE_DIFF_BYTES {
            tracing::debug!(
                "Skipping large file ({}KB): {:?}",
                bytes.len() / 1024,
                abs_path
            );
            return None;
        }

        // Binary guard - skip files containing null bytes
        if bytes.contains(&0) {
            tracing::debug!("Skipping binary file: {:?}", abs_path);
            return None;
        }

        // UTF-8 validation
        match String::from_utf8(bytes) {
            Ok(content) => Some(content),
            Err(e) => {
                tracing::debug!("File is not valid UTF-8: {:?}: {}", abs_path, e);
                None
            }
        }
    }

    /// Create Diff entries from git_cli::StatusDiffEntry
    /// New Diff format is flattened with change kind, paths, and optional contents.
    fn status_entry_to_diff(repo: &Repository, base_tree: &git2::Tree, e: StatusDiffEntry) -> Diff {
        // Map ChangeType to DiffChangeKind
        let mut change = match e.change {
            ChangeType::Added => DiffChangeKind::Added,
            ChangeType::Deleted => DiffChangeKind::Deleted,
            ChangeType::Modified => DiffChangeKind::Modified,
            ChangeType::Renamed => DiffChangeKind::Renamed,
            ChangeType::Copied => DiffChangeKind::Copied,
            // Treat type changes and unmerged as modified for now
            ChangeType::TypeChanged | ChangeType::Unmerged => DiffChangeKind::Modified,
            ChangeType::Unknown(_) => DiffChangeKind::Modified,
        };

        // Determine old/new paths based on change
        let (old_path_opt, new_path_opt): (Option<String>, Option<String>) = match e.change {
            ChangeType::Added => (None, Some(e.path.clone())),
            ChangeType::Deleted => (Some(e.old_path.unwrap_or(e.path.clone())), None),
            ChangeType::Modified | ChangeType::TypeChanged | ChangeType::Unmerged => (
                Some(e.old_path.unwrap_or(e.path.clone())),
                Some(e.path.clone()),
            ),
            ChangeType::Renamed | ChangeType::Copied => (e.old_path.clone(), Some(e.path.clone())),
            ChangeType::Unknown(_) => (e.old_path.clone(), Some(e.path.clone())),
        };

        // Decide if we should omit content by size (either side)
        let mut content_omitted = false;
        // Old side (from base tree)
        if let Some(ref oldp) = old_path_opt {
            let rel = std::path::Path::new(oldp);
            if let Ok(entry) = base_tree.get_path(rel)
                && entry.kind() == Some(git2::ObjectType::Blob)
                && let Ok(blob) = repo.find_blob(entry.id())
                && !blob.is_binary()
                && blob.size() > MAX_INLINE_DIFF_BYTES
            {
                content_omitted = true;
            }
        }
        // New side (from filesystem)
        if let Some(ref newp) = new_path_opt
            && let Some(workdir) = repo.workdir()
        {
            let abs = workdir.join(newp);
            if let Ok(md) = std::fs::metadata(&abs)
                && (md.len() as usize) > MAX_INLINE_DIFF_BYTES
            {
                content_omitted = true;
            }
        }

        // Load contents only if not omitted
        let (old_content, new_content) = if content_omitted {
            (None, None)
        } else {
            // Load old content from base tree if possible
            let old_content = if let Some(ref oldp) = old_path_opt {
                let rel = std::path::Path::new(oldp);
                match base_tree.get_path(rel) {
                    Ok(entry) if entry.kind() == Some(git2::ObjectType::Blob) => repo
                        .find_blob(entry.id())
                        .ok()
                        .and_then(|b| Self::blob_to_string(&b)),
                    _ => None,
                }
            } else {
                None
            };

            // Load new content from filesystem (worktree) when available
            let new_content = if let Some(ref newp) = new_path_opt {
                let rel = std::path::Path::new(newp);
                Self::read_file_to_string(repo, rel)
            } else {
                None
            };
            (old_content, new_content)
        };

        // If reported as Modified but content is identical, treat as a permission-only change
        if matches!(change, DiffChangeKind::Modified)
            && old_content.is_some()
            && new_content.is_some()
            && old_content == new_content
        {
            change = DiffChangeKind::PermissionChange;
        }

        // An absent side is only a zero-length input for a real add/delete.
        // Binary, unreadable or omitted content must not look like an add/delete.
        let (additions, deletions) = match (&old_content, &new_content) {
            (Some(old), Some(new)) => {
                let (adds, dels) = compute_line_change_counts(old, new);
                (Some(adds), Some(dels))
            }
            (Some(old), None) if matches!(change, DiffChangeKind::Deleted) => {
                (Some(0), Some(old.lines().count()))
            }
            (None, Some(new)) if matches!(change, DiffChangeKind::Added) => {
                (Some(new.lines().count()), Some(0))
            }
            _ => (None, None),
        };

        Diff {
            change,
            old_path: old_path_opt,
            new_path: new_path_opt,
            old_content,
            new_content,
            content_omitted,
            additions,
            deletions,
            repo_id: None,
        }
    }

    /// Find where a branch is currently checked out
    pub fn find_checkout_path_for_branch(
        &self,
        repo_path: &Path,
        branch_name: &str,
    ) -> Result<Option<std::path::PathBuf>, GitServiceError> {
        let git_cli = GitCli::new();
        let worktrees = git_cli.list_worktrees(repo_path).map_err(|e| {
            GitServiceError::InvalidRepository(format!("git worktree list failed: {e}"))
        })?;

        for worktree in worktrees {
            if let Some(ref branch) = worktree.branch
                && branch == branch_name
            {
                return Ok(Some(std::path::PathBuf::from(worktree.path)));
            }
        }
        Ok(None)
    }

    /// Merge changes from a task branch into the base branch.
    pub fn merge_changes(
        &self,
        base_worktree_path: &Path,
        task_worktree_path: &Path,
        task_branch_name: &str,
        base_branch_name: &str,
        commit_message: &str,
    ) -> Result<String, GitServiceError> {
        // Manual merge and Wiki publication participate in the same short
        // storage-scoped guard as exact-R Integration, even with Memory disabled.
        let guard = self.try_publication_guard(base_worktree_path)?;
        self.merge_changes_guarded(
            &guard,
            task_worktree_path,
            task_branch_name,
            base_branch_name,
            commit_message,
        )
    }

    /// Publish using the same guard held while preparing the candidate.
    pub fn merge_changes_guarded(
        &self,
        guard: &publication::GitPublicationGuard,
        task_worktree_path: &Path,
        task_branch_name: &str,
        base_branch_name: &str,
        commit_message: &str,
    ) -> Result<String, GitServiceError> {
        let base_worktree_path = &guard.root;
        // Open the repositories
        let task_repo = self.open_repo(task_worktree_path)?;
        let base_repo = self.open_repo(base_worktree_path)?;

        // Check if base branch is ahead of task branch - this indicates the base has moved
        // ahead since the task was created, which should block the merge
        let (_, task_behind) =
            self.get_branch_status(base_worktree_path, task_branch_name, base_branch_name)?;

        if task_behind > 0 {
            return Err(GitServiceError::BranchesDiverged(format!(
                "Cannot merge: base branch '{base_branch_name}' is {task_behind} commits ahead of task branch '{task_branch_name}'. The base branch has moved forward since the task was created.",
            )));
        }

        // Check where base branch is checked out (if anywhere)
        match self.find_checkout_path_for_branch(base_worktree_path, base_branch_name)? {
            Some(base_checkout_path) => {
                // base branch is checked out somewhere - use CLI merge
                let git_cli = GitCli::new();

                // Safety check: base branch has no staged changes
                if git_cli
                    .has_staged_changes(&base_checkout_path)
                    .map_err(|e| {
                        GitServiceError::InvalidRepository(format!("git diff --cached failed: {e}"))
                    })?
                {
                    return Err(GitServiceError::WorktreeDirty(
                        base_branch_name.to_string(),
                        "staged changes present".to_string(),
                    ));
                }

                // Use CLI merge in base context
                self.require_commit_identity(&base_checkout_path, false)?;
                let sha = git_cli
                    .merge_squash_commit(
                        &base_checkout_path,
                        base_branch_name,
                        task_branch_name,
                        commit_message,
                    )
                    .map_err(|e| {
                        GitServiceError::InvalidRepository(format!("CLI merge failed: {e}"))
                    })?;

                // Update task branch ref for continuity
                let task_refname = format!("refs/heads/{task_branch_name}");
                git_cli
                    .update_ref(base_worktree_path, &task_refname, &sha)
                    .map_err(|e| {
                        GitServiceError::InvalidRepository(format!("git update-ref failed: {e}"))
                    })?;

                Ok(sha)
            }
            None => {
                // base branch not checked out anywhere - use libgit2 pure ref operations
                let task_branch = Self::find_branch(&task_repo, task_branch_name)?;
                let base_branch = Self::find_branch(&task_repo, base_branch_name)?;

                // Resolve commits
                let base_commit = base_branch.get().peel_to_commit()?;
                let task_commit = task_branch.get().peel_to_commit()?;

                // Create the squash commit in-memory (no checkout) and update the base branch ref
                let (author, committer) = self.commit_signatures(task_worktree_path, false)?;
                let author = author.expect("new commits require an author");
                let squash_commit_id = self.perform_squash_merge(
                    &task_repo,
                    &base_commit,
                    &task_commit,
                    (&author, &committer),
                    commit_message,
                    base_branch_name,
                )?;

                // Update the task branch to the new squash commit so follow-up
                // work can continue from the merged state without conflicts.
                let task_refname = format!("refs/heads/{task_branch_name}");
                base_repo.reference(
                    &task_refname,
                    squash_commit_id,
                    true,
                    "Reset task branch after squash merge",
                )?;

                Ok(squash_commit_id.to_string())
            }
        }
    }
    fn get_branch_status_inner(
        &self,
        repo: &Repository,
        branch_ref: &Reference,
        base_branch_ref: &Reference,
    ) -> Result<(usize, usize), GitServiceError> {
        let (a, b) = repo.graph_ahead_behind(
            branch_ref.target().ok_or(GitServiceError::BranchNotFound(
                "Branch not found".to_string(),
            ))?,
            base_branch_ref
                .target()
                .ok_or(GitServiceError::BranchNotFound(
                    "Branch not found".to_string(),
                ))?,
        )?;
        Ok((a, b))
    }

    pub fn get_branch_status(
        &self,
        repo_path: &Path,
        branch_name: &str,
        base_branch_name: &str,
    ) -> Result<(usize, usize), GitServiceError> {
        let repo = Repository::open(repo_path)?;
        let branch = Self::find_branch(&repo, branch_name)?;
        let base_branch = Self::find_branch(&repo, base_branch_name)?;
        self.get_branch_status_inner(
            &repo,
            &branch.into_reference(),
            &base_branch.into_reference(),
        )
    }

    pub fn get_base_commit(
        &self,
        repo_path: &Path,
        branch_name: &str,
        base_branch_name: &str,
    ) -> Result<Commit, GitServiceError> {
        let repo = Repository::open(repo_path)?;
        let branch = Self::find_branch(&repo, branch_name)?;
        let base_branch = Self::find_branch(&repo, base_branch_name)?;
        // Find the common ancestor (merge base)
        let oid = repo
            .merge_base(
                branch.get().peel_to_commit()?.id(),
                base_branch.get().peel_to_commit()?.id(),
            )
            .map_err(GitServiceError::from)?;
        Ok(Commit::new(oid))
    }

    pub fn get_upstream_status(
        &self,
        repo_path: &Path,
        branch_name: &str,
    ) -> Result<(usize, usize), GitServiceError> {
        let repo = self.open_repo(repo_path)?;
        let branch = repo.find_branch(branch_name, BranchType::Local)?;
        self.get_branch_status_inner(&repo, branch.get(), branch.upstream()?.get())
    }

    /// Refresh only the remote-tracking refs that this panel displays.
    pub fn refresh_branch_status_refs(
        &self,
        repo_path: &Path,
        branch_name: &str,
        target_branch: &str,
        show_upstream: bool,
    ) -> Result<(), GitServiceError> {
        let repo = self.open_repo(repo_path)?;
        let mut refs = std::collections::BTreeSet::new();
        if let Some(target) = Self::status_remote_target(&repo, target_branch)? {
            refs.insert(target);
        }
        if show_upstream {
            let local = repo.find_branch(branch_name, BranchType::Local)?;
            if let Some(name) = local.get().name()
                && let Ok(upstream) = repo.branch_upstream_name(name)
                && let Some(upstream) = upstream.as_str()
                && upstream.starts_with("refs/remotes/")
            {
                refs.insert(upstream.to_owned());
            }
        }

        for dest in refs {
            let remote_name = repo.branch_remote_name(&dest)?;
            let remote = repo.find_remote(remote_name.as_str().ok_or_else(|| {
                GitServiceError::InvalidRepository("Invalid remote name".into())
            })?)?;
            let source = remote
                .refspecs()
                .find(|spec| spec.direction() == git2::Direction::Fetch && spec.dst_matches(&dest))
                .ok_or_else(|| {
                    GitServiceError::InvalidRepository("Missing fetch refspec for target".into())
                })?
                .rtransform(&dest)?;
            let source = source
                .as_str()
                .filter(|name| name.starts_with("refs/heads/"))
                .ok_or_else(|| {
                    GitServiceError::InvalidRepository("Invalid remote branch name".into())
                })?;
            self.fetch_from_remote(&repo, &remote, &format!("+{source}:{dest}"), true)?;
        }
        Ok(())
    }

    /// Infer a remote-tracking target from its configured mapping even when no
    /// local copy of that ref is available yet.
    pub fn status_target_is_remote(
        &self,
        repo: &Path,
        target: &str,
    ) -> Result<bool, GitServiceError> {
        Ok(Self::status_remote_target(&self.open_repo(repo)?, target)?.is_some())
    }

    fn status_remote_target(
        repo: &Repository,
        target: &str,
    ) -> Result<Option<String>, GitServiceError> {
        if repo.find_branch(target, BranchType::Local).is_ok() {
            return Ok(None);
        }
        if let Ok(branch) = repo.find_branch(target, BranchType::Remote) {
            let reference = branch.get().resolve()?;
            return Ok(reference.name().map(str::to_owned));
        }
        let reference = format!("refs/remotes/{target}");
        Ok((git2::Reference::is_valid_name(&reference)
            && repo.branch_remote_name(&reference).is_ok())
        .then_some(reference))
    }

    /// Read operation markers and index conflicts in a linked worktree.
    pub fn worktree_operation(
        &self,
        worktree: &Path,
    ) -> Result<(Option<ConflictOp>, Vec<String>), GitServiceError> {
        use git2::RepositoryState;
        let repo = self.open_repo(worktree)?;
        let op = match repo.state() {
            RepositoryState::Rebase
            | RepositoryState::RebaseInteractive
            | RepositoryState::RebaseMerge
            | RepositoryState::ApplyMailbox
            | RepositoryState::ApplyMailboxOrRebase => Some(ConflictOp::Rebase),
            RepositoryState::Merge => Some(ConflictOp::Merge),
            RepositoryState::CherryPick | RepositoryState::CherryPickSequence => {
                Some(ConflictOp::CherryPick)
            }
            RepositoryState::Revert | RepositoryState::RevertSequence => Some(ConflictOp::Revert),
            _ => None,
        };
        let mut paths = std::collections::BTreeSet::new();
        for conflict in repo.index()?.conflicts()? {
            let conflict = conflict?;
            for entry in [conflict.ancestor, conflict.our, conflict.their]
                .into_iter()
                .flatten()
            {
                paths.insert(String::from_utf8_lossy(&entry.path).into_owned());
            }
        }
        Ok((op, paths.into_iter().collect()))
    }

    pub fn is_worktree_clean(&self, worktree_path: &Path) -> Result<bool, GitServiceError> {
        let repo = self.open_repo(worktree_path)?;
        match self.check_worktree_clean(&repo) {
            Ok(()) => Ok(true),
            Err(GitServiceError::WorktreeDirty(_, _)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Check if the worktree is clean (no uncommitted changes to tracked files)
    fn check_worktree_clean(&self, repo: &Repository) -> Result<(), GitServiceError> {
        let mut status_options = git2::StatusOptions::new();
        status_options
            .include_untracked(false) // Don't include untracked files
            .include_ignored(false); // Don't include ignored files

        let statuses = repo.statuses(Some(&mut status_options))?;

        if !statuses.is_empty() {
            let mut dirty_files = Vec::new();
            for entry in statuses.iter() {
                let status = entry.status();
                // Only consider files that are actually tracked and modified
                if status.intersects(
                    git2::Status::INDEX_MODIFIED
                        | git2::Status::INDEX_NEW
                        | git2::Status::INDEX_DELETED
                        | git2::Status::INDEX_RENAMED
                        | git2::Status::INDEX_TYPECHANGE
                        | git2::Status::WT_MODIFIED
                        | git2::Status::WT_DELETED
                        | git2::Status::WT_RENAMED
                        | git2::Status::WT_TYPECHANGE,
                ) && let Some(path) = entry.path()
                {
                    dirty_files.push(path.to_string());
                }
            }

            if !dirty_files.is_empty() {
                let branch_name = repo
                    .head()
                    .ok()
                    .and_then(|h| h.shorthand().map(|s| s.to_string()))
                    .unwrap_or_else(|| "unknown branch".to_string());
                return Err(GitServiceError::WorktreeDirty(
                    branch_name,
                    dirty_files.join(", "),
                ));
            }
        }

        Ok(())
    }

    /// Get the HEAD commit OID for a repo/worktree. Returns None if HEAD is unborn.
    pub fn get_head_commit(&self, repo_path: &Path) -> Option<Commit> {
        let repo = self.open_repo(repo_path).ok()?;
        let head = repo.head().ok()?;
        head.target().map(Commit::new)
    }

    /// Get current HEAD information including branch name and commit OID
    pub fn get_head_info(&self, repo_path: &Path) -> Result<HeadInfo, GitServiceError> {
        let repo = self.open_repo(repo_path)?;
        let head = repo.head()?;

        let branch = if let Some(branch_name) = head.shorthand() {
            branch_name.to_string()
        } else {
            "HEAD".to_string()
        };

        let oid = if let Some(target_oid) = head.target() {
            target_oid.to_string()
        } else {
            // Handle case where HEAD exists but has no target (empty repo)
            return Err(GitServiceError::InvalidRepository(
                "Repository HEAD has no target commit".to_string(),
            ));
        };

        Ok(HeadInfo { branch, oid })
    }

    pub fn get_current_branch(&self, repo_path: &Path) -> Result<String, GitServiceError> {
        Ok(self.get_head_info(repo_path)?.branch)
    }

    /// Get the commit OID (as hex string) for a given branch without modifying HEAD
    pub fn get_branch_oid(
        &self,
        repo_path: &Path,
        branch_name: &str,
    ) -> Result<String, GitServiceError> {
        let repo = self.open_repo(repo_path)?;
        let branch = Self::find_branch(&repo, branch_name)?;
        let oid = branch.get().peel_to_commit()?.id().to_string();
        Ok(oid)
    }

    pub fn is_ancestor(
        &self,
        repo_path: &Path,
        ancestor: &str,
        descendant: &str,
    ) -> Result<bool, GitServiceError> {
        let repo = self.open_repo(repo_path)?;
        let ancestor = repo.revparse_single(ancestor)?.peel_to_commit()?.id();
        let descendant = repo.revparse_single(descendant)?.peel_to_commit()?.id();
        Ok(ancestor == descendant || repo.graph_descendant_of(descendant, ancestor)?)
    }

    pub fn get_fork_point(
        &self,
        worktree_path: &Path,
        target_branch: &str,
        task_branch: &str,
    ) -> Result<String, GitServiceError> {
        let git = GitCli::new();
        Ok(git.merge_base(worktree_path, target_branch, task_branch)?)
    }

    /// Return the full worktree status including all entries
    pub fn get_worktree_status(
        &self,
        worktree_path: &Path,
    ) -> Result<WorktreeStatus, GitServiceError> {
        let cli = GitCli::new();
        cli.get_worktree_status(worktree_path)
            .map_err(|e| GitServiceError::InvalidRepository(format!("git status failed: {e}")))
    }

    /// Return (uncommitted_tracked_changes, untracked_files) counts in worktree
    pub fn get_worktree_change_counts(
        &self,
        worktree_path: &Path,
    ) -> Result<(usize, usize), GitServiceError> {
        let st = self.get_worktree_status(worktree_path)?;
        Ok((st.uncommitted_tracked, st.untracked))
    }

    /// Evaluate whether any action is needed to reset to `target_commit_oid` and
    /// optionally perform the actions.
    pub fn reconcile_worktree_to_commit(
        &self,
        worktree_path: &Path,
        target_commit_oid: &str,
        options: WorktreeResetOptions,
    ) -> WorktreeResetOutcome {
        let WorktreeResetOptions {
            perform_reset,
            force_when_dirty,
            is_dirty,
            log_skip_when_dirty,
        } = options;

        let head_oid = self.get_head_info(worktree_path).ok().map(|h| h.oid);
        let mut outcome = WorktreeResetOutcome::default();

        if head_oid.as_deref() != Some(target_commit_oid) || is_dirty {
            outcome.needed = true;

            if perform_reset {
                if is_dirty && !force_when_dirty {
                    if log_skip_when_dirty {
                        tracing::warn!("Worktree dirty; skipping reset as not forced");
                    }
                } else if let Err(e) = self.reset_worktree_to_commit(
                    worktree_path,
                    target_commit_oid,
                    force_when_dirty,
                ) {
                    tracing::error!("Failed to reset worktree: {}", e);
                } else {
                    outcome.applied = true;
                }
            }
        }

        outcome
    }

    /// Reset the given worktree to the specified commit SHA.
    /// If `force` is false and the worktree is dirty, returns WorktreeDirty error.
    pub fn reset_worktree_to_commit(
        &self,
        worktree_path: &Path,
        commit_sha: &str,
        force: bool,
    ) -> Result<(), GitServiceError> {
        let repo = self.open_repo(worktree_path)?;
        if !force {
            // Avoid clobbering uncommitted changes unless explicitly forced
            self.check_worktree_clean(&repo)?;
        }
        let cli = GitCli::new();
        cli.git(worktree_path, ["reset", "--hard", commit_sha])
            .map_err(|e| {
                GitServiceError::InvalidRepository(format!("git reset --hard failed: {e}"))
            })?;
        if force {
            cli.git(worktree_path, ["clean", "-fd"]).map_err(|e| {
                GitServiceError::InvalidRepository(format!("git clean -fd failed: {e}"))
            })?;
        }
        // Reapply sparse-checkout if configured (non-fatal)
        let _ = cli.git(worktree_path, ["sparse-checkout", "reapply"]);
        Ok(())
    }

    /// Add a worktree for a branch, optionally creating the branch
    pub fn add_worktree(
        &self,
        repo_path: &Path,
        worktree_path: &Path,
        branch: &str,
        create_branch: bool,
    ) -> Result<(), GitServiceError> {
        let git = GitCli::new();
        git.worktree_add(repo_path, worktree_path, branch, create_branch)
            .map_err(|e| GitServiceError::InvalidRepository(e.to_string()))?;
        Ok(())
    }

    /// Remove a worktree
    pub fn remove_worktree(
        &self,
        repo_path: &Path,
        worktree_path: &Path,
        force: bool,
    ) -> Result<(), GitServiceError> {
        let git = GitCli::new();
        git.worktree_remove(repo_path, worktree_path, force)
            .map_err(|e| GitServiceError::InvalidRepository(e.to_string()))?;
        Ok(())
    }

    pub fn prune_worktrees(&self, repo_path: &Path) -> Result<(), GitServiceError> {
        let git = GitCli::new();
        git.worktree_prune(repo_path)
            .map_err(|e| GitServiceError::InvalidRepository(e.to_string()))?;
        Ok(())
    }

    pub fn delete_branch(
        &self,
        repo_path: &Path,
        branch_name: &str,
    ) -> Result<(), GitServiceError> {
        let git = GitCli::new();
        git.delete_branch(repo_path, branch_name)
            .map_err(|e| GitServiceError::InvalidRepository(e.to_string()))?;
        Ok(())
    }

    pub fn get_all_branches(&self, repo_path: &Path) -> Result<Vec<GitBranch>, GitServiceError> {
        let repo = Repository::open(repo_path)?;
        let current_branch = self.get_current_branch(repo_path).unwrap_or_default();
        let mut branches = Vec::new();

        // Helper function to get last commit date for a branch
        let get_last_commit_date = |branch: &git2::Branch| -> Result<DateTime<Utc>, git2::Error> {
            if let Some(target) = branch.get().target()
                && let Ok(commit) = repo.find_commit(target)
            {
                let timestamp = commit.time().seconds();
                return Ok(DateTime::from_timestamp(timestamp, 0).unwrap_or_else(Utc::now));
            }
            Ok(Utc::now()) // Default to now if we can't get the commit date
        };

        // Get local branches
        let local_branches = repo.branches(Some(BranchType::Local))?;
        for branch_result in local_branches {
            let (branch, _) = branch_result?;
            if let Some(name) = branch.name()? {
                let last_commit_date = get_last_commit_date(&branch)?;
                branches.push(GitBranch {
                    name: name.to_string(),
                    is_current: name == current_branch,
                    is_remote: false,
                    last_commit_date,
                });
            }
        }

        // Get remote branches
        let remote_branches = repo.branches(Some(BranchType::Remote))?;
        for branch_result in remote_branches {
            let (branch, _) = branch_result?;
            if let Some(name) = branch.name()? {
                // Skip remote HEAD references
                if !name.ends_with("/HEAD") {
                    let last_commit_date = get_last_commit_date(&branch)?;
                    branches.push(GitBranch {
                        name: name.to_string(),
                        is_current: false,
                        is_remote: true,
                        last_commit_date,
                    });
                }
            }
        }

        // Sort branches: current first, then by most recent commit date
        branches.sort_by(|a, b| {
            if a.is_current && !b.is_current {
                std::cmp::Ordering::Less
            } else if !a.is_current && b.is_current {
                std::cmp::Ordering::Greater
            } else {
                // Sort by most recent commit date (newest first)
                b.last_commit_date.cmp(&a.last_commit_date)
            }
        });

        Ok(branches)
    }

    /// Perform a squash merge of task branch into base branch, but fail on conflicts
    fn perform_squash_merge(
        &self,
        repo: &Repository,
        base_commit: &git2::Commit,
        task_commit: &git2::Commit,
        signatures: (&git2::Signature, &git2::Signature),
        commit_message: &str,
        base_branch_name: &str,
    ) -> Result<git2::Oid, GitServiceError> {
        // In-memory merge to detect conflicts without touching the working tree
        let mut merge_opts = git2::MergeOptions::new();
        // Safety and correctness options
        merge_opts.find_renames(true); // improve rename handling
        merge_opts.fail_on_conflict(true); // bail out instead of generating conflicted index
        let mut index = repo.merge_commits(base_commit, task_commit, Some(&merge_opts))?;

        // If there are conflicts, return an error
        if index.has_conflicts() {
            return Err(GitServiceError::MergeConflicts {
                message: "Merge failed due to conflicts. Please resolve conflicts manually."
                    .to_string(),
                conflicted_files: vec![],
            });
        }

        // Write the merged tree back to the repository
        let tree_id = index.write_tree_to(repo)?;
        let tree = repo.find_tree(tree_id)?;

        // Create a squash commit: use merged tree with base_commit as sole parent
        let squash_commit_id = repo.commit(
            None,           // Don't update any reference yet
            signatures.0,   // Author
            signatures.1,   // Committer
            commit_message, // Custom message
            &tree,          // Merged tree content
            &[base_commit], // Single parent: base branch commit
        )?;

        // Update the base branch reference to point to the new commit
        let refname = format!("refs/heads/{base_branch_name}");
        repo.reference(&refname, squash_commit_id, true, "Squash merge")?;

        Ok(squash_commit_id)
    }

    /// Rebase a worktree branch onto a new base
    pub fn rebase_branch(
        &self,
        repo_path: &Path,
        worktree_path: &Path,
        new_base_branch: &str,
        old_base_branch: &str,
        task_branch: &str,
    ) -> Result<String, GitServiceError> {
        let worktree_repo = Repository::open(worktree_path)?;
        let main_repo = self.open_repo(repo_path)?;

        // Safety guard: never operate on a dirty worktree. This preserves any
        // uncommitted changes to tracked files by failing fast instead of
        // resetting or cherry-picking over them. Untracked files are allowed.
        self.check_worktree_clean(&worktree_repo)?;

        // If a rebase is already in progress, refuse to proceed instead of
        // aborting (which might destroy user changes mid-rebase).
        let git = GitCli::new();
        if git.is_rebase_in_progress(worktree_path).unwrap_or(false) {
            return Err(GitServiceError::RebaseInProgress);
        }

        // Get the target base branch reference
        let nbr = Self::find_branch(&main_repo, new_base_branch)?.into_reference();
        // If the target base is remote, update it first so CLI sees latest
        if nbr.is_remote() {
            self.fetch_branch_from_remote(&main_repo, &nbr)?;
        }

        // Ensure identity for any commits produced by rebase
        self.require_commit_identity(worktree_path, true)?;
        // Use git CLI rebase to carry out the operation safely
        match git.rebase_onto(worktree_path, new_base_branch, old_base_branch, task_branch) {
            Ok(()) => {}
            Err(GitCliError::RebaseInProgress) => {
                return Err(GitServiceError::RebaseInProgress);
            }
            Err(GitCliError::CommandFailed(stderr)) => {
                // If the CLI indicates conflicts, return a concise, actionable error.
                let looks_like_conflict = stderr.contains("could not apply")
                    || stderr.contains("CONFLICT")
                    || stderr.to_lowercase().contains("resolve all conflicts");
                if looks_like_conflict {
                    // Determine current attempt branch name for clarity
                    let attempt_branch = worktree_repo
                        .head()
                        .ok()
                        .and_then(|h| h.shorthand().map(|s| s.to_string()))
                        .unwrap_or_else(|| "(unknown)".to_string());
                    // List conflicted files (best-effort)
                    let conflicted_files =
                        git.get_conflicted_files(worktree_path).unwrap_or_default();
                    let files_part = if conflicted_files.is_empty() {
                        "".to_string()
                    } else {
                        let mut sample = conflicted_files.clone();
                        let total = sample.len();
                        sample.truncate(10);
                        let list = sample.join(", ");
                        if total > sample.len() {
                            format!(
                                " Conflicted files (showing {} of {}): {}.",
                                sample.len(),
                                total,
                                list
                            )
                        } else {
                            format!(" Conflicted files: {list}.")
                        }
                    };
                    let msg = format!(
                        "Rebase encountered merge conflicts while rebasing '{attempt_branch}' onto '{new_base_branch}'.{files_part} Resolve conflicts and then continue or abort."
                    );
                    return Err(GitServiceError::MergeConflicts {
                        message: msg,
                        conflicted_files,
                    });
                }
                return Err(GitServiceError::InvalidRepository(format!(
                    "Rebase failed: {}",
                    stderr.lines().next().unwrap_or("")
                )));
            }
            Err(e) => {
                return Err(GitServiceError::InvalidRepository(format!(
                    "git rebase failed: {e}"
                )));
            }
        }

        // Return resulting HEAD commit
        let final_commit = worktree_repo.head()?.peel_to_commit()?;
        Ok(final_commit.id().to_string())
    }

    /// Returns true if the branch is a remote-tracking branch (not local).
    pub fn is_remote_branch(
        &self,
        repo_path: &Path,
        branch_name: &str,
    ) -> Result<bool, GitServiceError> {
        let repo = self.open_repo(repo_path)?;
        match repo.find_branch(branch_name, BranchType::Local) {
            Ok(_) => Ok(false),
            Err(_) => match repo.find_branch(branch_name, BranchType::Remote) {
                Ok(_) => Ok(true),
                Err(_) => Err(GitServiceError::BranchNotFound(branch_name.to_string())),
            },
        }
    }

    pub fn check_branch_exists(
        &self,
        repo_path: &Path,
        branch_name: &str,
    ) -> Result<bool, GitServiceError> {
        let repo = self.open_repo(repo_path)?;
        match repo.find_branch(branch_name, BranchType::Local) {
            Ok(_) => Ok(true),
            Err(_) => match repo.find_branch(branch_name, BranchType::Remote) {
                Ok(_) => Ok(true),
                Err(_) => Ok(false),
            },
        }
    }

    pub fn rename_local_branch(
        &self,
        worktree_path: &Path,
        old_branch_name: &str,
        new_branch_name: &str,
    ) -> Result<(), GitServiceError> {
        let repo = self.open_repo(worktree_path)?;

        let mut branch = repo
            .find_branch(old_branch_name, BranchType::Local)
            .map_err(|_| GitServiceError::BranchNotFound(old_branch_name.to_string()))?;

        branch.rename(new_branch_name, false)?;

        repo.set_head(&format!("refs/heads/{new_branch_name}"))?;

        Ok(())
    }

    /// Return true if a rebase is currently in progress in this worktree.
    pub fn is_rebase_in_progress(&self, worktree_path: &Path) -> Result<bool, GitServiceError> {
        let git = GitCli::new();
        git.is_rebase_in_progress(worktree_path).map_err(|e| {
            GitServiceError::InvalidRepository(format!("git rebase state check failed: {e}"))
        })
    }

    pub fn detect_conflict_op(
        &self,
        worktree_path: &Path,
    ) -> Result<Option<ConflictOp>, GitServiceError> {
        let git = GitCli::new();
        if git.is_rebase_in_progress(worktree_path).unwrap_or(false) {
            return Ok(Some(ConflictOp::Rebase));
        }
        if git.is_merge_in_progress(worktree_path).unwrap_or(false) {
            return Ok(Some(ConflictOp::Merge));
        }
        if git
            .is_cherry_pick_in_progress(worktree_path)
            .unwrap_or(false)
        {
            return Ok(Some(ConflictOp::CherryPick));
        }
        if git.is_revert_in_progress(worktree_path).unwrap_or(false) {
            return Ok(Some(ConflictOp::Revert));
        }
        Ok(None)
    }

    /// List conflicted (unmerged) files in the worktree.
    pub fn get_conflicted_files(
        &self,
        worktree_path: &Path,
    ) -> Result<Vec<String>, GitServiceError> {
        let git = GitCli::new();
        git.get_conflicted_files(worktree_path).map_err(|e| {
            GitServiceError::InvalidRepository(format!("git diff for conflicts failed: {e}"))
        })
    }

    /// Abort an in-progress rebase in this worktree (no-op if none).
    pub fn abort_rebase(&self, worktree_path: &Path) -> Result<(), GitServiceError> {
        let git = GitCli::new();
        git.abort_rebase(worktree_path).map_err(|e| {
            GitServiceError::InvalidRepository(format!("git rebase --abort failed: {e}"))
        })
    }

    /// Continue an in-progress rebase. Fails if there are unresolved conflicts.
    pub fn continue_rebase(&self, worktree_path: &Path) -> Result<(), GitServiceError> {
        let git = GitCli::new();
        self.require_commit_identity(worktree_path, true)?;
        git.continue_rebase(worktree_path).map_err(|e| {
            GitServiceError::InvalidRepository(format!("git rebase --continue failed: {e}"))
        })
    }

    pub fn abort_conflicts(&self, worktree_path: &Path) -> Result<(), GitServiceError> {
        let git = GitCli::new();
        if git.is_rebase_in_progress(worktree_path).unwrap_or(false) {
            // If there are no conflicted files, prefer `git rebase --quit` to clean up metadata
            let has_conflicts = !self
                .get_conflicted_files(worktree_path)
                .unwrap_or_default()
                .is_empty();
            if has_conflicts {
                return self.abort_rebase(worktree_path);
            } else {
                return git.quit_rebase(worktree_path).map_err(|e| {
                    GitServiceError::InvalidRepository(format!("git rebase --quit failed: {e}"))
                });
            }
        }
        if git.is_merge_in_progress(worktree_path).unwrap_or(false) {
            return git.abort_merge(worktree_path).map_err(|e| {
                GitServiceError::InvalidRepository(format!("git merge --abort failed: {e}"))
            });
        }
        if git
            .is_cherry_pick_in_progress(worktree_path)
            .unwrap_or(false)
        {
            return git.abort_cherry_pick(worktree_path).map_err(|e| {
                GitServiceError::InvalidRepository(format!("git cherry-pick --abort failed: {e}"))
            });
        }
        if git.is_revert_in_progress(worktree_path).unwrap_or(false) {
            return git.abort_revert(worktree_path).map_err(|e| {
                GitServiceError::InvalidRepository(format!("git revert --abort failed: {e}"))
            });
        }
        Ok(())
    }

    pub(crate) fn find_branch<'a>(
        repo: &'a Repository,
        branch_name: &str,
    ) -> Result<git2::Branch<'a>, GitServiceError> {
        // Try to find the branch as a local branch first
        match repo.find_branch(branch_name, BranchType::Local) {
            Ok(branch) => Ok(branch),
            Err(_) => {
                // If not found, try to find it as a remote branch
                match repo.find_branch(branch_name, BranchType::Remote) {
                    Ok(branch) => Ok(branch),
                    Err(_) => Err(GitServiceError::BranchNotFound(branch_name.to_string())),
                }
            }
        }
    }

    pub fn get_remote_from_branch_name(
        &self,
        repo_path: &Path,
        branch_name: &str,
    ) -> Result<GitRemote, GitServiceError> {
        let repo = Repository::open(repo_path)?;
        let branch_ref = Self::find_branch(&repo, branch_name)?.into_reference();
        let remote = self.get_remote_from_branch_ref(&repo, &branch_ref)?;
        let name = remote.name().map(|name| name.to_string()).ok_or_else(|| {
            GitServiceError::InvalidRepository(format!(
                "Remote for branch '{branch_name}' has no name"
            ))
        })?;
        let url = remote.url().map(|url| url.to_string()).ok_or_else(|| {
            GitServiceError::InvalidRepository(format!(
                "Remote for branch '{branch_name}' has no URL"
            ))
        })?;
        Ok(GitRemote { name, url })
    }

    pub fn get_remote_url(
        &self,
        repo_path: &Path,
        remote_name: &str,
    ) -> Result<String, GitServiceError> {
        let cli = GitCli::new();
        cli.get_remote_url(repo_path, remote_name)
            .map_err(GitServiceError::from)
    }

    pub fn get_default_remote(&self, repo_path: &Path) -> Result<GitRemote, GitServiceError> {
        let repo = self.open_repo(repo_path)?;
        self.default_remote(&repo, repo_path)
    }

    /// Resolve the URL actually used for pushing, including remote.<name>.pushurl.
    pub fn get_push_remote(&self, repo_path: &Path) -> Result<GitRemote, GitServiceError> {
        let mut remote = self.get_default_remote(repo_path)?;
        let repo = self.open_repo(repo_path)?;
        if let Some(url) = repo.find_remote(&remote.name)?.pushurl() {
            remote.url = url.to_owned();
        }
        Ok(remote)
    }

    pub fn list_remotes(&self, repo_path: &Path) -> Result<Vec<GitRemote>, GitServiceError> {
        let cli = GitCli::new();
        let remotes = cli.list_remotes(repo_path)?;

        Ok(remotes
            .into_iter()
            .map(|(name, url)| GitRemote { name, url })
            .collect())
    }

    pub fn check_remote_branch_exists(
        &self,
        repo_path: &Path,
        remote_url: &str,
        branch_name: &str,
    ) -> Result<bool, GitServiceError> {
        let git_cli = GitCli::new();
        git_cli
            .check_remote_branch_exists(repo_path, remote_url, branch_name)
            .map_err(GitServiceError::from)
    }

    pub fn resolve_remote_for_branch(
        &self,
        repo_path: &Path,
        branch_name: &str,
    ) -> Result<GitRemote, GitServiceError> {
        self.get_remote_from_branch_name(repo_path, branch_name)
            .or_else(|_| self.get_default_remote(repo_path))
    }

    fn get_remote_from_branch_ref<'a>(
        &self,
        repo: &'a Repository,
        branch_ref: &Reference,
    ) -> Result<Remote<'a>, GitServiceError> {
        let branch_name = branch_ref
            .name()
            .map(|name| name.to_string())
            .ok_or_else(|| GitServiceError::InvalidRepository("Invalid branch ref".into()))?;
        let remote_name_buf = repo.branch_remote_name(&branch_name)?;

        let remote_name = str::from_utf8(&remote_name_buf)
            .map_err(|e| {
                GitServiceError::InvalidRepository(format!(
                    "Invalid remote name for branch {branch_name}: {e}"
                ))
            })?
            .to_string();
        repo.find_remote(&remote_name).map_err(|_| {
            GitServiceError::InvalidRepository(format!(
                "Remote '{remote_name}' for branch '{branch_name}' not found"
            ))
        })
    }

    pub fn push_to_remote(
        &self,
        worktree_path: &Path,
        branch_name: &str,
        force: bool,
    ) -> Result<(), GitServiceError> {
        let repo = Repository::open(worktree_path)?;
        self.check_worktree_clean(&repo)?;

        // Get the remote
        let remote = self.get_push_remote(worktree_path)?;

        let git_cli = GitCli::new();
        if let Err(e) = git_cli.push(worktree_path, &remote.url, branch_name, force) {
            tracing::error!("Push to remote failed: {}", e);
            return Err(e.into());
        }

        let mut branch = Self::find_branch(&repo, branch_name)?;
        if !branch.get().is_remote() {
            if let Some(branch_target) = branch.get().target() {
                let remote_ref = format!("refs/remotes/{}/{branch_name}", remote.name);
                repo.reference(
                    &remote_ref,
                    branch_target,
                    true,
                    "update remote tracking branch",
                )?;
            }
            branch.set_upstream(Some(&format!("{}/{branch_name}", remote.name)))?;
        }

        Ok(())
    }

    /// Fetch from remote repository using native git authentication
    fn fetch_from_remote(
        &self,
        repo: &Repository,
        remote: &Remote,
        refspec: &str,
        only_requested_ref: bool,
    ) -> Result<(), GitServiceError> {
        // Get the remote
        let remote_url = remote
            .url()
            .ok_or_else(|| GitServiceError::InvalidRepository("Remote has no URL".to_string()))?;

        let git_cli = GitCli::new();
        if let Err(e) = git_cli.fetch_ref(repo.path(), remote_url, refspec, only_requested_ref) {
            tracing::error!("Fetch from GitHub failed: {}", e);
            return Err(e.into());
        }
        Ok(())
    }

    /// Fetch from remote repository using native git authentication
    fn fetch_branch_from_remote(
        &self,
        repo: &Repository,
        branch: &Reference,
    ) -> Result<(), GitServiceError> {
        let remote = self.get_remote_from_branch_ref(repo, branch)?;
        let default_remote = self.default_remote(repo, repo.path())?;
        let remote_name = remote.name().unwrap_or(&default_remote.name);
        let dest_ref = branch
            .name()
            .ok_or_else(|| GitServiceError::InvalidRepository("Invalid branch ref".into()))?;
        let remote_prefix = format!("refs/remotes/{remote_name}/");
        let src_ref = dest_ref.replacen(&remote_prefix, "refs/heads/", 1);
        let refspec = format!("+{src_ref}:{dest_ref}");
        self.fetch_from_remote(repo, &remote, &refspec, false)
    }

    /// Collect file statistics from recent commits for ranking purposes
    pub fn collect_recent_file_stats(
        &self,
        repo_path: &Path,
        commit_limit: usize,
    ) -> Result<HashMap<String, FileStat>, GitServiceError> {
        let repo = self.open_repo(repo_path)?;
        let mut stats: HashMap<String, FileStat> = HashMap::new();

        // Set up revision walk from HEAD
        let mut revwalk = repo.revwalk()?;
        revwalk.push_head()?;
        revwalk.set_sorting(Sort::TIME)?;

        // Iterate through recent commits
        for (commit_index, oid_result) in revwalk.take(commit_limit).enumerate() {
            let oid = oid_result?;
            let commit = repo.find_commit(oid)?;

            // Get commit timestamp
            let commit_time = {
                let time = commit.time();
                DateTime::from_timestamp(time.seconds(), 0).unwrap_or_else(Utc::now)
            };

            // Get the commit tree
            let commit_tree = commit.tree()?;

            // For the first commit (no parent), diff against empty tree
            let parent_tree = if commit.parent_count() == 0 {
                None
            } else {
                Some(commit.parent(0)?.tree()?)
            };

            // Create diff between parent and current commit
            let diff = repo.diff_tree_to_tree(parent_tree.as_ref(), Some(&commit_tree), None)?;

            // Process each changed file in this commit
            diff.foreach(
                &mut |delta, _progress| {
                    // Get the file path - prefer new file path, fall back to old
                    if let Some(path) = delta.new_file().path().or_else(|| delta.old_file().path())
                    {
                        let path_str = path.to_string_lossy().to_string();

                        // Update or insert file stats
                        let stat = stats.entry(path_str).or_insert(FileStat {
                            last_index: commit_index,
                            commit_count: 0,
                            last_time: commit_time,
                        });

                        // Increment commit count
                        stat.commit_count += 1;

                        // Keep the most recent change (smallest index)
                        if commit_index < stat.last_index {
                            stat.last_index = commit_index;
                            stat.last_time = commit_time;
                        }
                    }

                    true // Continue iteration
                },
                None, // No binary callback
                None, // No hunk callback
                None, // No line callback
            )?;
        }

        Ok(stats)
    }
}

/// Compute addition/deletion counts between two text snapshots using libgit2.
pub fn compute_line_change_counts(old: &str, new: &str) -> (usize, usize) {
    fn ensure_newline(s: &str) -> std::borrow::Cow<'_, str> {
        if s.ends_with('\n') {
            std::borrow::Cow::Borrowed(s)
        } else {
            let mut owned = s.to_owned();
            owned.push('\n');
            std::borrow::Cow::Owned(owned)
        }
    }

    let old = ensure_newline(old);
    let new = ensure_newline(new);

    let mut opts = DiffOptions::new();
    opts.context_lines(0);

    match git2::Patch::from_buffers(old.as_bytes(), None, new.as_bytes(), None, Some(&mut opts))
        .and_then(|patch| patch.line_stats())
    {
        Ok((_, adds, dels)) => (adds, dels),
        Err(e) => {
            tracing::error!("git2 diff failed: {}", e);
            (0, 0)
        }
    }
}

#[cfg(test)]
mod summary_read_failure_tests {
    use super::*;

    #[test]
    fn panel_refresh_fetches_only_selected_ref_with_custom_mapping() {
        let remote_dir = tempfile::tempdir().unwrap();
        let checkout_dir = tempfile::tempdir().unwrap();
        let remote = Repository::init_bare(remote_dir.path()).unwrap();
        let checkout = Repository::init(checkout_dir.path()).unwrap();
        let sig = git2::Signature::now("Fixture", "fixture@example.invalid").unwrap();
        let tree_id = remote.treebuilder(None).unwrap().write().unwrap();
        let tree = remote.find_tree(tree_id).unwrap();
        let old = remote
            .commit(Some("refs/heads/main"), &sig, &sig, "base", &tree, &[])
            .unwrap();
        let parent = remote.find_commit(old).unwrap();
        let new = remote
            .commit(
                Some("refs/heads/main"),
                &sig,
                &sig,
                "advance",
                &tree,
                &[&parent],
            )
            .unwrap();
        remote
            .reference("refs/heads/other", new, true, "fixture")
            .unwrap();
        remote
            .reference("refs/tags/auto", new, true, "fixture")
            .unwrap();

        let mut config = checkout.config().unwrap();
        config
            .set_str("remote.origin.url", remote_dir.path().to_str().unwrap())
            .unwrap();
        config
            .set_str(
                "remote.origin.fetch",
                "+refs/heads/*:refs/remotes/origin/mirror/*",
            )
            .unwrap();
        config.set_bool("fetch.prune", true).unwrap();
        config.set_bool("fetch.pruneTags", true).unwrap();
        checkout
            .odb()
            .unwrap()
            .write(git2::ObjectType::Tree, b"")
            .unwrap();
        let remote_odb = remote.odb().unwrap();
        let base = remote_odb.read(old).unwrap();
        checkout
            .odb()
            .unwrap()
            .write(git2::ObjectType::Commit, base.data())
            .unwrap();
        for name in [
            "refs/heads/main",
            "refs/remotes/origin/mirror/main",
            "refs/remotes/origin/mirror/obsolete",
        ] {
            checkout.reference(name, old, true, "fixture").unwrap();
        }
        let git = GitService::new();
        git.refresh_branch_status_refs(checkout_dir.path(), "main", "main", false)
            .unwrap();
        assert_eq!(
            checkout
                .refname_to_id("refs/remotes/origin/mirror/main")
                .unwrap(),
            old
        );
        git.refresh_branch_status_refs(checkout_dir.path(), "main", "origin/mirror/main", false)
            .unwrap();
        assert_eq!(
            checkout
                .refname_to_id("refs/remotes/origin/mirror/main")
                .unwrap(),
            new
        );
        assert!(
            checkout
                .find_reference("refs/remotes/origin/mirror/obsolete")
                .is_ok()
        );
        assert!(
            checkout
                .find_reference("refs/remotes/origin/mirror/other")
                .is_err()
        );
        assert!(checkout.find_reference("refs/tags/auto").is_err());
    }

    #[test]
    fn missing_modified_content_is_not_a_deletion() {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let oid = repo.blob(b"retained\n").unwrap();
        let mut builder = repo.treebuilder(None).unwrap();
        builder.insert("missing.txt", oid, 0o100644).unwrap();
        let tree = repo.find_tree(builder.write().unwrap()).unwrap();
        let diff = GitService::status_entry_to_diff(
            &repo,
            &tree,
            StatusDiffEntry {
                change: ChangeType::Modified,
                path: "missing.txt".into(),
                old_path: None,
            },
        );
        assert_eq!(diff.old_content.as_deref(), Some("retained\n"));
        assert!(diff.new_content.is_none());
        assert_eq!((diff.additions, diff.deletions), (None, None));
        assert!(!GitService::diff_is_binary(&repo, &tree, &diff));
    }
}
