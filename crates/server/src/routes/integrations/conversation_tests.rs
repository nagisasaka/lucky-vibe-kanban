//! Isolated real Git/SQLite/managed-process hand-off. The provider is reserved,
//! never launched. Requires a task-owned fresh LVK_INSTANCE_DIR.
use db::models::{
    integration::{IntegrationPayload, IntegrationSelection, IntegrationSource},
    repo::Repo,
    repository_state::RepositoryMemoryStore,
    workspace_diff_stats::WorkspaceDiffStats,
};
use executors::{executors::BaseCodingAgent, profile::ExecutorConfig};

use super::*;

#[tokio::test]
#[ignore = "fresh isolated instance only; no provider or live service"]
async fn isolated_conversation_repair_publication_drift_and_idempotence() -> anyhow::Result<()> {
    let instance = PathBuf::from(std::env::var("LVK_INSTANCE_DIR")?);
    ensure!(
        instance
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("lvk257-test-")
    );
    ensure!(!instance.join("data/db.v2.sqlite").exists());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let deployment = DeploymentImpl::new(shutdown.clone()).await?;
    use tower::ServiceExt;
    for route in ["adopt-checkpoint", "decision", "intervene"] {
        let response = super::super::router()
            .with_state(deployment.clone())
            .oneshot(
                axum::http::Request::post(format!("/integrations/{}/{route}", Uuid::new_v4()))
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from("{}"))?,
            )
            .await?;
        ensure!(response.status() == axum::http::StatusCode::NOT_FOUND);
    }
    let retired = crate::routes::workspaces::git::router()
        .with_state(deployment.clone())
        .oneshot(axum::http::Request::post("/merge").body(axum::body::Body::from("{}"))?)
        .await?;
    ensure!(retired.status() == axum::http::StatusCode::NOT_FOUND);
    let result = exercise(&deployment, &instance).await;
    shutdown.cancel();
    result
}

fn blocked_outcome(
    events: &mut tokio::sync::mpsc::UnboundedReceiver<db::domain_events::Event>,
    id: Uuid,
) -> anyhow::Result<Uuid> {
    let outcomes = std::iter::from_fn(|| events.try_recv().ok())
        .filter(|event| event.name().starts_with("auto_merge."))
        .collect::<Vec<_>>();
    ensure!(
        outcomes.len() == 1,
        "expected one blocked outcome, got {}",
        outcomes.len()
    );
    let failed = outcomes[0].mcp_payload();
    ensure!(failed["event_type"] == "auto_merge.failed");
    ensure!(failed["auto_merge_id"] == id.to_string());
    ensure!(failed["status"] == "blocked" && failed["published"] == false);
    ensure!(failed["needs_reconciliation"] == false);
    Ok(outcomes[0].event_id)
}

