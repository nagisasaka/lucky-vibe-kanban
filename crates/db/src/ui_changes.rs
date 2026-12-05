//! Commit-completion invalidations for the legacy UI projections and Issue search.
//!
//! Use `commit` at the owner of a pool-owned transaction, including for
//! single-statement writes and uncertain commit outcomes. Transaction helpers
//! leave completion to their owner. These
//! are wakeups, not row events: subscribers read committed state and retain their
//! previous snapshot to identify deletions, including cascades. A watch channel
//! coalesces bursts without losing the obligation to refresh.
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, Weak},
};

use sqlx::{SqlitePool, sqlite::SqliteConnectOptions};
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Clone, Copy, Debug)]
pub enum UiChange {
    Workspaces,
    WorkspaceSessions(Uuid),
    ExecutionProcesses,
    Scratch,
    IssueSearch,
    All,
}

struct PoolSubscriptions {
    // SQLx clones this Arc when a pool is cloned. Weak ownership keeps a test or
    // stopped instance from being retained by the process-local registry.
    options: Weak<SqliteConnectOptions>,
    workspaces: watch::Sender<()>,
    workspace_sessions: HashMap<Uuid, watch::Sender<()>>,
    execution_processes: watch::Sender<()>,
    scratch: watch::Sender<()>,
    issue_search: watch::Sender<()>,
    all: watch::Sender<()>,
}

static SUBSCRIPTIONS: LazyLock<Mutex<Vec<PoolSubscriptions>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

impl PoolSubscriptions {
    fn new(options: &Arc<SqliteConnectOptions>) -> Self {
        Self {
            options: Arc::downgrade(options),
            workspaces: watch::channel(()).0,
            workspace_sessions: HashMap::new(),
            execution_processes: watch::channel(()).0,
            scratch: watch::channel(()).0,
            issue_search: watch::channel(()).0,
            all: watch::channel(()).0,
        }
    }

    fn matches(&self, options: &Arc<SqliteConnectOptions>) -> bool {
        self.options.ptr_eq(&Arc::downgrade(options))
    }
}

/// Subscribe before reading the initial snapshot. Mark a notification seen
/// before, never after, its associated read so commits during that read remain
/// pending. The same pool must be used by the mutation and the subscription;
/// separate instances (including independent in-memory test DBs) stay isolated.
pub fn subscribe(pool: &SqlitePool, change: UiChange) -> watch::Receiver<()> {
    let options = pool.connect_options();
    let mut entries = SUBSCRIPTIONS
        .lock()
        .expect("UI subscriptions lock poisoned");
    entries.retain(|entry| entry.options.strong_count() != 0);
    let index = match entries.iter().position(|entry| entry.matches(&options)) {
        Some(index) => index,
        None => {
            entries.push(PoolSubscriptions::new(&options));
            entries.len() - 1
        }
    };
    let entry = &mut entries[index];
    match change {
        UiChange::Workspaces => entry.workspaces.subscribe(),
        UiChange::WorkspaceSessions(id) => {
            entry
                .workspace_sessions
                .retain(|_, tx| tx.receiver_count() != 0);
            entry
                .workspace_sessions
                .entry(id)
                .or_insert_with(|| watch::channel(()).0)
                .subscribe()
        }
        UiChange::ExecutionProcesses => entry.execution_processes.subscribe(),
        UiChange::Scratch => entry.scratch.subscribe(),
        UiChange::IssueSearch => entry.issue_search.subscribe(),
        UiChange::All => entry.all.subscribe(),
    }
}

/// Wake the existing UI projection after successful persistence. No DB access,
/// blocking send, async task, retry, or notification of uncommitted row values.
pub fn notify(pool: &SqlitePool, change: UiChange) {
    let options = pool.connect_options();
    let entries = SUBSCRIPTIONS
        .lock()
        .expect("UI subscriptions lock poisoned");
    let Some(entry) = entries.iter().find(|entry| entry.matches(&options)) else {
        // The first subscriber will read the current committed snapshot.
        return;
    };
    match change {
        UiChange::Workspaces => {
            entry.workspaces.send_replace(());
        }
        UiChange::WorkspaceSessions(id) => {
            if let Some(tx) = entry.workspace_sessions.get(&id) {
                tx.send_replace(());
            }
            return;
        }
        UiChange::ExecutionProcesses => {
            entry.execution_processes.send_replace(());
            entry.workspaces.send_replace(());
        }
        UiChange::Scratch => {
            entry.scratch.send_replace(());
        }
        UiChange::IssueSearch => {
            entry.issue_search.send_replace(());
            return;
        }
        UiChange::All => {
            entry.workspaces.send_replace(());
            entry.execution_processes.send_replace(());
            entry.scratch.send_replace(());
        }
    }
    entry.all.send_replace(());
}

