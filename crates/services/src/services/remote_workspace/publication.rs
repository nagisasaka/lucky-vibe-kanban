use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use db::models::{
    workspace::Workspace,
    workspace_assignment::{Assignment, Collection, Intent},
    workspace_repo::{RepoWithTargetBranch, WorkspaceRepo},
};
use executors::actions::script::{ScriptContext, ScriptRequest};
use git::{
    GitCli, bundle,
    workspace_snapshot::{self as snapshot, Layout},
};
use sqlx::SqlitePool;
use uuid::Uuid;
use worktree_manager::{
    WorktreeManager,
    remote::{Placement, Repository},
};

use super::{
    schedule::{Activity, Trigger},
    store_path,
};
use crate::services::{
    container::ContainerService, file::FileService, workspace_lifecycle, workspace_usage,
};

/// Only an admitted, unpublished placement may use the container's initial
/// checkout path. Keep construction private to this module.
pub struct Preparation<'a> {
    workspace: &'a Workspace,
    root: &'a Path,
}

impl Preparation<'_> {
    pub fn workspace(&self) -> &Workspace {
        self.workspace
    }
    pub fn root(&self) -> &Path {
        self.root
    }
}

/// Reserve the assignment before materializing anything. Publishing the
/// container path is Main's last step, so a lost reply never triggers a copy.
pub async fn prepare(
    container: &(impl ContainerService + Sync),
    workspace: Uuid,
    worker: Uuid,
    request: Uuid,
) -> Result<Assignment> {
    let pool = &container.db().pool;
    let _admission = crate::services::integration_admission::MUTATIONS
        .lock()
        .await;
    let _guard = workspace_lifecycle::lock(workspace).await;
    let current = Workspace::find_by_id(pool, workspace)
        .await?
        .context("Workspace missing")?;
    ensure!(
        current.is_managed_container()
            && !current.archived
            && !current.is_direct_folder()
            && !current.is_execution_only()
            && !current.worktree_deleted,
        "Expected a new managed Workspace"
    );
    ensure!(
        container.scripts_settled(workspace).await?
            && !workspace_lifecycle::has_active_writers(&mut *pool.acquire().await?, workspace)
                .await?,
        "Workspace still has a local writer"
    );
    // Retain the managed Workspace prefix used by archive/deletion checks.
    let root = WorktreeManager::get_worktree_base_dir().join(format!(
        "{}-remote-{workspace}-{request}",
        utils::text::short_uuid(&workspace)
    ));
    let assignment = if let Some(existing) = Assignment::find(pool, workspace).await? {
        ensure!(
            existing.worker_id == worker && existing.pending == Some(Intent::Place { request }),
            "Different assignment or placement"
        );
        existing.check(pool).await?;
        if current.container_ref.is_some() {
            ensure!(
                workspace_usage::inspection_root(&current)? == root,
                "Unexpected mirror path"
            );
            return Ok(existing);
        }
        existing
    } else {
        ensure!(
            current.container_ref.is_none() && !root.try_exists()?,
            "Existing Workspace checkout"
        );
        for repo in WorkspaceRepo::find_repos_for_workspace(pool, workspace).await? {
            ensure!(
                !container
                    .git()
                    .check_branch_exists(&repo.path, &current.branch)?,
                "Workspace branch already exists"
            );
        }
        Assignment::assign(pool, workspace, worker, request).await?
    };
    worktree_manager::remote::restart_placement(&root).await?;
    container
        .create_mirror_checkout(&Preparation {
            workspace: &current,
            root: &root,
        })
        .await?;
    FileService::new(pool.clone())
        .copy_for_placement(&root, workspace, Some(&assignment))
        .await?;
    Workspace::update_container_ref(pool, workspace, &root.to_string_lossy()).await?;
    Ok(assignment)
}

