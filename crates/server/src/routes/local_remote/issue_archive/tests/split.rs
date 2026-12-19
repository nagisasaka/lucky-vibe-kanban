use std::{path::Path, time::Duration};

use services::services::integration_admission::MUTATIONS;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use tokio::time::timeout;
use workspace_manager::WorkspaceManager;
use worktree_manager::WorktreeManager;

use super::*;
use crate::routes::workspaces::archive::tests::{self as ws_tests, INTERRUPT, Phase};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Route {
    Issue,
    Workspace,
    Retry,
    Wiki,
}

#[tokio::test]
async fn archive_releases_writer_and_pool_during_git_and_recursive_removal() -> anyhow::Result<()> {
    if !ws_tests::in_retry_test_instance() {
        return Ok(());
    }
    for route in [Route::Issue, Route::Workspace, Route::Retry, Route::Wiki] {
        timeout(Duration::from_secs(30), check_writes(route)).await??;
    }
    Ok(())
}

async fn check_writes(route: Route) -> anyhow::Result<()> {
    let database = tempfile::tempdir()?;
    let options = SqliteConnectOptions::new()
        .filename(database.path().join("archive.sqlite"))
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal);
    let connect = || {
        SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
    };
    let pool = connect().await?;
    sqlx::migrate!("../db/migrations").run(&pool).await?;
    let writer = connect().await?;
    let target = ws_tests::fixture_on(pool, Some(&ws_tests::retry_base())).await;
    let (_root, pool, ws, project, id, _) = if route == Route::Wiki {
        generated_from(OPENWIKI_SYNC, target).await
    } else {
        let (root, pool, mut ws, _, _) = target;
        if route == Route::Retry {
            Workspace::set_archived(&pool, ws.id, true).await?;
            ws.archived = true;
        }
        let (project, id, status) = issue(&pool, ProjectStatusKind::Ready).await;
        link(&pool, ws.id, project, id).await;
        (root, pool, ws, project, id, status)
    };
    let (_other, _, other, _, session) = ws_tests::fixture_on(writer.clone(), None).await;
    let unrelated = Uuid::new_v4();
    sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) SELECT ?,project_id,2,'LOCAL-2',status_id,'other',1 FROM local_issues WHERE id=?")
        .bind(unrelated).bind(id).execute(&writer).await?;
    link(&writer, other.id, project, unrelated).await;
    let path = Path::new(ws.container_ref.as_ref().unwrap());
    let repo = WorkspaceRepo::find_repos_for_workspace(&pool, ws.id)
        .await?
        .remove(0);
    let checkout = repo.worktree_dir(path);
    let (lock, waiting) = WorktreeManager::hold_cleanup_lock(&checkout).await;
    let (removing, resume) = WorkspaceManager::pause_before_removal(path);
    let (_observer, mut notifications) = crate::outbound::observe(&pool);
    let task = tokio::spawn({
        let pool = pool.clone();
        let ws = ws.clone();
        async move {
            match route {
                Route::Issue => {
                    let request = prepare(&pool, project, id, true).await;
                    let value =
                        archive_scoped(&pool, id, &request, ConfirmationScope::Local, |_| async {
                            Ok(true)
                        })
                        .await?;
                    assert_eq!(value["workspaces"][0]["worktree_deleted"], true);
                }
                Route::Workspace | Route::Retry => {
                    let _admission = MUTATIONS.lock().await;
                    let token =
                        archive::prepare_scoped(&pool, &ws, ConfirmationScope::Local, true).await?;
                    let result = archive::archive_scoped(
                        &pool,
                        ws.id,
                        token.confirmation_token,
                        ConfirmationScope::Local,
                        || async { Ok(true) },
                    )
                    .await?;
                    assert!(result.workspace.worktree_deleted);
                }
                Route::Wiki => {
                    archive_generated_for_pool(&pool, &ws, || async { Ok(true) }).await?
                }
            }
            Ok::<_, ApiError>(())
        }
    });

    let mut lock = Some(lock);
    for (point, entered) in [("git", waiting), ("recursive", removing)] {
        entered.await?;
        assert!(path.is_dir());
        assert_eq!(checkout.exists(), point == "git");
        let stored = Workspace::find_by_id(&writer, ws.id).await?.unwrap();
        assert!(stored.archived && !stored.worktree_deleted);
        let archived: bool = sqlx::query_scalar("SELECT archived FROM local_issues WHERE id=?")
            .bind(id)
            .fetch_one(&writer)
            .await?;
        assert_eq!(archived, matches!(route, Route::Issue | Route::Wiki));
        let run = Uuid::new_v4();
        let mut tx = writer.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("UPDATE local_issues SET title=? WHERE id=?")
            .bind(point)
            .bind(unrelated)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,status,request_envelope,execution_mode) VALUES(?,?,?,?,?,?,1,1,'fixture','codex','isolated_worktree','/fixture','succeeded','{}','code')")
            .bind(run).bind(session.id).bind(other.id).bind(Uuid::new_v4()).bind(run.to_string()).bind(run).execute(&mut *tx).await?;
        tx.commit().await?;
        // The archive pool has just one connection. It must also be available.
        let title: String = sqlx::query_scalar("SELECT title FROM local_issues WHERE id=? AND EXISTS(SELECT 1 FROM agent_runs WHERE id=?)")
            .bind(unrelated).bind(run).fetch_one(&pool).await?;
        assert_eq!(title, point);
        assert!(!task.is_finished(), "{route:?} returned during {point}");
        assert!(MUTATIONS.try_lock().is_err());
        drop(lock.take());
    }
    resume.send(()).unwrap();
    task.await??;
    assert!(!path.exists());
    assert!(
        Workspace::find_by_id(&pool, ws.id)
            .await?
            .unwrap()
            .worktree_deleted
    );
    let names: Vec<_> = std::iter::from_fn(|| notifications.try_recv().ok())
        .map(|e| e.name())
        .collect();
    assert_eq!(
        names.iter().filter(|&&n| n == "workspace.archived").count(),
        usize::from(route != Route::Retry)
    );
    assert_eq!(
        names.iter().filter(|&&n| n == "issue.archived").count(),
        usize::from(matches!(route, Route::Issue | Route::Wiki))
    );
    Ok(())
}

