//! Isolated regression fixtures for normal maintenance owner recovery and publication.
use std::path::{Path, PathBuf};

use chrono::Utc;
use db::models::{
    repository_state::RepositoryMemoryStore,
    session::{CreateSession, Session},
    workspace::Workspace,
    workspace_repo::{CreateWorkspaceRepo, WorkspaceRepo},
};
use executors::{
    executors::{BaseCodingAgent, provider_adapter::DirectProvider},
    profile::ExecutorConfig,
    provider_policy::direct_provider_capability_snapshot,
    runtime::*,
};
use serde_json::json;
use services::services::openwiki;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::DeploymentImpl;

fn git(root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}

async fn record_stub_audit(
    f: &Fixture,
    request: &AgentRunRequestEnvelope,
    attempt: &RunAttemptRequest,
    frames: Vec<serde_json::Value>,
    status: &str,
) -> anyhow::Result<()> {
    use executors::runtime::{
        NativeAuditChannel, NativeAuditDirection, NativeAuditMetadata, NativeAuditWriter,
    };
    let now = Utc::now();
    sqlx::query("UPDATE agent_runs SET status=? WHERE id=?")
        .bind(status)
        .bind(request.agent_run_id)
        .execute(&f.pool)
        .await?;
    sqlx::query("UPDATE agent_run_attempts SET status=?, finished_at=? WHERE id=?")
        .bind(status)
        .bind(now)
        .bind(attempt.run_attempt_id)
        .execute(&f.pool)
        .await?;
    sqlx::query("UPDATE agent_process_registry SET registry_status='exited', pid=123, process_started_at=?, observed_exited_at=? WHERE run_attempt_id=?")
        .bind(now).bind(now).bind(attempt.run_attempt_id).execute(&f.pool).await?;
    let mut writer = NativeAuditWriter::create_in(
        f._temp.path(),
        NativeAuditMetadata {
            session_id: request.session_id,
            agent_run_id: request.agent_run_id,
            turn_id: request.turn_id,
            run_attempt_id: attempt.run_attempt_id,
            run_attempt_number: attempt.attempt_number,
            provider_id: "codex".into(),
            runtime_profile_id: request.runtime_profile_id.clone(),
            workspace_path: request.workspace.path.clone(),
            runtime_version: None,
            protocol_version: None,
            adapter_version: "fixture".into(),
            mapper_version: "fixture".into(),
            created_at: now,
        },
    )?;
    let header = json!({"id":3,"result":{"thread":{"id":"root"},"cwd":request.workspace.path}});
    for frame in std::iter::once(header).chain(frames) {
        writer.append_bytes(
            NativeAuditDirection::Output,
            NativeAuditChannel::Stdout,
            "application/json",
            Uuid::new_v4(),
            &serde_json::to_vec(&frame)?,
            None,
        )?;
    }
    let manifest = writer.close()?;
    sqlx::query("INSERT INTO native_audit_streams (id, session_id, agent_run_id, run_attempt_id, audit_schema_version, adapter_version, mapper_version, manifest_relative_path, frames_relative_path, integrity_status) VALUES (?, ?, ?, ?, 1, 'fixture', 'fixture', ?, ?, 'complete')")
        .bind(attempt.run_attempt_id).bind(request.session_id).bind(request.agent_run_id).bind(attempt.run_attempt_id)
        .bind(f._temp.path().join(manifest.manifest_relative_path).to_str())
        .bind(f._temp.path().join(manifest.frames_relative_path).to_str()).execute(&f.pool).await?;
    Ok(())
}

async fn record_lifecycle(
    f: &Fixture,
    request: &AgentRunRequestEnvelope,
    attempt: &RunAttemptRequest,
    status: executors::runtime::AgentRunStatus,
) -> anyhow::Result<()> {
    use executors::runtime::{
        AGENT_EVENT_PAYLOAD_VERSION, AGENT_EVENT_SCHEMA_VERSION, AgentEventEnvelope,
        AgentEventPayload,
    };
    db::models::agent_runtime::AgentEventRecord::append_and_project(
        &f.pool,
        &AgentEventEnvelope {
            schema_version: AGENT_EVENT_SCHEMA_VERSION,
            payload_version: AGENT_EVENT_PAYLOAD_VERSION,
            event_id: Uuid::new_v4(),
            session_id: request.session_id,
            agent_run_id: request.agent_run_id,
            turn_id: request.turn_id,
            run_attempt_id: attempt.run_attempt_id,
            run_attempt_number: attempt.attempt_number,
            sequence: 1,
            correlation_id: request.correlation_id,
            timestamp: Utc::now(),
            native_refs: Vec::new(),
            payload: AgentEventPayload::LifecycleChanged { status },
        },
    )
    .await?;
    Ok(())
}

