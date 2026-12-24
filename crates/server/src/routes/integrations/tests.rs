use std::path::Path;

use db::models::{
    integration::{IntegrationPayload, IntegrationValidationMode::*},
    repo::Repo,
    workspace::{CreateWorkspace, Workspace},
    workspace_repo::{CreateWorkspaceRepo, WorkspaceRepo},
};
use sqlx::SqlitePool;
use uuid::Uuid;

use super::{admission, project_repository_ids};

async fn project(pool: &SqlitePool, key: &str) -> (Uuid, Uuid) {
    let id = Uuid::new_v4();
    let status = Uuid::new_v4();
    let card = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'local Board',?)")
        .bind(id)
        .bind(key)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order) VALUES(?,?,'Todo','blue',0)")
        .bind(status).bind(id).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) VALUES(?,?,1,'TEST-1',?,'request',0)")
        .bind(card).bind(id).bind(status).execute(pool).await.unwrap();
    (id, card)
}

#[tokio::test]
async fn local_board_repository_candidates_follow_real_workspace_links_without_legacy_binding() {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
    let (project_a, card_a) = project(&pool, "BOARD1").await;
    let (project_b, card_b) = project(&pool, "BOARD2").await;
    let repo = Repo::find_or_create(&pool, Path::new("/local-board-repo"), "repo")
        .await
        .unwrap();
    let unrelated = Repo::find_or_create(&pool, Path::new("/unrelated-repo"), "other")
        .await
        .unwrap();
    let mut workspaces = Vec::new();
    for _ in 0..2 {
        let workspace = Workspace::create(
            &pool,
            &CreateWorkspace {
                branch: "feature".into(),
                name: None,
            },
            Uuid::new_v4(),
        )
        .await
        .unwrap();
        WorkspaceRepo::create_many(
            &pool,
            workspace.id,
            &[CreateWorkspaceRepo {
                repo_id: repo.id,
                target_branch: "main".into(),
            }],
        )
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO local_workspace_links(workspace_id,issue_id,project_id) VALUES(?,?,?)",
        )
        .bind(workspace.id)
        .bind(card_a)
        .bind(project_a)
        .execute(&pool)
        .await
        .unwrap();
        workspaces.push(workspace.id);
    }
    let legacy_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM project_repos")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(legacy_count, 0);
    assert_eq!(
        project_repository_ids(&pool, project_a).await.unwrap(),
        vec![repo.id]
    );
    assert!(
        project_repository_ids(&pool, project_b)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !project_repository_ids(&pool, project_a)
            .await
            .unwrap()
            .contains(&unrelated.id)
    );
    // Re-linking changes current Board membership, not historical event ownership.
    for id in workspaces {
        sqlx::query(
            "UPDATE local_workspace_links SET issue_id=?,project_id=? WHERE workspace_id=?",
        )
        .bind(card_b)
        .bind(project_b)
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    }
    assert!(
        project_repository_ids(&pool, project_a)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        project_repository_ids(&pool, project_b).await.unwrap(),
        vec![repo.id]
    );
    // Existing explicit bindings still work; overlapping associations deduplicate.
    for project in [project_a, project_b] {
        sqlx::query("INSERT INTO project_repos(id,project_id,repo_id) VALUES(?,?,?)")
            .bind(Uuid::new_v4())
            .bind(project)
            .bind(repo.id)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            project_repository_ids(&pool, project).await.unwrap(),
            vec![repo.id]
        );
    }
}

#[test]
fn remote_target_selection_rejects_a_branch_changed_before_formal_admission() {
    let directory = tempfile::tempdir().unwrap();
    let command = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(directory.path())
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    command(&["init", "-b", "main"]);
    command(&["config", "user.name", "Integration fixture"]);
    command(&["config", "user.email", "fixture@example.invalid"]);
    command(&["commit", "--allow-empty", "-m", "first"]);
    let git = git::GitService::new();
    let selected = admission::observe_target(&git, directory.path(), "main", None).unwrap();
    command(&["commit", "--allow-empty", "-m", "direct target update"]);
    let error =
        admission::observe_target(&git, directory.path(), "main", Some(&selected)).unwrap_err();
    assert!(error.to_string().contains("TARGET_CHANGED"));
    let current = admission::observe_target(&git, directory.path(), "main", None).unwrap();
    assert_ne!(selected, current);
    assert_eq!(
        admission::observe_target(&git, directory.path(), "main", Some(&current)).unwrap(),
        current
    );
    assert!(admission::observe_target(&git, directory.path(), "missing", None).is_err());
}