/// Resolve the same configured scripts and placement names as local execution.
/// Setup must not run before the initial membership has been acknowledged.
/// Archive is authorized separately, never as a side effect of reconnect.
pub async fn worker_scripts(
    pool: &SqlitePool,
    target: &Assignment,
    context: ScriptContext,
) -> Result<Vec<ScriptRequest>> {
    let _guard = workspace_lifecycle::lock(target.workspace_id).await;
    target.check(pool).await?;
    ensure!(
        target.last_synced_at.is_some()
            && matches!(
                (&context, target.pending),
                (
                    ScriptContext::SetupScript | ScriptContext::CleanupScript,
                    None
                ) | (ScriptContext::ArchiveScript, Some(Intent::Archive { .. }))
            ),
        "Unexpected Worker script"
    );
    let repos = WorkspaceRepo::find_repos_for_workspace(pool, target.workspace_id).await?;
    Ok(crate::services::container::workspace_scripts(
        &repos, context,
    ))
}

/// Explicit rescue invalidates publication without dispatching cleanup.
/// A transfer already in progress may finish writing its private incoming
/// file, but it must reacquire this guard before touching the mirror.
pub async fn revoke(pool: &SqlitePool, target: &Assignment) -> Result<()> {
    let _admission = crate::services::integration_admission::MUTATIONS
        .lock()
        .await;
    let _guard = workspace_lifecycle::lock(target.workspace_id).await;
    // Rescue fences the Worker and generation even when the pending
    // collection can no longer prove its original Run/Attempt.
    target.revoke(pool).await?;
    Ok(())
}

struct Mirror {
    layout: Layout,
    branch: String,
    project: Option<Uuid>,
    repos: Vec<RepoWithTargetBranch>,
}

impl Mirror {
    async fn load(pool: &SqlitePool, assignment: &Assignment) -> Result<Self> {
        assignment.check(pool).await?;
        let ws = Workspace::find_by_id(pool, assignment.workspace_id)
            .await?
            .context("Workspace missing")?;
        ensure!(
            ws.is_managed_container() && !ws.archived && !ws.is_direct_folder(),
            "Invalid mirror"
        );
        let repos = WorkspaceRepo::find_repos_with_target_branch_for_workspace(pool, ws.id).await?;
        ensure!(!repos.is_empty(), "Missing repositories");
        let layout = Layout {
            root: workspace_usage::inspection_root(&ws)?,
            store: store_path(assignment),
            repos: repos
                .iter()
                .map(|r| r.repo.worktree_name().to_owned())
                .collect(),
        };
        Ok(Self {
            layout,
            project: ws.shared_project_id(pool).await?,
            branch: ws.branch,
            repos,
        })
    }

    fn checkout(&self, entry: &RepoWithTargetBranch) -> Result<PathBuf> {
        let path = entry.repo.worktree_dir(&self.layout.root);
        ensure!(
            self.branch != entry.target_branch.trim_start_matches("refs/heads/")
                && WorktreeManager::owned_worktree_or_absent(&entry.repo.path, &path)?,
            "Invalid Workspace checkout or integration target collision"
        );
        Ok(path)
    }

    fn placement(&self, assignment: &Assignment) -> Result<Placement> {
        let repos = self
            .repos
            .iter()
            .map(|entry| {
                let start = bundle::head(&self.checkout(entry)?, &self.branch)?;
                Ok(Repository {
                    id: entry.repo.id,
                    worktree_name: entry.repo.worktree_name().to_owned(),
                    branch: self.branch.clone(),
                    start,
                })
            })
            .collect::<Result<_>>()?;
        Ok(Placement {
            workspace: assignment.workspace_id,
            generation: assignment.generation,
            project: self.project,
            repos,
        })
    }
}

/// Build the initial archive only while an authorized placement is pending.
/// The start SHA is taken from the actual worktree, never a moving target ref.
pub async fn initial_archive(
    pool: &SqlitePool,
    assignment: &Assignment,
) -> Result<(Placement, tempfile::TempPath)> {
    ensure!(
        matches!(assignment.pending, Some(Intent::Place { .. })),
        "Not placing"
    );
    let guard = workspace_lifecycle::lock(assignment.workspace_id).await;
    let mirror = Mirror::load(pool, assignment).await?;
    let assignment = assignment.clone();
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        let placement = mirror.placement(&assignment)?;
        let file = tempfile::NamedTempFile::new()?.into_temp_path();
        worktree_manager::remote::pack(&placement, &mirror.layout.root, &file)?;
        Ok((placement, file))
    })
    .await?
}