async fn exercise(deployment: &DeploymentImpl, instance: &std::path::Path) -> anyhow::Result<()> {
    let modes = [
        "success",
        "archive-success",
        "archive-receipt-crash",
        "wiki-archive-receipt-crash",
        "archive-after-publication",
        "head-changed",
        "wiki-head-changed",
        "wiki-drift",
        "queued",
        "late-question",
        "late-steer",
        "non-code-publication",
        "archive-off",
        "target-change",
        "archive-collision",
        "wiki-archive-success",
        "archive-unchanged",
        "wiki-archive-unchanged",
        "multi-source",
        "source-head-unavailable",
        "safe-drift",
        "drift",
        "wiki-error",
        "wiki-resume",
        "wiki-target-busy",
        "wiki-success",
        "wiki-policy-changed",
        "wiki-noop",
        "wiki-unsettled",
        "wiki-missing-preparation",
        "wiki-before-preparation",
        "wiki-receipt-crash",
        "cancel",
        "wiki-cancel",
        "intent-crash",
        "receipt-crash",
        "diff-unavailable",
    ];
    let requested = std::env::var("LVK_INTEGRATION_TEST_MODES").ok();
    let selected = requested
        .as_deref()
        .map(|names| names.split(',').map(str::trim).collect::<Vec<_>>())
        .unwrap_or_else(|| modes.to_vec());
    ensure!(!selected.is_empty(), "No integration scenarios selected");
    for name in &selected {
        ensure!(
            modes.contains(name),
            "Unknown integration scenario: {name:?}"
        );
    }
    let mut unchanged = Vec::new();
    for (index, mode) in modes.into_iter().enumerate() {
        if !selected.contains(&mode) {
            continue;
        }
        eprintln!("isolated integration scenario: {mode}");
        let drift = matches!(mode, "drift" | "wiki-drift");
        let blocked = drift
            || matches!(
                mode,
                "late-question"
                    | "late-steer"
                    | "non-code-publication"
                    | "wiki-error"
                    | "wiki-before-preparation"
                    | "archive-collision"
                    | "head-changed"
                    | "wiki-head-changed"
            );
        let wiki_error = mode == "wiki-error";
        let wiki_resume = mode == "wiki-resume";
        let target_busy = mode == "wiki-target-busy";
        let cancel = mode.ends_with("cancel");
        let wiki = mode.starts_with("wiki-");
        let pool = &deployment.db().pool;
        let root = instance.join(mode);
        std::fs::create_dir_all(&root)?;
        let git = |a: &[&str]| support::git(&root, a);
        git(&["init", "-b", "main"])?;
        git(&["config", "commit.gpgSign", "false"])?;
        git(&["config", "user.name", "Fixture"])?;
        git(&["config", "user.email", "fixture@example.invalid"])?;
        std::fs::write(root.join("code"), "base")?;
        std::fs::write(root.join("AGENTS.md"), "# User rules\n")?;
        std::fs::write(root.join("CLAUDE.md"), "@AGENTS.md\n")?;
        if mode == "wiki-success" {
            std::fs::create_dir_all(root.join("openwiki"))?;
            std::fs::write(root.join("openwiki/INSTRUCTIONS.md"), "git-only marker\n")?;
        }
        utils::lvk_directory::LvkDirectory::open(&root)?.ensure_runtime_ignores()?;
        git(&["add", "."])?;
        git(&["commit", "-m", "base"])?;
        let base = git(&["rev-parse", "HEAD"])?;
        git(&["checkout", "-b", "source"])?;
        std::fs::write(root.join("code"), "source")?;
        let adopted_wiki = matches!(mode, "success" | "wiki-success");
        if adopted_wiki {
            std::fs::create_dir_all(root.join("openwiki"))?;
            std::fs::create_dir_all(root.join(".github/workflows"))?;
            std::fs::write(root.join("openwiki/adopted.md"), "selected Wiki")?;
            std::fs::write(root.join("openwiki/retired.md"), "old Wiki")?;
            std::fs::write(root.join("AGENTS.md"), "# Selected rules\n")?;
            std::fs::write(
                root.join(".github/workflows/openwiki-update.yml"),
                "selected workflow",
            )?;
            git(&["add", "."])?;
        }
        git(&["commit", "-am", "source"])?;
        let source = git(&["rev-parse", "HEAD"])?;
        git(&["checkout", "main"])?;
        let repo = Repo::find_or_create(pool, &root, "fixture").await?;
        let project = Uuid::new_v4();
        let status = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'conversation fixture',?)")
            .bind(project)
            .bind(format!("FIX{index}"))
            .execute(pool)
            .await?;
        for (id, name, order, kind) in [
            (status, "Done", 0, "done"),
            (Uuid::new_v4(), "In Progress", 1, "in_progress"),
            (Uuid::new_v4(), "In Review", 2, "in_review"),
        ] {
            sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order,kind) VALUES(?,?,?,'blue',?,?)").bind(id).bind(project).bind(name).bind(order).bind(kind).execute(pool).await?;
        }
        let source_workspace = frozen_source_workspace(
            pool,
            &repo,
            &instance.join(format!("{mode}-source")),
            "source",
        )
        .await?;
        let second_source = if matches!(mode, "multi-source" | "source-head-unavailable") {
            git(&["checkout", "-b", "source-two", &base])?;
            std::fs::write(root.join("second-code"), "second source")?;
            git(&["add", "second-code"])?;
            git(&["commit", "-m", "second source"])?;
            let commit = git(&["rev-parse", "HEAD"])?;
            git(&["checkout", "main"])?;
            let ws = frozen_source_workspace(
                pool,
                &repo,
                &instance.join(format!("{mode}-source-two")),
                "source-two",
            )
            .await?;
            Some((commit, ws))
        } else {
            None
        };
        let id = Uuid::new_v4();
        let workspace = Uuid::new_v4();
        let mut run = IntegrationRun {
            id,
            request_key: id.to_string(),
            project_id: project,
            repository_id: repo.id,
            storage_identity: deployment
                .git()
                .storage_identity(&root)?
                .to_string_lossy()
                .into(),
            target_ref: "refs/heads/main".into(),
            status: "queued".into(),
            workspace_id: Some(workspace),
            session_id: None,
            agent_run_id: None,
            payload: sqlx::types::Json(IntegrationPayload {
                observed_target: base.clone(),
                base_commit: Some(base.clone()),
                card_id: Some(Uuid::new_v4()),
                sources: vec![IntegrationSource {
                    selection: IntegrationSelection {
                        card_id: Uuid::new_v4(),
                        workspace_id: source_workspace.id,
                        expected_commit: source.clone(),
                    },
                    branch: "source".into(),
                    commit: source.clone(),
                    title: "source".into(),
                    description: None,
                    issue_snapshot: None,
                    retry_context: None,
                    status_id: status,
                    requirements_revision: 1,
                    event_ids: vec![],
                    related_workspaces: vec![],
                    done_result: None,
                }],
                executor_config: Some(serde_json::to_value(ExecutorConfig::new(
                    BaseCodingAgent::Codex,
                ))?),
                ..Default::default()
            }),
            cancel_requested: false,
            error: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        if let Some((commit, ws)) = &second_source {
            let mut selected = run.payload.sources[0].clone();
            selected.selection.card_id = Uuid::new_v4();
            selected.selection.workspace_id = ws.id;
            selected.selection.expected_commit = commit.clone();
            selected.commit = commit.clone();
            selected.branch = ws.branch.clone();
            run.payload.sources.push(selected);
        }
        if mode.contains("archive") || mode == "target-change" {
            let selected = run.payload.sources[0].selection.clone();
            sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,description,sort_order) VALUES(?,?,1,?,?, 'original title','original saved body',0)")
                .bind(selected.card_id).bind(project).bind(format!("FIX{index}-1")).bind(status).execute(pool).await?;
            sqlx::query(
                "INSERT INTO local_workspace_links(workspace_id,issue_id,project_id) VALUES(?,?,?)",
            )
            .bind(selected.workspace_id)
            .bind(selected.card_id)
            .bind(project)
            .execute(pool)
            .await?;
            let version: Uuid =
                sqlx::query_scalar("SELECT current_version_id FROM local_issues WHERE id=?")
                    .bind(selected.card_id)
                    .fetch_one(pool)
                    .await?;
            let current = Uuid::new_v4();
            crate::routes::local_remote::issue_versions::clone_version(
                pool,
                project,
                selected.card_id,
                version,
                current,
            )
            .await
            .map_err(crate::routes::local_remote::IssueMutationError::into_api_error)?;
            sqlx::query("UPDATE issue_versions SET description='wrong old body',acceptance_criteria='wrong old criteria',acceptance_result='wrong old result' WHERE id=?")
                .bind(version).execute(pool).await?;
            sqlx::query("UPDATE issue_versions SET acceptance_criteria='frozen criteria',
                acceptance_result='frozen result',acceptance_result_updated_at='2026-01-01T01:02:03.004Z' WHERE id=?")
                .bind(current).execute(pool).await?;
            let admission_request = super::super::CreateIntegrationRequest {
                request_id: Uuid::new_v4(),
                project_id: project,
                repository_id: repo.id,
                target_branch: "main".into(),
                selections: vec![selected.clone()],
                executor_config: None,
                validation_mode: None,
                instructions: None,
            };
            if mode == "target-change" {
                use tower::ServiceExt;
                git(&["branch", "experiment", &base])?;
                db::models::workspace_repo::WorkspaceRepo::update_target_branch(
                    pool,
                    selected.workspace_id,
                    repo.id,
                    "experiment",
                )
                .await?;
                ensure!(
                    super::super::create_with_expected_target(
                        deployment,
                        admission_request.clone(),
                        &base,
                    )
                    .await
                    .is_err()
                );
                let set_target = |target: &str| {
                    crate::routes::workspaces::router(deployment)
                        .with_state(deployment.clone())
                        .oneshot(
                            axum::http::Request::put(format!(
                                "/workspaces/{}/git/target-branch",
                                selected.workspace_id,
                            ))
                            .header("content-type", "application/json")
                            .body(axum::body::Body::from(
                                serde_json::json!({
                                    "repo_id":repo.id,"new_target_branch":target,
                                })
                                .to_string(),
                            ))
                            .unwrap(),
                        )
                };
                ensure!(set_target("main").await?.status() == axum::http::StatusCode::OK);
                let queued =
                    super::super::create_with_expected_target(deployment, admission_request, &base)
                        .await?;
                ensure!(queued.target_ref == "refs/heads/main");
                ensure!(queued.payload.sources[0].commit == source);
                ensure!(set_target("experiment").await?.status() == axum::http::StatusCode::OK);
                let observed = IntegrationRun::find(pool, queued.id).await?;
                ensure!(observed.target_ref == "refs/heads/main");
                ensure!(observed.payload.sources[0].commit == source);
                ensure!(observed.payload.sources[0].description.is_none());
                let response = super::super::for_api(observed);
                ensure!(
                    response.payload.sources[0].description.as_deref()
                        == Some("original saved body")
                );
                ensure!(git(&["rev-parse", "refs/heads/main"])? == base);
                ensure!(git(&["rev-parse", "refs/heads/experiment"])? == base);
                ensure!(git(&["rev-parse", "refs/heads/source"])? == source);
                continue;
            }
            run.payload.sources[0] =
                admission::source(deployment, &admission_request, &selected).await?;
            let snapshot = run.payload.sources[0].issue_snapshot.as_ref().unwrap();
            ensure!(snapshot.body == "original saved body");
            ensure!(snapshot.acceptance_criteria.as_deref() == Some("frozen criteria"));
            ensure!(snapshot.acceptance_result.as_deref() == Some("frozen result"));
            let mut wrong = admission_request.clone();
            wrong.repository_id = Repo::find_or_create(pool, &instance.join("other-repo"), "other")
                .await?
                .id;
            ensure!(
                admission::source(deployment, &wrong, &selected)
                    .await
                    .is_err()
            );
            wrong = admission_request;
            wrong.project_id = Uuid::new_v4();
            ensure!(
                admission::source(deployment, &wrong, &selected)
                    .await
                    .is_err()
            );
            run.payload.issue_archive_enabled = mode != "archive-off";
        }
        if mode == "source-head-unavailable" {
            let progress: Uuid = sqlx::query_scalar(
                "SELECT id FROM local_project_statuses WHERE project_id=? AND name='In Progress'",
            )
            .bind(project)
            .fetch_one(pool)
            .await?;
            for (i, selected) in run.payload.sources.iter_mut().enumerate() {
                selected.status_id = progress;
                sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) VALUES(?,?,?,?,?,'source',0)")
                    .bind(selected.selection.card_id).bind(project).bind(i as i64 + 1)
                    .bind(format!("FIX{index}-{}", i+1)).bind(progress).execute(pool).await?;
            }
        }
        let (_guard, mut notifications) = crate::outbound::observe(pool);
        run.create_with_card(pool, &format!("candidate-{id}"), "conversation fixture")
            .await?;
        let issue_event = notifications.try_recv()?;
        let workspace_event = notifications.try_recv()?;
        ensure!(
            issue_event.name() == "issue.created" && workspace_event.name() == "workspace.created"
        );
        ensure!(
            workspace_event.workspace_id() == Some(workspace)
                && workspace_event.project_id == project
        );
        if mode == "source-head-unavailable" {
            for selected in &run.payload.sources {
                for (kind, resource) in [
                    ("card", selected.selection.card_id),
                    ("workspace", selected.selection.workspace_id),
                ] {
                    sqlx::query("INSERT INTO integration_reservations VALUES(?,?,?)")
                        .bind(kind)
                        .bind(db::models::integration::resource_key(resource))
                        .bind(id)
                        .execute(pool)
                        .await?;
                }
            }
        }
        let ws = Workspace::find_by_id(pool, workspace).await?.unwrap();
        deployment
            .git()
            .create_branch_at_commit(&root, &ws.branch, &base)?;
        let container = deployment.container().ensure_container_exists(&ws).await?;
        let checkout = PathBuf::from(&container).join(&repo.name);
        let session = Session::create(
            pool,
            &CreateSession {
                executor: Some("CODEX".into()),
                name: None,
            },
            Uuid::new_v4(),
            workspace,
        )
        .await?;
        let session_event = notifications.try_recv()?;
        ensure!(
            session_event.name() == "session.created"
                && session_event.workspace_id() == Some(workspace)
        );
        run.session_id = Some(session.id);
        run.status = "integrating".into();
        run.save(pool).await?;
        let AgentRunPortCommand::Create { request, attempt } =
            support::worker_request(&run, container, "fixture only; never launched".into())?
        else {
            unreachable!()
        };
        let agent = request.agent_run_id;
        deployment
            .agent_run_port()
            .reserve(request.clone(), attempt.clone())
            .await?;
        run.agent_run_id = Some(agent);
        run.save(pool).await?;
        support::git(&checkout, &["merge", "--ff-only", &source])?;
        let source = if let Some((commit, _)) = &second_source {
            support::git(&checkout, &["merge", "--no-edit", commit])?;
            support::git(&checkout, &["rev-parse", "HEAD"])?
        } else {
            source
        };
        let call = |operation| WorkerRequest {
            workspace_id: workspace,
            agent_run_id: agent,
            operation,
        };
        let status_call = || {
            call(WorkerOperation::GetAutoMergeContext(ContextInput {
                section: Section::Status,
                offset: None,
                limit: None,
                expected_revision: None,
            }))
        };
        let publication = |key: &str| {
            call(WorkerOperation::PublishAutoMerge(WriteInput {
                request_id: key.into(),
            }))
        };
        if mode.contains("archive") {
            // Changes after admission do not replace the frozen input or its ON/OFF choice.
            deployment
                .config()
                .write()
                .await
                .config
                .issue_archive_enabled = !run.payload.issue_archive_enabled;
            let selected = run.payload.sources[0].selection.card_id;
            sqlx::query("UPDATE issue_versions SET description='later edited body',revision=revision+1 WHERE id=(SELECT current_version_id FROM local_issues WHERE id=?)")
                .bind(selected).execute(pool).await?;
            sqlx::query(
                "UPDATE issue_versions SET acceptance_result='later edited result',
                acceptance_result_updated_at='2026-01-01T01:02:03.005Z'
                WHERE id=(SELECT current_version_id FROM local_issues WHERE id=?)",
            )
            .bind(selected)
            .execute(pool)
            .await?;
            if mode.ends_with("archive-unchanged") {
                // Adopt a branch whose tree already contains the identical archive.
                let mut prior = run.clone();
                let archived = super::super::issue_archive::project(
                    deployment.git(),
                    &mut prior,
                    &checkout,
                    Uuid::new_v4(),
                    &source,
                )?;
                support::git(&checkout, &["merge", "--ff-only", &archived])?;
            }
            if mode == "archive-collision" {
                let snapshot = run.payload.sources[0].issue_snapshot.as_ref().unwrap();
                let date = &snapshot.frozen_at[..10];
                let path = format!(
                    "docs/changes/{date}-{}-{}.md",
                    snapshot.simple_id,
                    &snapshot.issue_id.simple().to_string()[..8]
                );
                std::fs::create_dir_all(checkout.join("docs/changes"))?;
                std::fs::write(checkout.join(path), "collision")?;
            }
        }
        if mode == "success" {
            support::git(&checkout, &["checkout", "--detach"])?;
            let diagnostic = action(deployment, status_call()).await?;
            ensure!(
                diagnostic["status"] == "integrating"
                    && diagnostic.get("repository_path").is_none()
            );
            ensure!(inspection(pool, &run).await?["branch_error"].is_string());
            ensure!(
                action(deployment, publication("wrong-branch"))
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("private branch")
            );
            support::git(&checkout, &["checkout", &ws.branch])?;
        }
        std::fs::write(checkout.join("repaired"), "repair")?;
        support::git(&checkout, &["add", "."])?;
        support::git(&checkout, &["commit", "-m", "repair"])?;
        let candidate = support::git(&checkout, &["rev-parse", "HEAD"])?;
        let mut outside = publication("foreign");
        outside.agent_run_id = Uuid::new_v4();
        ensure!(action(deployment, outside).await.is_err());
        if drift {
            std::fs::write(root.join("drift"), "later target")?;
            git(&["add", "."])?;
            git(&["commit", "-m", "target drift"])?;
        }
        if mode == "safe-drift" {
            git(&["merge", "--ff-only", &source])?;
        }
        if mode == "non-code-publication" {
            for mode in ["review", "plan", "goal"] {
                sqlx::query("UPDATE agent_runs SET execution_mode=? WHERE id=?")
                    .bind(mode)
                    .bind(agent)
                    .execute(pool)
                    .await?;
                ensure!(action(deployment, status_call()).await.is_ok());
                let err = action(deployment, publication(mode)).await.unwrap_err();
                ensure!(err.to_string().contains("Code worker"));
                ensure!(
                    IntegrationRun::find(pool, id)
                        .await?
                        .payload
                        .publication_request
                        .is_none()
                );
            }
            sqlx::query("UPDATE agent_runs SET execution_mode='code' WHERE id=?")
                .bind(agent)
                .execute(pool)
                .await?;
        }
        let mut code_candidate = candidate.clone();
        if wiki {
            let mut configured = IntegrationRun::find(pool, id).await?;
            use utils::repository_memory::DocumentationMode;
            let store = RepositoryMemoryStore::for_repository(pool, &repo.name, repo.id)?;
            let mut state = store.state().await?;
            state.documentation_mode = DocumentationMode::OpenWiki;
            store.save_state(&state).await?;
            admission::freeze_documentation(pool, &repo, &mut configured.payload).await?;
            configured.save(pool).await?;
            if mode == "wiki-policy-changed" {
                state.documentation_mode = DocumentationMode::General;
                state.target_branch = Some("main".into());
                store.save_state(&state).await?;
                let frozen = IntegrationRun::find(pool, id).await?;
                ensure!(frozen.payload.wiki_enabled);
                ensure!(frozen.payload.documentation_mode == DocumentationMode::OpenWiki);
                let mut next = IntegrationPayload::default();
                admission::freeze_documentation(pool, &repo, &mut next).await?;
                ensure!(
                    !next.wiki_enabled && next.documentation_mode == DocumentationMode::General
                );
            }
            if matches!(mode, "wiki-before-preparation" | "wiki-missing-preparation") {
                record_wiki_audit(
                    pool,
                    &request,
                    &attempt,
                    &checkout,
                    Uuid::new_v4(),
                    false,
                    true,
                    false,
                )
                .await?;
                std::fs::write(checkout.join("AGENTS.md"), "temporary writer setup")?;
                support::git(&checkout, &["add", "AGENTS.md"])?;
                support::git(
                    &checkout,
                    &["commit", "-m", "private setup before preparation"],
                )?;
                code_candidate = support::git(&checkout, &["rev-parse", "HEAD"])?;
            }
            if mode != "wiki-missing-preparation" {
                let prepare = call(WorkerOperation::PrepareWiki(WriteInput {
                    request_id: "wiki".into(),
                }));
                let receipt = action(deployment, prepare.clone()).await?;
                ensure!(receipt["candidate_commit"] == code_candidate);
                ensure!(action(deployment, prepare).await? == receipt);
                ensure!(action(deployment, publication("wiki")).await.is_err());
                if mode == "wiki-success" {
                    ensure!(
                        std::fs::read_to_string(checkout.join("openwiki/INSTRUCTIONS.md"))?
                            == "git-only marker\n"
                    );
                } else {
                    ensure!(!checkout.join("openwiki/INSTRUCTIONS.md").exists());
                }
            }
            std::fs::write(checkout.join("AGENTS.md"), "temporary writer setup")?;
            if matches!(mode, "wiki-success" | "wiki-noop") {
                // Even a committed side effect is only an input, never a public ancestor.
                std::fs::write(checkout.join("unknown-setup"), "private setup")?;
                support::git(&checkout, &["add", "AGENTS.md", "unknown-setup"])?;
                if mode == "wiki-success" {
                    std::fs::write(
                        checkout.join(".github/workflows/openwiki-update.yml"),
                        "writer workflow",
                    )?;
                    support::git(&checkout, &["mv", "openwiki/retired.md", "outside-wiki.md"])?;
                    support::git(
                        &checkout,
                        &[
                            "add",
                            ".github/workflows/openwiki-update.yml",
                            "openwiki/INSTRUCTIONS.md",
                        ],
                    )?;
                }
                support::git(&checkout, &["commit", "-m", "private writer setup"])?;
            }
        }
        let mut candidate = if wiki && mode != "wiki-noop" {
            std::fs::create_dir_all(checkout.join("openwiki"))?;
            std::fs::write(checkout.join("openwiki/index.md"), "fixture Wiki")?;
            support::git(&checkout, &["add", "openwiki/index.md"])?;
            support::git(&checkout, &["commit", "-m", "Wiki only"])?;
            support::git(&checkout, &["rev-parse", "HEAD"])?
        } else if wiki {
            support::git(&checkout, &["rev-parse", "HEAD"])?
        } else {
            candidate
        };
        let publish = publication("publish");
        if mode == "wiki-missing-preparation" {
            ensure!(action(deployment, publish).await.is_err());
            ensure!(
                std::fs::read_to_string(checkout.join("AGENTS.md"))? == "temporary writer setup"
            );
            ensure!(git(&["rev-parse", "main"])? == base);
            sqlx::query("UPDATE agent_runs SET status='failed' WHERE id=?")
                .bind(agent)
                .execute(pool)
                .await?;
            sqlx::query("UPDATE agent_run_attempts SET status='failed' WHERE agent_run_id=?")
                .bind(agent)
                .execute(pool)
                .await?;
            sqlx::query("UPDATE agent_process_registry SET registry_status='exited',pid=999999997,process_started_at=datetime('now','subsec'),observed_exited_at=datetime('now','subsec') WHERE run_attempt_id=?").bind(attempt.run_attempt_id).execute(pool).await?;
            advance(deployment, IntegrationRun::find(pool, id).await?).await?;
            let stopped = IntegrationRun::find(pool, id).await?;
            ensure!(stopped.status == "blocked");
            blocked_outcome(&mut notifications, id)?;
            reject_wiki_setup(deployment, &stopped, &candidate).await?;
            continue;
        }
        if !wiki_resume {
            let receipt = if mode == "success" {
                let (first, second) = tokio::join!(
                    action(deployment, publish.clone()),
                    action(deployment, publish)
                );
                let receipt = first.or(second)?;
                let current = IntegrationRun::find(pool, id).await?;
                ensure!(
                    current
                        .payload
                        .history
                        .iter()
                        .filter(|e| e["input"]["action"] == "publish_auto_merge")
                        .count()
                        == 1
                );
                receipt
            } else {
                action(deployment, publish).await?
            };
            ensure!(receipt["candidate_commit"] == candidate);
            if mode.ends_with("head-changed") {
                support::git(&checkout, &["commit", "--allow-empty", "-m", "late writer"])?;
            }
            let normalized = receipt["request_id"].as_str().unwrap();
            ensure!(action(deployment, publication(normalized)).await? == receipt);
            ensure!(action(deployment, publication(&format!("{agent}/publish"))).await? == receipt);
            ensure!(action(deployment, publication("second")).await.is_err());
            if wiki {
                ensure!(
                    action(
                        deployment,
                        call(WorkerOperation::PrepareWiki(WriteInput {
                            request_id: "wiki".into()
                        }))
                    )
                    .await?["candidate_commit"]
                        == code_candidate
                );
            }
        }
        ensure!(git(&["rev-parse", "main"])? != candidate); // acceptance never publishes while worker lives
        if mode == "wiki-unsettled" {
            advance(deployment, IntegrationRun::find(pool, id).await?).await?;
            ensure!(
                std::fs::read_to_string(checkout.join("AGENTS.md"))? == "temporary writer setup"
            );
            ensure!(!IntegrationRun::find(pool, id).await?.payload.published);
        }
        let cancellation = if cancel {
            let deployment = deployment.clone();
            let run = IntegrationRun::find(pool, id).await?;
            let call = tokio::spawn(async move {
                crate::remote_mcp::integration_write_tests::exercise_cancel(&deployment, &run).await
            });
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                // The fixture worker acts after the Integration accepts cancellation.
                while !IntegrationRun::find(pool, id).await?.cancel_requested {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                anyhow::Ok(())
            })
            .await??;
            ensure!(
                !call.is_finished(),
                "cancellation responded before the worker stopped"
            );
            Some(call)
        } else {
            None
        };
        use executors::runtime::*;
        for (index, status) in [
            AgentRunStatus::Starting,
            AgentRunStatus::Running,
            if cancel {
                AgentRunStatus::Cancelled
            } else {
                AgentRunStatus::Succeeded
            },
        ]
        .into_iter()
        .enumerate()
        {
            db::models::agent_runtime::AgentEventRecord::append_and_project(
                pool,
                &AgentEventEnvelope {
                    schema_version: AGENT_EVENT_SCHEMA_VERSION,
                    payload_version: AGENT_EVENT_PAYLOAD_VERSION,
                    event_id: Uuid::new_v4(),
                    session_id: request.session_id,
                    agent_run_id: agent,
                    turn_id: request.turn_id,
                    run_attempt_id: attempt.run_attempt_id,
                    run_attempt_number: 1,
                    sequence: index as u64 + 1,
                    correlation_id: id,
                    timestamp: chrono::Utc::now(),
                    native_refs: vec![],
                    payload: AgentEventPayload::LifecycleChanged { status },
                },
            )
            .await?
            .publish(pool);
        }
        if mode == "wiki-unsettled" {
            sqlx::query("UPDATE agent_process_registry SET registry_status='running',pid=999999997,process_started_at=datetime('now','subsec') WHERE run_attempt_id=?").bind(attempt.run_attempt_id).execute(pool).await?;
            advance(deployment, IntegrationRun::find(pool, id).await?).await?;
            ensure!(
                std::fs::read_to_string(checkout.join("AGENTS.md"))? == "temporary writer setup"
            );
            ensure!(!IntegrationRun::find(pool, id).await?.payload.published);
        }
        sqlx::query("UPDATE agent_process_registry SET registry_status='exited',pid=999999997,process_started_at=datetime('now','subsec'),observed_exited_at=datetime('now','subsec') WHERE run_attempt_id IN (SELECT id FROM agent_run_attempts WHERE agent_run_id=?)").bind(agent).execute(pool).await?;
        let mut failed_id = None;
        if wiki_resume || target_busy {
            let wiki_id = Uuid::new_v4();
            record_wiki_audit(
                pool,
                &request,
                &attempt,
                &checkout,
                wiki_id,
                false,
                target_busy,
                false,
            )
            .await?;
            if target_busy {
                // A target writer appears between attempts. Exercise the real
                // target-workspace idle guard before host publication.
                use db::models::{
                    execution_process::{
                        CreateExecutionProcess, ExecutionProcess, ExecutionProcessRunReason,
                    },
                    workspace::CreateWorkspace,
                    workspace_repo::{CreateWorkspaceRepo, WorkspaceRepo},
                };
                let target_ws = Workspace::create_direct_folder(
                    pool,
                    &CreateWorkspace {
                        branch: "main".into(),
                        name: None,
                    },
                    Uuid::new_v4(),
                    root.to_str().unwrap(),
                )
                .await?;
                WorkspaceRepo::create_many(
                    pool,
                    target_ws.id,
                    &[CreateWorkspaceRepo {
                        repo_id: repo.id,
                        target_branch: "main".into(),
                    }],
                )
                .await?;
                let target_session = Session::create(
                    pool,
                    &CreateSession {
                        executor: None,
                        name: None,
                    },
                    Uuid::new_v4(),
                    target_ws.id,
                )
                .await?;
                use executors::actions::{
                    ExecutorAction, ExecutorActionType,
                    script::{ScriptContext, ScriptRequest, ScriptRequestLanguage},
                };
                let target_writer = ExecutionProcess::create(
                    pool,
                    &CreateExecutionProcess {
                        session_id: target_session.id,
                        executor_action: ExecutorAction::new(
                            ExecutorActionType::ScriptRequest(ScriptRequest {
                                script: "fixture writer (not launched)".into(),
                                language: ScriptRequestLanguage::Bash,
                                context: ScriptContext::SetupScript,
                                working_dir: None,
                            }),
                            None,
                        ),
                        run_reason: ExecutionProcessRunReason::SetupScript,
                    },
                    Uuid::new_v4(),
                    &[],
                )
                .await?;
                let error = advance(deployment, IntegrationRun::find(pool, id).await?)
                    .await
                    .unwrap_err();
                ensure!(format!("{error:#}").contains("active or unconfirmed writer"));
                ensure!(git(&["rev-parse", "main"])? == base);
                sqlx::query("UPDATE execution_processes SET status='completed',exit_code=0,completed_at=datetime('now','subsec') WHERE id=?").bind(target_writer.id).execute(pool).await?;
                stop(
                    deployment,
                    IntegrationRun::find(pool, id).await?,
                    "target writer still active".into(),
                )
                .await?;
            } else {
                advance(deployment, IntegrationRun::find(pool, id).await?).await?;
            }
            let mut stopped = IntegrationRun::find(pool, id).await?;
            ensure!(stopped.status == "blocked" && !stopped.payload.published);
            failed_id = Some(blocked_outcome(&mut notifications, id)?);
            resume(deployment, &mut stopped).await?;
            // A later successful Run in the same conversation owns the finish.
            let mut followup = request.clone();
            followup.agent_run_id = Uuid::new_v4();
            followup.request_id = Uuid::new_v4();
            followup.turn_id = Uuid::new_v4();
            followup.idempotency_key = Uuid::new_v4().to_string();
            followup.intent = AgentRunIntent::FollowUp;
            followup.created_at = chrono::Utc::now();
            let mut followup_attempt = attempt.clone();
            followup_attempt.agent_run_id = followup.agent_run_id;
            followup_attempt.turn_id = followup.turn_id;
            followup_attempt.run_attempt_id = Uuid::new_v4();
            followup_attempt.request_id = Uuid::new_v4();
            followup_attempt.idempotency_key = Uuid::new_v4().to_string();
            followup_attempt.created_at = followup.created_at;
            deployment
                .agent_run_port()
                .reserve(followup.clone(), followup_attempt.clone())
                .await?;
            if target_busy {
                std::fs::write(
                    checkout.join("openwiki/continued.md"),
                    "new writer phase Wiki content",
                )?;
                support::git(&checkout, &["add", "openwiki/continued.md"])?;
                support::git(&checkout, &["commit", "-m", "continued Wiki phase"])?;
                candidate = support::git(&checkout, &["rev-parse", "HEAD"])?;
            }
            let mut publish = publication("continued");
            publish.agent_run_id = followup.agent_run_id;
            action(deployment, publish).await?;
            sqlx::query("UPDATE agent_runs SET status='succeeded' WHERE id=?")
                .bind(followup.agent_run_id)
                .execute(pool)
                .await?;
            sqlx::query("UPDATE agent_run_attempts SET status='succeeded' WHERE id=?")
                .bind(followup_attempt.run_attempt_id)
                .execute(pool)
                .await?;
            sqlx::query("UPDATE agent_process_registry SET registry_status='exited',pid=999999997,process_started_at=datetime('now','subsec'),observed_exited_at=datetime('now','subsec') WHERE run_attempt_id=?").bind(followup_attempt.run_attempt_id).execute(pool).await?;
            record_wiki_audit(
                pool,
                &followup,
                &followup_attempt,
                &checkout,
                if target_busy { Uuid::new_v4() } else { wiki_id },
                !target_busy,
                true,
                false,
            )
            .await?;
        }
        if wiki
            && !wiki_error
            && !wiki_resume
            && !target_busy
            && !cancel
            && mode != "wiki-before-preparation"
        {
            record_wiki_audit(
                pool,
                &request,
                &attempt,
                &checkout,
                Uuid::new_v4(),
                false,
                true,
                mode == "wiki-noop",
            )
            .await?;
        }
        if mode == "queued" {
            deployment.queued_message_service().queue_message(
                session.id,
                db::models::scratch::DraftFollowUpData {
                    graph_snapshot_id: None,
                    message: "new instruction".into(),
                    executor_config: ExecutorConfig::new(BaseCodingAgent::Codex),
                    selected_skills: None,
                },
            );
            advance(deployment, IntegrationRun::find(pool, id).await?).await?;
            let stopped = IntegrationRun::find(pool, id).await?;
            ensure!(stopped.status == "blocked" && stopped.payload.publication_request.is_none());
            blocked_outcome(&mut notifications, id)?;
            ensure!(git(&["rev-parse", "main"])? == base);
            continue;
        }
        if mode == "late-question" {
            let event = json!({"payload":{"type":"provider_extension","data":{"provider_namespace":"codex","provider_event":"async_questions","payload":{"schema_version":1,"message_id":"pending","questions":[{"title":"Continue?"}]}}}});
            sqlx::query("INSERT INTO agent_events(event_id,session_id,agent_run_id,turn_id,run_attempt_id,run_attempt_number,sequence,correlation_id,schema_version,payload_version,event_envelope) VALUES(?,?,?,?,?,1,4,?,1,1,?)")
                .bind(Uuid::new_v4()).bind(session.id).bind(agent).bind(request.turn_id).bind(attempt.run_attempt_id).bind(id).bind(event.to_string()).execute(pool).await?;
        }
        if mode == "late-steer" {
            let cmd = Uuid::new_v4();
            sqlx::query("INSERT INTO agent_run_commands(command_id,agent_run_id,idempotency_key,command_schema_version,command_envelope,delivery_status) VALUES(?,?,?,1,?,'delivered')")
                .bind(cmd).bind(agent).bind(cmd.to_string()).bind(json!({"command_id":cmd,"command":{"type":"steer","data":{"content":"Stop and check the new instructions"}}}).to_string()).execute(pool).await?;
        }
        if mode == "non-code-publication" {
            // Simulate a publication request saved by an older host.
            sqlx::query("UPDATE agent_runs SET execution_mode='review' WHERE id=?")
                .bind(agent)
                .execute(pool)
                .await?;
        }
        let mut next = IntegrationRun::find(pool, id).await?;
        let source_path = instance
            .join(format!("{mode}-source"))
            .join(repo.worktree_name());
        let stale = || measured_diff(7, 521, 167);
        for source in &next.payload.sources {
            WorkspaceDiffStats::save(pool, source.selection.workspace_id, Some(stale()), &[])
                .await?;
        }
        if mode == "multi-source" {
            // A related, unselected checkout with the same target must stay untouched.
            git(&["branch", "peer", &base])?;
            let peer = frozen_source_workspace(pool, &repo, &instance.join("peer"), "peer").await?;
            next.payload.sources[0].related_workspaces.push(peer.id);
            next.save(pool).await?;
            WorkspaceDiffStats::save(pool, peer.id, Some(stale()), &[]).await?;
            unchanged.push((peer.id, stale()));
            std::fs::write(source_path.join("later"), "new work\n")?;
        } else if mode == "diff-unavailable" {
            db::models::workspace_repo::WorkspaceRepo::update_target_branch(
                pool,
                source_workspace.id,
                repo.id,
                "missing",
            )
            .await?;
        }
        if mode == "intent-crash" {
            next.payload.result_commit = Some(candidate.clone());
            next.payload.publication_intent = true;
            next.status = "publishing".into();
            let mut tx = pool.begin().await?;
            IntegrationRun::record_publication_intent(&mut tx, &next).await?;
            tx.commit().await?;
            runtime::recover_publication(deployment, IntegrationRun::find(pool, id).await?).await?;
            let stopped = IntegrationRun::find(pool, id).await?;
            ensure!(
                stopped.status == "blocked"
                    && !stopped.payload.published
                    && !stopped.payload.publication_intent
            );
            ensure!(git(&["rev-parse", "main"])? == base);
            blocked_outcome(&mut notifications, id)?;
            unchanged.push((source_workspace.id, stale()));
            continue;
        }
        if mode.ends_with("receipt-crash") {
            sqlx::query(sqlx::AssertSqlSafe(format!("CREATE TRIGGER fixture_receipt_failure BEFORE UPDATE ON integration_runs WHEN NEW.id=X'{}' AND json_extract(NEW.payload,'$.published')=1 BEGIN SELECT RAISE(FAIL,'injected receipt failure'); END",id.simple()))).execute(pool).await?;
        }
        if mode == "source-head-unavailable" {
            sqlx::query("UPDATE workspaces SET container_ref=NULL WHERE id=?")
                .bind(source_workspace.id)
                .execute(pool)
                .await?;
        }
        if mode == "archive-after-publication" {
            sqlx::query("CREATE TRIGGER fixture_finish_failure BEFORE UPDATE ON integration_runs WHEN NEW.status='succeeded' BEGIN SELECT RAISE(FAIL,'injected finish failure'); END").execute(pool).await?;
        }
        let result = advance(deployment, next).await;
        if let Some(call) = cancellation {
            call.await??;
        }
        // Keep the fault installed while the production error handler
        // reconciles Git. Only the second, explicit recovery may succeed.
        if mode.ends_with("receipt-crash") || mode == "archive-after-publication" {
            let error = result.as_ref().unwrap_err();
            runtime::hold(deployment, id, error.to_string()).await?;
            let outcomes = std::iter::from_fn(|| notifications.try_recv().ok())
                .filter(|e| e.name().starts_with("auto_merge."))
                .collect::<Vec<_>>();
            ensure!(outcomes.len() == 1, "{mode} expected one failure");
            let failed = outcomes[0].mcp_payload();
            ensure!(failed["event_type"] == "auto_merge.failed");
            ensure!(failed["auto_merge_id"] == id.to_string());
            ensure!(
                failed["status"] == "recovery_required" && failed["needs_reconciliation"] == true
            );
            if mode == "archive-after-publication" {
                ensure!(failed["published"] == true);
            } else {
                ensure!(failed["published"].is_null());
            }
            failed_id = Some(outcomes[0].event_id);
        }
        if mode.ends_with("receipt-crash") {
            let uncertain = IntegrationRun::find(pool, id).await?;
            ensure!(
                result.is_err()
                    && uncertain.payload.result_commit.as_deref()
                        == Some(git(&["rev-parse", "main"])?.as_str())
            );
            ensure!(uncertain.payload.publication_intent && !uncertain.payload.published);
            check_source_diff(deployment, source_workspace.id, stale()).await?;
            sqlx::query("DROP TRIGGER fixture_receipt_failure")
                .execute(pool)
                .await?;
            if wiki {
                // Intent fixes the published tree. Reconciliation must not reconstruct it
                // from whatever is currently in the private writer checkout.
                std::fs::write(
                    checkout.join("openwiki/after-intent.md"),
                    "private later edit",
                )?;
            }
            runtime::recover_publication(deployment, uncertain).await?;
            ensure!(!root.join("openwiki/after-intent.md").exists());
        } else if mode == "archive-after-publication" {
            ensure!(result.is_err());
            let pending = IntegrationRun::find(pool, id).await?;
            ensure!(pending.payload.published && pending.status == "recovery_required");
            sqlx::query("DROP TRIGGER fixture_finish_failure")
                .execute(pool)
                .await?;
            check_source_diff(deployment, source_workspace.id, measured_diff(0, 0, 0)).await?;
            std::fs::write(source_path.join("after-receipt"), "later edit\n")?;
            runtime::request_recovery(deployment, pending.id).await?;
            unchanged.push((source_workspace.id, measured_diff(0, 0, 0)));
        } else if blocked {
            let reason = result.unwrap_err().to_string();
            if mode == "non-code-publication" {
                ensure!(reason.contains("Code worker") && git(&["rev-parse", "main"])? == base);
            }
            if mode == "wiki-before-preparation" {
                ensure!(reason.contains("preceded preparation"), "{reason}");
            }
            if mode == "late-steer" {
                ensure!(reason.contains("Instructions changed"), "{reason}");
            }
            if mode == "late-question" {
                ensure!(reason.contains("unanswered questions"), "{reason}");
            }
            stop(deployment, IntegrationRun::find(pool, id).await?, reason).await?;
        } else {
            result?;
        }
        let end = IntegrationRun::find(pool, id).await?;
        let outcomes: Vec<_> = std::iter::from_fn(|| notifications.try_recv().ok())
            .filter(|e| e.name().starts_with("auto_merge."))
            .collect();
        if cancel {
            ensure!(outcomes.is_empty());
        } else {
            ensure!(
                outcomes.len() == 1,
                "{mode}: {} outcome events",
                outcomes.len()
            );
            ensure!(Some(outcomes[0].event_id) != failed_id);
            let outcome = outcomes[0].mcp_payload();
            ensure!(outcome["auto_merge_id"] == id.to_string());
            ensure!(
                outcome["event_type"]
                    == if blocked {
                        "auto_merge.failed"
                    } else {
                        "auto_merge.succeeded"
                    }
            );
            ensure!(
                outcome["published"] == end.payload.published && outcome["status"] == end.status
            );
        }
        ensure!(!end.payload.retained.contains_key("evidence"));
        for selected in &end.payload.sources {
            let ws = selected.selection.workspace_id;
            if !end.payload.published
                || (mode == "source-head-unavailable" && ws == source_workspace.id)
            {
                unchanged.push((ws, stale()));
                continue;
            }
            let expected = match mode {
                "diff-unavailable" => WorkspaceDiffStats::default(),
                "multi-source" if ws == source_workspace.id => measured_diff(1, 1, 0),
                _ => measured_diff(0, 0, 0),
            };
            check_source_diff(deployment, ws, expected).await?;
        }
        if blocked {
            ensure!(
                end.status == "blocked"
                    && !end.payload.published
                    && git(&["rev-parse", "main"])? != candidate
            );
            let ws = Workspace::find_by_id(pool, workspace).await?.unwrap();
            ensure!(!ws.archived);
            if mode == "wiki-before-preparation" {
                reject_wiki_setup(deployment, &end, &code_candidate).await?;
                reject_wiki_setup(deployment, &end, &candidate).await?;
            }
            if mode == "wiki-drift" {
                let target = git(&["rev-parse", "main"])?;
                let mut retry = super::super::CreateIntegrationRequest {
                    request_id: Uuid::new_v4(),
                    project_id: project,
                    repository_id: repo.id,
                    target_branch: "main".into(),
                    executor_config: None,
                    validation_mode: None,
                    instructions: None,
                    selections: vec![IntegrationSelection {
                        card_id: end.payload.card_id.unwrap(),
                        workspace_id: workspace,
                        expected_commit: candidate.clone(),
                    }],
                };
                ensure!(
                    admission::submit_with_expected_target(
                        deployment,
                        retry.clone(),
                        Some(&target)
                    )
                    .await
                    .is_err()
                );
                retry.selections[0].expected_commit = code_candidate.clone();
                let queued = admission::submit_with_expected_target(
                    deployment,
                    retry.clone(),
                    Some(&target),
                )
                .await?;
                let replay =
                    admission::submit_with_expected_target(deployment, retry, Some(&target))
                        .await?;
                ensure!(
                    queued.id == replay.id
                        && queued.payload.observed_target == target
                        && queued.payload.sources[0].commit == code_candidate
                );
                ensure!(git(&["show", &format!("{code_candidate}:AGENTS.md")])? == "# User rules");
                let issue = context_page(&queued, Section::Issues, None, None, None)?;
                ensure!(issue["content"].as_str().unwrap().contains(&source));
                ensure!(support::git(&checkout, &["rev-parse", "HEAD"])? == candidate);
            }
        } else if cancel {
            if wiki {
                ensure!(
                    std::fs::read_to_string(checkout.join("AGENTS.md"))?
                        == "temporary writer setup"
                );
            }
            ensure!(
                end.status == "cancelled"
                    && !end.payload.published
                    && git(&["rev-parse", "main"])? == base
            );
            let mut resumed = end.clone();
            resume(deployment, &mut resumed).await?;
            ensure!(
                resumed.status == "integrating"
                    && !resumed.cancel_requested
                    && resumed.payload.publication_request.is_none()
            );
            ensure!(
                AgentRunRecord::find(pool, agent).await?.unwrap().status
                    == AgentRunStatus::Cancelled
            );
            let count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM agent_runs WHERE session_id=?")
                    .bind(session.id)
                    .fetch_one(pool)
                    .await?;
            ensure!(
                count == 1,
                "Resume admission must not automatically create another Run"
            );
        } else {
            let published = end.payload.result_commit.as_deref().unwrap();
            let request = end.payload.publication_request.as_ref().unwrap();
            ensure!(request.candidate_commit == candidate && request.code_commit == code_candidate);
            ensure!(support::git(&checkout, &["rev-parse", "HEAD"])? == candidate);
            ensure!(end.payload.base_commit.as_ref() == Some(&base));
            ensure!(
                end.payload.cas_expected.as_ref()
                    == Some(if mode == "safe-drift" { &source } else { &base })
            );
            let parent = request.wiki_commit.as_deref().unwrap_or(&candidate);
            if end.payload.issue_archive_enabled {
                let archive = end
                    .payload
                    .archive_publication
                    .as_ref()
                    .context("Missing archive receipt")?;
                ensure!(
                    archive.parent_commit == parent && archive.commit.as_deref() == Some(published)
                );
                if mode.ends_with("archive-unchanged") {
                    ensure!(published == parent);
                } else {
                    ensure!(git(&["show", "-s", "--format=%P", published])? == parent);
                    ensure!(!checkout.join("docs/changes").exists());
                }
                let docs =
                    std::fs::read_dir(root.join("docs/changes"))?.collect::<Result<Vec<_>, _>>()?;
                ensure!(docs.len() == 1);
                let doc = std::fs::read_to_string(docs[0].path())?;
                ensure!(
                    doc.contains("original saved body")
                        && doc.contains("frozen criteria")
                        && doc.contains("frozen result")
                        && !doc.contains("later edited")
                );
            } else {
                ensure!(published == parent && end.payload.archive_publication.is_none());
            }
            if adopted_wiki {
                ensure!(
                    std::fs::read_to_string(root.join("openwiki/adopted.md"))? == "selected Wiki"
                );
                ensure!(
                    std::fs::read_to_string(root.join(".github/workflows/openwiki-update.yml"))?
                        == "selected workflow"
                );
                ensure!(std::fs::read_to_string(root.join("AGENTS.md"))? == "# Selected rules\n");
            }
            if wiki {
                let request = end.payload.publication_request.as_ref().unwrap();
                let projected = request
                    .wiki_commit
                    .as_deref()
                    .context("Missing projected Wiki commit")?;
                ensure!(
                    request.candidate_commit == candidate && request.code_commit == code_candidate
                );
                ensure!(
                    end.payload
                        .history
                        .iter()
                        .any(|entry| entry["candidate_commit"] == candidate.as_str())
                );
                ensure!(!root.join("unknown-setup").exists());
                if mode == "wiki-noop" {
                    ensure!(published == code_candidate && published != candidate);
                } else {
                    ensure!(git(&["show", "-s", "--format=%P", projected])? == code_candidate);
                    ensure!(
                        std::fs::read_to_string(root.join("openwiki/index.md"))? == "fixture Wiki"
                    );
                }
                if !adopted_wiki {
                    ensure!(std::fs::read_to_string(root.join("AGENTS.md"))? == "# User rules\n");
                }
                deployment.git().require_clean_source(&root, published)?;
                if mode == "wiki-success" {
                    ensure!(!root.join("openwiki/retired.md").exists());
                    ensure!(!root.join("outside-wiki.md").exists());
                    ensure!(!deployment.git().is_ancestor(&root, &candidate, published)?);
                    ensure!(
                        std::fs::read_to_string(root.join("openwiki/INSTRUCTIONS.md"))?
                            == "git-only marker\n"
                    );
                }
                if mode == "wiki-policy-changed" {
                    ensure!(!root.join("openwiki/INSTRUCTIONS.md").exists());
                    let store =
                        RepositoryMemoryStore::existing_for_repository(pool, &repo.name, repo.id)
                            .await?
                            .unwrap();
                    let state = store.state().await?;
                    ensure!(
                        state.documentation_mode
                            == utils::repository_memory::DocumentationMode::General
                    );
                    ensure!(
                        end.payload.documentation_mode
                            == utils::repository_memory::DocumentationMode::OpenWiki
                    );
                }
            }
            ensure!(
                end.status == "succeeded"
                    && end.payload.published
                    && git(&["rev-parse", "main"])? == published
            );
            if mode == "source-head-unavailable" {
                ensure!(
                    end.payload.sources[0].done_result.as_deref()
                        == Some("not changed: source HEAD unavailable")
                );
                ensure!(end.payload.sources[1].done_result.as_deref() == Some("done"));
                for (i, selected) in end.payload.sources.iter().enumerate() {
                    let actual: Uuid =
                        sqlx::query_scalar("SELECT status_id FROM local_issues WHERE id=?")
                            .bind(selected.selection.card_id)
                            .fetch_one(pool)
                            .await?;
                    ensure!(actual == if i == 0 { selected.status_id } else { status });
                }
                let reservations: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM integration_reservations WHERE run_id=?",
                )
                .bind(id)
                .fetch_one(pool)
                .await?;
                ensure!(reservations == 0);
                // A receipt replay must preserve both the held source and a
                // successfully completed source that a human later reopens.
                sqlx::query("UPDATE local_issues SET status_id=? WHERE id=?")
                    .bind(end.payload.sources[1].status_id)
                    .bind(end.payload.sources[1].selection.card_id)
                    .execute(pool)
                    .await?;
                let heads = end
                    .payload
                    .sources
                    .iter()
                    .map(|source| (source.selection.workspace_id, source.commit.clone()))
                    .collect();
                let replay = IntegrationRun::complete_cards(pool, id, &heads).await?;
                ensure!(
                    replay.payload.sources[0].done_result == end.payload.sources[0].done_result
                );
                let actual: Uuid =
                    sqlx::query_scalar("SELECT status_id FROM local_issues WHERE id=?")
                        .bind(end.payload.sources[1].selection.card_id)
                        .fetch_one(pool)
                        .await?;
                ensure!(actual == end.payload.sources[1].status_id);
            }
            let diagnostic = action(deployment, status_call()).await?;
            ensure!(diagnostic["published"] == true);
            if mode == "success" {
                use tower::ServiceExt;
                let response = super::super::router()
                    .with_state(deployment.clone())
                    .oneshot(
                        axum::http::Request::get(format!("/integrations/{id}/inspect"))
                            .body(axum::body::Body::empty())?,
                    )
                    .await?;
                ensure!(response.status() == axum::http::StatusCode::OK);
                let body = axum::body::to_bytes(response.into_body(), 65536).await?;
                let read: serde_json::Value = serde_json::from_slice(&body)?;
                ensure!(read["data"]["candidate_branch"] == format!("refs/heads/{}", ws.branch));
                ensure!(read["data"]["published"] == true);
            }
            ensure!(action(deployment, publication("late")).await.is_err());
            let ws = Workspace::find_by_id(pool, workspace).await?.unwrap();
            let detail: Option<String> = sqlx::query_scalar(
                "SELECT attempt_result FROM generated_issue_workspaces WHERE workspace_id=?",
            )
            .bind(workspace)
            .fetch_one(pool)
            .await?;
            ensure!(
                !ws.archived && detail.is_none(),
                "Unexpected automatic archive: {detail:?}"
            );
            let done:bool=sqlx::query_scalar("SELECT s.kind='done' AND i.archived=0 FROM local_issues i JOIN local_project_statuses s ON s.id=i.status_id WHERE i.id=?")
                .bind(end.payload.card_id).fetch_one(pool).await?;
            ensure!(done && checkout.exists());
            if let Some((commit, _)) = &second_source {
                ensure!(deployment.git().is_ancestor(&root, commit, &candidate)?);
                ensure!(std::fs::read_to_string(root.join("second-code"))? == "second source");
                ensure!(
                    git(&["reflog", "show", "main", "--format=%H"])?
                        .lines()
                        .filter(|line| *line == candidate)
                        .count()
                        == 1
                );
            }
        }
    }
    // Check negative cases after subsequent publications have drained the queue.
    for (workspace, expected) in unchanged {
        check_source_diff(deployment, workspace, expected).await?;
    }
    anyhow::Ok(())
}

