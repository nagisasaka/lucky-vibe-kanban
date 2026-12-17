//! Two real sets of Git repositories on one test host. Only the request and
//! byte transport are substituted. No production local Worker fallback.
use std::{
    fs,
    path::Path,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
};

use anyhow::{Result, ensure};
use db::models::{
    repo::Repo,
    workspace_repo::{CreateWorkspaceRepo, WorkspaceRepo},
};
use executors::actions::script::ScriptContext;
use futures::StreamExt;
use git::{GitCli, GitService, bundle, workspace_snapshot as snapshot};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use tempfile::{NamedTempFile, TempPath};
use tokio::sync::{Notify, mpsc};
use worktree_manager::remote::{Placement, Worker};

use super::{
    schedule::{Activity, Schedule, Status, Trigger},
    *,
};
use crate::services::diff_stream;

struct TestPeer {
    id: Uuid,
    worker: Worker,
    placement: Placement,
    progress: AtomicUsize,
    history: AtomicUsize,
    fail_second: AtomicBool,
    connected: AtomicBool,
    hold: AtomicBool,
    hold_bundle: AtomicBool,
    started: Notify,
    release: Notify,
    captures: AtomicUsize,
}
#[async_trait::async_trait]
impl Peer for TestPeer {
    fn online(&self, id: Uuid) -> bool {
        self.id == id && self.connected.load(SeqCst) && self.worker.storage.exists()
    }
    async fn snapshot(
        &self,
        target: &Assignment,
        _: Trigger,
        request: Option<Uuid>,
    ) -> Result<String> {
        ensure!(
            target.workspace_id == self.placement.workspace
                && target.generation == self.placement.generation
        );
        self.captures.fetch_add(1, SeqCst);
        if self.hold.swap(false, SeqCst) {
            self.started.notify_one();
            self.release.notified().await;
        }
        snapshot::capture(&self.worker.layout(&self.placement)?, request)
    }
    async fn progress_bundle(
        &self,
        _: &Assignment,
        tip: &str,
        base: Option<String>,
    ) -> Result<TempPath> {
        let file = NamedTempFile::new()?.into_temp_path();
        ensure!(bundle::create(
            &self.worker.store(&self.placement),
            tip,
            &base.into_iter().collect::<Vec<_>>(),
            &file
        )?);
        if self.hold_bundle.swap(false, SeqCst) {
            self.started.notify_one();
            self.release.notified().await;
        }
        self.progress
            .fetch_add(file.metadata()?.len() as usize, SeqCst);
        Ok(file)
    }
    async fn compact(&self, _: &Assignment, request: Uuid) -> Result<String> {
        snapshot::compact_tip(&self.worker.layout(&self.placement)?, request)
    }
    async fn confirm_root(&self, _: &Assignment, root: &str) -> Result<()> {
        snapshot::collect_garbage(&self.worker.layout(&self.placement)?, root)
    }
    async fn heads(&self, _: &Assignment) -> Result<Heads> {
        self.worker.heads(&self.placement)
    }
    async fn development_bundle(
        &self,
        _: &Assignment,
        repo: Uuid,
        sha: &str,
        have: Vec<String>,
    ) -> Result<TempPath> {
        if self.history.fetch_add(1, SeqCst) == 1 && self.fail_second.swap(false, SeqCst) {
            anyhow::bail!("second Repository disconnected")
        }
        let file = NamedTempFile::new()?.into_temp_path();
        ensure!(
            self.worker
                .development_bundle(&self.placement, repo, sha, &have, &file)?
        );
        Ok(file)
    }
}

fn git(path: &Path, args: &[&str]) -> String {
    GitCli::new().git(path, args).unwrap().trim().to_string()
}

async fn database(path: &Path) -> Result<SqlitePool> {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true),
        )
        .await?;
    db::run_migrations(&pool).await?;
    Ok(pool)
}

