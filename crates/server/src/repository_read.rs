//! Shared read service for HTTP/stdio and remote MCP. Only registered roots.
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};

use anyhow::{Result, ensure};
use db::models::{repo::Repo, workspace::Workspace, workspace_repo::WorkspaceRepo};
use git::repository_read::{self as engine, QueryRequest, Request, Target};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;
use utils::mcp_error::{Category, Diagnostic, Outcome};

async fn root(pool: &SqlitePool, request: &Request) -> Result<(PathBuf, Option<(String, String)>)> {
    let mut branches = None;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id=?)")
        .bind(request.project_id)
        .fetch_one(pool)
        .await?;
    ensure!(exists, "Project does not exist");
    ensure!(
        crate::routes::local_remote::project_associated_repository_ids(pool, request.project_id)
            .await?
            .contains(&request.repository_id),
        "Repository does not belong to Project"
    );
    let repo = Repo::find_by_id(pool, request.repository_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("Repository not found"))?;
    let path = match &request.target {
        Target::Commit { .. } => repo.path,
        Target::Workspace { workspace_id } => {
            let linked: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM local_workspace_links l JOIN local_issues i ON i.id=l.issue_id AND i.project_id=l.project_id WHERE l.workspace_id=? AND l.project_id=?)")
                .bind(workspace_id).bind(request.project_id).fetch_one(pool).await?;
            ensure!(linked, "Workspace does not belong to Project");
            let membership = WorkspaceRepo::find_by_workspace_and_repo_id(
                pool,
                *workspace_id,
                request.repository_id,
            )
            .await?
            .ok_or_else(|| anyhow::anyhow!("Repository does not belong to Workspace"))?;
            let repo =
                WorkspaceRepo::find_repo_for_workspace(pool, *workspace_id, request.repository_id)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("Repository not found in Workspace"))?;
            let workspace = Workspace::find_by_id(pool, *workspace_id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("Workspace not found"))?;
            ensure!(!workspace.worktree_deleted, "Workspace checkout deleted");
            branches = Some((workspace.branch.clone(), membership.target_branch));
            if workspace.is_direct_folder() {
                repo.path
            } else {
                PathBuf::from(
                    workspace
                        .container_ref
                        .ok_or_else(|| anyhow::anyhow!("Workspace checkout unavailable"))?,
                )
                .join(repo.worktree_name())
            }
        }
    };
    let path = path.canonicalize()?;
    ensure!(path.is_dir(), "Repository unavailable");
    Ok((path, branches))
}
const QUERY_SLOTS: usize = 2;

fn query_error(category: Category, message: &'static str) -> anyhow::Error {
    let mut diagnostic = Diagnostic::new(category, Outcome::Failed);
    diagnostic.recovery = "retry_read";
    diagnostic.message = message;
    diagnostic.into()
}

fn admit(slots: &Arc<Semaphore>) -> Result<OwnedSemaphorePermit> {
    slots.clone().try_acquire_owned().map_err(|_| {
        query_error(
            Category::Busy,
            "Repository query workers are busy; retry the read",
        )
    })
}

struct QueuedWorker {
    permit: Arc<Mutex<Option<OwnedSemaphorePermit>>>,
    abort: tokio::task::AbortHandle,
}

impl Drop for QueuedWorker {
    fn drop(&mut self) {
        // Tokio may leave an aborted blocking closure queued until a thread is free.
        // Return the permit here if that closure has yet to take ownership of it.
        let permit = self
            .permit
            .lock()
            .expect("query permit lock poisoned")
            .take();
        drop(permit);
        self.abort.abort();
    }
}

pub(crate) async fn run_query_worker<T: Send + 'static>(
    slots: &Arc<Semaphore>,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let permit = Arc::new(Mutex::new(Some(admit(slots)?)));
    let worker_permit = permit.clone();
    let task = tokio::task::spawn_blocking(move || {
        let _permit = worker_permit
            .lock()
            .expect("query permit lock poisoned")
            .take()
            .ok_or_else(|| {
                query_error(
                    Category::Unavailable,
                    "Repository query cancelled before the worker started",
                )
            })?;
        work()
    });
    let _queued = QueuedWorker {
        permit,
        abort: task.abort_handle(),
    };
    task.await?
}

pub(crate) async fn query(pool: &SqlitePool, request: QueryRequest) -> Result<Value> {
    query_cancellable(pool, request, CancellationToken::new()).await
}