fn measured_diff(files: i64, additions: i64, removals: i64) -> WorkspaceDiffStats {
    WorkspaceDiffStats {
        files_changed: Some(files),
        lines_added: Some(additions),
        lines_removed: Some(removals),
    }
}

async fn check_source_diff(
    deployment: &DeploymentImpl,
    workspace: Uuid,
    expected: WorkspaceDiffStats,
) -> anyhow::Result<()> {
    use std::time::Duration;

    use crate::routes::workspaces::workspace_summary::{
        WorkspaceSummaryRequest, get_workspace_summaries,
    };

    let pool = &deployment.db().pool;
    tokio::time::timeout(Duration::from_secs(5), async {
        while WorkspaceDiffStats::for_archived_status(pool, false)
            .await?
            .get(&workspace)
            != Some(&expected)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        anyhow::Ok(())
    })
    .await
    .context("source diff did not settle")??;
    let Json(response) = get_workspace_summaries(
        State(deployment.clone()),
        Json(WorkspaceSummaryRequest { archived: false }),
    )
    .await?;
    let row = response
        .into_data()
        .unwrap()
        .summaries
        .into_iter()
        .find(|row| row.workspace_id == workspace)
        .context("missing source summary")?;
    ensure!(
        row.files_changed == expected.files_changed
            && row.lines_added == expected.lines_added
            && row.lines_removed == expected.lines_removed
    );
    Ok(())
}

