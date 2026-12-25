use std::time::Instant;

use chrono::Utc;
use db::models::{agent_runtime::AgentRunRecord, repo::Repo, workspace_repo::CreateWorkspaceRepo};
use executors::runtime::AgentRunStatus;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

use super::*;

async fn database(path: &Path) -> SqlitePool {
    SqlitePoolOptions::new()
        .max_connections(3)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true),
        )
        .await
        .unwrap()
}

async fn workspace(pool: &SqlitePool, root: &Path) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO workspaces(id,branch,container_ref) VALUES (?,'main',?)")
        .bind(id)
        .bind(root.to_str())
        .execute(pool)
        .await
        .unwrap();
    id
}

async fn attempt(pool: &SqlitePool, workspace: Uuid) -> (Uuid, AgentRunTerminalEvent) {
    let session = Uuid::new_v4();
    let run = Uuid::new_v4();
    let turn = Uuid::new_v4();
    let attempt = Uuid::new_v4();
    sqlx::query("INSERT INTO sessions(id,workspace_id) VALUES (?,?)")
        .bind(session)
        .bind(workspace)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,
           schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,request_envelope)
         VALUES (?,?,?,randomblob(16),hex(randomblob(16)),randomblob(16),1,1,
           'fixture','fixture','shared_workspace','/fixture',json_object('input',json('{}')))",
    )
    .bind(run)
    .bind(session)
    .bind(workspace)
    .execute(pool)
    .await
    .unwrap();
    // Upgrade fixtures use the schema from before diff tracking was introduced.
    let before_cutover: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('agent_turns') WHERE name='input_message')",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(if before_cutover {
        "INSERT INTO agent_turns(id,agent_run_id,request_id,intent,input_message)
         VALUES (?,?,randomblob(16),'initial','{}')"
    } else {
        "INSERT INTO agent_turns(id,agent_run_id,request_id,intent)
         VALUES (?,?,randomblob(16),'initial')"
    })
    .bind(turn)
    .bind(run)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,
         attempt_number,mode,transport,schema_version,payload_version,capability_snapshot,request_envelope)
         VALUES (?,?,?,randomblob(16),hex(randomblob(16)),1,'launch','stdio_cli',1,1,'{}','{}')",
    )
    .bind(attempt)
    .bind(run)
    .bind(turn)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO agent_process_registry(id,run_attempt_id) VALUES (randomblob(16),?)")
        .bind(attempt)
        .execute(pool)
        .await
        .unwrap();
    (
        attempt,
        AgentRunTerminalEvent {
            attempt_id: attempt,
            agent_run_id: run,
            session_id: session,
            status: AgentRunStatus::Succeeded,
        },
    )
}

async fn start(pool: &SqlitePool, attempt: Uuid, pid: u32) {
    AgentRunRecord::mark_process_started(pool, attempt, pid, None, None, Utc::now())
        .await
        .unwrap();
    sqlx::query("UPDATE agent_run_attempts SET status='awaiting_approval' WHERE id=?")
        .bind(attempt)
        .execute(pool)
        .await
        .unwrap();
}

async fn finish(pool: &SqlitePool, attempt: Uuid, status: &str) {
    sqlx::query("UPDATE agent_run_attempts SET status=? WHERE id=?")
        .bind(status)
        .bind(attempt)
        .execute(pool)
        .await
        .unwrap();
    AgentRunRecord::mark_process_exited(pool, attempt, None, Utc::now())
        .await
        .unwrap();
}

async fn repo(pool: &SqlitePool, workspace: Uuid, path: &Path) -> Uuid {
    let repo = Repo::find_or_create(pool, path, "Fixture").await.unwrap();
    WorkspaceRepo::create_many(
        pool,
        workspace,
        &[CreateWorkspaceRepo {
            repo_id: repo.id,
            target_branch: "main".into(),
        }],
    )
    .await
    .unwrap();
    std::fs::create_dir(path).unwrap();
    let cli = git::GitCli::new();
    cli.git(path, ["init", "-b", "main"]).unwrap();
    cli.git(path, ["config", "user.name", "Fixture"]).unwrap();
    cli.git(path, ["config", "user.email", "fixture@example.invalid"])
        .unwrap();
    std::fs::write(path.join("base.txt"), "base\n").unwrap();
    GitService::new().commit(path, "base").unwrap();
    repo.id
}