pub(crate) async fn query_cancellable(
    pool: &SqlitePool,
    request: QueryRequest,
    cancellation: CancellationToken,
) -> Result<Value> {
    static SLOTS: std::sync::LazyLock<Arc<Semaphore>> =
        std::sync::LazyLock::new(|| Arc::new(Semaphore::new(QUERY_SLOTS)));

    let started = Instant::now();
    let cancellation = cancellation.child_token();
    let _cancel_on_drop = cancellation.clone().drop_guard();
    let query = async {
        let (request, root, source) = match request {
            QueryRequest::Project(request) => {
                let registration = root(pool, &request).await?;
                (request, registration, None)
            }
            QueryRequest::Bundled(request) => {
                let source = crate::bundled_source::current()?;
                let request = bundled_target(&source, request)?;
                let path = source.path.clone();
                (request, (path, None), Some(source))
            }
        };

        let mut metadata = match &source {
            Some(source) => json!({"source":source}),
            None => json!({"project_id":request.project_id,"repository_id":request.repository_id}),
        };
        // Reserve a full nanosecond timestamp before the engine budgets any rows.
        metadata["observed_at"] = json!("0000-00-00T00:00:00.000000000Z");
        let metadata_bytes = metadata.to_string().len();
        let owned_root = root.clone();
        let owned_request = request.clone();
        let worker_cancel = cancellation.clone();
        let mut value = run_query_worker(&SLOTS, move || {
            let branches = owned_root
                .1
                .as_ref()
                .map(|(branch, target)| (branch.as_str(), target.as_str()));
            engine::read_controlled(
                &owned_root.0,
                &owned_request,
                branches,
                metadata_bytes,
                started,
                || worker_cancel.is_cancelled(),
            )
        })
        .await?;
        if source.is_none() {
            ensure!(
                self::root(pool, &request).await? == root,
                "Repository registration changed during read"
            );
        }
        metadata["observed_at"] = json!(chrono::Utc::now());
        let result = value
            .as_object_mut()
            .expect("repository result is an object");
        result.extend(std::mem::take(
            metadata
                .as_object_mut()
                .expect("repository metadata is an object"),
        ));
        ensure!(
            value.to_string().len() <= engine::OUTPUT,
            "Repository query response exceeds output budget"
        );
        Ok(value)
    };
    let deadline = tokio::time::Instant::from_std(started + engine::DEADLINE + engine::FINALIZE);
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => Err(query_error(Category::Unavailable, "Repository query cancelled")),
        result = tokio::time::timeout_at(deadline, query) => result.map_err(|_| {
            query_error(Category::Unavailable, "Repository query time_limit expired before the result could be verified")
        })?,
    }
}

fn bundled_target(
    source: &crate::bundled_source::SourceInfo,
    request: git::repository_read::BundledRequest,
) -> Result<Request> {
    let target = request.target.unwrap_or_else(|| Target::Commit {
        r#ref: source.commit.clone(),
    });
    ensure!(
        matches!(target, Target::Commit { .. }),
        "Bundled LVK source supports commit mode only"
    );
    // A distinct identity binds continuation cursors without extending Project access.
    Ok(Request {
        project_id: uuid::Uuid::nil(),
        repository_id: uuid::Uuid::nil(),
        target,
        operation: request.operation,
        limit: request.limit,
        cursor: request.cursor,
        expected_revision: request.expected_revision,
    })
}

#[cfg(test)]
pub(crate) async fn read(pool: &SqlitePool, request: Request) -> Result<Value> {
    query(pool, request.into()).await
}

#[cfg(test)]
mod bundled_tests {
    use git::repository_read::BundledRequest;

    use super::*;

    #[test]
    fn query_slots_report_busy_and_reopen_on_release() {
        let slots = Arc::new(Semaphore::new(QUERY_SLOTS));
        let one = admit(&slots).unwrap();
        let two = admit(&slots).unwrap();
        let error = admit(&slots).unwrap_err();
        let diagnostic = error.downcast_ref::<Diagnostic>().unwrap();
        assert_eq!(diagnostic.category, Category::Busy);
        assert_eq!(diagnostic.recovery, "retry_read");
        drop(one);
        assert!(admit(&slots).is_ok());
        drop(two);
    }