/// Answer a Worker offer only for the start previously announced by Main.
/// Keep the transfer file alive until the admitted reader has finished.
pub async fn initial_bundle(
    pool: &SqlitePool,
    assignment: &Assignment,
    id: Uuid,
    start: String,
    have: Vec<String>,
) -> Result<Option<tempfile::TempPath>> {
    ensure!(
        matches!(assignment.pending, Some(Intent::Place { .. })),
        "Not placing"
    );
    let guard = workspace_lifecycle::lock(assignment.workspace_id).await;
    let mirror = Mirror::load(pool, assignment).await?;
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        let entry = mirror
            .repos
            .iter()
            .find(|r| r.repo.id == id)
            .context("Unassigned Repository")?;
        let path = mirror.checkout(entry)?;
        ensure!(
            bundle::head(&path, &mirror.branch)? == start,
            "Placement start changed"
        );
        let file = tempfile::NamedTempFile::new()?.into_temp_path();
        Ok(bundle::create(&path, &start, &have, &file)?.then_some(file))
    })
    .await?
}

/// A queued end can appear during an admitted progress transfer. Validate
/// against that intent without promoting the transfer to a final request.
/// Keep the original Worker and generation for every subsequent check.
pub(super) async fn authority(pool: &SqlitePool, admitted: &Assignment) -> Result<Assignment> {
    let mut current = admitted.clone();
    if admitted.pending.is_none()
        && let Some(intent @ Intent::Run { .. }) = Assignment::find(pool, admitted.workspace_id)
            .await?
            .and_then(|a| a.pending)
    {
        current.pending = Some(intent);
    }
    Ok(current)
}

/// Only use a candidate SHA after Worker announces an identical initial tree.
/// Never commit Main-only ignored files in the snapshot store.
async fn progress_base(
    pool: &SqlitePool,
    assignment: &Assignment,
    tip: String,
    recovery: bool,
) -> Result<Option<String>> {
    let guard = workspace_lifecycle::lock(assignment.workspace_id).await;
    let mirror = Mirror::load(pool, &authority(pool, assignment).await?).await?;
    let intent = assignment.pending;
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        let layout = &mirror.layout;
        if matches!(intent, Some(Intent::Place { .. })) && snapshot::candidate(layout, &tip)? {
            return Ok(Some(tip));
        }
        let base = snapshot::applied(layout, recovery || intent.is_some())?;
        match intent {
            Some(Intent::Archive { .. }) => anyhow::bail!("Archive pending"),
            Some(Intent::Place { .. }) => Ok(base),
            Some(i) if snapshot::reuse_tree(layout, i.id(), &tip)? => Ok(Some(tip)),
            _ => Ok(base),
        }
    })
    .await?
}

/// A completed transfer is independent of the connection that admitted it.
/// Acquire the lifecycle guard only to publish, never across network I/O.
async fn publish(
    pool: &SqlitePool,
    assignment: &Assignment,
    tip: String,
    incoming: Option<tempfile::TempPath>,
    trigger: Trigger,
    recovery: bool,
) -> Result<bool> {
    let guard = workspace_lifecycle::lock(assignment.workspace_id).await;
    let current = authority(pool, assignment).await?;
    let mirror = Mirror::load(pool, &current).await?;
    if let Trigger::Periodic(Activity::Run { run, attempt }) = trigger {
        current.check_run(pool, run, attempt).await?;
    }
    let intent = assignment.pending;
    ensure!(
        !matches!(intent, Some(Intent::Archive { .. })),
        "Archive pending"
    );
    let (_guard, changed) = tokio::task::spawn_blocking(move || -> Result<_> {
        let layout = &mirror.layout;
        for entry in &mirror.repos {
            mirror.checkout(entry)?;
        }
        if let Some(path) = incoming {
            bundle::import(&layout.store, &tip, &path)?;
        }
        let changed = match intent {
            Some(Intent::Place { .. }) => {
                snapshot::baseline(layout, &tip)?;
                true
            }
            Some(i) => {
                snapshot::receive_final(layout, &tip, i.id())?;
                true
            }
            None => snapshot::receive(layout, &tip, recovery)?.1,
        };
        Ok((guard, changed))
    })
    .await??;
    current.synced(pool).await?;
    Ok(changed)
}

