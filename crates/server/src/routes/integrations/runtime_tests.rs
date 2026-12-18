use db::models::{
    workspace::CreateWorkspace,
    workspace_repo::{CreateWorkspaceRepo, WorkspaceRepo},
};

use super::{super::conversation::context_tests::frozen_run, *};

async fn fixture() -> (SqlitePool, IntegrationRun) {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
    let repo = Repo::find_or_create(&pool, Path::new("/test-integration"), "source")
        .await
        .unwrap();
    let mut run = frozen_run();
    run.repository_id = repo.id;
    (pool, run)
}

#[tokio::test]
async fn direct_folder_parent_uses_member_checkout_and_remains_a_target_writer() {
    let (pool, mut run) = fixture().await;
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join("repos");
    let root = parent.join("nested-repository");
    std::fs::create_dir_all(&root).unwrap();
    let cmd = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    cmd(&["init", "-b", "main"]);
    cmd(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "--allow-empty",
        "-m",
        "base",
    ]);
    let head = cmd(&["rev-parse", "HEAD"]);
    let repo = Repo::find_or_create(&pool, &root, "nested").await.unwrap();
    run.repository_id = repo.id;
    run.target_ref = "refs/heads/main".into();
    let git = git::GitService::new();
    // Reproduce the original failure: the selected folder is not itself a repo.
    assert!(git.require_clean_source(&parent, &head).is_err());
    let mut direct_ids = Vec::new();
    for directory in [&parent, &root] {
        let workspace = Workspace::create_direct_folder(
            &pool,
            &CreateWorkspace {
                branch: "main".into(),
                name: None,
            },
            Uuid::new_v4(),
            directory.to_str().unwrap(),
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
        let checkout = super::super::repository_checkout(directory, true, &repo.path, &repo.name);
        git.require_clean_source(&checkout, &head).unwrap();
        direct_ids.push(workspace.id);
    }
    let container = temp.path().join("managed");
    std::fs::create_dir(&container).unwrap();
    let peer_root = container.join(&repo.name);
    cmd(&["worktree", "add", "-b", "peer", peer_root.to_str().unwrap()]);
    let peer = Workspace::create(
        &pool,
        &CreateWorkspace {
            branch: "peer".into(),
            name: None,
        },
        Uuid::new_v4(),
    )
    .await
    .unwrap();
    Workspace::update_container_ref(&pool, peer.id, container.to_str().unwrap())
        .await
        .unwrap();
    WorkspaceRepo::create_many(
        &pool,
        peer.id,
        &[CreateWorkspaceRepo {
            repo_id: repo.id,
            target_branch: "main".into(),
        }],
    )
    .await
    .unwrap();
    let checkout = super::super::repository_checkout(&container, false, &repo.path, &repo.name);
    assert_eq!(checkout, peer_root);
    git.require_clean_source(&checkout, &head).unwrap();
    std::fs::write(peer_root.join("uncommitted.txt"), "pending work").unwrap();
    assert!(git.require_clean_source(&checkout, &head).is_err());
    git.require_clean_source(&root, &head).unwrap();

    let (targets, writers) = managed_targets(&pool, &repo, &run).await.unwrap();
    assert!(targets.iter().all(|path| path == &root));
    assert_eq!(
        writers.into_iter().collect::<HashSet<_>>(),
        direct_ids.into_iter().collect()
    );
    // A managed peer only blocks publication when its own checkout holds target.
    run.target_ref = "refs/heads/peer".into();
    let (targets, writers) = managed_targets(&pool, &repo, &run).await.unwrap();
    assert!(targets.contains(&peer_root));
    assert_eq!(writers, vec![peer.id]);
}

#[test]
fn workers_require_code_mode() {
    use executors::{
        executors::BaseCodingAgent,
        model_selector::PermissionPolicy,
        profile::{ExecutionMode, ExecutorConfig},
    };

    use super::super::support::require_code_mode;

    let mut config = ExecutorConfig::new(BaseCodingAgent::Codex);
    for mode in [
        ExecutionMode::Review,
        ExecutionMode::Plan,
        ExecutionMode::Goal,
    ] {
        config.execution_mode = Some(mode);
        assert!(require_code_mode(&config).is_err());
    }
    config.execution_mode = Some(ExecutionMode::Code);
    require_code_mode(&config).unwrap();
    config.permission_policy = Some(PermissionPolicy::Plan);
    assert!(require_code_mode(&config).is_err());
}