async fn frozen_source_workspace(
    pool: &sqlx::SqlitePool,
    repo: &Repo,
    container: &std::path::Path,
    branch: &str,
) -> anyhow::Result<Workspace> {
    let workspace = Workspace::create(
        pool,
        &db::models::workspace::CreateWorkspace {
            branch: branch.into(),
            name: None,
        },
        Uuid::new_v4(),
    )
    .await?;
    db::models::workspace_repo::WorkspaceRepo::create_many(
        pool,
        workspace.id,
        &[db::models::workspace_repo::CreateWorkspaceRepo {
            repo_id: repo.id,
            target_branch: "main".into(),
        }],
    )
    .await?;
    std::fs::create_dir_all(container)?;
    let checkout = container.join(repo.worktree_name());
    support::git(
        &repo.path,
        &["worktree", "add", checkout.to_str().unwrap(), branch],
    )?;
    sqlx::query("UPDATE workspaces SET container_ref=? WHERE id=?")
        .bind(container.to_str().unwrap())
        .bind(workspace.id)
        .execute(pool)
        .await?;
    Ok(workspace)
}

async fn reject_wiki_setup(
    deployment: &DeploymentImpl,
    stopped: &IntegrationRun,
    sha: &str,
) -> anyhow::Result<()> {
    let pool = &deployment.db().pool;
    let repo = Repo::find_by_id(pool, stopped.repository_id)
        .await?
        .unwrap();
    let store = RepositoryMemoryStore::for_repository(pool, &repo.name, repo.id)?;
    let mut state = store.state().await?;
    state.documentation_mode = utils::repository_memory::DocumentationMode::General;
    store.save_state(&state).await?;
    let workspace_id = stopped.workspace_id.unwrap();
    let choices = services::services::integration_admission::wiki_code_candidates(
        pool,
        &repo,
        &[workspace_id],
    )
    .await?;
    ensure!(choices.get(&workspace_id) == Some(&None));
    let retry = super::super::CreateIntegrationRequest {
        request_id: Uuid::new_v4(),
        project_id: stopped.project_id,
        repository_id: repo.id,
        target_branch: "main".into(),
        executor_config: None,
        validation_mode: None,
        instructions: None,
        selections: vec![IntegrationSelection {
            card_id: stopped.payload.card_id.unwrap(),
            workspace_id,
            expected_commit: sha.to_owned(),
        }],
    };
    let err = admission::submit(deployment, retry).await.unwrap_err();
    ensure!(
        err.to_string().contains("no stopped Code candidate"),
        "{err}"
    );
    Ok(())
}