async fn place(
    dir: &Path,
    pool: &SqlitePool,
    ws: Uuid,
) -> Result<(Assignment, TestPeer, Vec<Repo>)> {
    let root = dir.join("mirror");
    fs::create_dir_all(root.join(".lvk/local"))?;
    fs::write(root.join("AGENTS.md"), "Main instructions")?;
    sqlx::query("INSERT INTO workspaces(id,branch,container_ref) VALUES(?,'topic',?)")
        .bind(ws)
        .bind(root.to_str().unwrap())
        .execute(pool)
        .await?;
    let mut repos = vec![];
    for name in ["alpha", "beta", "unchanged"] {
        let path = dir.join(name);
        fs::create_dir_all(&path)?;
        git(&path, &["init", "-b", "main"]);
        fs::write(path.join("file"), "base\n")?;
        fs::write(path.join(".gitignore"), ".env.server\nforced\n")?;
        git(&path, &["add", "."]);
        git(
            &path,
            &[
                "-c",
                "user.name=user",
                "-c",
                "user.email=user@test",
                "commit",
                "-m",
                "base",
            ],
        );
        let repo = Repo::find_or_create(pool, &path, name).await?;
        repos.push(repo);
    }
    WorkspaceRepo::create_many(
        pool,
        ws,
        &repos
            .iter()
            .map(|r| CreateWorkspaceRepo {
                repo_id: r.id,
                target_branch: "main".into(),
            })
            .collect::<Vec<_>>(),
    )
    .await?;
    for repo in &repos {
        let checkout = repo.worktree_dir(&root);
        git(
            &repo.path,
            &["worktree", "add", "-b", "topic", checkout.to_str().unwrap()],
        );
        fs::write(checkout.join(".env.server"), "dummy")?;
    }
    let a = Assignment::assign(pool, ws, Uuid::new_v4(), Uuid::new_v4()).await?;
    let (placement, archive) = initial_archive(pool, &a).await?;
    let worker = Worker {
        storage: dir.join("worker"),
    };
    let bundles = tempfile::tempdir()?;
    for repo in &placement.repos {
        let file = initial_bundle(pool, &a, repo.id, repo.start.clone(), worker.offer(repo)?)
            .await?
            .unwrap();
        fs::copy(file, bundles.path().join(repo.id.to_string()))?;
    }
    worker.place(&placement, bundles.path(), &archive).await?;
    let peer = TestPeer {
        id: a.worker_id,
        worker,
        placement,
        progress: 0.into(),
        history: 0.into(),
        fail_second: true.into(),
        connected: true.into(),
        hold: false.into(),
        hold_bundle: false.into(),
        started: Notify::new(),
        release: Notify::new(),
        captures: 0.into(),
    };
    Ok((a, peer, repos))
}

async fn script(
    pool: &SqlitePool,
    target: &Assignment,
    peer: &TestPeer,
    context: ScriptContext,
) -> Result<()> {
    let layout = peer.worker.layout(&peer.placement)?;
    let request = worker_scripts(pool, target, context).await?.pop().unwrap();
    let mut invalid = request.clone();
    invalid.working_dir = Some("../".into());
    assert!(
        invalid
            .spawn_on_worker(peer.placement.workspace, &layout.root, &layout.repos)
            .is_err()
    );
    let mut child = request
        .spawn_on_worker(peer.placement.workspace, &layout.root, &layout.repos)?
        .child;
    ensure!(child.wait().await?.success(), "Worker script failed");
    Ok(())
}
async fn add_run(pool: &SqlitePool, ws: Uuid) -> (Uuid, Uuid, Uuid) {
    let [session, run, turn, attempt] = std::array::from_fn(|_| Uuid::new_v4());
    sqlx::query("INSERT INTO sessions(id,workspace_id) VALUES(?,?)")
        .bind(session)
        .bind(ws)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,
            schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,status,request_envelope)
            VALUES(?,?,?,?,?,?,1,1,'CODEX:default','codex','shared_workspace','/fixture','succeeded','{}')")
            .bind(run).bind(session).bind(ws).bind(Uuid::new_v4()).bind(run.to_string()).bind(Uuid::new_v4())
            .execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO agent_turns(id,agent_run_id,request_id,intent) VALUES(?,?,?,'initial')",
    )
    .bind(turn)
    .bind(run)
    .bind(Uuid::new_v4())
    .execute(pool)
    .await
    .unwrap();
    new_attempt(pool, run, turn, attempt, 1).await;
    sqlx::query("INSERT INTO agent_run_state(agent_run_id,state_schema_version,reducer_version,last_run_attempt_id,
            last_run_attempt_number,last_event_sequence,state_json,status) VALUES(?,1,1,?,1,1,'{}','succeeded')")
            .bind(run).bind(attempt).execute(pool).await.unwrap();
    (run, turn, attempt)
}