fn stub_wiki_call(
    tool: &str,
    args: serde_json::Value,
    result: serde_json::Value,
) -> Vec<serde_json::Value> {
    let id = Uuid::new_v4();
    ["item/started", "item/completed"].into_iter().map(|method| json!({
        "method":method,"params":{"threadId":"root","item":{
            "id":id,"type":"mcpToolCall","server":"openwiki","tool":tool,
            "arguments":args,"result":{"structuredContent":result},"error":null,"status":"completed"
        }}
    })).collect()
}

struct Fixture {
    _temp: tempfile::TempDir,
    pool: SqlitePool,
    root: PathBuf,
    maintenance: PathBuf,
    source: String,
    store: RepositoryMemoryStore,
    repository_id: Uuid,
    workspace_id: Uuid,
}

impl Fixture {
    async fn with_deployment_pool(pool: SqlitePool, existing_wiki: bool) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        std::fs::create_dir(&root).unwrap();
        git(&root, &["init", "-b", "main"]);
        git(&root, &["config", "user.name", "LVK fixture"]);
        git(&root, &["config", "user.email", "fixture@example.invalid"]);
        std::fs::write(root.join("source.rs"), "authoritative source").unwrap();
        if existing_wiki {
            std::fs::create_dir(root.join("openwiki")).unwrap();
            std::fs::write(
                root.join("openwiki/index.md"),
                "# Previously published Wiki\n",
            )
            .unwrap();
            std::fs::write(
                root.join("openwiki/quickstart.md"),
                "# Previous quickstart\n",
            )
            .unwrap();
        }
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "integrated source"]);
        let source = git(&root, &["rev-parse", "HEAD"]);
        let maintenance = temp.path().join("maintenance/repo");
        git(
            &root,
            &[
                "worktree",
                "add",
                "-b",
                "wiki",
                maintenance.to_str().unwrap(),
            ],
        );
        let repository_id = Uuid::new_v4();
        let store = RepositoryMemoryStore::for_repository(&pool, "repo", repository_id).unwrap();
        let workspace_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO repos (id, path, name, display_name) VALUES (?, ?, 'repo', 'Fixture')",
        )
        .bind(repository_id)
        .bind(root.to_str())
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO workspaces (id, branch, container_ref, usage, execution_owner) VALUES (?, 'wiki', ?, 'execution_only', ?)")
            .bind(workspace_id)
            // This fixture imports an already-owned checkout. Publish its root
            // only after its membership/placement has been established.
            .bind(Option::<String>::None)
            .bind(sqlx::types::Json(db::models::workspace_usage::WorkspaceExecutionOwner::new(
                db::models::workspace_usage::OPENWIKI_SYNC, repository_id, None,
            )))
            .execute(&pool)
            .await
            .unwrap();
        WorkspaceRepo::create_many(
            &pool,
            workspace_id,
            &[CreateWorkspaceRepo {
                repo_id: repository_id,
                target_branch: "main".into(),
            }],
        )
        .await
        .unwrap();
        db::models::workspace::Workspace::update_container_ref(
            &pool,
            workspace_id,
            maintenance.parent().unwrap().to_str().unwrap(),
        )
        .await
        .unwrap();
        Self {
            _temp: temp,
            pool,
            root,
            maintenance,
            source,
            store,
            repository_id,
            workspace_id,
        }
    }
}
#[tokio::test]
async fn generation_publication_drives_generated_issue_status() -> anyhow::Result<()> {
    use deployment::Deployment;
    use utils::repository_memory::RepositoryWikiOperation::{Initialize, Rebuild};

    // Deployment reads process-wide paths. Run only this test in a fresh instance
    // so parallel tests and the developer's instance cannot share its database.
    const CHILD: &str = "LVK_TEST_OPENWIKI_GENERATION_DIR";
    let Some(directory) = std::env::var_os(CHILD) else {
        let instance = tempfile::Builder::new()
            .prefix("lvk-openwiki-generation-")
            .tempdir()?;
        let output = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env(CHILD, instance.path())
            .env("LVK_INSTANCE_DIR", instance.path())
            .env("LVK_REQUIRE_ISOLATED_INSTANCE", "1")
            .output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return Ok(());
    };
    let instance = PathBuf::from(directory);
    anyhow::ensure!(
        instance == PathBuf::from(std::env::var_os("LVK_INSTANCE_DIR").unwrap())
            && instance.is_absolute()
            && instance
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("lvk-openwiki-generation-")
            && instance.read_dir()?.next().is_none()
    );
    let shutdown = tokio_util::sync::CancellationToken::new();
    let deployment = DeploymentImpl::new(shutdown.clone()).await?;
    for operation in [Initialize, Rebuild] {
        check_generation_publication(&deployment, operation).await?;
    }
    shutdown.cancel();
    Ok(())
}

