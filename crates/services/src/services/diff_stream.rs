use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};

use db::{
    DBService,
    models::{workspace::Workspace, workspace_repo::WorkspaceRepo},
};
use executors::logs::utils::ConversationPatch;
use futures::StreamExt;
use git::{Commit, GitService, GitServiceError};
use json_patch::Patch;
use notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{
    DebounceEventResult, DebouncedEvent, Debouncer, RecommendedCache, new_debouncer,
};
use thiserror::Error;
use tokio::{sync::mpsc, task::JoinHandle};
use tokio_stream::wrappers::ReceiverStream;
use utils::{diff::Diff, log_msg::LogMsg};
use uuid::Uuid;

use crate::services::filesystem_watcher;

/// Maximum cumulative diff bytes to stream before omitting content (200MB)
pub const MAX_CUMULATIVE_DIFF_BYTES: usize = 200 * 1024 * 1024;

const DIFF_STREAM_CHANNEL_CAPACITY: usize = 1000;
const REF_CHECK_INTERVAL: Duration = Duration::from_secs(5);
const WATCH_RECOVERY_INTERVAL: Duration = Duration::from_secs(30);
const DISCOVERY_INTERVAL: Duration = Duration::from_secs(60);

type PathStamps = HashMap<String, Option<(SystemTime, u64)>>;