async fn new_attempt(pool: &SqlitePool, run: Uuid, turn: Uuid, attempt: Uuid, n: i64) {
    sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,attempt_number,
                  mode,transport,schema_version,payload_version,capability_snapshot,request_envelope,status)
                  VALUES(?,?,?,?,?,?,'launch','stdio_rpc',1,1,'{}','{}','succeeded')")
            .bind(attempt).bind(run).bind(turn).bind(Uuid::new_v4()).bind(attempt.to_string()).bind(n)
            .execute(pool).await.unwrap();
}

#[tokio::test]
async fn collect_only_at_final_resume_and_review_offline() -> Result<()> {
    // Re-enter on a fresh process without an in-memory queue, connection,
    // snapshot store or access to a running Worker.
    const OFFLINE: &str = "LVK_TEST_OFFLINE_REVIEW";
    if let Ok(input) = std::env::var(OFFLINE) {
        let (path, ws, heads, tree): (std::path::PathBuf, Uuid, Heads, String) =
            serde_json::from_str(&input)?;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
        let target = Assignment::find(&pool, ws).await?.unwrap();
        let checked = verified_collection(&pool, &target).await?;
        assert_eq!((checked.heads, checked.tree), (heads, tree));
        return Ok(());
    }
    let tmp = tempfile::tempdir()?;
    let db_path = tmp.path().join("db");
    let pool = database(&db_path).await?;
    let ws = Uuid::new_v4();
    let (placing, peer, repos) = place(tmp.path(), &pool, ws).await?;
    assert!(
        worker_scripts(&pool, &placing, ScriptContext::SetupScript)
            .await
            .is_err()
    );
    let (tx, mut published) = mpsc::unbounded_channel();
    let queue = Schedule::for_workspace(ws, tx);
    queue
        .synchronize(&pool, &placing, &peer, Trigger::Baseline)
        .await?;
    assert_eq!(peer.progress.load(SeqCst), 0);
    let a = Assignment::find(&pool, ws).await?.unwrap();
    assert!(a.pending.is_none() && a.last_synced_at.is_some());
    assert!(verified_collection(&pool, &a).await.is_err());
    let main = tmp.path().join("mirror");
    let worker = peer.worker.root(&peer.placement);
    sqlx::query("UPDATE repos SET setup_script=?,cleanup_script=?,archive_script=? WHERE id=?").bind(format!(
        "test \"$VK_WORKSPACE_ID\" = {ws} && test \"$VK_WORKSPACE_DIR/alpha\" -ef . && echo pending > file && echo visible > forced && git add -f forced"
    )).bind("echo cleaned > ../.lvk/local/cleanup").bind("echo archived > ../.lvk/local/archive")
        .bind(repos[0].id).execute(&pool).await?;
    assert!(
        worker_scripts(&pool, &a, ScriptContext::ArchiveScript)
            .await
            .is_err()
    );
    script(&pool, &a, &peer, ScriptContext::SetupScript).await?;
    script(&pool, &a, &peer, ScriptContext::CleanupScript).await?;
    assert!(!main.join("alpha/forced").exists());
    fs::write(worker.join("beta/file"), "second\n")?;
    queue
        .synchronize(&pool, &a, &peer, Trigger::Explicit)
        .await?;
    assert_eq!(
        fs::read_to_string(main.join(".lvk/local/cleanup"))?,
        "cleaned\n"
    );
    let progress = peer.progress.load(SeqCst);
    assert!(progress > 0);
    for name in ["alpha", "beta"] {
        let path = worker.join(name);
        if name == "beta" {
            git(&path, &["add", "file"]);
        }
        git(
            &path,
            &[
                "-c",
                "user.name=user",
                "-c",
                "user.email=user@test",
                "commit",
                "-m",
                "manual",
            ],
        );
    }
    queue
        .synchronize(&pool, &a, &peer, Trigger::Explicit)
        .await?;
    assert_eq!(peer.history.load(SeqCst), 0);
    let (run, _, attempt) = add_run(&pool, ws).await;
    let wanted = peer.heads(&a).await?;
    let failure = queue
        .synchronize(&pool, &a, &peer, Trigger::RunFinished { run, attempt })
        .await
        .unwrap_err();
    assert!(
        failure.to_string().contains("second Repository"),
        "{failure:#}"
    );
    assert_eq!(queue.status(), Status::Failed);
    assert_eq!(
        peer.progress.load(SeqCst),
        progress,
        "HEAD-only update sent progress"
    );
    let pending = Assignment::find(&pool, ws).await?.unwrap();
    assert!(verified_collection(&pool, &pending).await.is_err());
    let have = || {
        repos
            .iter()
            .filter(|r| git(&r.path, &["rev-parse", "topic"]) == wanted[&r.id])
            .count()
    };
    assert_eq!(have(), 2); // One new commit and the unchanged repository
    queue
        .synchronize(&pool, &pending, &peer, Trigger::Reconnect)
        .await?;
    assert_eq!(have(), 3);
    assert_eq!(peer.history.load(SeqCst), 3);
    assert_eq!(published.len(), 3); // baseline, changed mirror, formal receipt
    assert_eq!(published.try_recv()?, ws);
    let receipt = verified_collection(&pool, &a).await?;
    assert_eq!(receipt.heads, wanted);
    assert_eq!(receipt.attempt_id, Some(attempt));
    assert_eq!(fs::read_to_string(main.join("alpha/file"))?, "pending\n");
    assert_eq!(git(&repos[0].path, &["show", "topic:file"]), "base");
    for r in &repos {
        assert_eq!(
            git(&r.path, &["rev-parse", "main"]),
            peer.placement
                .repos
                .iter()
                .find(|p| p.id == r.id)
                .unwrap()
                .start
        );
    }
    let mut stream = diff_stream::create(diff_stream::DiffStreamArgs {
        git_service: GitService::new(),
        db: db::DBService { pool: pool.clone() },
        workspace_id: ws,
        repo_id: repos[0].id,
        repo_path: repos[0].path.clone(),
        worktree_path: main.join("alpha"),
        branch: "topic".into(),
        target_branch: "main".into(),
        path_prefix: Some("alpha".into()),
    })
    .await?;
    let patch = format!("{:?}", stream.next().await.unwrap()?);
    assert!(
        patch.contains("visible") && patch.contains("pending") && !patch.contains(".env.server"),
        "{patch}"
    );
    drop(stream);
    pool.close().await;
    fs::rename(&peer.worker.storage, tmp.path().join("offline"))?;
    fs::remove_dir_all(store_path(&a))?;
    let fresh = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ])
        .env(
            OFFLINE,
            serde_json::to_string(&(&db_path, ws, &receipt.heads, &receipt.tree))?,
        )
        .env("LVK_INSTANCE_DIR", tmp.path().join("fresh-instance"))
        .output()?;
    ensure!(
        fresh.status.success() && String::from_utf8_lossy(&fresh.stdout).contains("1 passed"),
        "Offline process failed: {} {}",
        String::from_utf8_lossy(&fresh.stdout),
        String::from_utf8_lossy(&fresh.stderr)
    );
    let pool = database(&db_path).await?;
    let current = Assignment::find(&pool, ws).await?.unwrap();
    assert_eq!(verified_collection(&pool, &current).await?, receipt);
    assert!(
        queue
            .synchronize(&pool, &current, &peer, Trigger::Explicit)
            .await
            .is_err()
    );
    let checkout = main.join("alpha");
    git(&checkout, &["update-ref", "refs/heads/topic", "main"]);
    assert!(verified_collection(&pool, &current).await.is_err());
    git(
        &checkout,
        &["update-ref", "refs/heads/topic", &wanted[&repos[0].id]],
    );
    fs::rename(tmp.path().join("offline"), &peer.worker.storage)?;
    fs::write(checkout.join("file"), "wrong")?;
    queue
        .synchronize(&pool, &current, &peer, Trigger::Reconnect)
        .await?;
    assert_eq!(fs::read_to_string(checkout.join("file"))?, "pending\n");
    assert_eq!(
        fs::read_to_string(worker.join("alpha/.env.server"))?,
        "dummy"
    );
    assert_eq!(verified_collection(&pool, &current).await?, receipt);
    let alpha = worker.join("alpha");
    git(&alpha, &["rm", "--cached", "forced"]);
    git(
        &alpha,
        &[
            "-c",
            "user.name=user",
            "-c",
            "user.email=user@test",
            "commit",
            "--amend",
            "--allow-empty",
            "-m",
            "rewrite",
        ],
    );
    queue
        .synchronize(
            &pool,
            &a,
            &peer,
            Trigger::BeforeRelocation {
                request: Uuid::new_v4(),
            },
        )
        .await?;
    assert!(alpha.join("forced").exists() && !checkout.join("forced").exists());
    assert_eq!(
        verified_collection(&pool, &a).await?.heads,
        peer.heads(&a).await?
    );
    assert_ne!(git(&checkout, &["rev-parse", "HEAD"]), wanted[&repos[0].id]);
    let archive = a
        .begin(
            &pool,
            db::models::workspace_assignment::Intent::Archive {
                request: Uuid::new_v4(),
            },
        )
        .await?;
    script(&pool, &archive, &peer, ScriptContext::ArchiveScript).await?;
    assert!(
        worker.join(".lvk/local/archive").exists() && !main.join(".lvk/local/archive").exists()
    );
    peer.worker.remove(&peer.placement).await?;
    assert!(peer.worker.absent(&peer.placement)?);
    assert!(archive.check(&pool).await.is_ok());
    fs::remove_dir_all(store_path(&a).parent().unwrap())?;
    Ok(())
}

