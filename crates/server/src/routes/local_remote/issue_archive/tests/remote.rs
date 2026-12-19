use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
};

use db::models::workspace_assignment::Assignment;
use services::services::remote_workspace::{store_path, transport};

use super::*;

#[derive(Default)]
struct Worker {
    connected: AtomicBool,
    checks: AtomicUsize,
    deleted: AtomicBool,
    requests: Mutex<Vec<(String, Uuid)>>,
}

#[async_trait::async_trait]
impl transport::Transport for Worker {
    async fn online(&self, worker: Uuid) -> bool {
        if worker.is_nil() {
            return false;
        }
        self.checks.fetch_add(1, SeqCst);
        self.connected.load(SeqCst)
    }

    async fn call(
        &self,
        _: &transport::Target,
        method: &str,
        input: Value,
        _: Option<&Path>,
        _: Option<&Path>,
    ) -> anyhow::Result<Value> {
        self.requests
            .lock()
            .await
            .push((method.into(), serde_json::from_value(input[0].clone())?));
        Ok(json!(self.deleted.load(SeqCst)))
    }
}

async fn place(pool: &SqlitePool, id: Uuid, worker: Uuid) -> anyhow::Result<Assignment> {
    sqlx::query("UPDATE workspaces SET container_ref=NULL WHERE id=?")
        .bind(id)
        .execute(pool)
        .await?;
    Assignment::assign(pool, id, worker, Uuid::new_v4())
        .await?
        .synced(pool)
        .await?;
    Ok(Assignment::find(pool, id).await?.unwrap())
}