#[test]
fn worker_verification_matches_the_frozen_mode_and_commands() {
    use db::models::integration::IntegrationValidationMode::*;
    use services::services::integration_admission::worker_context;
    let mut run = frozen_run();
    let commands = serde_json::json!([
        {"command":"first","cwd":".","evidence":"saved"},
        {"command":"second","cwd":".","evidence":"saved"}
    ]);
    let policies = [
        (
            Auto,
            include_str!("../../../../../assets/instructions/auto-merge/verification-auto.md"),
        ),
        (
            Skip,
            "Skip all additional verification during this Auto-merge.",
        ),
        (
            Full,
            "Run every command in `validation_suggestions`, the repository-configured verification commands fixed at admission.",
        ),
    ];
    for (mode, _) in policies {
        run.payload.validation_suggestions = serde_json::from_value(commands.clone()).unwrap();
        run.payload.validation_mode = mode;
        let text = worker_context(&run, "candidate", Path::new("/repo"), None);
        let (instructions, data) = text.rsplit_once('\n').unwrap();
        for (choice, policy) in policies {
            assert_eq!(
                instructions.matches(policy.trim()).count(),
                usize::from(mode == choice)
            );
        }
        assert_eq!(
            instructions
                .matches("Report the verification performed")
                .count(),
            1
        );
        assert!(
            instructions
                .trim_end()
                .ends_with("# Auto-merge Execution Context")
        );
        let context: serde_json::Value = serde_json::from_str(data).unwrap();
        assert_eq!(context["validation_mode"], serde_json::json!(mode));
        assert_eq!(context["validation_suggestions"], commands);
        if mode == Full {
            run.payload.validation_suggestions.clear();
            let empty = worker_context(&run, "candidate", Path::new("/repo"), None);
            let (same, data) = empty.rsplit_once('\n').unwrap();
            assert_eq!(same, instructions);
            let empty: serde_json::Value = serde_json::from_str(data).unwrap();
            assert_eq!(empty["validation_suggestions"], serde_json::json!([]));
        }
    }
}

#[test]
fn worker_input_preserves_user_text_and_separates_fixed_instructions_and_context() {
    use executors::{
        executors::BaseCodingAgent,
        profile::ExecutorConfig,
        runtime::{AgentRunPortCommand, AgentRuntimeMessageRole},
    };
    use services::services::{
        integration_admission::worker_context, openwiki::AUTHORING_GUIDELINES,
    };
    use utils::repository_memory::DocumentationMode;

    let mut run = frozen_run();
    run.payload.instructions = "  今回の追加指示を原文で保持\n/fast は質問の一部  \n".into();
    run.payload.executor_config =
        Some(serde_json::to_value(ExecutorConfig::new(BaseCodingAgent::Codex)).unwrap());
    run.payload.reference_materials = Some(serde_json::json!({
        "auto_merge_skill": "historical skill",
        "public_manifests": ["historical CM"],
    }));
    let user = super::super::support::worker_content(&run);
    assert_eq!(
        user,
        format!(
            "Execute Auto-merge for LOCAL-1, LOCAL-2 into `main`.\n\n{}",
            run.payload.instructions
        )
    );
    let AgentRunPortCommand::Create { request, .. } =
        super::super::support::worker_request(&run, "/candidate".into(), user.clone()).unwrap()
    else {
        panic!("expected an initial worker request")
    };
    assert_eq!(request.input.role, AgentRuntimeMessageRole::User);
    assert_eq!(request.input.content, user);
    let skill = Path::new("/installed/OpenWiki Skill/SKILL.md");
    let modes = [
        (
            DocumentationMode::Disabled,
            "Automated documentation maintenance is disabled",
        ),
        (
            DocumentationMode::General,
            "Review the existing repository documentation",
        ),
        (DocumentationMode::OpenWiki, "Call `prepare_wiki`"),
    ];
    for (mode, _) in modes {
        let wiki = mode == DocumentationMode::OpenWiki;
        run.payload.documentation_mode = mode;
        run.payload.wiki_enabled = wiki;
        let text = worker_context(
            &run,
            "candidate",
            Path::new("/candidate/repo"),
            wiki.then_some(skill),
        );
        let (fixed, dynamic) = text.split_once("# Auto-merge Execution Context").unwrap();
        let documentation = fixed
            .split_once("## Documentation")
            .unwrap()
            .1
            .split_once("## Publication")
            .unwrap()
            .0;
        for (expected_mode, marker) in modes {
            assert_eq!(documentation.contains(marker), mode == expected_mode);
        }
        assert_eq!(documentation.contains(skill.to_str().unwrap()), wiki);
        assert_eq!(
            fixed.matches(AUTHORING_GUIDELINES).count(),
            usize::from(wiki)
        );
        if wiki {
            assert!(fixed.trim_end().ends_with(AUTHORING_GUIDELINES.trim_end()));
        }
        for absent in [
            "historical",
            "auto_merge_action",
            "{openwiki_skill_path}",
            "採用した本文",
            &run.payload.instructions,
        ] {
            assert!(!text.contains(absent), "{absent}");
        }
        assert!(
            fixed.contains("`get_auto_merge_context`") && fixed.contains("`publish_auto_merge`")
        );

        let context: serde_json::Value =
            serde_json::from_str(dynamic.lines().last().unwrap()).unwrap();
        assert_eq!(context["repository_path"], "/candidate/repo");
        assert_eq!(context["candidate_branch"], "candidate");
        assert_eq!(context["target_branch"], "main");
        assert_eq!(context["base_commit"], run.payload.observed_target);
        assert_eq!(
            context["sources"].as_array().unwrap().len(),
            run.payload.sources.len()
        );
        for (item, source) in context["sources"]
            .as_array()
            .unwrap()
            .iter()
            .zip(&run.payload.sources)
        {
            assert_eq!(item["commit"], source.commit);
            assert_eq!(
                item["workspace_id"],
                source.selection.workspace_id.to_string()
            );
        }
    }
    run.payload.instructions.clear();
    run.payload.reference_materials = None;
    assert_eq!(
        super::super::support::worker_content(&run),
        "Execute Auto-merge for LOCAL-1, LOCAL-2 into `main`."
    );
}