#[tokio::test]
async fn periodic_waits_for_completion_finals_queue_and_rescue_blocks_publication() -> Result<()> {
    use tokio::{
        sync::watch,
        time::{Duration, timeout},
    };
    let tmp = tempfile::tempdir()?;
    let pool = database(&tmp.path().join("db")).await?;
    let ws = Uuid::new_v4();
    let (placing, peer, _) = place(tmp.path(), &pool, ws).await?;
    let (published, _events) = mpsc::unbounded_channel();
    let queue = Schedule::for_workspace(ws, published.clone());
    let second = Schedule::for_workspace(ws, published);
    queue
        .synchronize(&pool, &placing, &peer, Trigger::Baseline)
        .await?;
    let a = Assignment::find(&pool, ws).await?.unwrap();
    let (run, _, attempt) = add_run(&pool, ws).await;
    let (active, rx) = watch::channel(false);
    queue.make_due();
    queue
        .while_active(&pool, &a, &peer, Activity::Cleanup, rx.clone())
        .await?;
    assert_eq!(peer.captures.load(SeqCst), 1);
    assert!(
        queue
            .synchronize(
                &pool,
                &a,
                &peer,
                Trigger::Periodic(Activity::Run {
                    run,
                    attempt: Uuid::new_v4()
                })
            )
            .await
            .is_err()
    );
    // A rejected request must not postpone a due periodic synchronization.
    assert!(queue.until_due().is_zero());
    active.send(true)?;
    peer.hold.store(true, SeqCst);
    let periodic = queue.while_active(&pool, &a, &peer, Activity::Run { run, attempt }, rx);
    tokio::pin!(periodic);
    tokio::select! { _=peer.started.notified()=>{}, result=&mut periodic=>panic!("{result:?}") }
    let explicit = second.synchronize(&pool, &a, &peer, Trigger::Explicit);
    let run_end = queue.synchronize(&pool, &a, &peer, Trigger::RunFinished { run, attempt });
    let relocate = second.synchronize(
        &pool,
        &a,
        &peer,
        Trigger::BeforeRelocation {
            request: Uuid::new_v4(),
        },
    );
    tokio::pin!(explicit, run_end, relocate);
    assert!(
        timeout(Duration::from_millis(10), &mut explicit)
            .await
            .is_err()
    );
    assert!(
        timeout(Duration::from_millis(10), &mut run_end)
            .await
            .is_err()
    );
    assert!(
        timeout(Duration::from_millis(10), &mut relocate)
            .await
            .is_err()
    );
    assert_eq!(peer.captures.load(SeqCst), 2);
    active.send(false)?;
    peer.release.notify_one();
    tokio::try_join!(periodic, explicit, run_end, relocate)?;
    assert!((59..=60).contains(&queue.until_due().as_secs()));
    assert_eq!(peer.captures.load(SeqCst), 5);
    let receipts: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM workspace_collections WHERE workspace_id=?")
            .bind(ws)
            .fetch_one(&pool)
            .await?;
    assert_eq!(receipts, 2);
    let worker = peer.worker.root(&peer.placement);
    fs::write(worker.join("alpha/file"), "rescue")?;
    peer.hold.store(true, SeqCst);
    let pending = queue.synchronize(&pool, &a, &peer, Trigger::Explicit);
    tokio::pin!(pending);
    tokio::select! { _=peer.started.notified()=>{}, result=&mut pending=>panic!("{result:?}") }
    revoke(&pool, &a).await?;
    peer.release.notify_one();
    assert!(pending.await.is_err());
    assert_eq!(fs::read_to_string(worker.join("alpha/file"))?, "rescue");
    assert_eq!(
        fs::read_to_string(tmp.path().join("mirror/alpha/file"))?,
        "base\n"
    );
    assert!(verified_collection(&pool, &a).await.is_err());
    fs::remove_dir_all(store_path(&a).parent().unwrap())?;
    Ok(())
}