#[tokio::test]
async fn failed_admission_reconciles_durable_identity_without_replaying_or_leaking_diagnostics() {
    use db::models::integration::{IntegrationSelection, IntegrationSource};
    use executors::{executors::BaseCodingAgent, profile::ExecutorConfig};

    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
    let (project_id, card_id) = project(&pool, "BOARD").await;
    let repo = Repo::find_or_create(&pool, Path::new("/reconciliation-fixture"), "repo")
        .await
        .unwrap();
    let selection = IntegrationSelection {
        card_id,
        workspace_id: Uuid::new_v4(),
        expected_commit: "source-head".into(),
    };
    let mut request = super::CreateIntegrationRequest {
        request_id: Uuid::new_v4(),
        project_id,
        repository_id: repo.id,
        target_branch: "main".into(),
        selections: vec![selection.clone()],
        instructions: None,
        executor_config: None,
        validation_mode: Some(Auto),
    };
    for (error, expected_code) in [
        (
            anyhow::Error::from(admission::SelectionChanged::Target),
            "target_changed",
        ),
        (
            anyhow::Error::from(admission::SelectionChanged::Source),
            "source_changed",
        ),
        (
            anyhow::anyhow!("private diagnostic /secrets/token-123"),
            "integration_not_admitted",
        ),
    ] {
        let failure = admission::reconcile_failed_admission(&pool, &request, "target-head", &error)
            .await
            .unwrap_err();
        match failure {
            admission::AdmissionFailure::Rejected { code, message } => {
                assert_eq!(code, expected_code);
                assert!(!message.contains("token-123"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    let id = Uuid::new_v4();
    let payload = IntegrationPayload {
        observed_target: "target-head".into(),
        executor_config: Some(
            serde_json::to_value(ExecutorConfig::new(BaseCodingAgent::Codex)).unwrap(),
        ),
        sources: vec![IntegrationSource {
            selection,
            branch: "feature".into(),
            commit: "source-head".into(),
            title: "request".into(),
            description: None,
            issue_snapshot: None,
            retry_context: None,
            status_id: Uuid::new_v4(),
            requirements_revision: 1,
            event_ids: vec![],
            related_workspaces: vec![],
            done_result: None,
        }],
        ..Default::default()
    };
    sqlx::query("INSERT INTO integration_runs(id,request_key,project_id,repository_id,storage_identity,target_ref,status,payload) VALUES(?,?,?,?,?,'refs/heads/main','blocked',?)")
        .bind(id).bind(request.request_id.to_string()).bind(project_id).bind(repo.id)
        .bind("/reconciliation-fixture").bind(sqlx::types::Json(payload)).execute(&pool).await.unwrap();
    let lost_ack = anyhow::Error::from(std::io::Error::other("lost acknowledgement"));
    let recovered =
        admission::reconcile_failed_admission(&pool, &request, "target-head", &lost_ack)
            .await
            .unwrap();
    assert_eq!(recovered.id, id);
    assert_eq!(recovered.status, "blocked"); // Admission does not imply successful Integration.
    assert!(matches!(
        admission::reconcile_failed_admission(&pool, &request, "changed-target", &lost_ack).await,
        Err(admission::AdmissionFailure::Uncertain)
    ));
    request.validation_mode = Some(Skip);
    assert!(matches!(
        admission::reconcile_failed_admission(&pool, &request, "target-head", &lost_ack).await,
        Err(admission::AdmissionFailure::Uncertain)
    ));
    // Omitted preference on an idempotent retry keeps the original admitted choice.
    request.validation_mode = None;
    let retried = admission::reconcile_failed_admission(&pool, &request, "target-head", &lost_ack)
        .await
        .unwrap();
    assert_eq!(retried.payload.validation_mode, Auto);
    request.validation_mode = Some(Auto);
    request.selections[0].expected_commit = "different-source".into();
    assert!(matches!(
        admission::reconcile_failed_admission(&pool, &request, "target-head", &lost_ack).await,
        Err(admission::AdmissionFailure::Uncertain)
    ));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM integration_runs")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    pool.close().await;
    assert!(matches!(
        admission::reconcile_failed_admission(&pool, &request, "target-head", &lost_ack).await,
        Err(admission::AdmissionFailure::Uncertain)
    ));
}

#[test]
fn omitted_validation_choice_preserves_default_and_rejects_unknown_modes() {
    let mut value = serde_json::json!({
        "request_id": Uuid::new_v4(), "project_id": Uuid::new_v4(),
        "repository_id": Uuid::new_v4(), "target_branch": "main", "selections": []
    });
    for (choice, expected) in [
        (None, Full),
        (Some(serde_json::Value::Null), Full),
        (Some(serde_json::json!("auto")), Auto),
        (Some(serde_json::json!("skip")), Skip),
        (Some(serde_json::json!("full")), Full),
    ] {
        let mut input = value.clone();
        if let Some(choice) = choice {
            input["validation_mode"] = choice;
        }
        let request: super::CreateIntegrationRequest = serde_json::from_value(input).unwrap();
        assert_eq!(request.resolved_validation_mode(Full), expected);
    }
    value["validation_mode"] = serde_json::json!("true");
    assert!(serde_json::from_value::<super::CreateIntegrationRequest>(value).is_err());
}

#[tokio::test]
async fn manifest_admission_preserves_workspace_and_ancestry_selection_without_event_files() {
    use db::models::repository_state::RepositoryMemoryStore;
    use utils::repository_memory::{ChangeManifest, SemanticChanges};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    let git = |args: &[&str]| super::support::git(&root, args).unwrap();
    git(&["init", "-b", "main"]);
    git(&["config", "user.name", "Manifest fixture"]);
    git(&["config", "user.email", "fixture@example.test"]);
    git(&["commit", "--allow-empty", "-m", "selected"]);
    let selected = git(&["rev-parse", "HEAD"]);
    git(&["commit", "--allow-empty", "-m", "later task"]);
    let later = git(&["rev-parse", "HEAD"]);
    let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
    db::run_migrations(&pool).await.unwrap();
    let repo = Repo::find_or_create(&pool, &root, "manifest fixture")
        .await
        .unwrap();
    std::fs::create_dir(temp.path().join("memory")).unwrap();
    let files =
        utils::repository_memory::RepositoryMemoryStore::at_artifacts(&temp.path().join("memory"))
            .unwrap();
    let store = RepositoryMemoryStore::with_artifacts(&pool, repo.id, files);
    let (project_id, issue) = project(&pool, "TEST").await;
    let workspace = Uuid::new_v4();
    let event = ChangeManifest {
        version: 1,
        event_id: Uuid::new_v4(),
        repository_id: repo.id,
        workspace_id: workspace,
        task_id: Some(issue),
        created_at: chrono::Utc::now(),
        base_commit: selected.clone(),
        source_commit: selected.clone(),
        target_branch: Some("main".into()),
        changed_paths: vec!["source".into()],
        semantics: SemanticChanges {
            summary: "selected".into(),
            ..Default::default()
        },
    };
    sqlx::query("INSERT INTO workspaces(id,branch) VALUES(?,'selected')")
        .bind(event.workspace_id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        admission::selected_manifest_ids(
            &store,
            &git::GitService::new(),
            &repo,
            workspace,
            &selected
        )
        .await
        .is_empty()
    );
    store.publish_event(&event).await.unwrap();
    // The later commit has no Manifest. Its ancestor still provides a valid hint.
    assert_eq!(
        admission::selected_manifest_ids(&store, &git::GitService::new(), &repo, workspace, &later)
            .await,
        vec![event.event_id]
    );
    let mut future = event.clone();
    future.event_id = Uuid::new_v4();
    future.source_commit = later;
    store.publish_event(&future).await.unwrap();
    let mut peer = event.clone();
    peer.event_id = Uuid::new_v4();
    peer.workspace_id = Uuid::new_v4();
    sqlx::query("INSERT INTO workspaces(id,branch) VALUES(?,'other')")
        .bind(peer.workspace_id)
        .execute(&pool)
        .await
        .unwrap();
    store.publish_event(&peer).await.unwrap();
    assert!(!temp.path().join("memory/knowledge/events").exists());
    assert_eq!(
        admission::selected_manifest_ids(
            &store,
            &git::GitService::new(),
            &repo,
            workspace,
            &selected
        )
        .await,
        vec![event.event_id]
    );

    let scope = utils::repository_memory::RepositoryWikiSyncScope::SinceCommit {
        base_commit: selected.clone(),
    };
    let hints = || {
        services::services::openwiki::sync_scope::manifest_hints(&store, &root, &selected, &scope)
    };
    assert_eq!(hints().await.len(), 2);

    let search = async || {
        use crate::change_manifests::{ManifestQuery, Selection, search};
        let mut conn = pool.acquire().await.unwrap();
        search(
            &mut conn,
            project_id,
            ManifestQuery {
                keywords: Some(vec!["selected".into()]),
                ..Default::default()
            },
            Selection::default(),
        )
        .await
        .unwrap()
        .items
    };
    assert_eq!(search().await.len(), 3);
    let mut tx = pool.begin().await.unwrap();
    workspace_manager::delete_workspace_record_in_transaction(&mut tx, workspace)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    // A delayed completion must not recreate either a deleted or a new event.
    let mut late = event.clone();
    late.event_id = Uuid::new_v4();
    for deleted in [&event, &future, &late] {
        assert_eq!(
            store.publish_event(deleted).await.unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(store.event(deleted.event_id).await.unwrap(), None);
    }
    assert_eq!(hints().await, vec![peer.clone()]);
    let remaining = search().await;
    assert_eq!(remaining.len(), 1);
    assert_eq!(
        serde_json::json!(remaining[0])["workspace_id"],
        serde_json::json!(peer.workspace_id)
    );
    assert!(
        admission::selected_manifest_ids(
            &store,
            &git::GitService::new(),
            &repo,
            workspace,
            &selected
        )
        .await
        .is_empty()
    );
    assert_eq!(
        admission::selected_manifest_ids(
            &store,
            &git::GitService::new(),
            &repo,
            peer.workspace_id,
            &selected
        )
        .await,
        vec![peer.event_id]
    );
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn remote_assignment_source_requires_matching_offline_receipt() -> anyhow::Result<()> {
    use db::models::{integration::IntegrationSelection, workspace_assignment::Assignment};

    use crate::routes::workspaces::archive::tests::{fixture, in_retry_test_instance};
    if !in_retry_test_instance() {
        return Ok(());
    }
    let (dir, pool, ws, repo, session) = fixture().await;
    let (project_id, card_id) = project(&pool, "MIRROR").await;
    sqlx::query(
        "INSERT INTO local_workspace_links(workspace_id,issue_id,project_id) VALUES(?,?,?)",
    )
    .bind(ws.id)
    .bind(card_id)
    .bind(project_id)
    .execute(&pool)
    .await?;
    let path = repo.worktree_dir(ws.container_ref.as_ref().unwrap());
    let git = git::GitService::new();
    let initial = git.get_branch_oid(&repo.path, "main")?;
    std::fs::write(path.join("file"), "committed")?;
    let cli = git::GitCli::new();
    cli.git(&path, ["add", "file"])?;
    cli.git(
        &path,
        [
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=user@example.test",
            "commit",
            "-m",
            "collected",
        ],
    )?;
    let sha = git.get_branch_oid(&repo.path, &ws.branch)?;
    std::fs::write(path.join("file"), "uncommitted")?;
    let selection = IntegrationSelection {
        card_id,
        workspace_id: ws.id,
        expected_commit: sha.clone(),
    };
    let request = super::CreateIntegrationRequest {
        request_id: Uuid::new_v4(),
        project_id,
        repository_id: repo.id,
        target_branch: "main".into(),
        selections: vec![selection.clone()],
        instructions: None,
        executor_config: None,
        validation_mode: None,
    };
    let resolve = || admission::source_from_main(&pool, &git, &request, &selection);
    assert_eq!(resolve().await?.commit, sha);
    Assignment::assign(&pool, ws.id, Uuid::new_v4(), Uuid::new_v4())
        .await?
        .synced(&pool)
        .await?;
    assert!(resolve().await.is_err());
    let target = Assignment::find(&pool, ws.id).await?.unwrap();
    let [run, turn, attempt] = std::array::from_fn(|_| Uuid::new_v4());
    sqlx::query("INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,
            schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,status,request_envelope)
            VALUES(?,?,?,?,?,?,1,1,'CODEX:default','codex','shared_workspace','/fixture','succeeded','{}')")
            .bind(run).bind(session.id).bind(ws.id).bind(Uuid::new_v4()).bind(run.to_string()).bind(Uuid::new_v4())
            .execute(&pool).await?;
    sqlx::query(
        "INSERT INTO agent_turns(id,agent_run_id,request_id,intent) VALUES(?,?,?,'initial')",
    )
    .bind(turn)
    .bind(run)
    .bind(Uuid::new_v4())
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,attempt_number,
                  mode,transport,schema_version,payload_version,worker_id,assignment_generation,capability_snapshot,request_envelope,status)
                  VALUES(?,?,?,?,?,?,'launch','stdio_rpc',1,1,?,?,'{}','{}','succeeded')")
            .bind(attempt).bind(run).bind(turn).bind(Uuid::new_v4()).bind(attempt.to_string()).bind(1).bind(target.worker_id).bind(target.generation)
            .execute(&pool).await?;
    let other_path = dir.path().join("second");
    cli.git(
        &repo.path,
        ["clone", "--bare", ".", other_path.to_str().unwrap()],
    )?;
    let other = Repo::find_or_create(&pool, &other_path, "Second").await?;
    WorkspaceRepo::create_many(
        &pool,
        ws.id,
        &[CreateWorkspaceRepo {
            repo_id: other.id,
            target_branch: "main".into(),
        }],
    )
    .await?;
    let mut heads = std::collections::BTreeMap::from([(repo.id, sha.clone())]);
    assert!(
        target
            .record(&mut *pool.acquire().await?, attempt, &heads)
            .await
            .is_err()
    );
    heads.insert(other.id, sha.clone());
    target
        .record(&mut *pool.acquire().await?, attempt, &heads)
        .await?;
    let frozen = resolve().await?;
    assert_eq!(frozen.commit, sha);
    assert_eq!(
        cli.git(&path, ["show", &format!("{}:file", frozen.commit)])?
            .trim(),
        "committed"
    );
    assert_eq!(std::fs::read_to_string(path.join("file"))?, "uncommitted");
    let mut changed = selection.clone();
    changed.expected_commit = initial.clone();
    assert!(
        admission::source_from_main(&pool, &git, &request, &changed)
            .await
            .is_err()
    );
    // Moving only the unselected Repository must also invalidate admission.
    let other_ref = format!("refs/heads/{}", ws.branch);
    cli.git(&other_path, ["update-ref", &other_ref, &initial])?;
    assert!(resolve().await.is_err());
    cli.git(&other_path, ["update-ref", &other_ref, &sha])?;
    assert_eq!(resolve().await?.commit, sha);
    cli.git(&path, ["update-ref", "HEAD", &initial])?;
    assert!(
        admission::source_from_main(&pool, &git, &request, &changed)
            .await
            .is_err()
    );
    assert_eq!(git.get_branch_oid(&repo.path, "main")?, initial);
    Ok(())
}
