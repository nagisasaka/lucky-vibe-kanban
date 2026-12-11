#[cfg(test)]
use sqlite_test_init as _;

#[cfg(target_os = "linux")]
mod archive_mounts;
pub mod shared_resources;
mod workspace_manager;

pub use workspace_manager::{
    ManagedWorkspace, RepoWorkspaceInput, RepoWorktree, WorkspaceCleanupError,
    WorkspaceDeletionCleanup, WorkspaceDeletionContext, WorkspaceError, WorkspaceManager,
    WorktreeContainer, delete_workspace_record_in_transaction,
};