#[tokio::test]
async fn queued_run_end_survives_disconnect_without_displacing_progress() -> Result<()> {
    use tokio::time::{Duration, timeout};
    let tmp = tempfile::tempdir()?;
    let pool = database(&tmp.path().join("db")).await?;
    let ws = Uuid::new_v4();
    let (placing, peer, _) = place(tmp.path(), &pool, ws).await?;
    let (tx, mut events) = mpsc::unbounded_channel();
    let queue = Schedule::for_workspace(ws, tx);
    queue
        .synchronize(&pool, &placing, &peer, Trigger::Baseline)
        .await?;
    let a = Assignment::find(&pool, ws).await?.unwrap();
    assert_eq!(events.try_recv()?, ws);
    let (run, _, attempt) = add_run(&pool, ws).await;
    let worker = peer.worker.root(&peer.placement).join("alpha");
    fs::write(worker.join("file"), "final")?;
    git(
        &worker,
        &[
            "-c",
            "user.name=user",
            "-c",
            "user.email=user@test",
            "commit",
            "-am",
            "manual",
        ],
    );
    let heads = peer.heads(&a).await?;

    peer.hold_bundle.store(true, SeqCst);
    let explicit = queue.synchronize(&pool, &a, &peer, Trigger::Explicit);
    tokio::pin!(explicit);
    tokio::select! { _=peer.started.notified()=>{}, result=&mut explicit=>panic!("{result:?}") }
    let end = queue.synchronize(&pool, &a, &peer, Trigger::RunFinished { run, attempt });
    tokio::pin!(end);
    let pending = async {
        loop {
            let current = Assignment::find(&pool, ws).await.unwrap().unwrap();
            if current.pending.is_some() {
                break current;
            }
            tokio::task::yield_now().await;
        }
    };
    let saved = tokio::select! {
        result=timeout(Duration::from_secs(5),pending)=>result?,
        result=&mut end=>panic!("{result:?}")
    };
    assert_eq!(
        saved.pending,
        Some(db::models::workspace_assignment::Intent::Run { run, attempt })
    );
    assert!(
        saved
            .check_next_run(&mut *pool.acquire().await?)
            .await
            .is_err()
    );
    peer.connected.store(false, SeqCst);
    peer.release.notify_one();
    explicit.await?;
    assert_eq!(events.try_recv()?, ws);
    assert_eq!(
        fs::read_to_string(tmp.path().join("mirror/alpha/file"))?,
        "final"
    );
    assert!(end.await.is_err());
    assert_eq!(queue.status(), Status::Failed);
    assert_eq!(peer.history.load(SeqCst), 0);
    let pending = Assignment::find(&pool, ws).await?.unwrap();
    assert_eq!(pending.pending, saved.pending);
    let bytes = peer.progress.load(SeqCst);
    peer.connected.store(true, SeqCst);
    queue
        .synchronize(&pool, &pending, &peer, Trigger::Reconnect)
        .await?;
    assert_eq!(peer.progress.load(SeqCst), bytes);
    assert_eq!(peer.history.load(SeqCst), 1);
    assert_eq!(events.try_recv()?, ws);
    a.check_next_run(&mut *pool.acquire().await?).await?;
    assert_eq!(verified_collection(&pool, &a).await?.heads, heads);
    fs::remove_dir_all(store_path(&a).parent().unwrap())?;
    Ok(())
}