#[tokio::test]
async fn archive_three_targets_distinguish_cleanup_failure_from_result_failure()
-> anyhow::Result<()> {
    for failure in ["physical", "write", "unknown"] {
        let (root, pool, ws, _, _) = fixture().await;
        let (project, id, status) = issue(&pool, ProjectStatusKind::Ready).await;
        let mut targets = vec![ws];
        let mut roots = vec![root];
        for _ in 0..2 {
            let (root, _, ws, _, _) = ws_tests::fixture_on(pool.clone(), None).await;
            targets.push(ws);
            roots.push(root);
        }
        targets.sort_by_key(|ws| ws.id);
        for ws in &targets {
            link(&pool, ws.id, project, id).await;
        }
        let second = &targets[1];
        let middle = Path::new(second.container_ref.as_ref().unwrap());
        if failure == "physical" {
            // A real Git refusal, leaving the checkout intact.
            git::GitCli::new().git(&middle.join("repo"), ["worktree", "lock", "."])?;
        } else if failure == "write" {
            sqlx::query("CREATE TRIGGER reject_second BEFORE UPDATE OF worktree_deleted ON workspaces WHEN NEW.worktree_deleted=1 AND NEW.id=(SELECT id FROM workspaces ORDER BY id LIMIT 1 OFFSET 1) BEGIN SELECT RAISE(ABORT,'write rejected'); END").execute(&pool).await?;
        }
        let request = prepare(&pool, project, id, true).await;
        let archive = archive_scoped(&pool, id, &request, ConfirmationScope::Local, |_| async {
            Ok(true)
        });
        let result = if failure == "unknown" {
            INTERRUPT
                .scope(Phase::ResultCommit(second.id), archive)
                .await?
        } else {
            archive.await?
        };
        assert_issue(&pool, id, status, true).await;
        if failure == "physical" {
            assert!(result["workspaces"][1]["deletion_error"].is_string());
        } else {
            assert_eq!(result["outcome"], "uncertain");
            assert_eq!(result["archive_commit_confirmed"], true);
            assert_eq!(result["physical_results"][0]["worktree_deleted"], true);
            assert!(
                result["physical_results"][1]
                    .get("worktree_deleted")
                    .is_none()
            );
        }
        for (index, ws) in targets.iter().enumerate() {
            let stored = Workspace::find_by_id(&pool, ws.id).await?.unwrap();
            assert!(stored.archived);
            let removed = [true, failure != "physical", failure == "physical"][index];
            let recorded = [true, failure == "unknown", failure == "physical"][index];
            assert_eq!(
                !Path::new(ws.container_ref.as_ref().unwrap()).exists(),
                removed
            );
            assert_eq!(stored.worktree_deleted, recorded);
        }
    }
    Ok(())
}