/// Errors that can occur during diff stream creation and operation
#[derive(Error, Debug)]
pub enum DiffStreamError {
    #[error("Git service error: {0}")]
    GitService(#[from] GitServiceError),
    #[error("Task join error: {0}")]
    TaskJoin(#[from] tokio::task::JoinError),
    #[error("IO error: {0}")]
    Io(#[from] io::Error),
}

/// Diff stream that owns the filesystem watcher task.
/// When this stream is dropped, the watcher is automatically cleaned up.
pub struct DiffStreamHandle {
    stream: futures::stream::BoxStream<'static, Result<LogMsg, io::Error>>,
    _watcher_task: Option<JoinHandle<()>>,
}

impl futures::Stream for DiffStreamHandle {
    type Item = Result<LogMsg, io::Error>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        // Delegate to inner stream.
        std::pin::Pin::new(&mut self.stream).poll_next(cx)
    }
}

impl Drop for DiffStreamHandle {
    fn drop(&mut self) {
        if let Some(handle) = self._watcher_task.take() {
            handle.abort();
        }
    }
}

impl DiffStreamHandle {
    /// Create a new DiffStreamHandle from a boxed stream and optional watcher task.
    pub fn new(
        stream: futures::stream::BoxStream<'static, Result<LogMsg, io::Error>>,
        watcher_task: Option<JoinHandle<()>>,
    ) -> Self {
        Self {
            stream,
            _watcher_task: watcher_task,
        }
    }
}

#[derive(Clone)]
pub struct DiffStreamArgs {
    pub git_service: GitService,
    pub db: DBService,
    pub workspace_id: Uuid,
    pub repo_id: Uuid,
    pub repo_path: PathBuf,
    pub worktree_path: PathBuf,
    pub branch: String,
    pub target_branch: String,
    pub path_prefix: Option<String>,
}

/// Archived workspaces have no filesystem watcher or recreation side effects.
pub fn archived_snapshot(args: &DiffStreamArgs) -> Result<Vec<LogMsg>, DiffStreamError> {
    let base =
        args.git_service
            .get_base_commit(&args.repo_path, &args.branch, &args.target_branch)?;
    let diffs = args
        .git_service
        .get_branch_diffs(&args.repo_path, &base, &args.branch)?;
    let mut entries = HashMap::new();
    let cumulative = Arc::new(AtomicUsize::new(0));
    for mut diff in diffs {
        let raw_path = GitService::diff_path(&diff);
        apply_stream_omit_policy(&mut diff, &cumulative);
        diff.old_path = diff
            .old_path
            .map(|path| prefix_path(path, args.path_prefix.as_deref()));
        diff.new_path = diff
            .new_path
            .map(|path| prefix_path(path, args.path_prefix.as_deref()));
        diff.repo_id = Some(args.repo_id);
        entries.insert(raw_path, diff);
    }
    Ok(vec![
        LogMsg::JsonPatch(ConversationPatch::replace_repo_diffs(
            args.path_prefix.as_deref().unwrap_or("_"),
            entries,
        )),
        LogMsg::JsonPatch(Patch(vec![json_patch::PatchOperation::Add(
            json_patch::AddOperation {
                path: "/includesCommittedSnapshot"
                    .parse()
                    .expect("valid patch path"),
                value: serde_json::Value::Bool(true),
            },
        )])),
        LogMsg::Ready,
    ])
}

struct DiffStreamManager {
    args: DiffStreamArgs,
    tx: mpsc::Sender<Result<LogMsg, io::Error>>,
    cumulative: Arc<AtomicUsize>,
    current_base_commit: Option<Commit>,
    snapshot_store: Option<PathBuf>,
    last_refs: Option<(String, String, String)>,
    last_paths: PathStamps,
    renamed_paths: HashSet<String>,
    last_full_scan: tokio::time::Instant,
}

enum DiffEvent {
    Filesystem(Option<DebounceEventResult>),
    Index(Option<bool>),
    Reconcile,
}

pub async fn create(args: DiffStreamArgs) -> Result<DiffStreamHandle, DiffStreamError> {
    let (tx, rx) = mpsc::channel::<Result<LogMsg, io::Error>>(DIFF_STREAM_CHANNEL_CAPACITY);
    let manager_args = args.clone();

    let watcher_task = tokio::spawn(async move {
        let mut manager = DiffStreamManager::new(manager_args, tx);
        if let Err(e) = manager.run().await {
            tracing::warn!("Diff stream ended: {e}");
            let _ = manager.tx.send(Err(io::Error::other(e.to_string()))).await;
        }
    });

    Ok(DiffStreamHandle::new(
        ReceiverStream::new(rx).boxed(),
        Some(watcher_task),
    ))
}

impl DiffStreamManager {
    fn new(args: DiffStreamArgs, tx: mpsc::Sender<Result<LogMsg, io::Error>>) -> Self {
        Self {
            current_base_commit: None,
            args,
            tx,
            cumulative: Arc::new(AtomicUsize::new(0)),
            snapshot_store: None,
            last_refs: None,
            last_paths: HashMap::new(),
            renamed_paths: HashSet::new(),
            last_full_scan: tokio::time::Instant::now(),
        }
    }

    async fn run(&mut self) -> Result<(), DiffStreamError> {
        self.snapshot_store =
            super::remote_workspace::snapshot_store(&self.args.db.pool, self.args.workspace_id)
                .await
                .map_err(io::Error::other)?;
        if self.snapshot_store.is_some() {
            // Remote assignments have no local worktree to watch. Refresh
            // on a new published tree or on a change to the development refs.
            self.refresh_snapshot().await?;
            let _ = self.tx.send(Ok(LogMsg::Ready)).await;
            loop {
                tokio::select! {
                    _ = self.tx.closed() => return Ok(()),
                    _ = tokio::time::sleep(REF_CHECK_INTERVAL) => {
                        let refs = self.read_refs().await?;
                        if self.last_refs.as_ref() != Some(&refs) {
                            self.reset_for_refs(refs).await?;
                        }
                    }
                }
            }
        }
        // Start watching before the snapshot so events racing the read are queued.
        let mut fs_watch = filesystem_watcher::async_watcher(self.args.worktree_path.clone()).ok();
        let mut index_watch = setup_git_watcher(&self.args.git_service, &self.args.worktree_path);
        self.refresh_snapshot().await?;
        let _ = self.tx.send(Ok(LogMsg::Ready)).await;
        let tick = REF_CHECK_INTERVAL;
        let mut reconcile = tokio::time::interval_at(tokio::time::Instant::now() + tick, tick);
        reconcile.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            let event = tokio::select! {
                event = async {
                    match &mut fs_watch {
                        Some((_, rx, _)) => rx.next().await,
                        None => std::future::pending().await,
                    }
                } => DiffEvent::Filesystem(event),
                event = async {
                    match &mut index_watch {
                        Some((_, rx)) => rx.changed().await.ok().map(|_| *rx.borrow_and_update()),
                        None => std::future::pending().await,
                    }
                } => DiffEvent::Index(event),
                _ = reconcile.tick() => DiffEvent::Reconcile,
                _ = self.tx.closed() => return Ok(()),
            };
            match event {
                DiffEvent::Filesystem(Some(Ok(events))) => {
                    let root = &fs_watch.as_ref().expect("received from watcher").2;
                    // A path-limited Git diff cannot reliably pair both sides of a rename.
                    let paths = extract_changed_paths(&events, root, &self.args.worktree_path);
                    if events.iter().all(|event| {
                        matches!(
                            event.kind,
                            notify::EventKind::Modify(notify::event::ModifyKind::Data(_))
                        )
                    }) && !paths.iter().any(|path| self.renamed_paths.contains(path))
                    {
                        if let Err(error) = self.handle_fs_paths(paths).await {
                            tracing::debug!("Incremental diff failed, retrying snapshot: {error}");
                            self.refresh_snapshot().await?;
                        }
                    } else {
                        self.refresh_snapshot().await?;
                    }
                }
                DiffEvent::Filesystem(_) => {
                    fs_watch = None;
                    self.refresh_snapshot().await?;
                }
                DiffEvent::Index(Some(true)) => self.refresh_snapshot().await?,
                DiffEvent::Index(_) => {
                    index_watch = None;
                    self.refresh_snapshot().await?;
                }
                DiffEvent::Reconcile => {
                    let refs = self.read_refs().await?;
                    let healthy = fs_watch.is_some() && index_watch.is_some();
                    let interval = if healthy {
                        DISCOVERY_INTERVAL
                    } else {
                        WATCH_RECOVERY_INTERVAL
                    };
                    if self.last_refs.as_ref() != Some(&refs) {
                        self.reset_for_refs(refs).await?;
                    } else if self.last_full_scan.elapsed() >= interval {
                        if fs_watch.is_none() {
                            fs_watch =
                                filesystem_watcher::async_watcher(self.args.worktree_path.clone())
                                    .ok();
                        }
                        if index_watch.is_none() {
                            index_watch =
                                setup_git_watcher(&self.args.git_service, &self.args.worktree_path);
                        }
                        if !healthy || self.paths_have_changed().await? {
                            self.reset_for_refs(refs).await?;
                        }
                        self.last_full_scan = tokio::time::Instant::now();
                    }
                }
            }
        }
    }

    async fn read_refs(&mut self) -> Result<(String, String, String), DiffStreamError> {
        let repo = WorkspaceRepo::find_by_workspace_and_repo_id(
            &self.args.db.pool,
            self.args.workspace_id,
            self.args.repo_id,
        )
        .await
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::other("Repository no longer attached"))?;
        let workspace = Workspace::find_by_id(&self.args.db.pool, self.args.workspace_id)
            .await
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("Workspace is unavailable"))?;
        let git = self.args.git_service.clone();
        let worktree = self.args.worktree_path.clone();
        let repo_path = self.args.repo_path.clone();
        let target = repo.target_branch;
        self.args.branch = workspace.branch;
        self.args.target_branch = target.clone();
        let store = self.snapshot_store.clone();
        if workspace.worktree_deleted
            || (store.is_none()
                && workspace
                    .container_ref
                    .as_deref()
                    .is_none_or(|root| worktree.parent() != Some(Path::new(root))))
            || (store.is_some()
                && super::remote_workspace::snapshot_store(
                    &self.args.db.pool,
                    self.args.workspace_id,
                )
                .await
                .map_err(io::Error::other)?
                    != store)
        {
            return Err(io::Error::other("Workspace moved or archived").into());
        }
        let branch = self.args.branch.clone();
        tokio::task::spawn_blocking(move || {
            let head = if let Some(store) = store {
                git::GitCli::new()
                    .git(
                        &store,
                        ["rev-parse", "--verify", "refs/lvk/published^{tree}"],
                    )
                    .map_err(io::Error::other)?
            } else {
                if !worktree_manager::WorktreeManager::owned_worktree_or_absent(
                    &repo_path, &worktree,
                )
                .map_err(io::Error::other)?
                {
                    return Err(io::Error::other("Worktree is unavailable").into());
                }
                git.get_head_info(&worktree)?.oid
            };
            let source = git.get_branch_oid(&repo_path, &branch)?;
            let target_oid = git.get_branch_oid(&repo_path, &target)?;
            Ok((head, source, target_oid))
        })
        .await?
    }

    async fn refresh_snapshot(&mut self) -> Result<(), DiffStreamError> {
        let refs = self.read_refs().await?;
        self.reset_for_refs(refs).await
    }

    async fn reset_for_refs(
        &mut self,
        refs: (String, String, String),
    ) -> Result<(), DiffStreamError> {
        if self.last_refs.as_ref() != Some(&refs) {
            let git = self.args.git_service.clone();
            let repo = self.args.repo_path.clone();
            let branch = self.args.branch.clone();
            let target = self.args.target_branch.clone();
            self.current_base_commit = Some(
                tokio::task::spawn_blocking(move || git.get_base_commit(&repo, &branch, &target))
                    .await??,
            );
        }
        self.reset_stream().await?;
        self.last_refs = Some(refs);
        self.last_full_scan = tokio::time::Instant::now();
        Ok(())
    }

    async fn paths_have_changed(&self) -> Result<bool, DiffStreamError> {
        let git = self.args.git_service.clone();
        let worktree = self.args.worktree_path.clone();
        let base = self.current_base_commit.clone().expect("initialized base");
        let known = self.last_paths.clone();
        tokio::task::spawn_blocking(move || {
            let paths = git.get_diff_file_paths(&worktree, &base)?;
            Ok(paths.len() != known.len()
                || paths
                    .into_iter()
                    .any(|path| known.get(&path) != Some(&path_stamp(&worktree.join(&path)))))
        })
        .await?
    }

    async fn send_patch(&self, patch: Patch) -> Result<bool, DiffStreamError> {
        if patch.0.is_empty() {
            return Ok(true);
        }
        Ok(self.tx.send(Ok(LogMsg::JsonPatch(patch))).await.is_ok())
    }

    async fn reset_stream(&mut self) -> Result<(), DiffStreamError> {
        self.cumulative.store(0, Ordering::Relaxed);

        let diffs = self.fetch_diffs().await?;
        let mut entries = HashMap::new();
        self.last_paths.clear();
        self.renamed_paths.clear();
        for mut diff in diffs {
            let raw_path = GitService::diff_path(&diff);
            for path in [diff.old_path.as_ref(), diff.new_path.as_ref()]
                .into_iter()
                .flatten()
            {
                if self.snapshot_store.is_some() {
                    continue;
                }
                self.last_paths.insert(
                    path.clone(),
                    path_stamp(&self.args.worktree_path.join(path)),
                );
                if matches!(
                    diff.change,
                    utils::diff::DiffChangeKind::Renamed | utils::diff::DiffChangeKind::Copied
                ) {
                    self.renamed_paths.insert(path.clone());
                }
            }
            if let Some(old) = diff.old_path {
                diff.old_path = Some(prefix_path(old, self.args.path_prefix.as_deref()));
            }
            if let Some(new) = diff.new_path {
                diff.new_path = Some(prefix_path(new, self.args.path_prefix.as_deref()));
            }
            diff.repo_id = Some(self.args.repo_id);

            entries.insert(raw_path, diff);
        }

        let repo_key = self.repo_key();
        let patch = ConversationPatch::replace_repo_diffs(&repo_key, entries);
        self.send_patch(patch).await?;

        Ok(())
    }

    async fn fetch_diffs(&self) -> Result<Vec<Diff>, DiffStreamError> {
        let git = self.args.git_service.clone();
        let worktree = self.args.worktree_path.clone();
        let base = self
            .current_base_commit
            .clone()
            .expect("base set before refreshing diffs");
        let cumulative = self.cumulative.clone();

        let snapshot_store = self.snapshot_store.clone();
        let repo_path = self.args.repo_path.clone();
        let placement = self.args.path_prefix.clone();
        tokio::task::spawn_blocking(move || {
            let diffs = if let Some(store) = snapshot_store {
                git.snapshot_diffs(
                    &repo_path,
                    &base,
                    &store,
                    &placement.ok_or_else(|| io::Error::other("Missing repository placement"))?,
                )?
            } else {
                git.get_diffs_with_binary_flags(&worktree, &base, None)?
            };
            let mut processed_diffs = Vec::with_capacity(diffs.len());
            for (mut diff, binary) in diffs {
                set_binary_line_counts(&mut diff, binary);
                apply_stream_omit_policy(&mut diff, &cumulative);
                processed_diffs.push(diff);
            }
            Ok(processed_diffs)
        })
        .await?
    }

    async fn handle_fs_paths(&mut self, changed_paths: Vec<String>) -> Result<(), DiffStreamError> {
        if changed_paths.is_empty() {
            return Ok(());
        }

        let git = self.args.git_service.clone();
        let worktree = self.args.worktree_path.clone();
        let base = self
            .current_base_commit
            .clone()
            .expect("base set before refreshing diffs");
        let cumulative = self.cumulative.clone();
        let prefix = self.args.path_prefix.clone();
        let repo_id = self.args.repo_id;
        let repo_path = self.args.repo_path.clone();

        let mut last_paths = std::mem::take(&mut self.last_paths);
        let (patch, last_paths) = tokio::task::spawn_blocking(move || {
            if !worktree_manager::WorktreeManager::owned_worktree_or_absent(&repo_path, &worktree)
                .map_err(io::Error::other)?
            {
                return Err(io::Error::other("Worktree is unavailable").into());
            }
            let patch = process_file_changes(
                &git,
                &worktree,
                &base,
                &changed_paths,
                &cumulative,
                prefix.as_deref(),
                repo_id,
                &mut last_paths,
            )?;
            Ok::<_, DiffStreamError>((patch, last_paths))
        })
        .await??;

        self.last_paths = last_paths;
        self.send_patch(patch).await?;
        Ok(())
    }

    fn repo_key(&self) -> String {
        self.args
            .path_prefix
            .clone()
            .unwrap_or_else(|| "_".to_string())
    }
}