#[tokio::test]
async fn changed_target_cannot_collect_but_rescue_still_works() -> Result<()> {
    for relocate in [false, true] {
        let tmp = tempfile::tempdir()?;
        let pool = database(&tmp.path().join("db")).await?;
        let ws = Uuid::new_v4();
        let (placing, peer, _) = place(tmp.path(), &pool, ws).await?;
        let (tx, _events) = mpsc::unbounded_channel();
        let queue = Schedule::for_workspace(ws, tx);
        queue
            .synchronize(&pool, &placing, &peer, Trigger::Baseline)
            .await?;
        let a = Assignment::find(&pool, ws).await?.unwrap();
        let trigger = if relocate {
            Trigger::BeforeRelocation {
                request: Uuid::new_v4(),
            }
        } else {
            let (run, _, attempt) = add_run(&pool, ws).await;
            Trigger::RunFinished { run, attempt }
        };
        peer.hold.store(true, SeqCst);
        let final_sync = queue.synchronize(&pool, &a, &peer, trigger);
        tokio::pin!(final_sync);
        tokio::select! { _=peer.started.notified()=>{}, result=&mut final_sync=>panic!("{result:?}") }
        let pending = Assignment::find(&pool, ws).await?.unwrap();
        assert!(
            pending
                .check_next_run(&mut *pool.acquire().await?)
                .await
                .is_err()
        );
        add_run(&pool, ws).await;
        peer.release.notify_one();
        assert!(final_sync.await.is_err());
        assert!(
            queue
                .synchronize(&pool, &pending, &peer, Trigger::Reconnect)
                .await
                .is_err()
        );
        assert_eq!(queue.status(), Status::Failed);
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM workspace_collections")
            .fetch_one(&pool)
            .await?;
        assert_eq!(count, 0);
        revoke(&pool, &pending).await?;
        assert!(Assignment::find(&pool, ws).await?.unwrap().revoked);
        assert!(
            peer.worker
                .root(&peer.placement)
                .join("alpha/file")
                .exists()
        );
        assert!(
            queue
                .synchronize(&pool, &a, &peer, Trigger::Explicit)
                .await
                .is_err()
        );
        fs::remove_dir_all(store_path(&a).parent().unwrap())?;
    }
    Ok(())
}