async fn counts(pool: &SqlitePool, workspace: Uuid) -> Option<WorkspaceDiffStats> {
    WorkspaceDiffStats::for_archived_status(pool, false)
        .await
        .unwrap()
        .remove(&workspace)
}

fn stats(files: i64, added: Option<i64>, removed: Option<i64>) -> WorkspaceDiffStats {
    WorkspaceDiffStats {
        files_changed: Some(files),
        lines_added: added,
        lines_removed: removed,
    }
}

#[tokio::test]
async fn workspace_diff_stats_recovers_short_runs_and_rolls_back_failed_ack() {
    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("fixture.sqlite");
    let pool = database(&db_path).await;
    db::run_migrations(&pool).await.unwrap();
    let ws = workspace(&pool, temp.path()).await;
    let path = temp.path().join("repo");
    repo(&pool, ws, &path).await;
    let (never_started, _) = attempt(&pool, ws).await;
    finish(&pool, never_started, "failed").await;
    assert!(
        WorkspaceDiffStats::candidates(&pool, true, None)
            .await
            .unwrap()
            .is_empty()
    );

    let (short, event) = attempt(&pool, ws).await;
    start(&pool, short, 41).await;
    assert_eq!(
        WorkspaceDiffStats::candidates(&pool, true, None)
            .await
            .unwrap(),
        [ws]
    );
    assert!(
        WorkspaceDiffStats::candidates(&pool, false, None)
            .await
            .unwrap()
            .is_empty()
    );
    std::fs::write(path.join("untracked.txt"), "one\ntwo\n").unwrap();
    finish(&pool, short, "succeeded").await;

    // Abort after the statistics UPSERT. Both the value and the obligation
    // must roll back, so reopening SQLite still recovers the terminal attempt.
    sqlx::raw_sql(
        "CREATE TRIGGER fail_ack BEFORE UPDATE OF workspace_diff_pending ON agent_process_registry
                  WHEN NEW.workspace_diff_pending=0 BEGIN SELECT RAISE(ABORT,'fixture'); END;",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(
        sample(&pool, &GitService::new(), ws, Sample::Final)
            .await
            .is_err()
    );
    assert!(counts(&pool, ws).await.is_none());
    assert_eq!(
        WorkspaceDiffStats::pending_sample(&pool, ws, false)
            .await
            .unwrap(),
        [(short, true)]
    );
    sqlx::query("DROP TRIGGER fail_ack")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;

    let pool = database(&db_path).await;
    let (sender, receiver) = broadcast::channel(1);
    let shutdown = CancellationToken::new();
    spawn(pool.clone(), GitService::new(), receiver, shutdown.clone());
    let started = Instant::now();
    tokio::time::timeout(Duration::from_secs(4), async {
        while counts(&pool, ws).await.is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    eprintln!(
        "Recovered terminal without broadcast in {:?}",
        started.elapsed()
    );
    assert_eq!(counts(&pool, ws).await, Some(stats(1, Some(2), Some(0))));
    assert!(
        WorkspaceDiffStats::candidates(&pool, true, None)
            .await
            .unwrap()
            .is_empty()
    );

    std::fs::write(path.join("untracked.txt"), "external edit\n").unwrap();
    for _ in 0..4 {
        sender.send(event).unwrap();
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(counts(&pool, ws).await, Some(stats(1, Some(2), Some(0))));

    // A second attempt starts and ends while the scheduler is running, before
    // the next tick. There is deliberately no terminal notification.
    let (between_ticks, _) = attempt(&pool, ws).await;
    start(&pool, between_ticks, 43).await;
    finish(&pool, between_ticks, "failed").await;
    let started = Instant::now();
    tokio::time::timeout(SAMPLE_INTERVAL + Duration::from_secs(4), async {
        while !WorkspaceDiffStats::pending_sample(&pool, ws, false)
            .await
            .unwrap()
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    eprintln!("Recovered between-tick terminal in {:?}", started.elapsed());
    assert_eq!(counts(&pool, ws).await, Some(stats(1, Some(1), Some(0))));
    shutdown.cancel();
}

#[tokio::test]
async fn workspace_diff_stats_uses_local_251_and_preserves_deleted_worktrees() {
    let temp = tempfile::tempdir().unwrap();
    let pool = database(&temp.path().join("fixture.sqlite")).await;
    db::run_migrations(&pool).await.unwrap();
    let ws = workspace(&pool, temp.path()).await;
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    repo(&pool, ws, &first).await;
    let second_repository = repo(&pool, ws, &second).await;
    let git = GitService::new();
    let (a, _) = attempt(&pool, ws).await;
    let (b, _) = attempt(&pool, ws).await;
    start(&pool, a, 41).await;
    start(&pool, b, 42).await;
    sample(&pool, &git, ws, Sample::Periodic).await.unwrap();
    assert_eq!(counts(&pool, ws).await, Some(stats(0, Some(0), Some(0))));

    std::fs::write(first.join("binary"), b"binary\0").unwrap();
    finish(&pool, a, "cancelled").await;
    sample(&pool, &git, ws, Sample::Final).await.unwrap();
    assert_eq!(counts(&pool, ws).await, Some(stats(1, Some(0), Some(0))));
    assert_eq!(
        WorkspaceDiffStats::pending_sample(&pool, ws, true)
            .await
            .unwrap(),
        [(b, false)]
    );

    std::fs::write(second.join("untracked"), "untracked\n").unwrap();
    sample(&pool, &git, ws, Sample::Periodic).await.unwrap();
    assert_eq!(counts(&pool, ws).await, Some(stats(2, Some(1), Some(0))));
    std::fs::write(second.join("large.txt"), vec![b'x'; 2 * 1024 * 1024 + 1]).unwrap();
    sample(&pool, &git, ws, Sample::Periodic).await.unwrap();
    assert_eq!(counts(&pool, ws).await, Some(stats(3, None, None)));

    sqlx::query("UPDATE workspace_repos SET target_branch='missing' WHERE repo_id=?")
        .bind(second_repository)
        .execute(&pool)
        .await
        .unwrap();
    sample(&pool, &git, ws, Sample::Periodic).await.unwrap();
    assert_eq!(counts(&pool, ws).await, Some(WorkspaceDiffStats::default()));
    sqlx::query("UPDATE workspace_repos SET target_branch='main' WHERE repo_id=?")
        .bind(second_repository)
        .execute(&pool)
        .await
        .unwrap();
    sample(&pool, &git, ws, Sample::Periodic).await.unwrap();

    // Hold the same lock used by managed deletion so that it wins over save.
    let lifecycle = workspace_lifecycle::lock(ws).await;
    finish(&pool, b, "crashed").await;
    let worker = {
        let pool = pool.clone();
        tokio::spawn(async move {
            sample(&pool, &GitService::new(), ws, Sample::Final)
                .await
                .unwrap()
        })
    };
    std::fs::remove_dir_all(&second).unwrap();
    drop(lifecycle);
    worker.await.unwrap();
    assert_eq!(counts(&pool, ws).await, Some(stats(3, None, None)));
    assert!(
        WorkspaceDiffStats::candidates(&pool, true, None)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
#[ignore = "isolated performance measurement across production-length sampling intervals"]
async fn workspace_diff_stats_measure_idle_active_and_final() {
    let temp = tempfile::tempdir().unwrap();
    let pool = database(&temp.path().join("measurement.sqlite")).await;
    db::run_migrations(&pool).await.unwrap();

    let mut active = Vec::new();
    for index in 0..32 {
        let root = temp.path().join(format!("workspace-{index}"));
        std::fs::create_dir(&root).unwrap();
        let ws = workspace(&pool, &root).await;
        let path = root.join("repo");
        repo(&pool, ws, &path).await;
        if index >= 16 {
            sqlx::query("UPDATE workspaces SET archived=1 WHERE id=?")
                .bind(ws)
                .execute(&pool)
                .await
                .unwrap();
        }
        if index < 3 {
            active.push((ws, path));
        }
    }

    let sql_start = Instant::now();
    for _ in 0..200 {
        assert!(
            WorkspaceDiffStats::candidates(&pool, true, None)
                .await
                .unwrap()
                .is_empty()
        );
    }
    eprintln!("200 idle candidate queries: {:?}", sql_start.elapsed());

    let (sender, receiver) = broadcast::channel(1);
    let shutdown = CancellationToken::new();
    eprintln!("phase idle {}", Utc::now().timestamp_millis());
    spawn(pool.clone(), GitService::new(), receiver, shutdown.clone());
    tokio::time::sleep(SAMPLE_INTERVAL + Duration::from_secs(1)).await;

    let mut attempts = Vec::new();
    for (index, (ws, path)) in active.iter().enumerate() {
        for file in 0..24 {
            std::fs::write(
                path.join(format!("{file}.txt")),
                "fixture content\n".repeat(16_384),
            )
            .unwrap();
        }
        let (attempt, event) = attempt(&pool, *ws).await;
        start(&pool, attempt, 100 + index as u32).await;
        attempts.push((attempt, event));
    }
    eprintln!("phase active {}", Utc::now().timestamp_millis());
    tokio::time::timeout(SAMPLE_INTERVAL + Duration::from_secs(5), async {
        for (ws, _) in &active {
            while counts(&pool, *ws).await.is_none() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert_eq!(
                counts(&pool, *ws).await,
                Some(stats(24, Some(393_216), Some(0)))
            );
        }
    })
    .await
    .unwrap();

    eprintln!("phase final {}", Utc::now().timestamp_millis());
    for (attempt, event) in attempts {
        finish(&pool, attempt, "succeeded").await;
        sender.send(event).unwrap();
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        while !WorkspaceDiffStats::candidates(&pool, false, None)
            .await
            .unwrap()
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();

    eprintln!("phase settled {}", Utc::now().timestamp_millis());
    for _ in 0..2 {
        for archived in [false, true] {
            assert_eq!(
                WorkspaceDiffStats::for_archived_status(&pool, archived)
                    .await
                    .unwrap()
                    .len(),
                if archived { 0 } else { 3 }
            );
        }
        tokio::time::sleep(Duration::from_secs(8)).await;
    }
    assert!(
        WorkspaceDiffStats::candidates(&pool, true, None)
            .await
            .unwrap()
            .is_empty()
    );
    shutdown.cancel();
    eprintln!("phase done {}", Utc::now().timestamp_millis());
}

#[tokio::test]
async fn workspace_diff_stats_upgrade_adopts_started_attempts_with_unsettled_state() {
    use std::borrow::Cow;

    use sqlx::migrate::Migrator;

    let temp = tempfile::tempdir().unwrap();
    let pool = database(&temp.path().join("upgrade.sqlite")).await;
    let all = sqlx::migrate!("../db/migrations");
    Migrator {
        migrations: Cow::Owned(
            all.iter()
                .filter(|migration| migration.version < 20261206000001)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
    .run(&pool)
    .await
    .unwrap();

    let mut cases = Vec::new();
    for (index, (registry_status, attempt_status, adopted)) in [
        ("running", "running", true),     // S1
        ("running", "starting", true),    // S2
        ("running", "succeeded", true),   // S3
        ("exited", "running", true),      // S4
        ("exited", "succeeded", false),   // S5
        ("reserved", "failed", false),    // S6
        ("unreachable", "crashed", true), // S7
        ("running", "running", false),    // Execution-only
    ]
    .into_iter()
    .enumerate()
    {
        let ws = workspace(&pool, temp.path()).await;
        let (id, _) = attempt(&pool, ws).await;
        if registry_status != "reserved" {
            sqlx::query(
                "UPDATE agent_process_registry SET host_protocol_version=? WHERE run_attempt_id=?",
            )
            // This fixture predates the v2 runtime cutover migration.
            .bind(2)
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
            start(&pool, id, (index + 1) as u32).await;
        }
        match registry_status {
            "exited" => AgentRunRecord::mark_process_exited(&pool, id, None, Utc::now())
                .await
                .unwrap(),
            "unreachable" => {
                sqlx::query("UPDATE agent_process_registry SET registry_status='unreachable' WHERE run_attempt_id=?")
                    .bind(id).execute(&pool).await.unwrap();
            }
            _ => {}
        }
        sqlx::query("UPDATE agent_run_attempts SET status=? WHERE id=?")
            .bind(attempt_status)
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        if index == 7 {
            sqlx::query(
                "UPDATE workspaces SET usage='execution_only', execution_owner='{}' WHERE id=?",
            )
            .bind(ws)
            .execute(&pool)
            .await
            .unwrap();
        }
        cases.push((ws, id, adopted));
    }

    db::run_migrations(&pool).await.unwrap();
    for (index, &(ws, id, adopted)) in cases.iter().enumerate() {
        let pending: bool = sqlx::query_scalar(
            "SELECT workspace_diff_pending FROM agent_process_registry WHERE run_attempt_id=?",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(pending, adopted, "case {}", index + 1);
        assert_eq!(
            !WorkspaceDiffStats::pending_sample(&pool, ws, false)
                .await
                .unwrap()
                .is_empty(),
            index == 3,
            "only S4 is already eligible for a final sample",
        );

        finish(&pool, id, "succeeded").await;
        sample(&pool, &GitService::new(), ws, Sample::Final)
            .await
            .unwrap();
        assert_eq!(
            counts(&pool, ws).await,
            adopted.then(|| stats(0, Some(0), Some(0))),
            "case {}",
            index + 1,
        );
        assert!(
            WorkspaceDiffStats::pending_sample(&pool, ws, false)
                .await
                .unwrap()
                .is_empty()
        );
    }
}

#[tokio::test]
async fn workspace_diff_stats_finishes_another_workspace_while_first_save_is_blocked() {
    let temp = tempfile::tempdir().unwrap();
    let pool = database(&temp.path().join("fixture.sqlite")).await;
    db::run_migrations(&pool).await.unwrap();

    let first_root = temp.path().join("first");
    let second_root = temp.path().join("second");
    std::fs::create_dir(&first_root).unwrap();
    std::fs::create_dir(&second_root).unwrap();
    let a = workspace(&pool, &first_root).await;
    let b = workspace(&pool, &second_root).await;
    repo(&pool, a, &first_root.join("repo")).await;
    repo(&pool, a, &first_root.join("other")).await;
    repo(&pool, b, &second_root.join("repo")).await;
    std::fs::write(second_root.join("repo/untracked.txt"), "one\ntwo\n").unwrap();

    let (a_attempt, a_terminal) = attempt(&pool, a).await;
    let (b_attempt, b_terminal) = attempt(&pool, b).await;
    start(&pool, a_attempt, 41).await;
    finish(&pool, a_attempt, "succeeded").await;

    let blocked = workspace_lifecycle::lock(a).await;
    let (sender, receiver) = broadcast::channel(8);
    let shutdown = CancellationToken::new();
    let publications = spawn(pool.clone(), GitService::new(), receiver, shutdown.clone());

    // Let the initial tick claim A. Additional terminal hints queue A again
    // while its first sample is still blocked on the lifecycle lock.
    tokio::time::sleep(Duration::from_millis(100)).await;
    for _ in 0..3 {
        sender.send(a_terminal).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    start(&pool, b_attempt, 42).await;
    finish(&pool, b_attempt, "succeeded").await;
    sender.send(b_terminal).unwrap();

    tokio::time::timeout(Duration::from_secs(3), async {
        while counts(&pool, b).await.is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("B must save in the second slot while A remains blocked");
    assert_eq!(counts(&pool, b).await, Some(stats(1, Some(2), Some(0))));
    assert!(counts(&pool, a).await.is_none());
    assert_eq!(
        WorkspaceDiffStats::pending_sample(&pool, a, false)
            .await
            .unwrap(),
        [(a_attempt, true)]
    );
    assert!(
        WorkspaceDiffStats::pending_sample(&pool, b, false)
            .await
            .unwrap()
            .is_empty()
    );

    // A's final sample already captured the old tree. The publication must
    // follow it even if another terminal sweep queues A and the old save
    // clears its last pending attempt. Include residual work in another repo.
    std::fs::write(first_root.join("other/new.txt"), "after selection\n").unwrap();
    publications.send(a).unwrap();
    sender.send(a_terminal).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(blocked);
    tokio::time::timeout(Duration::from_secs(3), async {
        while counts(&pool, a).await != Some(stats(1, Some(1), Some(0))) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        WorkspaceDiffStats::candidates(&pool, true, None)
            .await
            .unwrap()
            .is_empty()
    );
    shutdown.cancel();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn remote_snapshot_stats_use_published_tree_and_new_merge_base() -> anyhow::Result<()> {
    use db::models::workspace_assignment::Assignment;
    use git::workspace_snapshot as snapshot;
    use services::services::remote_workspace::store_path;
    let temp = tempfile::tempdir()?;
    let pool = database(&temp.path().join("db")).await;
    db::run_migrations(&pool).await?;
    let ws = workspace(&pool, temp.path()).await;
    let path = temp.path().join("repo");
    repo(&pool, ws, &path).await;
    let cli = git::GitCli::new();
    let git = |args: &[&str]| cli.git(&path, args).unwrap().trim().to_owned();
    git(&["checkout", "-b", "topic"]);
    sqlx::query("UPDATE workspaces SET branch='topic' WHERE id=?")
        .bind(ws)
        .execute(&pool)
        .await?;
    let placing = Assignment::assign(&pool, ws, Uuid::new_v4(), Uuid::new_v4()).await?;
    let main = snapshot::Layout {
        root: temp.path().into(),
        store: store_path(&placing),
        repos: vec!["repo".into()],
    };
    let scratch = tempfile::tempdir()?;
    let source = snapshot::Layout {
        store: scratch.path().join("worker.git"),
        ..main.clone()
    };
    std::fs::write(path.join(".gitignore"), "forced\n.env.server\n")?;
    std::fs::write(path.join(".env.server"), "never counted")?;
    std::fs::write(path.join("forced"), "a\nb\n")?;
    std::fs::write(path.join("base.txt"), "base")?;
    git(&["add", "-f", "forced", ".gitignore", "base.txt"]);
    git(&["commit", "-m", "manual"]);
    sqlx::query("UPDATE workspaces SET container_ref=NULL WHERE id=?")
        .bind(ws)
        .execute(&pool)
        .await?;
    let (tip, _) = snapshot::capture(&source, false)?;
    let initial = scratch.path().join("initial");
    snapshot::progress_bundle(&source.store, &tip, None, &initial)?;
    snapshot::publish(&main, &tip, Some(&initial), false)?;
    placing.synced(&pool).await?;
    let numstat = || {
        let mut counts = (0, 0, 0);
        for row in git(&["diff", "--numstat", "main...topic"]).lines() {
            let mut fields = row.split('\t');
            counts.0 += 1;
            counts.1 += fields.next().unwrap().parse::<i64>().unwrap();
            counts.2 += fields.next().unwrap().parse::<i64>().unwrap();
        }
        stats(counts.0, Some(counts.1), Some(counts.2))
    };
    let service = GitService::new();
    sample(&pool, &service, ws, Sample::Published).await?;
    assert_eq!(counts(&pool, ws).await, Some(numstat()));
    assert_eq!(numstat(), stats(3, Some(5), Some(1)));
    // Main index now ignores forced. The published tree must still contain
    // it until the Worker publishes its removal.
    git(&["rm", "--cached", "forced"]);
    git(&["commit", "-m", "untrack"]);
    sample(&pool, &service, ws, Sample::Published).await?;
    assert_eq!(counts(&pool, ws).await, Some(stats(3, Some(5), Some(1))));
    let (updated, _) = snapshot::capture(&source, false)?;
    let file = scratch.path().join("progress");
    snapshot::progress_bundle(&source.store, &updated, Some(tip), &file)?;
    snapshot::publish(&main, &updated, Some(&file), false)?;
    sample(&pool, &service, ws, Sample::Published).await?;
    assert_eq!(counts(&pool, ws).await, Some(numstat()));
    assert_eq!(numstat(), stats(2, Some(3), Some(1)));
    git(&["branch", "-f", "main", "topic"]);
    sample(&pool, &service, ws, Sample::Published).await?;
    assert_eq!(counts(&pool, ws).await, Some(numstat()));
    assert_eq!(numstat(), stats(0, Some(0), Some(0)));
    std::fs::remove_dir_all(main.store.parent().unwrap())?;
    Ok(())
}