async fn check_generation_publication(
    deployment: &DeploymentImpl,
    operation: utils::repository_memory::RepositoryWikiOperation,
) -> anyhow::Result<()> {
    use db::models::workspace_usage::{OPENWIKI_SYNC, WorkspaceExecutionTerminalStatus};
    use deployment::Deployment;
    use utils::repository_memory::{
        RepositoryMemoryState, RepositoryWikiOperation, RepositoryWikiSyncScope,
    };

    let rebuild = operation == RepositoryWikiOperation::Rebuild;
    let f = Fixture::with_deployment_pool(deployment.db().pool.clone(), rebuild).await;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'Fixture',?)")
        .bind(project)
        .bind(if rebuild { "REBUILD" } else { "INIT" })
        .execute(&f.pool)
        .await?;
    sqlx::query("INSERT INTO project_repos(id,project_id,repo_id) VALUES(?,?,?)")
        .bind(Uuid::new_v4())
        .bind(project)
        .bind(f.repository_id)
        .execute(&f.pool)
        .await?;
    db::models::project_status::seed_default_statuses(&mut *f.pool.acquire().await?, project)
        .await?;
    let workspace = Workspace::find_by_id(&f.pool, f.workspace_id)
        .await?
        .unwrap();
    super::project_context::link(&f.pool, &workspace, Some(project)).await?;
    let issue_status = || {
        sqlx::query_scalar::<_, String>(
            "SELECT s.kind
             FROM generated_issue_workspaces g
             JOIN local_issues i ON i.id = g.issue_id
             JOIN local_project_statuses s ON s.id = i.status_id
             WHERE g.workspace_id = ?",
        )
        .bind(f.workspace_id)
        .fetch_one(&f.pool)
    };
    let session = Session::create(
        &f.pool,
        &CreateSession {
            executor: Some("CODEX".into()),
            name: None,
        },
        Uuid::new_v4(),
        f.workspace_id,
    )
    .await?;
    let (mut request, mut attempt) = dispatch_envelopes(&f, session.id, Uuid::new_v4());
    request.workspace.path = f
        .maintenance
        .parent()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    attempt.workspace.path = request.workspace.path.clone();
    attempt.executor_config.execution_mode = Some(executors::profile::ExecutionMode::Goal);
    let run = request.agent_run_id;
    db::models::agent_runtime::AgentRunRecord::persist_identity_before_launch(
        &f.pool, &request, &attempt,
    )
    .await?;
    Workspace::bind_execution_owner(&f.pool, f.workspace_id, OPENWIKI_SYNC, run).await?;
    if rebuild {
        openwiki::management::remove_generated(&f.maintenance, &f.source)?;
    }
    std::fs::create_dir_all(f.maintenance.join("openwiki"))?;
    let instructions = super::select_wiki_instructions(&f.maintenance, None)?;
    f.store
        .save_state(&RepositoryMemoryState {
            enabled: true,
            target_branch: Some("main".into()),
            active_operation: operation,
            active_source_commit: Some(f.source.clone()),
            active_run_id: Some(run),
            maintenance_workspace_id: Some(f.workspace_id),
            maintenance_session_id: Some(session.id),
            active_wiki_instructions_digest: Some(format!("{:x}", Sha256::digest(&instructions))),
            active_wiki_instructions: Some(instructions.clone()),
            active_sync_scope: RepositoryWikiSyncScope::CurrentSource,
            ..Default::default()
        })
        .await?;
    openwiki::setup::prepare_with_instructions(
        &f.store,
        f.workspace_id,
        &f.maintenance,
        &f.source,
        Some(&instructions),
    )?;
    std::fs::write(
        f.maintenance.join("openwiki/index.md"),
        "# Generated Wiki\n",
    )?;
    if !rebuild {
        std::fs::write(
            f.maintenance.join("openwiki/quickstart.md"),
            "# New quickstart\n",
        )?;
    }
    let wiki_run = Uuid::new_v4();
    let (mode, args) = if rebuild {
        (
            "update",
            json!({"root":f.maintenance,"mode":"update","force":true}),
        )
    } else {
        ("init", json!({"root":f.maintenance,"mode":"init"}))
    };
    let mut frames = stub_wiki_call(
        "openwiki_begin",
        args,
        json!({"status":"active","root":f.maintenance,"mode":mode,"runId":wiki_run,"resumed":false}),
    );
    frames.extend(stub_wiki_call(
        "openwiki_finish",
        json!({"runId":wiki_run}),
        json!({"status":"complete"}),
    ));
    record_stub_audit(&f, &request, &attempt, frames, "succeeded").await?;
    record_lifecycle(&f, &request, &attempt, AgentRunStatus::Succeeded).await?;
    assert_eq!(issue_status().await?, "in_progress");
    super::complete_sync(deployment, f.repository_id, run).await?;
    let outcome = wait_for_release(&f)
        .await?
        .execution_owner
        .unwrap()
        .0
        .result
        .unwrap();
    let target = git(&f.root, &["rev-parse", "main"]);
    let checkpoint = f.store.publication(run).await?;
    if rebuild {
        assert_eq!(outcome.status, WorkspaceExecutionTerminalStatus::Failed);
        assert!(
            outcome
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("quickstart.md"),
            "{outcome:?}"
        );
        assert!(checkpoint.is_none());
        assert_eq!(target, f.source);
        assert_eq!(
            git(&f.root, &["show", "main:openwiki/quickstart.md"]),
            "# Previous quickstart"
        );
        assert_eq!(issue_status().await?, "in_review");
    } else {
        assert_eq!(
            outcome.status,
            WorkspaceExecutionTerminalStatus::Succeeded,
            "{outcome:?}"
        );
        assert_ne!(target, f.source);
        assert_eq!(
            checkpoint.unwrap().maintenance_commit.as_deref(),
            Some(target.as_str())
        );
        assert_eq!(outcome.wiki_commit.as_deref(), Some(target.as_str()));
        assert_eq!(
            git(&f.root, &["show", "main:openwiki/quickstart.md"]),
            "# New quickstart"
        );
        assert_eq!(issue_status().await?, "done");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a fresh task-owned lvk-openwiki-files-* LVK_INSTANCE_DIR; run alone"]
async fn same_sha_instruction_only_sync_publishes_frozen_text() -> anyhow::Result<()> {
    use deployment::Deployment;
    use utils::repository_memory::{RepositoryMemoryState, RepositoryWikiSyncScope};

    let instance = PathBuf::from(std::env::var("LVK_INSTANCE_DIR")?);
    anyhow::ensure!(
        instance.is_absolute()
            && instance
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("lvk-openwiki-files-")
            && !instance.join("data/db.v2.sqlite").exists()
    );
    let shutdown = tokio_util::sync::CancellationToken::new();
    let deployment = DeploymentImpl::new(shutdown.clone()).await?;
    let f = Fixture::with_deployment_pool(deployment.db().pool.clone(), true).await;
    let digest = |text: &str| format!("{:x}", Sha256::digest(text.as_bytes()));
    let old = crate::routes::openwiki::select_wiki_instructions(&f.maintenance, None)?;
    let mut state = RepositoryMemoryState {
        enabled: true,
        target_branch: Some("main".into()),
        applied_wiki_instructions_digest: Some(digest(&old)),
        ..Default::default()
    };
    f.store.save_state(&state).await?;
    let save =
        |content: &'static str| crate::routes::openwiki::management::SaveRepositoryWikiFile {
            branch: "main".into(),
            source: f.source.clone(),
            path: "openwiki/INSTRUCTIONS.md".into(),
            content: content.into(),
            clear_override: Some(false),
        };
    let _ = crate::routes::openwiki::management::save_file(
        axum::extract::State(deployment.clone()),
        axum::extract::Path(f.repository_id),
        axum::Json(save("A\n")),
    )
    .await?;
    assert_eq!(git(&f.root, &["rev-parse", "HEAD"]), f.source);
    assert!(git(&f.root, &["status", "--porcelain"]).is_empty());
    assert_eq!(git(&f.maintenance, &["rev-parse", "HEAD"]), f.source);
    assert!(git(&f.maintenance, &["status", "--porcelain"]).is_empty());
    assert!(!f.root.join("openwiki/INSTRUCTIONS.md").exists());
    let session = Session::create(
        &f.pool,
        &CreateSession {
            executor: Some("CODEX".into()),
            name: None,
        },
        Uuid::new_v4(),
        f.workspace_id,
    )
    .await?;
    let (mut request, mut attempt) = dispatch_envelopes(&f, session.id, Uuid::new_v4());
    request.workspace.path = f
        .maintenance
        .parent()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    attempt.workspace.path = request.workspace.path.clone();
    db::models::agent_runtime::AgentRunRecord::persist_identity_before_launch(
        &f.pool, &request, &attempt,
    )
    .await?;
    state = f.store.state().await?;
    let frozen = crate::routes::openwiki::select_wiki_instructions(
        &f.maintenance,
        state.wiki_instructions.as_deref(),
    )?;
    assert_eq!(frozen, "A\n");
    state.active_wiki_instructions_digest = Some(digest(&frozen));
    state.active_wiki_instructions_override = true;
    state.active_wiki_instructions = Some(frozen);
    state.active_source_commit = Some(f.source.clone());
    state.active_sync_scope = RepositoryWikiSyncScope::CurrentSource;
    state.active_run_id = Some(request.agent_run_id);
    state.maintenance_workspace_id = Some(f.workspace_id);
    state.maintenance_session_id = Some(session.id);
    let (input_digest, _) = openwiki::sync_input::prepare(
        &f.store,
        f.repository_id,
        f.workspace_id,
        &f.source,
        "main",
        &[],
        &state.active_sync_scope,
    )?;
    state.active_sync_input_digest = Some(input_digest);
    f.store.save_state(&state).await?;
    openwiki::setup::prepare_with_instructions(
        &f.store,
        f.workspace_id,
        &f.maintenance,
        &f.source,
        state.active_wiki_instructions.as_deref(),
    )?;
    assert_eq!(
        std::fs::read_to_string(f.maintenance.join("openwiki/INSTRUCTIONS.md"))?,
        "A\n"
    );
    let wiki_run = Uuid::new_v4();
    let args = json!({"root":f.maintenance,"mode":"update","force":true});
    record_stub_audit(&f, &request, &attempt, stub_wiki_call(
        "openwiki_begin", args.clone(),
        json!({"status":"active","root":f.maintenance,"mode":"update","runId":wiki_run,"resumed":false}),
    ), "failed").await?;
    let _ = crate::routes::openwiki::management::save_file(
        axum::extract::State(deployment.clone()),
        axum::extract::Path(f.repository_id),
        axum::Json(save("B\n")),
    )
    .await?;
    state = f.store.state().await?;
    assert_eq!(state.active_wiki_instructions.as_deref(), Some("A\n"));
    openwiki::setup::prepare_with_instructions(
        &f.store,
        f.workspace_id,
        &f.maintenance,
        &f.source,
        state.active_wiki_instructions.as_deref(),
    )?;
    assert_eq!(
        std::fs::read_to_string(f.maintenance.join("openwiki/INSTRUCTIONS.md"))?,
        "A\n"
    );
    std::fs::write(
        f.maintenance.join("openwiki/index.md"),
        "# Updated with A\n",
    )?;
    let mut retry = attempt.clone();
    retry.request_id = Uuid::new_v4();
    retry.idempotency_key = Uuid::new_v4().to_string();
    retry.run_attempt_id = Uuid::new_v4();
    retry.attempt_number = 2;
    retry.mode = RunAttemptMode::Resume;
    db::models::agent_runtime::AgentRunRecord::persist_retry_attempt_before_launch(
        &f.pool, &request, &retry,
    )
    .await?;
    sqlx::query("UPDATE agent_runs SET status='succeeded' WHERE id=?")
        .bind(request.agent_run_id)
        .execute(&f.pool)
        .await?;
    sqlx::query("UPDATE agent_run_attempts SET status='succeeded' WHERE id=?")
        .bind(retry.run_attempt_id)
        .execute(&f.pool)
        .await?;
    sqlx::query("UPDATE agent_process_registry SET registry_status='exited', pid=123, process_started_at=?, observed_exited_at=? WHERE run_attempt_id=?")
        .bind(Utc::now()).bind(Utc::now()).bind(retry.run_attempt_id).execute(&f.pool).await?;
    let incomplete = db::models::agent_runtime::AgentRunRecord::find(&f.pool, request.agent_run_id)
        .await?
        .unwrap();
    let repo = db::models::repo::Repo::find_by_id(&f.pool, f.repository_id)
        .await?
        .unwrap();
    // Missing retry audit must never count as a successful resumed Sync.
    let attempts = super::completion::ensure_processes_exited(&f.pool, &incomplete).await?;
    assert!(super::completion::resumable_writer_completion_proof(
        &f.pool, &incomplete, &attempts, f.workspace_id, Path::new(&incomplete.workspace_path),
        &f.maintenance, openwiki::completion::CompletionPolicy::ForcedUpdate
    ).await.is_err());
    let mut frames = stub_wiki_call(
        "openwiki_begin",
        args,
        json!({"status":"active","root":f.maintenance,"mode":"update","runId":wiki_run,"resumed":true}),
    );
    frames.extend(stub_wiki_call(
        "openwiki_finish",
        json!({"runId":wiki_run}),
        json!({"status":"complete"}),
    ));
    record_stub_audit(&f, &request, &retry, frames, "succeeded").await?;
    use db::models::workspace_usage::{
        OPENWIKI_SYNC, WorkspaceExecutionOwner, WorkspaceExecutionTerminalStatus,
    };
    use executors::runtime::AgentRunStatus;
    let run_id = request.agent_run_id;
    sqlx::query("UPDATE workspaces SET execution_owner=? WHERE id=?")
        .bind(sqlx::types::Json(WorkspaceExecutionOwner::new(
            OPENWIKI_SYNC,
            f.repository_id,
            Some(run_id),
        )))
        .bind(f.workspace_id)
        .execute(&f.pool)
        .await?;
    record_lifecycle(&f, &request, &retry, AgentRunStatus::Succeeded).await?;
    let wiki_guard = f.store.try_lock()?;
    let git_guard = deployment.git().try_publication_guard(&f.root)?;
    crate::routes::openwiki::watch_sync_completion(&deployment, f.repository_id, run_id).await?;
    crate::routes::openwiki::confirm_interrupted(&deployment, &repo, &f.store, &mut state, false)
        .await?;
    assert_eq!(state.active_run_id, Some(run_id));
    assert!(f.maintenance.join("openwiki/INSTRUCTIONS.md").exists());
    drop(wiki_guard);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while f.maintenance.join("openwiki/INSTRUCTIONS.md").exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await?;
    assert_eq!(git(&f.maintenance, &["rev-parse", "HEAD"]), f.source);
    assert_eq!(git(&f.root, &["rev-parse", "main"]), f.source);
    assert!(f.store.publication(run_id).await?.is_none());
    assert_eq!(f.store.state().await?.active_run_id, Some(run_id));
    drop(git_guard);
    let workspace = wait_for_release(&f).await?;
    let outcome = workspace.execution_owner.unwrap().0.result.unwrap();
    assert_eq!(outcome.status, WorkspaceExecutionTerminalStatus::Succeeded);
    assert!(!outcome.no_op);
    assert_eq!(
        outcome.wiki_commit.as_deref(),
        Some(git(&f.root, &["rev-parse", "main"]).as_str())
    );
    assert!(!f.maintenance.join("openwiki/INSTRUCTIONS.md").exists());
    assert!(
        !git(&f.root, &["diff", "--name-only", &f.source, "main"])
            .lines()
            .any(|path| path == "openwiki/INSTRUCTIONS.md")
    );
    let state = f.store.state().await?;
    assert_eq!(state.applied_wiki_instructions_digest, Some(digest("A\n")));
    assert_eq!(
        state.applied_wiki_instructions_override.as_deref(),
        Some("A\n")
    );
    assert_eq!(state.wiki_instructions.as_deref(), Some("B\n"));
    let (shown, _) = crate::routes::openwiki::status_snapshot(&deployment, f.repository_id).await?;
    assert!(shown.wiki_instructions_pending);
    shutdown.cancel();
    Ok(())
}