#[tokio::test]
async fn routine_sync_only_notifies_on_change_and_failed_final_is_retryable() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let pool = database(&tmp.path().join("db")).await?;
    let ws = Uuid::new_v4();
    let (placing, peer, _) = place(tmp.path(), &pool, ws).await?;
    let (tx, mut events) = mpsc::unbounded_channel();
    let queue = Schedule::for_workspace(ws, tx);
    queue
        .synchronize(&pool, &placing, &peer, Trigger::Baseline)
        .await?;
    assert_eq!(events.try_recv()?, ws);
    let a = Assignment::find(&pool, ws).await?.unwrap();
    let (run, _, attempt) = add_run(&pool, ws).await;
    let end = Trigger::RunFinished { run, attempt };
    sqlx::query("UPDATE agent_runs SET status='running'")
        .execute(&pool)
        .await?;
    assert!(queue.synchronize(&pool, &a, &peer, end).await.is_err());
    assert_eq!(peer.captures.load(SeqCst), 1);
    let worker = peer.worker.root(&peer.placement).join("alpha");
    for trigger in [
        Trigger::Explicit,
        Trigger::Periodic(Activity::Run { run, attempt }),
    ] {
        sqlx::query("UPDATE workspace_assignments SET last_synced_at='2000-01-01 00:00:00'")
            .execute(&pool)
            .await?;
        queue.synchronize(&pool, &a, &peer, trigger).await?;
        assert_eq!(queue.status(), Status::Synced);
        assert!(Assignment::find(&pool, ws).await?.unwrap().last_synced_at >= a.last_synced_at);
        assert!(events.is_empty());
        fs::write(worker.join("file"), format!("{trigger:?}"))?;
        queue.synchronize(&pool, &a, &peer, trigger).await?;
        assert_eq!(events.try_recv()?, ws);
    }
    sqlx::query("UPDATE agent_runs SET status='succeeded'")
        .execute(&pool)
        .await?;
    git(&worker, &["checkout", "--detach"]);
    assert!(queue.synchronize(&pool, &a, &peer, end).await.is_err());
    assert_eq!(queue.status(), Status::Failed);
    assert!(events.is_empty());
    let pending = Assignment::find(&pool, ws).await?.unwrap();
    assert!(
        pending
            .check_next_run(&mut *pool.acquire().await?)
            .await
            .is_err()
    );
    git(&worker, &["checkout", "topic"]);
    let frozen = fs::read(worker.join("file"))?;
    fs::write(worker.join("file"), "later write")?;
    let bytes = peer.progress.load(SeqCst);
    queue.synchronize(&pool, &a, &peer, end).await?;
    assert_eq!(queue.status(), Status::Synced);
    assert_eq!(fs::read(tmp.path().join("mirror/alpha/file"))?, frozen);
    assert_eq!(peer.progress.load(SeqCst), bytes);
    assert_eq!(events.try_recv()?, ws);
    assert!(events.is_empty());
    a.check_next_run(&mut *pool.acquire().await?).await?;
    fs::remove_dir_all(store_path(&a).parent().unwrap())?;
    Ok(())
}

