//! One-way Linux Workspace snapshots. The caller serializes operations for a
//! Workspace and authenticates the assigned host and operation before publishing.
//! The bare store belongs to exactly one side of one Workspace, never a developer
//! repository. No user index, staging information or protected-file list is saved.
use std::{
    fs,
    path::{Component, Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use git2::{Commit, ErrorClass, ErrorCode, Oid, Repository, Signature, Time};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use uuid::Uuid;

use crate::bundle;

mod files;
#[cfg(test)]
mod tests;

pub const TIP: &str = "refs/lvk/tip";
pub const PUBLISHED: &str = "refs/lvk/published";

#[derive(Debug, Clone)]
pub struct Layout {
    pub root: PathBuf,
    pub store: PathBuf,
    /// Registered worktree placements, supplied by the host, never the bundle.
    pub repos: Vec<String>,
}

impl Layout {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.store.is_absolute()
                && (self.root.as_os_str().is_empty()
                    || (self.root.is_absolute()
                        && !self.store.starts_with(&self.root)
                        && !self.root.starts_with(&self.store)))
                && !self
                    .root
                    .components()
                    .chain(self.store.components())
                    .any(|c| c == Component::ParentDir),
            "Expected independent absolute Workspace and snapshot paths"
        );
        for name in &self.repos {
            ensure!(
                !name.is_empty()
                    && !name.contains(['/', '\0'])
                    && !matches!(name.as_str(), "." | ".." | ".git" | ".lvk"),
                "Invalid Repository placement"
            );
        }
        Ok(())
    }
}

// A host or an invoking Git process may have a repository in its
// environment. The explicit command directory must be authoritative.
fn command() -> Result<Command> {
    let mut cmd = Command::new(crate::GitCli::executable_path().context("Git executable missing")?);
    for key in [
        "GIT_DIR",
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
    ] {
        cmd.env_remove(key);
    }
    cmd.arg("--no-replace-objects");
    Ok(cmd)
}

fn parse(sha: &str) -> Result<Oid> {
    ensure!(sha.len() == 40, "Expected a full snapshot commit ID");
    Ok(Oid::from_str(sha)?)
}