/// Finish a pool-owned transaction and then invalidate its UI projection.
/// An error can mean the commit outcome is unknown. Refreshing committed state
/// is safe even when SQLite rejected the commit: it emits no invented success.
/// The task owns completion so cancellation of the request cannot leave a
/// committed transaction without its refresh. This does not retry the write.
pub async fn commit(
    transaction: sqlx::Transaction<'static, sqlx::Sqlite>,
    pool: &SqlitePool,
    change: UiChange,
) -> Result<(), sqlx::Error> {
    commit_many(transaction, pool, [change]).await
}

pub async fn commit_many(
    transaction: sqlx::Transaction<'static, sqlx::Sqlite>,
    pool: &SqlitePool,
    changes: impl IntoIterator<Item = UiChange> + Send + 'static,
) -> Result<(), sqlx::Error> {
    let pool = pool.clone();
    tokio::spawn(async move {
        let result = transaction.commit().await;
        for change in changes {
            // A Session wakeup carries no rows. Re-read on uncertain outcomes
            // too, but avoid a list fetch for a definitely rejected commit.
            if !matches!(change, UiChange::WorkspaceSessions(_))
                || !result
                    .as_ref()
                    .is_err_and(crate::commit_definitely_rejected)
            {
                notify(&pool, change);
            }
        }
        result
    })
    .await
    .map_err(|error| sqlx::Error::Protocol(format!("UI transaction completion failed: {error}")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cloned_pool_shares_wakeups_but_other_databases_do_not() {
        let pool = SqlitePool::connect_lazy("sqlite::memory:").unwrap();
        let other = SqlitePool::connect_lazy("sqlite::memory:").unwrap();
        let mut workspaces = subscribe(&pool, UiChange::Workspaces);
        let processes = subscribe(&pool, UiChange::ExecutionProcesses);
        let scratch = subscribe(&pool, UiChange::Scratch);
        let unrelated = subscribe(&other, UiChange::All);
        notify(&pool.clone(), UiChange::ExecutionProcesses);
        assert!(workspaces.has_changed().unwrap());
        assert!(processes.has_changed().unwrap());
        assert!(!scratch.has_changed().unwrap());
        assert!(!unrelated.has_changed().unwrap());
        workspaces.borrow_and_update();
        // A commit arriving while its predecessor's snapshot is being read
        // must leave another refresh pending.
        notify(&pool, UiChange::Workspaces);
        assert!(workspaces.has_changed().unwrap());
    }

    #[tokio::test]
    async fn session_wakeups_are_scoped_to_the_pool_and_workspace() {
        let pool = SqlitePool::connect_lazy("sqlite::memory:").unwrap();
        let other_pool = SqlitePool::connect_lazy("sqlite::memory:").unwrap();
        let target = UiChange::WorkspaceSessions(Uuid::new_v4());
        let other_workspace = subscribe(&pool, UiChange::WorkspaceSessions(Uuid::new_v4()));
        let other_host = subscribe(&other_pool, target);
        let global = subscribe(&pool, UiChange::All);
        let mut first = subscribe(&pool, target);
        let second = subscribe(&pool, target);
        notify(&pool, target);
        notify(&pool, target);
        assert!(first.has_changed().unwrap());
        first.borrow_and_update();
        assert!(!first.has_changed().unwrap());
        assert!(second.has_changed().unwrap());
        for unaffected in [other_workspace, other_host, global] {
            assert!(!unaffected.has_changed().unwrap());
        }
    }

    #[tokio::test]
    async fn rejected_commit_refreshes_without_exposing_rolled_back_rows() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql("PRAGMA foreign_keys=ON; CREATE TABLE parent(id PRIMARY KEY); CREATE TABLE child(id PRIMARY KEY, parent REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED);")
            .execute(&pool).await.unwrap();
        let mut rx = subscribe(&pool, UiChange::Workspaces);
        let scope = UiChange::WorkspaceSessions(Uuid::new_v4());
        let sessions = subscribe(&pool, scope);
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("INSERT INTO child VALUES(1,999)")
            .execute(&mut *tx)
            .await
            .unwrap();
        assert!(!rx.has_changed().unwrap());
        assert!(
            commit_many(tx, &pool, [UiChange::Workspaces, scope])
                .await
                .is_err()
        );
        rx.changed().await.unwrap();
        assert!(!sessions.has_changed().unwrap());
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM child")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
        pool.close().await;
    }

    #[tokio::test]
    async fn caller_cancellation_does_not_cancel_commit_refresh() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE changes(value)")
            .execute(&pool)
            .await
            .unwrap();
        let mut rx = subscribe(&pool, UiChange::Workspaces);
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("INSERT INTO changes VALUES(1)")
            .execute(&mut *tx)
            .await
            .unwrap();
        {
            let completion = commit(tx, &pool, UiChange::Workspaces);
            futures::pin_mut!(completion);
            // Poll once to hand transaction ownership to its completion task,
            // then cancel the caller while the child has not yet been polled.
            assert!(futures::poll!(completion).is_pending());
        }
        tokio::time::timeout(std::time::Duration::from_secs(5), rx.changed())
            .await
            .unwrap()
            .unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM changes")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
        pool.close().await;
    }

    #[tokio::test]
    async fn cancelled_model_dml_rolls_back_before_commit_in_delete_and_wal() {
        use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

        use crate::models::scratch::{CreateScratch, Scratch, ScratchPayload};
        for mode in [SqliteJournalMode::Delete, SqliteJournalMode::Wal] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory
                .path()
                .canonicalize()
                .unwrap()
                .join("cancel.sqlite");
            eprintln!("disposable cancellation DB: {} ({mode:?})", path.display());
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(
                    SqliteConnectOptions::new()
                        .filename(&path)
                        .create_if_missing(true)
                        .journal_mode(mode),
                )
                .await
                .unwrap();
            sqlx::raw_sql(include_str!(
                "../migrations/20251120000001_refactor_to_scratch.sql"
            ))
            .execute(&pool)
            .await
            .unwrap();
            let (entered, reached) = tokio::sync::oneshot::channel();
            let (release, resume) = std::sync::mpsc::channel();
            {
                let mut connection = pool.acquire().await.unwrap();
                let mut handle = connection.lock_handle().await.unwrap();
                let mut entered = Some(entered);
                // A test-only hook makes the cancellation point deterministic:
                // the SQL worker has entered DML but cannot finish it yet.
                handle.set_preupdate_hook(move |_| {
                    if let Some(entered) = entered.take() {
                        let _ = entered.send(());
                        let _ = resume.recv_timeout(std::time::Duration::from_secs(5));
                    }
                });
            }
            let changes = subscribe(&pool, UiChange::Scratch);
            let writer_pool = pool.clone();
            let writer = tokio::spawn(async move {
                let payload: ScratchPayload = serde_json::from_value(serde_json::json!({
                    "type": "WORKSPACE_NOTES", "data": {"content":"cancelled"}
                }))
                .unwrap();
                Scratch::create(
                    &writer_pool,
                    uuid::Uuid::new_v4(),
                    &CreateScratch { payload },
                )
                .await
            });
            tokio::time::timeout(std::time::Duration::from_secs(5), reached)
                .await
                .unwrap()
                .unwrap();
            writer.abort();
            assert!(writer.await.unwrap_err().is_cancelled());
            release.send(()).unwrap();
            // Reacquiring the only connection waits for its queued rollback.
            let count: i64 = sqlx::query_scalar("SELECT count(*) FROM scratch")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(count, 0);
            assert!(!changes.has_changed().unwrap());
            pool.close().await;
        }
    }
}