#[tokio::test]
#[ignore = "uses the production 60 second interval"]
async fn active_interval_restarts_after_a_long_transfer() -> Result<()> {
    use tokio::{
        sync::watch,
        time::{Duration, Instant, timeout},
    };
    let tmp = tempfile::tempdir()?;
    let pool = database(&tmp.path().join("db")).await?;
    let ws = Uuid::new_v4();
    let (placing, peer, _) = place(tmp.path(), &pool, ws).await?;
    let (published, mut events) = mpsc::unbounded_channel();
    let queue = Schedule::for_workspace(ws, published);
    queue
        .synchronize(&pool, &placing, &peer, Trigger::Baseline)
        .await?;
    assert_eq!(events.recv().await, Some(ws));
    let a = Assignment::find(&pool, ws).await?.unwrap();
    let (active, rx) = watch::channel(true);
    let worker = peer.worker.root(&peer.placement);
    fs::write(worker.join("alpha/file"), "explicit")?;
    let periodic = queue.while_active(&pool, &a, &peer, Activity::Setup, rx);
    tokio::pin!(periodic);
    peer.hold.store(true, SeqCst);
    let explicit = queue.synchronize(&pool, &a, &peer, Trigger::Explicit);
    tokio::pin!(explicit);
    tokio::select! { _=peer.started.notified()=>{}, result=&mut explicit=>panic!("{result:?}") }
    assert!(
        timeout(Duration::from_secs(61), &mut periodic)
            .await
            .is_err()
    );
    assert_eq!(peer.captures.load(SeqCst), 2);
    peer.release.notify_one();
    explicit.await?;
    let completed = Instant::now();
    assert_eq!(events.try_recv()?, ws);
    fs::write(worker.join("alpha/file"), "periodic")?;
    tokio::select! {
        result=timeout(Duration::from_secs(75),events.recv())=>assert_eq!(result?,Some(ws)),
        result=&mut periodic=>panic!("{result:?}")
    }
    assert_eq!(peer.captures.load(SeqCst), 3);
    assert!(completed.elapsed() >= Duration::from_millis(59990));
    active.send(false)?;
    periodic.await?;
    assert_eq!(peer.history.load(SeqCst), 0);
    fs::remove_dir_all(store_path(&a).parent().unwrap())?;
    Ok(())
}
