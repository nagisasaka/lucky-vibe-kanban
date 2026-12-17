use std::{
    collections::{BTreeMap, HashMap},
    io::ErrorKind,
    path::Path,
    time::Duration,
};

use db::models::{
    workspace::Workspace,
    workspace_diff_stats::{SAMPLE_PAGE_SIZE, WorkspaceDiffStats},
    workspace_repo::{RepoWithTargetBranch, WorkspaceRepo},
};
use git::{GitService, GitServiceError};
use services::services::{remote_workspace::snapshot_store, workspace_lifecycle};
use sqlx::SqlitePool;
use tokio::{
    sync::{broadcast, mpsc},
    task::JoinSet,
    time::{MissedTickBehavior, interval},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::agent_run_port::AgentRunTerminalEvent;

const SAMPLE_INTERVAL: Duration = Duration::from_secs(15);
const MAX_CONCURRENT_WORKSPACES: usize = 2;

// Coalesce requests for the same Workspace without losing a publication
// when a Run sweep arrives before the worker can start.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Sample {
    Final,
    Periodic,
    Published,
}

pub(crate) fn spawn(
    pool: SqlitePool,
    git: GitService,
    mut terminal_events: broadcast::Receiver<AgentRunTerminalEvent>,
    shutdown: CancellationToken,
) -> mpsc::UnboundedSender<Uuid> {
    let (sender, mut publications) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut periodic = interval(SAMPLE_INTERVAL);
        periodic.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut workers = JoinSet::new();
        let mut running = HashMap::new();
        let mut queued = BTreeMap::<Uuid, Sample>::new();
        let mut sweep = None;
        let mut next_periodic = false;
        let mut next_final = false;
        let mut terminal_open = true;

        loop {
            if shutdown.is_cancelled() {
                break;
            }
            while workers.len() < MAX_CONCURRENT_WORKSPACES {
                let Some((&workspace, &kind)) = queued
                    .iter()
                    .find(|(id, _)| !running.values().any(|running_id| running_id == *id))
                else {
                    break;
                };
                queued.remove(&workspace);
                let pool = pool.clone();
                let git = git.clone();
                let task = workers.spawn(async move { sample(&pool, &git, workspace, kind).await });
                running.insert(task.id(), workspace);
            }

            // A queued follow-up for a running Workspace cannot use an idle slot.
            let queued_only_running = queued
                .keys()
                .all(|id| running.values().any(|running_id| running_id == id));
            if queued_only_running && sweep.is_none() && (next_periodic || next_final) {
                sweep = Some((next_periodic, None));
                next_periodic = false;
                next_final = false;
            }

            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = periodic.tick() => next_periodic = true,
                result = workers.join_next_with_id(), if !workers.is_empty() => {
                    match result {
                        Some(Ok((task, result))) => {
                            let workspace = running.remove(&task);
                            if let Err(error) = result {
                                tracing::warn!(?workspace, %error, "Workspace diff sample failed");
                            }
                        }
                        Some(Err(error)) => {
                            let workspace = running.remove(&error.id());
                            tracing::error!(?workspace, %error, "Workspace diff sample worker stopped");
                        }
                        None => {}
                    }
                }
                Some(id) = publications.recv() => {
                    queued.insert(id, Sample::Published);
                }
                event = terminal_events.recv(), if terminal_open => {
                    match event {
                        Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => next_final = true,
                        Err(broadcast::error::RecvError::Closed) => terminal_open = false,
                    }
                }
                _ = std::future::ready(()), if queued_only_running && sweep.is_some() => {
                    let (periodic, after) = sweep.take().expect("candidate sweep");
                    match WorkspaceDiffStats::candidates(&pool, periodic, after).await {
                        Ok(page) => {
                            if page.len() == SAMPLE_PAGE_SIZE {
                                sweep = Some((periodic, page.last().copied()));
                            }
                            let kind = if periodic { Sample::Periodic } else { Sample::Final };
                            for id in page {
                                let entry = queued.entry(id).or_insert(kind);
                                *entry = (*entry).max(kind);
                            }
                        }
                        Err(error) => tracing::warn!(%error, "Workspace diff candidate query failed"),
                    }
                }
            }
        }
    });
    sender
}