fn path_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

fn prefix_path(path: String, prefix: Option<&str>) -> String {
    match prefix {
        Some(p) => format!("{p}/{path}"),
        None => path,
    }
}

fn apply_stream_omit_policy(diff: &mut Diff, sent_bytes: &Arc<AtomicUsize>) {
    let mut size = 0usize;
    if let Some(ref s) = diff.old_content {
        size += s.len();
    }
    if let Some(ref s) = diff.new_content {
        size += s.len();
    }

    if size == 0 {
        return;
    }

    let current = sent_bytes.load(Ordering::Relaxed);
    if current.saturating_add(size) > MAX_CUMULATIVE_DIFF_BYTES {
        omit_diff_contents(diff);
    } else {
        let _ = sent_bytes.fetch_add(size, Ordering::Relaxed);
    }
}

fn omit_diff_contents(diff: &mut Diff) {
    diff.old_content = None;
    diff.new_content = None;
    diff.content_omitted = true;
}

// Line counts are text-only. A classified binary is a known zero.
fn set_binary_line_counts(diff: &mut Diff, binary: bool) {
    if binary {
        diff.additions = Some(0);
        diff.deletions = Some(0);
    }
}

fn extract_changed_paths(
    events: &[DebouncedEvent],
    canonical_worktree_path: &Path,
    worktree_path: &Path,
) -> Vec<String> {
    events
        .iter()
        .flat_map(|event| &event.paths)
        .filter_map(|path| {
            path.strip_prefix(canonical_worktree_path)
                .or_else(|_| path.strip_prefix(worktree_path))
                .ok()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
        })
        .filter(|s| !s.is_empty())
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn process_file_changes(
    git_service: &GitService,
    worktree_path: &Path,
    base_commit: &Commit,
    changed_paths: &[String],
    cumulative_bytes: &Arc<AtomicUsize>,
    path_prefix: Option<&str>,
    repo_id: Uuid,
    last_paths: &mut PathStamps,
) -> Result<Patch, DiffStreamError> {
    let path_filter: Vec<&str> = changed_paths.iter().map(|s| s.as_str()).collect();
    let current_diffs =
        git_service.get_diffs_with_binary_flags(worktree_path, base_commit, Some(&path_filter))?;

    let mut ops = Vec::new();
    let mut files_with_diffs = HashSet::new();

    for (mut diff, binary) in current_diffs {
        set_binary_line_counts(&mut diff, binary);
        let raw_file_path = GitService::diff_path(&diff);
        files_with_diffs.insert(raw_file_path.clone());
        last_paths.insert(
            raw_file_path.clone(),
            path_stamp(&worktree_path.join(&raw_file_path)),
        );
        apply_stream_omit_policy(&mut diff, cumulative_bytes);

        if let Some(old) = diff.old_path {
            diff.old_path = Some(prefix_path(old, path_prefix));
        }
        if let Some(new) = diff.new_path {
            diff.new_path = Some(prefix_path(new, path_prefix));
        }
        diff.repo_id = Some(repo_id);

        let repo_key = path_prefix.unwrap_or("_");
        let patch = ConversationPatch::add_repo_diff(repo_key, &raw_file_path, diff);
        ops.extend(patch.0);
    }

    for changed_path in changed_paths {
        if !files_with_diffs.contains(changed_path) {
            last_paths.remove(changed_path);
            let repo_key = path_prefix.unwrap_or("_");
            let patch = ConversationPatch::remove_repo_diff(repo_key, changed_path);
            ops.extend(patch.0);
        }
    }

    Ok(Patch(ops))
}

/// Watch the worktree-specific gitdir so atomic replacements of index and HEAD
/// continue to be observed. Other Git metadata writes do not invalidate diffs.
fn setup_git_watcher(
    git: &GitService,
    worktree_path: &Path,
) -> Option<(
    Debouncer<RecommendedWatcher, RecommendedCache>,
    tokio::sync::watch::Receiver<bool>,
)> {
    let gitdir = git.get_git_dir(worktree_path).ok()?;
    let head = gitdir.join("HEAD");
    let index = gitdir.join("index");
    let (tx, rx) = tokio::sync::watch::channel(true);
    let mut debouncer = new_debouncer(
        Duration::from_millis(200),
        None,
        move |res: DebounceEventResult| match res {
            Ok(events)
                if events.iter().any(|event| {
                    !event.kind.is_access()
                        && event
                            .paths
                            .iter()
                            .any(|path| path == &head || path == &index)
                }) =>
            {
                tx.send_if_modified(|healthy| *healthy);
            }
            Err(_) => {
                let _ = tx.send(false);
            }
            _ => {}
        },
    )
    .ok()?;
    debouncer.watch(&gitdir, RecursiveMode::NonRecursive).ok()?;
    Some((debouncer, rx))
}

#[cfg(test)]
#[path = "diff_stats_tests.rs"]
mod diff_stats_tests;