#[tokio::test]
async fn integration_memory_reads_only_frozen_db_ids_without_legacy_event_files() {
    use utils::repository_memory::{ChangeManifest, SemanticChanges};
    let (pool, mut run) = fixture().await;
    let temp = tempfile::tempdir().unwrap();
    let files = utils::repository_memory::RepositoryMemoryStore::at_artifacts(temp.path()).unwrap();
    let store = RepositoryMemoryStore::with_artifacts(&pool, run.repository_id, files);
    let source = &mut run.payload.sources[0];
    let event = ChangeManifest {
        version: 1,
        event_id: Uuid::new_v4(),
        repository_id: run.repository_id,
        workspace_id: source.selection.workspace_id,
        task_id: None,
        created_at: chrono::Utc::now(),
        base_commit: "a".repeat(40),
        source_commit: source.commit.clone(),
        target_branch: Some("main".into()),
        changed_paths: vec!["source.rs".into()],
        semantics: SemanticChanges {
            summary: "selected public intent".into(),
            ..Default::default()
        },
    };
    sqlx::query("INSERT INTO workspaces(id,branch) VALUES(?,'selected')")
        .bind(event.workspace_id)
        .execute(&pool)
        .await
        .unwrap();
    store.publish_event(&event).await.unwrap();
    let mut unrelated = event.clone();
    unrelated.event_id = Uuid::new_v4();
    unrelated.workspace_id = Uuid::new_v4();
    sqlx::query("INSERT INTO workspaces(id,branch) VALUES(?,'other')")
        .bind(unrelated.workspace_id)
        .execute(&pool)
        .await
        .unwrap();
    store.publish_event(&unrelated).await.unwrap();
    let missing = Uuid::new_v4();
    source.event_ids = vec![event.event_id, missing];
    assert!(!temp.path().join("knowledge/events").exists());
    let material = integration_memory(&run, Some(&store)).await.unwrap();
    assert_eq!(material[0]["events"].as_array().unwrap().len(), 1);
    assert_eq!(
        material[0]["events"][0]["event_id"],
        event.event_id.to_string()
    );
    assert_eq!(material[0]["unavailable_event_ids"][0], missing.to_string());
    run.payload.sources[0].event_ids = vec![unrelated.event_id];
    assert!(integration_memory(&run, Some(&store)).await.is_err());
}
