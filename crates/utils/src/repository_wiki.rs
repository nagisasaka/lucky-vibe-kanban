use std::{
    fs::{File, OpenOptions},
    io,
    path::Path,
};

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::{
    change_manifest::commit_id,
    path::{managed_directory, reject_symlinks},
};
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RepositoryWikiStatus {
    Disabled,
    #[default]
    Uninitialized,
    Initializing,
    Available,
    Unconfirmed,
    Reconciling,
    Error,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RepositoryWikiSyncScope {
    #[default]
    CurrentSource,
    SinceCommit {
        base_commit: String,
    },
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RepositoryWikiOperation {
    Initialize,
    Rebuild,
    #[default]
    Sync,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, TS,
)]
#[serde(rename_all = "lowercase")]
pub enum DocumentationMode {
    #[default]
    Disabled,
    OpenWiki,
    General,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DocumentationState {
    pub version: u32,
    #[serde(default)]
    pub documentation_mode: DocumentationMode,
    pub target_branch: Option<String>,
    pub active_run_id: Option<Uuid>,
    #[serde(default)]
    pub active_operation: RepositoryWikiOperation,
    pub maintenance_workspace_id: Option<Uuid>,
    #[serde(default)]
    pub maintenance_session_id: Option<Uuid>,
    pub error: Option<String>,
    #[serde(default)]
    pub quality_warnings: Vec<WikiQualityWarning>,
    #[serde(default = "default_output_language")]
    pub output_language: String,
    #[serde(default)]
    pub active_source_commit: Option<String>,
    // Binds the frozen sync input to this maintenance operation.
    #[serde(default)]
    pub active_sync_input_digest: Option<String>,
    #[serde(default)]
    pub active_sync_scope: RepositoryWikiSyncScope,
    /// A scoped adoption did not verify older Wiki content. Automatic updates
    /// do not erase that limitation; a full reconciliation can clear it.
    #[serde(default)]
    pub unverified_before: Option<String>,
    /// Saved repository-file maintenance uses the same publication checkpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub file_operation: Option<RepositoryWikiFileOperation>,
    /// Explicit deletion suppresses automatic integrations until explicit init.
    #[serde(default)]
    pub generation_suppressed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct RepositoryWikiFileOperation {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub source: String,
    pub branch: String,
    pub paths: Vec<String>,
    pub delete: bool,
}

fn default_output_language() -> String {
    "en".into()
}

impl Default for DocumentationState {
    fn default() -> Self {
        Self {
            version: 1,
            documentation_mode: DocumentationMode::Disabled,
            target_branch: None,
            active_run_id: None,
            active_operation: RepositoryWikiOperation::default(),
            quality_warnings: Vec::new(),
            maintenance_workspace_id: None,
            maintenance_session_id: None,
            error: None,
            output_language: default_output_language(),
            active_source_commit: None,
            active_sync_input_digest: None,
            active_sync_scope: RepositoryWikiSyncScope::default(),
            unverified_before: None,
            file_operation: None,
            generation_suppressed: false,
        }
    }
}

/// Quality is separate from publication safety and remains tied to its checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WikiQualityWarning {
    pub node_id: String,
    pub summary: String,
    pub findings: Vec<WikiQualityFinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct WikiQualityFinding {
    pub title: String,
    pub description: String,
    pub evidence_paths: Vec<String>,
}

impl DocumentationState {
    pub fn openwiki_enabled(&self) -> bool {
        self.documentation_mode == DocumentationMode::OpenWiki
    }

    pub fn defaults_for_branch(target_branch: Option<String>) -> Self {
        Self {
            target_branch,
            ..Self::default()
        }
    }
}

/// Written after host finalisation and validation, before publishing to the
/// integrated branch. This bridges Git publication and outbox acknowledgements.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiPublication {
    pub run_id: Uuid,
    pub source_commit: String,
    pub target_branch: String,
    pub maintenance_commit: Option<String>,
    pub no_op: bool,
    #[serde(default)]
    pub quality_warnings: Vec<WikiQualityWarning>,
}

pub fn validate_publication(value: &WikiPublication) -> io::Result<()> {
    if !commit_id(&value.source_commit)
        || value
            .maintenance_commit
            .as_ref()
            .is_some_and(|id| !commit_id(id))
    {
        return Err(invalid("Invalid Wiki publication Git identity"));
    }
    Ok(())
}

/// Explicitly release ownership, not just its file descriptor. On Unix a
/// concurrent fork can briefly inherit the open file description before exec;
/// closing only the parent's descriptor then leaves flock held by that child.
#[derive(Debug)]
pub struct WikiLock(File);

impl Drop for WikiLock {
    fn drop(&mut self) {
        if let Err(error) = File::unlock(&self.0) {
            tracing::warn!(%error, "Failed to explicitly release Wiki lock");
        }
    }
}

pub fn try_lock(repo: Uuid) -> io::Result<WikiLock> {
    lock_at(&Path::new("/tmp/lvk-repository-locks").join(repo.to_string()))
}
fn lock_at(directory: &Path) -> io::Result<WikiLock> {
    let name = "wiki-reconcile.lock";
    managed_directory(directory)?;
    let path = directory.join(name);
    reject_symlinks(&path)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid("Repository lock is not a regular file"));
    }
    file.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => io::Error::from(io::ErrorKind::WouldBlock),
        std::fs::TryLockError::Error(error) => error,
    })?;
    Ok(WikiLock(file))
}

fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subprocess_lock_probe() {
        let Ok(base) = std::env::var("LVK_TEST_LOCK_BASE") else {
            return;
        };
        let directory = Path::new(&base);
        assert_eq!(
            lock_at(directory).is_ok(),
            std::env::var("LVK_TEST_LOCK_AVAILABLE").unwrap() == "yes"
        );
    }

    #[test]
    fn repo_locks_are_shared_by_processes_and_never_deleted_during_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path();
        let probe = |available| {
            assert!(
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "repository_wiki::tests::subprocess_lock_probe"])
                    .env("LVK_TEST_LOCK_BASE", temp.path())
                    .env("LVK_TEST_LOCK_AVAILABLE", available)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        let lock = lock_at(directory).unwrap();
        probe("no");

        drop(lock);
        probe("yes");
    }

    #[test]
    fn dropping_guard_unlocks_even_with_an_inherited_open_file_description() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path();
        let guard = lock_at(directory).unwrap();
        // dup shares flock ownership just like a descriptor inherited by fork.
        let inherited = guard.0.try_clone().unwrap();
        assert_eq!(
            lock_at(directory).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(guard);
        let next = lock_at(directory).expect("the old child's fd must not retain ownership");
        drop(inherited);
        assert_eq!(
            lock_at(directory).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(next);
        assert!(lock_at(directory).is_ok());
    }
}