/// Only final sync may request development history. Inputs are matched by
/// Repository UUID, never a Worker-supplied filesystem path or ref.
pub type Heads = BTreeMap<Uuid, String>;

fn final_id(assignment: &Assignment) -> Result<Uuid> {
    match assignment.pending {
        Some(i @ (Intent::Run { .. } | Intent::Relocate { .. })) => Ok(i.id()),
        _ => anyhow::bail!("No final synchronization requested"),
    }
}

async fn development_bases(
    pool: &SqlitePool,
    assignment: &Assignment,
    heads: Heads,
) -> Result<BTreeMap<Uuid, Vec<String>>> {
    final_id(assignment)?;
    let guard = workspace_lifecycle::lock(assignment.workspace_id).await;
    let mirror = Mirror::load(pool, assignment).await?;
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        ensure!(heads.len() == mirror.repos.len(), "Unexpected repositories");
        mirror
            .repos
            .iter()
            .map(|entry| {
                let path = mirror.checkout(entry)?;
                let sha = heads.get(&entry.repo.id).context("Missing Worker HEAD")?;
                let have = bundle::offer(
                    &path,
                    &[
                        &format!("refs/heads/{}", mirror.branch),
                        &format!("refs/heads/{}", entry.target_branch),
                    ],
                    sha,
                )?;
                Ok((entry.repo.id, have))
            })
            .collect()
    })
    .await?
}

async fn record(pool: &SqlitePool, assignment: &Assignment, heads: Heads) -> Result<()> {
    let request = final_id(assignment)?;
    let guard = workspace_lifecycle::lock(assignment.workspace_id).await;
    let mirror = Mirror::load(pool, assignment).await?;
    let (_guard, tree, heads) = tokio::task::spawn_blocking(move || -> Result<_> {
        let tree = snapshot::verify_final(&mirror.layout, request)?;
        verify_heads(&mirror.repos, &mirror.branch, &heads)?;
        Ok((guard, tree, heads))
    })
    .await??;
    assignment.complete(pool, &tree, &heads).await?;
    Ok(())
}

fn verify_heads(repos: &[RepoWithTargetBranch], branch: &str, heads: &Heads) -> Result<()> {
    ensure!(
        repos.len() == heads.len() && !repos.is_empty(),
        "Repository membership changed"
    );
    for entry in repos {
        let sha = heads.get(&entry.repo.id).context("Missing collected SHA")?;
        let actual = GitCli::new().git(
            &entry.repo.path,
            [
                "show-ref",
                "--verify",
                "--hash",
                &format!("refs/heads/{branch}"),
            ],
        )?;
        ensure!(
            actual.trim() == sha && bundle::healthy(&entry.repo.path, sha),
            "Collected commit unavailable or changed"
        );
    }
    Ok(())
}

/// This check works after Main restart with Worker offline, including after
/// snapshot GC. Never fall back to HEAD if a remote receipt is unavailable.
pub async fn verified_collection(pool: &SqlitePool, assignment: &Assignment) -> Result<Collection> {
    let _guard = workspace_lifecycle::lock(assignment.workspace_id).await;
    let receipt = assignment.current_collection(pool).await?;
    let ws = Workspace::find_by_id(pool, assignment.workspace_id)
        .await?
        .context("Workspace missing")?;
    let repos = WorkspaceRepo::find_repos_with_target_branch_for_workspace(pool, ws.id).await?;
    tokio::task::spawn_blocking(move || {
        verify_heads(&repos, &ws.branch, &receipt.heads)?;
        Ok(receipt)
    })
    .await?
}