#[tokio::test]
async fn both_ui_confirmations_require_exact_risks_before_any_reservation() -> anyhow::Result<()> {
    let (_root, pool, ws, repo, session) = fixture().await;
    let (project, issue, _) = issue(&pool, ProjectStatusKind::Ready).await;
    let worker = Arc::new(Worker::default());
    transport::register(&pool, worker.clone());
    let a = place(&pool, ws.id, Uuid::new_v4()).await?;
    let ws = Workspace::find_by_id(&pool, ws.id).await?.unwrap();
    let other = Workspace::create(
        &pool,
        &CreateWorkspace {
            branch: "other".into(),
            name: None,
        },
        Uuid::new_v4(),
    )
    .await?;
    let b = place(&pool, other.id, Uuid::nil()).await?;
    link(&pool, ws.id, project, issue).await;
    link(&pool, other.id, project, issue).await;
    let scope = ConfirmationScope::Local;
    for group in [false, true] {
        let [run, turn, attempt] = std::array::from_fn(|_| Uuid::new_v4());
        for change in ["connect", "disconnect", "finish", "collect"] {
            let request = if group {
                prepare(&pool, project, issue, true).await
            } else {
                let prepared = archive::prepare_scoped(&pool, &ws, scope.clone(), true).await?;
                Confirm {
                    project_id: project,
                    confirmation_token: prepared.confirmation_token,
                    request_id: Uuid::new_v4(),
                }
            };
            match change {
                "connect" => worker.connected.store(true, SeqCst),
                "disconnect" => worker.connected.store(false, SeqCst),
                "finish" => {
                    sqlx::query("INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,status,request_envelope) VALUES(?,?,?,?,?,?,1,1,'CODEX','codex','isolated_worktree','/fixture','succeeded','{}')")
                        .bind(run).bind(session.id).bind(ws.id).bind(Uuid::new_v4()).bind(run.to_string()).bind(run).execute(&pool).await?;
                    sqlx::query("INSERT INTO agent_turns(id,agent_run_id,request_id,intent) VALUES(?,?,?,'initial')").bind(turn).bind(run).bind(run).execute(&pool).await?;
                    sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,attempt_number,mode,transport,schema_version,payload_version,capability_snapshot,request_envelope,status,worker_id,assignment_generation) VALUES(?,?,?,?,?,1,'launch','stdio_rpc',1,1,'{}','{}','succeeded',?,?)")
                        .bind(attempt).bind(run).bind(turn).bind(attempt).bind(attempt.to_string()).bind(a.worker_id).bind(a.generation).execute(&pool).await?;
                }
                _ => {
                    a.record(
                        &mut *pool.acquire().await?,
                        attempt,
                        &[(repo.id, "sha".into())].into(),
                    )
                    .await?
                }
            }
            let rejected = if group {
                archive_scoped(&pool, issue, &request, scope.clone(), |_| async {
                    Ok(true)
                })
                .await
                .is_err()
            } else {
                archive::archive_scoped(
                    &pool,
                    ws.id,
                    request.confirmation_token,
                    scope.clone(),
                    || async { Ok(true) },
                )
                .await
                .is_err()
            };
            assert!(rejected, "group={group} {change}");
            assert_eq!(worker.checks.swap(0, SeqCst), 2);
            assert!(worker.requests.lock().await.is_empty());
            a.check(&pool).await?;
            b.check(&pool).await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn mixed_archive_failure_retains_snapshots_until_each_commit() -> anyhow::Result<()> {
    if !archive::tests::in_retry_test_instance() {
        return Ok(());
    }
    let (_root, pool, ws, _, _) = fixture().await;
    let (project, issue, _) = issue(&pool, ProjectStatusKind::Ready).await;
    let worker = Arc::new(Worker::default());
    worker.connected.store(true, SeqCst);
    transport::register(&pool, worker.clone());
    let a = place(&pool, ws.id, Uuid::nil()).await?;
    let other = Workspace::create(
        &pool,
        &CreateWorkspace {
            branch: "other".into(),
            name: None,
        },
        Uuid::new_v4(),
    )
    .await?;
    let b = place(&pool, other.id, Uuid::new_v4()).await?;
    for item in [&a, &b] {
        link(&pool, item.workspace_id, project, issue).await;
        std::fs::create_dir_all(store_path(item))?;
        std::fs::write(store_path(item).join("snapshot"), "published")?;
    }
    let request = prepare(&pool, project, issue, true).await;
    assert!(
        archive_scoped(
            &pool,
            issue,
            &request,
            ConfirmationScope::Local,
            |_| async { Ok(true) }
        )
        .await
        .is_err()
    );
    assert!(Assignment::find(&pool, ws.id).await?.unwrap().revoked);
    for item in [&a, &b] {
        assert!(
            !Workspace::find_by_id(&pool, item.workspace_id)
                .await?
                .unwrap()
                .archived
        );
        assert_eq!(
            std::fs::read(store_path(item).join("snapshot"))?,
            b"published"
        );
    }
    worker.deleted.store(true, SeqCst);
    sqlx::query(
        "CREATE TRIGGER reject_commit BEFORE UPDATE OF archived ON workspaces
                 BEGIN SELECT RAISE(ABORT, 'fixture'); END",
    )
    .execute(&pool)
    .await?;
    archive::recover_remote(&pool, b.worker_id).await?;
    assert!(
        !Workspace::find_by_id(&pool, b.workspace_id)
            .await?
            .unwrap()
            .archived
    );
    assert!(store_path(&b).exists());
    sqlx::query("DROP TRIGGER reject_commit")
        .execute(&pool)
        .await?;
    archive::recover_remote(&pool, b.worker_id).await?;
    assert!(
        Workspace::find_by_id(&pool, b.workspace_id)
            .await?
            .unwrap()
            .archived
    );
    assert!(!store_path(&b).exists());
    assert!(store_path(&a).exists());
    let request = prepare(&pool, project, issue, true).await;
    archive_scoped(
        &pool,
        issue,
        &request,
        ConfirmationScope::Local,
        |_| async { Ok(true) },
    )
    .await?;
    assert!(!store_path(&a).exists());
    let calls = worker.requests.lock().await;
    let id = calls[0].1;
    assert_eq!(
        *calls,
        [
            ("remove".into(), id),
            ("absent".into(), id),
            ("absent".into(), id)
        ]
    );
    Ok(())
}

#[tokio::test]
async fn tokenless_archive_checks_once_and_keeps_commit_on_cleanup_error() -> anyhow::Result<()> {
    if !archive::tests::in_retry_test_instance() {
        return Ok(());
    }
    let (_root, pool, ws, _, _) = fixture().await;
    let worker = Arc::new(Worker::default());
    transport::register(&pool, worker.clone());
    let a = place(&pool, ws.id, Uuid::new_v4()).await?;
    let path = store_path(&a);
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, "not a directory")?;
    let result = archive::archive_scoped_observed(
        &pool,
        ws.id,
        None,
        ConfirmationScope::WorkspaceOperation { project: None },
        None,
        None,
        || async { Ok(false) },
    )
    .await
    .unwrap();
    assert!(result.workspace.archived && result.worker_retained);
    assert_eq!(worker.checks.load(SeqCst), 1);
    assert!(path.is_file());
    Ok(())
}
