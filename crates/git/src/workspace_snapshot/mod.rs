//! One-way Linux Workspace snapshots. The caller serializes operations for a
//! Workspace and authenticates the assigned host and operation before publishing.
//! The bare store belongs to exactly one side of one Workspace, never a developer
//! repository. No user index, staging information or protected-file list is saved.
use std::{
    fs,
    io::Write,
    path::{Component, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};
use git2::{Commit, Oid, Repository, Signature, Time};
use uuid::Uuid;

use crate::bundle;

mod files;
mod mirror;
#[cfg(test)]
mod tests;

pub const TIP: &str = "refs/lvk/tip";
pub const RECEIVED: &str = "refs/lvk/received";
pub const APPLIED: &str = "refs/lvk/applied";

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
            self.root.is_absolute()
                && self.store.is_absolute()
                && !self.store.starts_with(&self.root)
                && !self.root.starts_with(&self.store)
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

    fn open(&self) -> Result<Repository> {
        self.validate()?;
        let repo = if self.store.try_exists()? {
            ensure!(
                fs::symlink_metadata(&self.store)?.is_dir(),
                "Unsafe snapshot store"
            );
            Repository::open_bare(&self.store)?
        } else {
            let repo = Repository::init_bare(&self.store)?;
            repo.config()?.set_i32("gc.auto", 0)?;
            repo
        };
        ensure!(repo.is_bare(), "Expected a dedicated bare snapshot store");
        Ok(repo)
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
        Ok(r) => Ok(Some(r.target().context("Expected a direct snapshot ref")?)),
        Err(e) if e.code() == git2::ErrorCode::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn valid(repo: &Repository, id: Oid) -> bool {
    bundle::healthy(repo.path(), &id.to_string())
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

// Deterministic so initial handoff, empty final deltas and compact roots can be
// reproduced locally. The operation ID belongs to the commit, not an ACK ledger.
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

/// Main can try this before requesting the initial bundle. Worker membership
/// is authoritative if the hosts use different local exclusion rules.
pub fn candidate(layout: &Layout, tip: &str) -> Result<bool> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};

    layout.validate()?;
    let id = parse(tip)?;
    if layout.store.try_exists()? {
        return Ok(valid(&layout.open()?, id));
    }
    let parent = layout.store.parent().context("Missing snapshot parent")?;
    fs::create_dir_all(parent)?;
    // On mismatched host-local ignore rules no Main-only file can survive
    // in the long-lived object store, even as an unreachable blob.
    let staging = tempfile::tempdir_in(parent)?;
    let repo = Repository::init_bare(staging.path())?;
    repo.config()?.set_i32("gc.auto", 0)?;
    let tree = files::snapshot(layout, &repo)?;
    let same = write_commit(&repo, tree, None, None)? == id;
    drop(repo);
    if same {
        renameat_with(
            CWD,
            staging.path(),
            CWD,
            &layout.store,
            RenameFlags::NOREPLACE,
        )?;
    } else {
        layout.open()?;
    }
    Ok(same)
}

/// Worker. Call once immediately after restoring the initial Archive, before
/// Setup. A repeated final request freezes the same tree despite later writes.
pub fn capture(layout: &Layout, final_request: Option<Uuid>) -> Result<String> {
    let repo = layout.open()?;
    let old = read_ref(&repo, TIP)?;
    let parent = old
        .filter(|id| valid(&repo, *id))
        .map(|id| repo.find_commit(id))
        .transpose()?;
    if let (Some(request), Some(parent)) = (final_request, parent.as_ref())
        && parent.message() == Some(marker(request).as_str())
    {
        return Ok(parent.id().to_string());
    }
    let tree = files::snapshot(layout, &repo)?;
    if let Some(parent) = parent.as_ref()
        && final_request.is_none()
        && parent.tree_id() == tree
    {
        return Ok(parent.id().to_string());
    }
    let id = write_commit(&repo, tree, parent.as_ref(), final_request)?;
    ensure!(valid(&repo, id), "Incomplete snapshot");
    advance(&repo, TIP, old, id)?;
    Ok(id.to_string())
}

/// Main. Read actual positions before every transfer, even when no changes
/// are expected. A lost ref or missing object forces full transfer.
pub fn applied(layout: &Layout) -> Result<Option<String>> {
    let repo = layout.open()?;
    let (Some(base), Some(pending)) = (read_ref(&repo, APPLIED)?, read_ref(&repo, RECEIVED)?)
    else {
        return Ok(None);
    };
    Ok(
        (valid(&repo, base) && (base == pending || valid(&repo, pending)))
            .then(|| base.to_string()),
    )
}

/// Main. Test whether a final operation reuses the current tree. On a match
/// the caller can immediately receive the announced commit with no Bundle.
pub fn reuse_tree(layout: &Layout, request: Uuid, tip: &str) -> Result<bool> {
    let repo = layout.open()?;
    let Some(base) = applied(layout)? else {
        return Ok(false);
    };
    if base == tip {
        return Ok(true);
    }
    let parent = repo.find_commit(parse(&base)?)?;
    Ok(write_commit(&repo, parent.tree_id(), Some(&parent), Some(request))? == parse(tip)?)
}

/// Main. Prove the initial projection against prepared files without deleting
/// anything absent from it. Only valid during handoff, before any Worker edits.
pub fn baseline(layout: &Layout, tip: &str) -> Result<String> {
    let repo = layout.open()?;
    let id = parse(tip)?;
    let received = read_ref(&repo, RECEIVED)?;
    let applied = read_ref(&repo, APPLIED)?;
    ensure!(
        received.is_none_or(|v| v == id) && applied.is_none_or(|v| v == id),
        "Already placed"
    );
    ensure!(valid(&repo, id), "Incomplete initial snapshot");
    let commit = repo.find_commit(id)?;
    ensure!(
        commit.parent_count() == 0 && commit.message() == Some("snapshot"),
        "Expected initial snapshot"
    );
    let tree = commit.tree()?;
    mirror::verify_tree(layout, &repo, &tree)?;
    advance(&repo, RECEIVED, received, id)?;
    advance(&repo, APPLIED, applied, id)?;
    Ok(tree.id().to_string())
}

/// Main. Import the Bundle first, when one is needed. Resume interrupted work
/// before accepting a new position. Full verification is mandatory on final
/// sync, after reconnect and after a failed apply.
pub fn receive(layout: &Layout, tip: &str, full_check: bool) -> Result<String> {
    let repo = layout.open()?;
    let id = parse(tip)?;
    let received = read_ref(&repo, RECEIVED)?;
    let applied = read_ref(&repo, APPLIED)?;
    ensure!(valid(&repo, id), "Incomplete received snapshot");
    let mut base = applied.filter(|v| *v == id || valid(&repo, *v));
    if let Some(pending) = received
        && Some(pending) != applied
        && pending != id
        && valid(&repo, pending)
    {
        let tree = repo.find_commit(pending)?.tree()?;
        mirror::Plan::prepare(layout, &repo, base, &tree)?.apply(layout, &repo, true)?;
        advance(&repo, APPLIED, applied, pending)?;
        base = Some(pending);
    }
    let commit = repo.find_commit(id)?;
    let tree = commit.tree()?;
    let full = full_check
        || received != applied
        || base.is_none()
        || (received != Some(id) && commit.message().is_some_and(|m| m.starts_with("final ")));
    if !full && received == Some(id) {
        return Ok(tree.id().to_string());
    }
    let plan = mirror::Plan::prepare(layout, &repo, base, &tree)?;
    advance(&repo, RECEIVED, received, id)?;
    plan.apply(layout, &repo, full)?;
    ensure!(
        read_ref(&repo, RECEIVED)? == Some(id),
        "Received position changed"
    );
    advance(&repo, APPLIED, base.or(applied), id)?;
    Ok(tree.id().to_string())
}

/// Reject an out-of-order final response before moving either ref or changing
/// the mirror. This check is in addition to host and assignment admission.
pub fn receive_final(layout: &Layout, tip: &str, request: Uuid) -> Result<String> {
    let repo = layout.open()?;
    ensure!(
        repo.find_commit(parse(tip)?)?.message() == Some(marker(request).as_str()),
        "Unexpected final snapshot request"
    );
    receive(layout, tip, true)
}

fn finalized(repo: &Repository, name: &str, request: Uuid) -> Result<Oid> {
    let id = read_ref(repo, name)?.context("Missing final snapshot")?;
    ensure!(
        valid(repo, id) && repo.find_commit(id)?.message() == Some(marker(request).as_str()),
        "Final snapshot mismatch"
    );
    Ok(id)
}

/// Main. Called before recording completion of the formal collection.
pub fn verify_final(layout: &Layout, request: Uuid) -> Result<String> {
    let repo = layout.open()?;
    let id = finalized(&repo, APPLIED, request)?;
    ensure!(read_ref(&repo, RECEIVED)? == Some(id), "Pending snapshot");
    let tree = repo.find_commit(id)?.tree()?;
    mirror::verify_tree(layout, &repo, &tree)?;
    Ok(tree.id().to_string())
}

/// Worker. Called only after Main verifies Run-end final sync. Replaying an
/// interrupted cutover returns exactly the same parentless commit.
pub fn compact_tip(layout: &Layout, request: Uuid) -> Result<String> {
    let repo = layout.open()?;
    let tip = finalized(&repo, TIP, request)?;
    let root = write_commit(&repo, repo.find_commit(tip)?.tree_id(), None, Some(request))?;
    advance(&repo, TIP, Some(tip), root)?;
    Ok(root.to_string())
}

/// Main. Recreate and compare Worker's new root before switching both refs.
pub fn compact_applied(layout: &Layout, request: Uuid, root: &str) -> Result<()> {
    let repo = layout.open()?;
    let old = finalized(&repo, APPLIED, request)?;
    let received = finalized(&repo, RECEIVED, request)?;
    let tree = repo.find_commit(old)?.tree_id();
    ensure!(
        repo.find_commit(received)?.tree_id() == tree
            && write_commit(&repo, tree, None, Some(request))? == parse(root)?,
        "Different compact root"
    );
    let mut child = command()?
        .current_dir(&layout.store)
        .args(["update-ref", "--stdin"])
        .stdin(Stdio::piped())
        .spawn()?;
    let input = format!("update {RECEIVED} {root} {received}\nupdate {APPLIED} {root} {old}\n");
    let sent = child.stdin.take().unwrap().write_all(input.as_bytes());
    let status = child.wait()?;
    sent?;
    ensure!(status.success(), "Failed to publish common snapshot root");
    Ok(())
}

/// Both sides under Workspace exclusion, only after confirming the peer
/// reports the same root. No development repository may be collected here.
pub fn collect_garbage(layout: &Layout, common: &str) -> Result<()> {
    let repo = layout.open()?;
    let root = parse(common)?;
    let refs = (
        read_ref(&repo, TIP)?,
        read_ref(&repo, RECEIVED)?,
        read_ref(&repo, APPLIED)?,
    );
    ensure!(
        (refs == (Some(root), None, None) || refs == (None, Some(root), Some(root)))
            && valid(&repo, root)
            && repo.find_commit(root)?.parent_count() == 0
            && repo
                .find_commit(root)?
                .message()
                .is_some_and(|m| m.starts_with("final ")),
        "Unconfirmed compact root"
    );
    for args in [
        ["reflog", "expire", "--expire=now", "--all"].as_slice(),
        &["gc", "--prune=now"],
    ] {
        ensure!(
            command()?
                .current_dir(&layout.store)
                .args(args)
                .status()?
                .success(),
            "Failed to collect snapshot history"
        );
    }
    Ok(())
}