    #[test]
    fn dropping_or_timing_out_queued_query_reopens_slot_before_pool_drains() {
        use std::{
            sync::atomic::{AtomicBool, Ordering},
            time::Duration,
        };

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let (started, worker_started) = tokio::sync::oneshot::channel();
            let (unblock, worker_blocked) = tokio::sync::oneshot::channel();
            let blocking = tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                let _ = worker_blocked.blocking_recv();
            });
            worker_started.await.unwrap();
            let slots = Arc::new(Semaphore::new(1));
            let ran = Arc::new(AtomicBool::new(false));
            for timed_out in [false, true] {
                let worker_ran = ran.clone();
                let mut queued = Box::pin(run_query_worker(&slots, move || {
                    worker_ran.store(true, Ordering::Relaxed);
                    Ok(())
                }));
                assert!(futures_util::poll!(queued.as_mut()).is_pending());
                assert!(admit(&slots).is_err());
                if timed_out {
                    assert!(
                        tokio::time::timeout(Duration::from_millis(20), queued)
                            .await
                            .is_err()
                    );
                } else {
                    drop(queued);
                }
                assert!(
                    admit(&slots).is_ok(),
                    "queued query must release before the blocking pool drains"
                );
            }

            unblock.send(()).unwrap();
            blocking.await.unwrap();
            run_query_worker(&slots, || Ok(())).await.unwrap();
            assert!(!ran.load(Ordering::Relaxed));

            let (started, worker_started) = tokio::sync::oneshot::channel();
            let (unblock, release_worker) = tokio::sync::oneshot::channel();
            let active_slots = slots.clone();
            let active = tokio::spawn(async move {
                run_query_worker(&active_slots, move || {
                    started.send(()).unwrap();
                    let _ = release_worker.blocking_recv();
                    Ok(())
                })
                .await
            });
            worker_started.await.unwrap();
            active.abort();
            assert!(active.await.unwrap_err().is_cancelled());
            assert!(admit(&slots).is_err(), "running queries retain their slots");
            unblock.send(()).unwrap();
            let _permit = slots.acquire().await.unwrap();
        });
    }

    #[tokio::test]
    async fn cancelled_query_returns_a_safe_diagnostic_before_opening_the_source() {
        let pool = SqlitePool::connect_lazy("sqlite::memory:").unwrap();
        let request =
            serde_json::from_value(json!({"source":"lvk","operation":{"kind":"list"}})).unwrap();
        let cancellation = CancellationToken::new();
        cancellation.cancel();
        let error = query_cancellable(&pool, request, cancellation)
            .await
            .unwrap_err();
        let diagnostic = error.downcast_ref::<Diagnostic>().unwrap();
        assert_eq!(diagnostic.category, Category::Unavailable);
        assert_eq!(diagnostic.message, "Repository query cancelled");
    }

    #[test]
    fn bundled_object_reads_share_budgets_history_and_ignore_dirty_worktree() {
        let temp = tempfile::tempdir().unwrap();
        let repo = git2::Repository::init(temp.path()).unwrap();
        let sig = git2::Signature::now("Author", "author@example.invalid").unwrap();
        let commit = |text: &str, message: &str, parent: Option<git2::Oid>| {
            std::fs::write(temp.path().join("guide.md"), text).unwrap();
            let mut index = repo.index().unwrap();
            index.add_path(std::path::Path::new("guide.md")).unwrap();
            let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
            let parents: Vec<_> = parent
                .map(|id| repo.find_commit(id).unwrap())
                .into_iter()
                .collect();
            let refs: Vec<_> = parents.iter().collect();
            repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &refs)
                .unwrap()
        };
        let first = commit("Original help\n", "Explain the original problem", None);
        let head = commit("Current help\n", "Update general help", Some(first));
        let source = crate::bundled_source::SourceInfo {
            path: temp.path().to_owned(),
            build_revision: head.to_string(),
            commit: head.to_string(),
            history_scope: "fixture ancestors",
        };
        std::fs::write(temp.path().join("guide.md"), "dirty content\n").unwrap();
        let read = |input: Value| -> Result<Value> {
            let request: BundledRequest = serde_json::from_value(input).unwrap();
            engine::read(&source.path, &bundled_target(&source, request)?)
        };
        let current = read(json!({"source":"lvk","operation":{"kind":"read","path":"guide.md","start_line":1,"end_line":1}})).unwrap();
        assert_eq!(current["items"][0]["lines"][0], "Current help");
        assert_eq!(current["source_head"], head.to_string());
        let old = read(json!({"source":"lvk","target":{"mode":"commit","ref":first.to_string()},"operation":{"kind":"read","path":"guide.md","start_line":1,"end_line":1}})).unwrap();
        assert_eq!(old["items"][0]["lines"][0], "Original help");
        let list = read(json!({"source":"lvk","operation":{"kind":"list"}})).unwrap();
        assert!(list.to_string().contains("guide.md"));
        let grep = read(json!({"source":"lvk","operation":{"kind":"grep","query":"Current","syntax":"literal","case_sensitive":true,"output":"content"}})).unwrap();
        assert!(grep.to_string().contains("Current help"));
        let log = read(json!({"source":"lvk","operation":{"kind":"log","base":null}})).unwrap();
        assert!(log.to_string().contains("Explain the original problem"));
        let diff = read(json!({"source":"lvk","target":{"mode":"commit","ref":head.to_string()},"operation":{"kind":"diff","comparison":"direct","base":null,"end":null,"parent":null,"path":"guide.md"}})).unwrap();
        assert!(diff.to_string().contains("Original help"));
        assert!(diff.to_string().contains("Current help"));
        assert!(read(json!({"source":"lvk","target":{"mode":"workspace","workspace_id":uuid::Uuid::new_v4()},"operation":{"kind":"list"}})).is_err());
        assert!(read(json!({"source":"lvk","operation":{"kind":"read","path":"../outside","start_line":1,"end_line":1}})).is_err());
    }

    #[test]
    fn bundled_selector_cannot_become_an_arbitrary_path_or_project_bypass() {
        for input in [
            json!({"source":"/repos/private","operation":{"kind":"list"}}),
            json!({"source":"lvk","path":"/repos/private","operation":{"kind":"list"}}),
            json!({"source":"lvk","project_id":uuid::Uuid::new_v4(),"operation":{"kind":"list"}}),
            json!({"source":"lvk","repository_id":uuid::Uuid::new_v4(),"operation":{"kind":"list"}}),
        ] {
            assert!(serde_json::from_value::<QueryRequest>(input).is_err());
        }
    }
}
