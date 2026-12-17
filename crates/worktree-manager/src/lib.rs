#[cfg(target_os = "linux")]
pub mod remote;
mod worktree_manager;

pub use worktree_manager::{WorktreeCleanup, WorktreeError, WorktreeManager};