#[tokio::test]
async fn archive_interruption_requires_confirmation_for_present_and_absent_roots()
-> anyhow::Result<()> {
    if !ws_tests::in_retry_test_instance() {
        return Ok(());
    }
    for after_removal in [false, true] {
        let (_root, pool, ws, _, _) = ws_tests::fixture_in(Some(&ws_tests::retry_base())).await;
        let (project, id, _) = issue(&pool, ProjectStatusKind::Ready).await;
        link(&pool, ws.id, project, id).await;
        let (_observer, mut notifications) = crate::outbound::observe(&pool);
        let request = prepare(&pool, project, id, true).await;
        let phase = if after_removal {
            Phase::Removed(ws.id)
        } else {
            Phase::LogicalCommit
        };
        let result = INTERRUPT
            .scope(
                phase,
                archive_scoped(&pool, id, &request, ConfirmationScope::Local, |_| async {
                    Ok(true)
                }),
            )
            .await?;
        assert_eq!(result["outcome"], "uncertain");
        let stored = Workspace::find_by_id(&pool, ws.id).await?.unwrap();
        assert!(stored.archived && !stored.worktree_deleted);
        let path = Path::new(ws.container_ref.as_ref().unwrap());
        assert_eq!(path.exists(), !after_removal);
        assert_eq!(notifications.try_recv().is_ok(), after_removal);
        if after_removal {
            assert_eq!(notifications.try_recv()?.name(), "workspace.archived");
        }
        let token = archive::prepare_scoped(&pool, &stored, ConfirmationScope::Local, true).await?;
        assert_eq!(token.message, archive::RETRY_CONFIRMATION);
        let result = archive::archive_scoped(
            &pool,
            ws.id,
            token.confirmation_token,
            ConfirmationScope::Local,
            || async { Ok(true) },
        )
        .await?;
        assert!(result.workspace.worktree_deleted && !path.exists());
        assert!(notifications.try_recv().is_err());
    }
    Ok(())
}

#[tokio::test]
async fn generated_archive_failure_keeps_wiki_success_and_consumes_claim() -> anyhow::Result<()> {
    let (_root, pool, ws, _, id, status) = generated_fixture(OPENWIKI_SYNC).await;
    let path = Path::new(ws.container_ref.as_ref().unwrap()).join("repo");
    let git = git::GitCli::new();
    git.git(&path, ["worktree", "lock", "."])?;
    archive_generated_for_pool(&pool, &ws, || async { Ok(true) }).await?;
    assert_issue(&pool, id, status, true).await;
    let stored = Workspace::find_by_id(&pool, ws.id).await?.unwrap();
    assert!(stored.archived && !stored.worktree_deleted);
    assert_eq!(stored.execution_owner, ws.execution_owner);
    let attempt: String = sqlx::query_scalar(
        "SELECT attempt_result FROM generated_issue_workspaces WHERE workspace_id=?",
    )
    .bind(ws.id)
    .fetch_one(&pool)
    .await?;
    assert!(serde_json::from_str::<Value>(&attempt)?["deletion_error"].is_string());
    git.git(&path, ["worktree", "unlock", "."])?;
    archive_generated_for_pool(&pool, &ws, || async { panic!("duplicate cleanup") }).await?;
    assert!(path.is_dir());
    Ok(())
}