fn read_ref(repo: &Repository, name: &str) -> Result<Option<Oid>> {
    match repo.find_reference(name) {
        Ok(r) => Ok(Some(r.target().ok_or_else(|| {
            git2::Error::new(
                ErrorCode::Invalid,
                ErrorClass::Reference,
                "Expected a direct snapshot ref",
            )
        })?)),
        Err(e) if e.code() == git2::ErrorCode::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn advance(repo: &Repository, name: &str, old: Option<Oid>, id: Oid) -> Result<()> {
    if old != Some(id) {
        repo.reference_matching(name, id, true, old.unwrap_or(Oid::zero()), "snapshot")?;
    }
    Ok(())
}

fn marker(request: Uuid) -> String {
    format!("final {request}")
}

// The operation ID belongs to the commit so a repeated request can
// reuse its frozen result without an acknowledgement ledger.
fn write_commit(
    repo: &Repository,
    tree: Oid,
    parent: Option<&Commit<'_>>,
    request: Option<Uuid>,
) -> Result<Oid> {
    let signature = Signature::new("LVK", "snapshot@localhost", &Time::new(0, 0))?;
    let message = request.map(marker).unwrap_or_else(|| "snapshot".into());
    Ok(repo.commit(
        None,
        &signature,
        &signature,
        &message,
        &repo.find_tree(tree)?,
        parent.as_slice(),
    )?)
}

fn open(path: &Path) -> Result<Repository> {
    ensure!(
        fs::symlink_metadata(path)?.is_dir(),
        "Unsafe snapshot store"
    );
    Ok(Repository::open_bare(path)?)
}

/// The caller serializes a Workspace. On first use or recovery the candidate
/// lives beside the old store, never inside it. Even a failure updating the
/// new ref leaves the published store in place.
fn update<T>(
    layout: &Layout,
    reference: &str,
    rebuild: bool,
    apply: impl FnOnce(&Repository, Option<Oid>) -> Result<T>,
) -> Result<T> {
    layout.validate()?;
    let exists = layout.store.try_exists()?;
    if exists && !rebuild {
        let repo = open(&layout.store)?;
        let old = read_ref(&repo, reference)?.context("Missing snapshot base ref")?;
        return apply(&repo, Some(old));
    }
    let parent = layout.store.parent().context("Missing snapshot parent")?;
    fs::create_dir_all(parent)?;
    let fresh = tempfile::tempdir_in(parent)?;
    let result = apply(&Repository::init_bare(fresh.path())?, None)?;
    let flags = if exists {
        ensure!(
            fs::symlink_metadata(&layout.store)?.is_dir(),
            "Unsafe snapshot store"
        );
        RenameFlags::EXCHANGE
    } else {
        RenameFlags::NOREPLACE
    };
    renameat_with(CWD, fresh.path(), CWD, &layout.store, flags)?;
    Ok(result)
}

fn verify(repo: &Repository, id: Oid) -> Result<()> {
    let output = command()?
        .current_dir(repo.path())
        .args(["fsck", "--no-reflogs", "--no-dangling", &id.to_string()])
        .output()?;
    ensure!(
        output.status.success(),
        "Invalid snapshot objects: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

/// Worker. A repeated final request freezes the same tree despite later writes.
pub fn capture(layout: &Layout, final_request: Option<Uuid>, rebuild: bool) -> Result<String> {
    ensure!(layout.root.is_absolute(), "Missing Worker root");
    update(layout, TIP, rebuild, |repo, old| {
        let parent = old.map(|id| repo.find_commit(id)).transpose()?;
        if let (Some(request), Some(parent)) = (final_request, parent.as_ref())
            && parent.message() == Some(marker(request).as_str())
        {
            verify(repo, parent.id())?;
            return Ok(parent.id().to_string());
        }
        let tree = files::snapshot(layout, repo)?;
        if let Some(parent) = parent.as_ref()
            && final_request.is_none()
            && parent.tree_id() == tree
        {
            verify(repo, parent.id())?;
            return Ok(parent.id().to_string());
        }
        let id = write_commit(repo, tree, parent.as_ref(), final_request)?;
        verify(repo, id)?;
        advance(repo, TIP, old, id)?;
        Ok(id.to_string())
    })
}

/// Main advertises only the actual public ref, never a cached position.
pub fn published(store: &Path) -> Result<Option<String>> {
    if !store.try_exists()? {
        return Ok(None);
    }
    let repo = open(store)?;
    let id = read_ref(&repo, PUBLISHED)?.context("Missing published snapshot ref")?;
    repo.find_commit(id)?.tree()?;
    Ok(Some(id.to_string()))
}

fn check_request(commit: &Commit<'_>, request: Uuid) -> Result<()> {
    ensure!(
        commit.message() == Some(marker(request).as_str()),
        "Unexpected final snapshot request"
    );
    Ok(())
}

/// Main. Validate the complete candidate before advancing the one public ref.
/// A final commit need not change its tree or trigger another diff calculation.
pub fn publish(
    layout: &Layout,
    tip: &str,
    file: Option<&Path>,
    final_request: Option<Uuid>,
    rebuild: bool,
) -> Result<(String, bool)> {
    let id = parse(tip)?;
    update(layout, PUBLISHED, rebuild, |repo, old| {
        if let Some(file) = file {
            bundle::import(repo.path(), tip, file)?;
        }
        let commit = repo.find_commit(id)?;
        if let Some(request) = final_request {
            check_request(&commit, request)?;
        }
        verify(repo, id)?;
        let changed = if let Some(old) = old {
            ensure!(
                old == id || repo.graph_descendant_of(id, old)?,
                "Divergent snapshot"
            );
            repo.find_commit(old)?.tree_id() != commit.tree_id()
        } else {
            true
        };
        if changed {
            files::entries(layout, &commit.tree()?)?;
        }
        advance(repo, PUBLISHED, old, id)?;
        Ok((commit.tree_id().to_string(), changed))
    })
}

/// Main. Called before recording completion of the formal collection.
pub fn verify_final(layout: &Layout, request: Uuid) -> Result<String> {
    let repo = open(&layout.store)?;
    let id = read_ref(&repo, PUBLISHED)?.context("Missing final snapshot")?;
    let commit = repo.find_commit(id)?;
    check_request(&commit, request)?;
    verify(&repo, id)?;
    Ok(commit.tree_id().to_string())
}

/// Restore only onto a fresh destination checkout before extra files and
/// Setup. Copy raw bytes without invoking checkout filters a second time.
pub fn restore(layout: &Layout, tip: &str) -> Result<()> {
    layout.validate()?;
    ensure!(layout.root.is_absolute(), "Missing restore destination");
    let repo = open(&layout.store)?;
    let id = parse(tip)?;
    verify(&repo, id)?;
    files::restore(layout, &repo, &repo.find_commit(id)?.tree()?)
}