/// Audits belong to the isolated instance and are removed with that instance.
#[allow(clippy::too_many_arguments)]
async fn record_wiki_audit(
    pool: &sqlx::SqlitePool,
    request: &executors::runtime::AgentRunRequestEnvelope,
    attempt: &executors::runtime::RunAttemptRequest,
    root: &std::path::Path,
    wiki_id: Uuid,
    resumed: bool,
    finished: bool,
    noop: bool,
) -> anyhow::Result<()> {
    use executors::runtime::*;
    use serde_json::json;
    let mut writer = NativeAuditWriter::create_in(
        utils::assets::asset_dir(),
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
            created_at: chrono::Utc::now(),
        },
    )?;
    let mut frames =
        vec![json!({"id":3,"result":{"thread":{"id":"root"},"cwd":request.workspace.path}})];
    let mut calls = vec![
        (
            "openwiki_list_workspaces",
            json!({"root":root}),
            json!({"workspaces":[]}),
        ),
        (
            "openwiki_search",
            json!({"root":root,"query":"contract"}),
            json!({"results":[]}),
        ),
        (
            "openwiki_begin",
            json!({"root":root,"mode":"update"}),
            if noop {
                json!({"root":root,"mode":"update","status":"noop"})
            } else {
                json!({"root":root,"mode":"update","runId":wiki_id,"status":"active","resumed":resumed})
            },
        ),
    ];
    if finished && !noop {
        calls.push((
            "openwiki_finish",
            json!({"runId":wiki_id}),
            json!({"status":"complete"}),
        ));
    }
    calls.push((
        "openwiki_read",
        json!({"root":root,"page":"openwiki/quickstart.md","sections":["contract"]}),
        json!({"sections":[]}),
    ));
    calls.push((
        "openwiki_list_wikis",
        json!({"root":root,"workspace":"fixture"}),
        json!({"wikis":[]}),
    ));
    for (tool, args, result) in calls {
        let call_id = Uuid::new_v4();
        for method in ["item/started", "item/completed"] {
            frames.push(json!({"method":method,"params":{"threadId":"root","item":{
                "id":call_id,"type":"mcpToolCall","server":"openwiki","tool":tool,"arguments":args,
                "result":{"structuredContent":result},"error":null,"status":"completed"
            }}}));
        }
    }
    for frame in frames {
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
    sqlx::query("INSERT INTO native_audit_streams (id,session_id,agent_run_id,run_attempt_id,audit_schema_version,adapter_version,mapper_version,manifest_relative_path,frames_relative_path,integrity_status) VALUES(?,?,?,?,1,'fixture','fixture',?,?,'complete')")
        .bind(attempt.run_attempt_id).bind(request.session_id).bind(request.agent_run_id).bind(attempt.run_attempt_id)
        .bind(manifest.manifest_relative_path).bind(manifest.frames_relative_path).execute(pool).await?;
    Ok(())
}