#[tokio::test]
async fn archive_disconnected_confirm_keeps_guards_until_result_saved() -> anyhow::Result<()> {
    use axum::extract::Path as Id;

    use crate::routes::{repo::delete_repo, workspaces::links::unlink_workspace};

    if !ws_tests::in_retry_test_instance() {
        return Ok(());
    }
    let shutdown = tokio_util::sync::CancellationToken::new();
    let d = DeploymentImpl::new(shutdown.clone()).await?;
    let (_root, pool, ws, repo, _) =
        ws_tests::fixture_on(d.db().pool.clone(), Some(&ws_tests::retry_base())).await;
    let (project, id, status) = issue(&pool, ProjectStatusKind::Ready).await;
    link(&pool, ws.id, project, id).await;
    let request = prepare(&pool, project, id, true).await;
    let path = Path::new(ws.container_ref.as_ref().unwrap());
    let checkout = repo.worktree_dir(path);
    let (lock, waiting) = WorktreeManager::hold_cleanup_lock(&checkout).await;
    let (mut removing, resume) = WorkspaceManager::pause_before_removal(path);
    let limit = Duration::from_secs(30);
    tokio::select! {
        _ = super::super::confirm(State(d.clone()), Id(id), Json(request)) => panic!("premature response"),
        entered = timeout(limit, waiting) => entered??,
    }
    // The HTTP future is gone. Keep contenders live through both checkpoints.
    let mut restore = Box::pin(unarchive(&pool, project, id, None));
    let mut reuse = Box::pin(d.container().ensure_container_exists(&ws));
    let mut unlink = Box::pin(unlink_workspace(Id(ws.id), State(d.clone())));
    let mut unregister = Box::pin(delete_repo(State(d.clone()), Id(repo.id)));
    let mut lock = Some(lock);
    for step in 0..2 {
        assert!(futures_util::poll!(&mut restore).is_pending());
        assert!(futures_util::poll!(&mut reuse).is_pending());
        assert!(futures_util::poll!(&mut unlink).is_pending());
        assert!(futures_util::poll!(&mut unregister).is_pending());
        assert_issue(&pool, id, status, true).await;
        let stored = Workspace::find_by_id(&pool, ws.id).await?.unwrap();
        assert!(stored.archived && !stored.worktree_deleted);
        assert_eq!(
            WorkspaceRepo::find_repos_for_workspace(&pool, ws.id).await?[0].id,
            repo.id
        );
        let linked: Uuid =
            sqlx::query_scalar("SELECT issue_id FROM local_workspace_links WHERE workspace_id=?")
                .bind(ws.id)
                .fetch_one(&pool)
                .await?;
        assert_eq!(linked, id);
        if step == 0 {
            // Registration can finish during cleanup. It does not protect the checkout.
            let register = d.repo().register(&pool, checkout.to_str().unwrap(), None);
            let registered = tokio::select! {
                biased;
                _ = &mut unregister => panic!("unregistered during cleanup"),
                result = timeout(limit, register) => result??,
            };
            assert_eq!(registered.path, checkout);
            drop(lock.take());
            timeout(limit, &mut removing).await??;
        }
    }
    resume.send(()).unwrap();
    timeout(limit, restore).await??;
    assert!(
        Workspace::find_by_id(&pool, ws.id)
            .await?
            .unwrap()
            .worktree_deleted
    );
    assert!(!path.exists());
    timeout(limit, reuse).await??;
    assert!(checkout.is_dir());
    let stored = Workspace::find_by_id(&pool, ws.id).await?.unwrap();
    assert!(!stored.archived && !stored.worktree_deleted);
    let _ = timeout(limit, unlink).await??;
    assert_eq!(
        timeout(limit, unregister).await??.0,
        axum::http::StatusCode::CONFLICT
    );
    shutdown.cancel();
    Ok(())
}