async fn wait_for_release(f: &Fixture) -> anyhow::Result<Workspace> {
    Ok(
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let workspace = Workspace::find_by_id(&f.pool, f.workspace_id)
                    .await?
                    .unwrap();
                if !workspace.is_execution_only() {
                    return Ok::<_, sqlx::Error>(workspace);
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await??,
    )
}

#[tokio::test]
#[ignore = "requires a fresh task-owned lvk-openwiki-files-* LVK_INSTANCE_DIR; run alone"]
async fn startup_wiki_sync_only_resubscribes_existing_run_and_releases_terminal_workspaces()
-> anyhow::Result<()> {
    use deployment::Deployment;

    let instance = PathBuf::from(std::env::var("LVK_INSTANCE_DIR")?);
    anyhow::ensure!(
        instance.is_absolute()
            && instance
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("lvk-openwiki-files-")
            && !instance.join("data/db.v2.sqlite").exists()
    );
    let shutdown = tokio_util::sync::CancellationToken::new();
    let deployment = DeploymentImpl::new(shutdown.clone()).await?;
    for already_running in [false, true] {
        check_sync_startup(&deployment, already_running).await?;
    }
    shutdown.cancel();
    Ok(())
}

async fn check_sync_startup(
    deployment: &DeploymentImpl,
    already_running: bool,
) -> anyhow::Result<()> {
    use db::models::{
        agent_runtime::AgentRunRecord,
        workspace_usage::{
            OPENWIKI_SYNC, WorkspaceExecutionOwner, WorkspaceExecutionTerminalStatus,
        },
    };
    use deployment::Deployment;
    use executors::runtime::{
        AGENT_RUN_COMMAND_SCHEMA_VERSION, AgentRunPortCommand, AgentRunPortCommandEnvelope,
        AgentRunStatus,
    };
    use utils::repository_memory::RepositoryMemoryState;
    let f = Fixture::with_deployment_pool(deployment.db().pool.clone(), true).await;
    let session = Session::create(
        &f.pool,
        &CreateSession {
            executor: Some("CODEX".into()),
            name: None,
        },
        Uuid::new_v4(),
        f.workspace_id,
    )
    .await?;
    let (mut request, mut attempt) = dispatch_envelopes(&f, session.id, Uuid::new_v4());
    request.workspace.path = f
        .maintenance
        .parent()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    attempt.workspace.path = request.workspace.path.clone();
    let run_id = request.agent_run_id;
    sqlx::query("UPDATE workspaces SET execution_owner=? WHERE id=?")
        .bind(sqlx::types::Json(WorkspaceExecutionOwner::new(
            OPENWIKI_SYNC,
            f.repository_id,
            Some(run_id),
        )))
        .bind(f.workspace_id)
        .execute(&f.pool)
        .await?;
    AgentRunRecord::persist_identity_before_launch(&f.pool, &request, &attempt).await?;
    f.store
        .save_state(&RepositoryMemoryState {
            target_branch: Some("main".into()),
            active_run_id: Some(run_id),
            maintenance_workspace_id: Some(f.workspace_id),
            maintenance_session_id: Some(session.id),
            active_source_commit: Some(f.source.clone()),
            ..RepositoryMemoryState::enabled_defaults(None)
        })
        .await?;
    openwiki::setup::prepare_with_instructions(
        &f.store,
        f.workspace_id,
        &f.maintenance,
        &f.source,
        Some("temporary instructions"),
    )?;
    if already_running {
        record_lifecycle(&f, &request, &attempt, AgentRunStatus::Running).await?;
    }
    crate::routes::openwiki::confirm_startup(deployment).await?;
    let run = AgentRunRecord::find(&f.pool, run_id).await?.unwrap();
    if already_running {
        assert_eq!(run.status, AgentRunStatus::Running);
        assert!(f.maintenance.join("openwiki/INSTRUCTIONS.md").exists());
        // Simulate a hostless fixture reporting cancellation through the real
        // port after startup, rather than invoking product completion directly.
        services::services::agent_runtime::AgentRunCommandService::new(
            &f.pool,
            deployment.agent_run_port(),
        )
        .dispatch(AgentRunPortCommandEnvelope {
            schema_version: AGENT_RUN_COMMAND_SCHEMA_VERSION,
            command_id: Uuid::new_v4(),
            idempotency_key: format!("fixture-cancel:{run_id}"),
            agent_run_id: run_id,
            correlation_id: request.correlation_id,
            created_at: Utc::now(),
            command: AgentRunPortCommand::Cancel {
                reason: "fixture".into(),
            },
        })
        .await?;
    } else {
        assert_eq!(run.status, AgentRunStatus::Failed);
    }
    let workspace = wait_for_release(&f).await?;
    let result = workspace.execution_owner.unwrap().0.result.unwrap();
    assert_eq!(
        result.status,
        if already_running {
            WorkspaceExecutionTerminalStatus::Cancelled
        } else {
            WorkspaceExecutionTerminalStatus::Failed
        }
    );
    assert!(result.error.is_some());
    assert!(f.store.state().await?.active_run_id.is_none());
    assert!(!f.maintenance.join("openwiki/INSTRUCTIONS.md").exists());
    assert_eq!(git(&f.root, &["rev-parse", "HEAD"]), f.source);
    Ok(())
}

fn dispatch_envelopes(
    f: &Fixture,
    session: Uuid,
    run_id: Uuid,
) -> (AgentRunRequestEnvelope, RunAttemptRequest) {
    let agent_run = Uuid::new_v4();
    let turn = Uuid::new_v4();
    let attempt = Uuid::new_v4();
    let executor_config = ExecutorConfig::new(BaseCodingAgent::Codex);
    let request = AgentRunRequestEnvelope {
        schema_version: AGENT_REQUEST_SCHEMA_VERSION,
        payload_version: AGENT_REQUEST_PAYLOAD_VERSION,
        request_id: Uuid::new_v4(),
        idempotency_key: format!("cleanup-host-{agent_run}"),
        session_id: session,
        agent_run_id: agent_run,
        turn_id: turn,
        correlation_id: run_id,
        intent: AgentRunIntent::Initial,
        runtime_profile_id: executor_config.profile_id().cache_key(),
        provider_id: "codex".into(),
        workspace: WorkspaceReference {
            workspace_id: f.workspace_id,
            mode: WorkspaceMode::IsolatedWorktree,
            path: f.maintenance.to_string_lossy().into_owned(),
        },
        input: CanonicalMessage {
            message_id: Uuid::new_v4(),
            role: AgentRuntimeMessageRole::User,
            content: "cleanup fixture".into(),
        },
        created_at: Utc::now(),
    };
    let attempt_request = RunAttemptRequest {
        schema_version: request.schema_version,
        payload_version: request.payload_version,
        request_id: request.request_id,
        idempotency_key: format!("cleanup-attempt-{attempt}"),
        session_id: session,
        agent_run_id: agent_run,
        turn_id: turn,
        run_attempt_id: attempt,
        attempt_number: 1,
        correlation_id: run_id,
        mode: RunAttemptMode::Launch,
        transport: DirectProvider::Codex.transport(),
        runtime_profile_id: request.runtime_profile_id.clone(),
        provider_id: request.provider_id.clone(),
        workspace: request.workspace.clone(),
        capability_snapshot: direct_provider_capability_snapshot(
            DirectProvider::Codex,
            request.runtime_profile_id.clone(),
        ),
        executor_config,
        selected_skills: None,
        reset_to_message_id: None,
        provider_session: None,
        created_at: request.created_at,
    };
    (request, attempt_request)
}