async fn sample(
    pool: &SqlitePool,
    git: &GitService,
    workspace_id: Uuid,
    kind: Sample,
) -> Result<(), sqlx::Error> {
    let pending =
        WorkspaceDiffStats::pending_sample(pool, workspace_id, kind == Sample::Periodic).await?;
    if pending.is_empty() && kind != Sample::Published {
        return Ok(());
    }
    let completed: Vec<_> = pending
        .into_iter()
        .filter_map(|(id, due)| due.then_some(id))
        .collect();

    let Some(workspace) = Workspace::find_by_id(pool, workspace_id).await? else {
        return Ok(());
    };
    let store = snapshot_store(pool, workspace_id).await?;
    let root = workspace.container_ref.as_deref().map(Path::new);
    let repos =
        WorkspaceRepo::find_repos_with_target_branch_for_workspace(pool, workspace_id).await?;
    let present = |root: Option<&Path>| {
        store
            .as_deref()
            .is_some_and(|store| !missing_directory(store))
            || (store.is_none()
                && root.is_some_and(|dir| {
                    !missing_directory(dir)
                        && repos
                            .iter()
                            .all(|entry| !missing_directory(&entry.repo.worktree_dir(dir)))
                }))
    };
    if workspace.worktree_deleted || !present(root) {
        return WorkspaceDiffStats::save(pool, workspace_id, None, &completed).await;
    }
    let git = git.clone();
    let branch = workspace.branch;
    let source = store.clone().or_else(|| root.map(Path::to_owned)).unwrap();
    let remote = store.is_some();
    let targets = repos.clone();
    let result =
        tokio::task::spawn_blocking(move || compute(&git, &branch, &targets, &source, remote))
            .await;
    let stats = match result {
        Ok(Ok(stats)) => stats,
        Ok(Err(error)) => {
            tracing::debug!(%workspace_id, %error, "Workspace diff counts unavailable");
            WorkspaceDiffStats::default()
        }
        Err(error) => {
            tracing::warn!(%workspace_id, %error, "Workspace diff calculation task stopped");
            WorkspaceDiffStats::default()
        }
    };

    // Recheck removals after Git and serialize the short save with managed deletion.
    let _lifecycle = workspace_lifecycle::lock(workspace_id).await;
    let present = Workspace::find_by_id(pool, workspace_id)
        .await?
        .is_some_and(|current| {
            !current.worktree_deleted
                && current.container_ref.as_deref().map(Path::new) == root
                && present(root)
        })
        && snapshot_store(pool, workspace_id).await? == store;
    WorkspaceDiffStats::save(pool, workspace_id, present.then_some(stats), &completed).await
}

fn missing_directory(path: &Path) -> bool {
    match path.metadata() {
        Ok(metadata) => !metadata.is_dir(),
        Err(error) => matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory),
    }
}

fn compute(
    git: &GitService,
    branch: &str,
    repos: &[RepoWithTargetBranch],
    source: &Path,
    remote: bool,
) -> Result<WorkspaceDiffStats, GitServiceError> {
    let mut files_changed = 0;
    let mut lines_added = Some(0);
    let mut lines_removed = Some(0);
    for entry in repos {
        let base = git.get_base_commit(&entry.repo.path, branch, &entry.target_branch)?;
        let mut count = |diff: utils::diff::Diff, binary: bool| {
            files_changed += 1;
            if !binary {
                lines_added = lines_added
                    .zip(diff.additions)
                    .map(|(sum, n)| sum + n as i64);
                lines_removed = lines_removed
                    .zip(diff.deletions)
                    .map(|(sum, n)| sum + n as i64);
            }
        };
        if remote {
            for (diff, binary) in
                git.snapshot_diffs(&entry.repo.path, &base, source, entry.repo.worktree_name())?
            {
                count(diff, binary);
            }
        } else {
            git.visit_diffs_with_binary_flags(
                &entry.repo.worktree_dir(source),
                &base,
                None,
                count,
            )?;
        }
    }
    Ok(WorkspaceDiffStats {
        files_changed: Some(files_changed),
        lines_added,
        lines_removed,
    })
}

#[cfg(test)]
mod tests;