/// Transport boundary. All file paths returned by an adapter are isolated
/// Main-local incoming files. The Worker never supplies a Main path.
#[async_trait::async_trait]
pub trait Peer: Sync {
    fn online(&self, worker: Uuid) -> bool;
    async fn snapshot(
        &self,
        target: &Assignment,
        trigger: Trigger,
        request: Option<Uuid>,
    ) -> Result<String>;
    async fn progress_bundle(
        &self,
        target: &Assignment,
        tip: &str,
        base: Option<String>,
    ) -> Result<tempfile::TempPath>;
    async fn compact(&self, target: &Assignment, request: Uuid) -> Result<String>;
    async fn confirm_root(&self, target: &Assignment, common: &str) -> Result<()>;
    async fn heads(&self, target: &Assignment) -> Result<Heads>;
    async fn development_bundle(
        &self,
        target: &Assignment,
        repo: Uuid,
        sha: &str,
        have: Vec<String>,
    ) -> Result<tempfile::TempPath>;
}

async fn compact(
    pool: &SqlitePool,
    assignment: &Assignment,
    peer: &impl Peer,
    request: Uuid,
) -> Result<()> {
    let root = peer.compact(assignment, request).await?;
    let main_root = root.clone();
    let guard = workspace_lifecycle::lock(assignment.workspace_id).await;
    let layout = Mirror::load(pool, assignment).await?.layout;
    let layout = tokio::task::spawn_blocking(move || -> Result<_> {
        let _guard = guard;
        snapshot::compact_applied(&layout, request, &main_root)?;
        Ok(layout)
    })
    .await??;
    peer.confirm_root(assignment, &root).await?;
    let guard = workspace_lifecycle::lock(assignment.workspace_id).await;
    assignment.check(pool).await?;
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        snapshot::collect_garbage(&layout, &root)
    })
    .await?
}

/// No new trigger can displace a final operation. After a disconnect, the
/// persisted intent selects the same final snapshot, including a half-switched
/// compact root. Routine sync never asks for development history.
pub(super) async fn exchange(
    pool: &SqlitePool,
    assignment: &Assignment,
    peer: &impl Peer,
    trigger: Trigger,
    recovery: bool,
) -> Result<bool> {
    let request = match assignment.pending {
        Some(Intent::Archive { .. }) => anyhow::bail!("Archive pending"),
        Some(Intent::Place { .. }) | None => None,
        Some(intent) => Some(intent.id()),
    };
    let tip = peer.snapshot(assignment, trigger, request).await?;
    let base = progress_base(pool, assignment, tip.clone(), recovery).await?;
    let recovery = recovery || base.is_none();
    let transfer = if base.as_ref() == Some(&tip) {
        None
    } else {
        Some(peer.progress_bundle(assignment, &tip, base).await?)
    };
    let changed = publish(pool, assignment, tip, transfer, trigger, recovery).await?;
    let Some(request) = request else {
        return Ok(changed);
    };
    let heads = peer.heads(assignment).await?;
    let bases = development_bases(pool, assignment, heads.clone()).await?;
    if matches!(assignment.pending, Some(Intent::Run { .. })) {
        compact(pool, assignment, peer, request).await?;
    }
    // Receive each repository separately. Do not discard previous successes
    // if the next transfer fails. No per-repository recovery journal.
    for (id, have) in bases {
        let sha = &heads[&id];
        let file = if have.contains(sha) {
            None
        } else {
            Some(peer.development_bundle(assignment, id, sha, have).await?)
        };
        let guard = workspace_lifecycle::lock(assignment.workspace_id).await;
        let mirror = Mirror::load(pool, assignment).await?;
        let sha = sha.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let _guard = guard;
            let entry = mirror
                .repos
                .iter()
                .find(|r| r.repo.id == id)
                .context("Repository removed")?;
            let path = mirror.checkout(entry)?;
            if let Some(file) = file {
                bundle::import(&path, &sha, &file)?;
            }
            bundle::accept_head(&path, &mirror.branch, &sha)
        })
        .await??;
    }
    ensure!(
        peer.heads(assignment).await? == heads,
        "Worker HEAD changed during collection"
    );
    record(pool, assignment, heads).await?;
    Ok(true) // The formal base can move even with zero progress bytes.
}
