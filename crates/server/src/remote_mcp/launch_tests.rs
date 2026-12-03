//! Adapter integration fixtures replace domain launch, not Git discovery or
//! database admission. Actual formal Integration regression tests remain separate.
use std::{process::Command, sync::Arc};

use async_trait::async_trait;
use db::models::{
    repo::Repo,
    requests::CreateAndStartWorkspaceRequest,
    session::{CreateSession, Session},
    workspace::{CreateWorkspace, Workspace},
    workspace_repo::{CreateWorkspaceRepo, WorkspaceRepo},
};
use executors::{executors::BaseCodingAgent, profile::ExecutorConfig};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use uuid::Uuid;

use super::{
    Remote,
    auth::Principal,
    launch::{self, LaunchActions},
    runtime_write::Target,
    runtime_write_tests,
    tests::settled_operation,
};
use crate::{error::ApiError, routes::integrations::CreateIntegrationRequest};

pub(super) struct FixtureLaunch {
    pool: SqlitePool,
    starts: tokio::sync::Mutex<Vec<Value>>,
    integrations: tokio::sync::Mutex<Vec<Value>>,
    wiki_requests: tokio::sync::Mutex<Vec<Value>>,
    wiki_success: std::sync::atomic::AtomicBool,
    pause: bool,
    skip_default: std::sync::atomic::AtomicBool,
    admission_failure: tokio::sync::Mutex<Option<crate::routes::integrations::AdmissionFailure>>,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
#[async_trait]
impl LaunchActions for FixtureLaunch {
    async fn validate_initial_config(
        &self,
        config: &ExecutorConfig,
        _path: &std::path::Path,
    ) -> Result<(), ApiError> {
        if config.model_id.as_deref() == Some("unsupported") {
            return Err(ApiError::BadRequest("model_id cannot be verified".into()));
        }
        Ok(())
    }
    async fn workflow(&self, args: super::workflow::WorkflowArgs) -> anyhow::Result<Value> {
        assert!(matches!(args.action, super::workflow::Action::Defaults));
        Ok(serde_json::to_value(
            crate::routes::workflow_presets::defaults(&self.pool, args.project_id).await?,
        )?)
    }

    async fn wiki_status(&self, repository: Uuid) -> anyhow::Result<Value> {
        Ok(
            json!({"repository_id":repository,"status":"stale","current_source_commit":"a".repeat(40)}),
        )
    }
    async fn wiki_sync(&self, request: super::repository_wiki::SyncArgs) -> anyhow::Result<Value> {
        self.wiki_requests.lock().await.push(json!({"project_id":request.project_id,"repository_id":request.repository_id,"source":request.expected_source_commit,"from_commit":request.from_commit}));
        self.entered.notify_one();
        if self.pause {
            self.release.notified().await;
        }
        if self.wiki_success.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(
                json!({"repository_id":request.repository_id,"workspace_id":Uuid::new_v4(),"agent_run_id":Uuid::new_v4(),"execution_accepted":true,"wiki_complete":false}),
            );
        }
        // A mock rejects admission; no model or real Wiki is used.
        anyhow::bail!("Repository maintenance already active; inspect the existing execution")
    }

    async fn defaults(&self) -> ExecutorConfig {
        let mut config = ExecutorConfig::new(BaseCodingAgent::Codex);
        config.variant = Some("SAVED".into());
        config.goal_max_concurrent_agents = Some(3);
        config
    }
    async fn start(
        &self,
        request: CreateAndStartWorkspaceRequest,
        workspace_id: Uuid,
    ) -> Result<Value, ApiError> {
        self.starts
            .lock()
            .await
            .push(serde_json::to_value(&request).unwrap());
        self.entered.notify_one();
        if self.pause {
            self.release.notified().await;
        }
        Workspace::create(
            &self.pool,
            &CreateWorkspace {
                branch: format!("fixture-{workspace_id}"),
                name: request.name,
            },
            workspace_id,
        )
        .await?;
        let issue = request.linked_issue.unwrap();
        sqlx::query(
            "INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)",
        )
        .bind(workspace_id)
        .bind(issue.remote_project_id)
        .bind(issue.issue_id)
        .execute(&self.pool)
        .await?;
        let session = Uuid::new_v4();
        let run = Uuid::new_v4();
        Session::create(
            &self.pool,
            &CreateSession {
                executor: Some("CODEX".into()),
                name: None,
            },
            session,
            workspace_id,
        )
        .await?;
        runtime_write_tests::insert_run(&self.pool, session, workspace_id, run).await;
        Ok(
            json!({"workspace_id":workspace_id,"session_id":session,"agent_run_id":run,"execution_accepted":true,"implementation_complete":false}),
        )
    }
    async fn start_validated(
        &self,
        request: CreateAndStartWorkspaceRequest,
        workspace_id: Uuid,
        validate_initial: bool,
    ) -> Result<Value, ApiError> {
        if validate_initial && request.executor_config.model_id.as_deref() == Some("unsupported") {
            return Err(ApiError::InitialConfigurationRejected(
                "model_id cannot be verified".into(),
            ));
        }
        self.start(request, workspace_id).await
    }
    async fn start_session(
        &self,
        workspace_id: Uuid,
        prompt: String,
        config: ExecutorConfig,
    ) -> Result<Value, ApiError> {
        self.starts
            .lock()
            .await
            .push(json!({"workspace_id":workspace_id,"prompt":prompt,"executor_config":config}));
        let session = Session::create(
            &self.pool,
            &CreateSession {
                executor: Some(config.executor.to_string()),
                name: None,
            },
            Uuid::new_v4(),
            workspace_id,
        )
        .await?;
        let run = Uuid::new_v4();
        runtime_write_tests::insert_run(&self.pool, session.id, workspace_id, run).await;
        Ok(
            json!({"workspace_id":workspace_id,"session_id":session.id,"agent_run_id":run,"new_session":true,"native_conversation_inherited":false}),
        )
    }
    async fn integration(
        &self,
        request: CreateIntegrationRequest,
        expected_target: String,
    ) -> Result<Value, crate::routes::integrations::AdmissionFailure> {
        self.integrations.lock().await.push(json!({"request_id":request.request_id,"project_id":request.project_id,"repository_id":request.repository_id,"target_branch":request.target_branch,"expected_target":expected_target,"selections":request.selections,"executor_config":request.executor_config,"skip_validation":request.skip_validation}));
        if let Some(failure) = self.admission_failure.lock().await.take() {
            return Err(failure);
        }
        let payload = db::models::integration::IntegrationPayload {
            skip_validation: request.resolved_skip_validation(
                self.skip_default.load(std::sync::atomic::Ordering::SeqCst),
            ),
            ..Default::default()
        };
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO integration_runs(id,request_key,project_id,repository_id,storage_identity,target_ref,status,payload) VALUES(?,?,?,?,?,'refs/heads/main','queued',?)")
            .bind(id).bind(request.request_id.to_string()).bind(request.project_id)
            .bind(request.repository_id).bind("fixture")
            .bind(sqlx::types::Json(payload)).execute(&self.pool).await.unwrap();
        let run = db::models::integration::IntegrationRun::find(&self.pool, id)
            .await
            .unwrap();
        Ok(launch::integration_result(&run))
    }
}
fn git(path: &std::path::Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(path)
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
pub(super) async fn fixture(
    pause: bool,
) -> (
    tempfile::TempDir,
    Remote,
    Arc<FixtureLaunch>,
    Principal,
    Target,
    Uuid,
    Uuid,
) {
    let (mut remote, _, mut principal, target, issue) = runtime_write_tests::fixture().await;
    principal.scopes.insert("lvk:merge".into());
    let directory = tempfile::tempdir().unwrap();
    git(directory.path(), &["init", "-b", "main"]);
    git(directory.path(), &["config", "user.name", "MCP Fixture"]);
    git(
        directory.path(),
        &["config", "user.email", "fixture@example.invalid"],
    );
    git(
        directory.path(),
        &["commit", "--allow-empty", "-m", "fixture"],
    );
    git(directory.path(), &["branch", "fixture"]);
    let repo = Repo::find_or_create(&remote.pool, directory.path(), "fixture-repository")
        .await
        .unwrap();
    WorkspaceRepo::create_many(
        &remote.pool,
        target.workspace_id,
        &[CreateWorkspaceRepo {
            repo_id: repo.id,
            target_branch: "main".into(),
        }],
    )
    .await
    .unwrap();
    // New Issue workspaces use an explicit Project preset, never linked history.
    use db::models::scratch::{
        CreateScratch, DraftWorkspaceRepo, ProjectRepoDefaultsData, Scratch, ScratchPayload,
    };
    Scratch::create(
        &remote.pool,
        target.project_id,
        &CreateScratch {
            payload: ScratchPayload::ProjectRepoDefaults(ProjectRepoDefaultsData {
                repos: vec![DraftWorkspaceRepo {
                    repo_id: repo.id,
                    target_branch: String::new(),
                }],
                directory_path: None,
            }),
        },
    )
    .await
    .unwrap();
    use crate::routes::local_remote::issue_versions;
    let state = issue_versions::list(&remote.pool, issue).await.unwrap();
    issue_versions::edit(
        &remote.pool,
        issue,
        state.current_version_id,
        issue_versions::EditVersion {
            description: Some(Some("Agreed behavior and acceptance criteria".into())),
            acceptance_criteria: Some("Independent launch criterion".into()),
            acceptance_result: Some("Retrospective launch evidence".into()),
            expected_acceptance_result_updated_at: Some(None),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let dispatch = Arc::new(FixtureLaunch {
        pool: remote.pool.clone(),
        starts: Default::default(),
        integrations: Default::default(),
        wiki_requests: Default::default(),
        wiki_success: Default::default(),
        pause,
        skip_default: Default::default(),
        admission_failure: Default::default(),
        entered: Default::default(),
        release: Default::default(),
    });
    remote.launch = Some(dispatch.clone());
    (
        directory, remote, dispatch, principal, target, issue, repo.id,
    )
}
pub(super) async fn start_args(remote: &Remote, target: &Target, issue: Uuid, repo: Uuid) -> Value {
    let revision: String = sqlx::query_scalar("SELECT updated_at FROM local_issues WHERE id=?")
        .bind(issue)
        .fetch_one(&remote.pool)
        .await
        .unwrap();
    json!({"project_id":target.project_id,"issue_id":issue,"request_id":Uuid::new_v4(),"expected_revision":revision,"repositories":[{"repository_id":repo,"target_branch":"main"}],"execution_mode":"goal","goal_token_budget":1234})
}

#[tokio::test]
async fn preset_removal_keeps_read_scope_but_blocks_new_workspace_admission() {
    use db::models::scratch::{
        ProjectRepoDefaultsData, Scratch, ScratchPayload, ScratchType, UpdateScratch,
    };
    let (_directory, remote, dispatch, principal, target, issue, repo) = fixture(false).await;
    Scratch::update(
        &remote.pool,
        target.project_id,
        &ScratchType::ProjectRepoDefaults,
        &UpdateScratch {
            payload: ScratchPayload::ProjectRepoDefaults(ProjectRepoDefaultsData {
                repos: vec![],
                directory_path: None,
            }),
        },
    )
    .await
    .unwrap();
    assert!(
        crate::routes::local_remote::project_associated_repository_ids(
            &remote.pool,
            target.project_id
        )
        .await
        .unwrap()
        .contains(&repo)
    );
    assert!(
        crate::routes::local_remote::project_creation_repository_ids(
            &remote.pool,
            target.project_id
        )
        .await
        .unwrap()
        .is_empty()
    );
    let input = start_args(&remote, &target, issue, repo).await;
    let rejected = launch::call(&remote, &principal, "start_workspace", input)
        .await
        .unwrap();
    assert_eq!(
        rejected["status"], "failed",
        "Removed preset must not be inferred from linked history"
    );
    assert!(dispatch.starts.lock().await.is_empty());
    let candidate = json!({"project_id":target.project_id,"repository_id":repo,"workspace_id":target.workspace_id,"target_branch":"main"});
    assert!(
        launch::call(
            &remote,
            &principal,
            "get_integration_candidate",
            candidate.clone()
        )
        .await
        .is_ok()
    );
    sqlx::query(
        "UPDATE workspace_repos SET target_branch='stable' WHERE workspace_id=? AND repo_id=?",
    )
    .bind(target.workspace_id)
    .bind(repo)
    .execute(&remote.pool)
    .await
    .unwrap();
    assert!(
        launch::call(&remote, &principal, "get_integration_candidate", candidate)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn review_launch_preserves_intent_and_permissions_without_goal_budget() {
    let (_directory, remote, dispatch, principal, target, issue, repo) = fixture(false).await;
    let mut input = start_args(&remote, &target, issue, repo).await;
    input["execution_mode"] = json!("review");
    input.as_object_mut().unwrap().remove("goal_token_budget");
    let result = launch::call(&remote, &principal, "start_workspace", input.clone())
        .await
        .unwrap();
    assert_eq!(result["status"], "succeeded");
    let starts = dispatch.starts.lock().await;
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0]["executor_config"]["execution_mode"], "review");
    assert!(
        starts[0]["executor_config"]
            .get("permission_policy")
            .is_none()
    );
    assert!(
        starts[0]["executor_config"]
            .get("goal_token_budget")
            .is_none()
    );
    let prompt = starts[0]["prompt"].as_str().unwrap();
    assert!(prompt.contains("Agreed behavior and acceptance criteria"));
    assert!(prompt.contains("## Acceptance Criteria\n\nIndependent launch criterion"));
    assert!(!prompt.contains("Retrospective launch evidence"));
    drop(starts);
    let again = launch::call(&remote, &principal, "start_workspace", input)
        .await
        .unwrap();
    assert_eq!(again["operation_id"], result["operation_id"]);
    assert_eq!(dispatch.starts.lock().await.len(), 1);
}

#[tokio::test]
async fn manual_versions_feed_current_launch_without_rewriting_dispatched_prompts() {
    use crate::routes::local_remote::issue_versions as versions;
    let (_directory, remote, dispatch, principal, target, issue, repo) = fixture(false).await;
    let old_input = start_args(&remote, &target, issue, repo).await;
    let created = versions::create(
        &remote.pool,
        issue,
        versions::CreateVersion {
            name: "proposal".into(),
            source_version_id: None,
        },
    )
    .await
    .unwrap();
    let draft = created
        .versions
        .iter()
        .find(|v| v.name == "proposal")
        .unwrap()
        .id;
    versions::edit(
        &remote.pool,
        issue,
        draft,
        versions::EditVersion {
            expected_revision: 0,
            name: None,
            description: Some(Some("Saved selected specification".into())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    versions::select(
        &remote.pool,
        issue,
        versions::SelectVersion {
            version_id: draft,
            expected_current_revision: created.current_revision,
            expected_version_revision: 1,
        },
    )
    .await
    .unwrap();
    assert!(dispatch.starts.lock().await.is_empty());
    let stale = launch::call(&remote, &principal, "start_workspace", old_input)
        .await
        .unwrap();
    assert_eq!(stale["status"], "failed");
    assert!(dispatch.starts.lock().await.is_empty());
    let input = start_args(&remote, &target, issue, repo).await;
    let started = launch::call(&remote, &principal, "start_workspace", input.clone())
        .await
        .unwrap();
    assert_eq!(started["status"], "succeeded");
    let dispatched = {
        let starts = dispatch.starts.lock().await;
        assert_eq!(starts.len(), 1);
        let prompt = starts[0]["prompt"].as_str().unwrap();
        assert!(prompt.contains(&format!("version_id={draft}, version revision=1")));
        assert!(!prompt.contains("Saved selected specification"));
        assert!(!prompt.contains("Agreed behavior and acceptance criteria"));
        starts[0].clone()
    };
    versions::edit(
        &remote.pool,
        issue,
        draft,
        versions::EditVersion {
            expected_revision: 1,
            name: None,
            description: Some(Some("Later edited specification".into())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let replay = launch::call(&remote, &principal, "start_workspace", input)
        .await
        .unwrap();
    assert_eq!(replay["operation_id"], started["operation_id"]);
    assert_eq!(replay["result"], started["result"]);
    let starts = dispatch.starts.lock().await;
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0], dispatched);
    assert!(
        !starts[0]["prompt"]
            .as_str()
            .unwrap()
            .contains("Later edited specification")
    );
}

#[tokio::test]
async fn issue_goal_admits_long_current_body_and_validates_final_unicode_length_before_dispatch() {
    use executors::goal::{CODEX_OBJECTIVE_MAX_CHARS, compose_prompt, validate_codex_objective};

    use crate::routes::local_remote::issue_versions as versions;

    let (_directory, remote, dispatch, principal, target, issue, repo) = fixture(false).await;
    let current = versions::list(&remote.pool, issue).await.unwrap();
    let original = current
        .versions
        .iter()
        .find(|v| v.id == current.current_version_id)
        .unwrap();
    let description = "## 仕様 🌏\n- Prüfen **باختبار**.\n".repeat(400);
    assert!(description.chars().count() >= 9_253);
    let saved = versions::edit(
        &remote.pool,
        issue,
        original.id,
        versions::EditVersion {
            expected_revision: original.revision,
            name: None,
            description: Some(Some(description.clone())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut first = start_args(&remote, &target, issue, repo).await;
    first["goal_objective"] = Value::Null;
    let read_page = |offset, expected_revision: Option<&str>| {
        super::read::call(
            &remote,
            "get_issue",
            json!({"project_id":target.project_id,"issue_id":issue,"offset":offset,"expected_revision":expected_revision}),
        )
    };
    let page = read_page(0, None).await.unwrap();
    let page_revision = page["page_revision"].as_str().unwrap();
    let mut restored = page["description_page"].as_str().unwrap().to_owned();
    let mut next = page["next_offset"].as_u64();
    assert!(next.is_some());
    while let Some(offset) = next {
        let page = read_page(offset, Some(page_revision)).await.unwrap();
        restored.push_str(page["description_page"].as_str().unwrap());
        next = page["next_offset"].as_u64();
    }
    assert_eq!(restored, description);
    assert!(validate_codex_objective(&format!("Issue title\n\n{description}")).is_err());

    let standard = launch::call(&remote, &principal, "start_workspace", first)
        .await
        .unwrap();
    assert_eq!(standard["status"], "succeeded");
    let standard_prompt = dispatch.starts.lock().await[0]["prompt"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(standard_prompt.contains("stdio MCP get_issue"));
    assert!(!standard_prompt.contains("Prüfen"));

    // Use a one-character explicit objective to measure the actual additions,
    // including the inherited concurrency constraint and the operation ID.
    let mut short = start_args(&remote, &target, issue, repo).await;
    short["goal_objective"] = json!("界");
    let accepted = launch::call(&remote, &principal, "start_workspace", short.clone())
        .await
        .unwrap();
    assert_eq!(accepted["status"], "succeeded");
    let short_prompt = dispatch.starts.lock().await[1]["prompt"]
        .as_str()
        .unwrap()
        .to_owned();
    let overhead = compose_prompt(&short_prompt, None, Some(3)).chars().count() - 1;
    assert!(short_prompt.contains("界"));
    let max_explicit = CODEX_OBJECTIVE_MAX_CHARS - overhead;

    let mut exact = short.clone();
    exact["request_id"] = json!(Uuid::new_v4());
    exact["goal_objective"] = json!("🌏".repeat(max_explicit));
    let receipt = launch::call(&remote, &principal, "start_workspace", exact.clone())
        .await
        .unwrap();
    assert_eq!(receipt["status"], "succeeded");
    let run_id = Uuid::parse_str(receipt["result"]["agent_run_id"].as_str().unwrap()).unwrap();
    let run_status: String = sqlx::query_scalar("SELECT status FROM agent_runs WHERE id=?")
        .bind(run_id)
        .fetch_one(&remote.pool)
        .await
        .unwrap();
    assert_eq!(run_status, "running");
    let replay = launch::call(&remote, &principal, "start_workspace", exact.clone())
        .await
        .unwrap();
    assert_eq!(replay["result"], receipt["result"]);

    let counts = || async {
        sqlx::query_as::<_, (i64, i64, i64)>(
            "SELECT (SELECT count(*) FROM workspaces), (SELECT count(*) FROM sessions), (SELECT count(*) FROM agent_runs)"
        ).fetch_one(&remote.pool).await.unwrap()
    };
    let baseline = counts().await;
    exact["request_id"] = json!(Uuid::new_v4());
    exact["goal_objective"] = json!("🌏".repeat(max_explicit + 1));
    let rejected = launch::call(&remote, &principal, "start_workspace", exact)
        .await
        .unwrap();
    assert_eq!(rejected["status"], "failed");
    let message = rejected["result"]["message"].as_str().unwrap();
    assert!(
        message.contains("4001 characters; maximum is 4000"),
        "{message}"
    );
    assert!(message.contains(&format!(
        "Supplied objective: {} characters",
        max_explicit + 1
    )));
    assert!(message.contains(&format!("LVK additions: {overhead} characters")));
    assert!(message.contains(&format!(
        "Maximum supplied objective with these additions: {max_explicit}"
    )));

    for (mode, objective) in [("goal", ""), ("goal", "　 "), ("code", "work")] {
        let mut invalid = short.clone();
        invalid["request_id"] = json!(Uuid::new_v4());
        invalid["execution_mode"] = json!(mode);
        invalid["goal_objective"] = json!(objective);
        invalid.as_object_mut().unwrap().remove("goal_token_budget");
        let rejected = launch::call(&remote, &principal, "start_workspace", invalid)
            .await
            .unwrap();
        assert_eq!(rejected["status"], "failed");
    }
    assert_eq!(dispatch.starts.lock().await.len(), 3);
    assert_eq!(counts().await, baseline);
    let after = versions::list(&remote.pool, issue).await.unwrap();
    assert_eq!(after.current_version_id, saved.current_version_id);
    assert_eq!(after.current_revision, saved.current_revision);
    assert_eq!(
        after.versions[0].description.as_deref(),
        Some(description.as_str())
    );
    assert_eq!(after.versions[0].revision, saved.versions[0].revision);
}

#[tokio::test]
async fn launch_uses_agreed_revision_native_goal_and_stable_admission_identity() {
    let (_directory, remote, dispatch, principal, target, issue, repo) = fixture(false).await;
    let input = start_args(&remote, &target, issue, repo).await;
    let first = launch::call(&remote, &principal, "start_workspace", input.clone())
        .await
        .unwrap();
    assert_eq!(first["status"], "succeeded");
    assert_eq!(first["result"]["workspace_id"], first["operation_id"]);
    assert!(first["result"]["session_id"].is_string());
    assert!(first["result"]["agent_run_id"].is_string());
    assert_eq!(first["result"]["implementation_complete"], false);
    let second = launch::call(&remote, &principal, "start_workspace", input.clone())
        .await
        .unwrap();
    assert_eq!(first["operation_id"], second["operation_id"]);
    let starts = dispatch.starts.lock().await;
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0]["executor_config"]["variant"], "SAVED");
    assert_eq!(starts[0]["executor_config"]["execution_mode"], "goal");
    assert_eq!(starts[0]["executor_config"]["goal_token_budget"], 1234);
    assert!(starts[0]["executor_config"].get("model_id").is_none());
    let prompt = starts[0]["prompt"].as_str().unwrap();
    assert!(prompt.contains("stdio MCP get_issue"));
    assert!(prompt.contains("Report the verification evidence"));
    assert!(!prompt.contains("Agreed behavior and acceptance criteria"));
    assert!(!prompt.contains("Independent launch criterion"));
    assert!(!prompt.contains("Retrospective launch evidence"));
    assert!(!prompt.contains("/goal"));
    drop(starts);
    let mut stale = input.clone();
    stale["request_id"] = json!(Uuid::new_v4());
    stale["expected_revision"] = json!("old");
    assert_eq!(
        launch::call(&remote, &principal, "start_workspace", stale)
            .await
            .unwrap()["status"],
        "failed"
    );
    let mut foreign = input;
    foreign["request_id"] = json!(Uuid::new_v4());
    foreign["repositories"][0]["repository_id"] = json!(Uuid::new_v4());
    assert_eq!(
        launch::call(&remote, &principal, "start_workspace", foreign)
            .await
            .unwrap()["status"],
        "failed"
    );
    assert_eq!(dispatch.starts.lock().await.len(), 1);
    let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM sqlite_master WHERE name IN
             ('project_conversations', 'project_chat_messages', 'project_chat_operations', 'project_chat_events')",
        )
        .fetch_one(&remote.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn initial_settings_are_part_of_workspace_admission_identity() {
    let (_directory, remote, dispatch, principal, target, issue, repo) = fixture(false).await;
    let mut input = start_args(&remote, &target, issue, repo).await;
    input["model_id"] = json!("model-a");
    input["reasoning_id"] = json!("high");
    let first = launch::call(&remote, &principal, "start_workspace", input.clone())
        .await
        .unwrap();
    assert_eq!(first["status"], "succeeded");
    let replay = launch::call(&remote, &principal, "start_workspace", input.clone())
        .await
        .unwrap();
    assert_eq!(first["operation_id"], replay["operation_id"]);
    input["model_id"] = json!("model-b");
    assert!(
        launch::call(&remote, &principal, "start_workspace", input)
            .await
            .is_err()
    );
    let starts = dispatch.starts.lock().await;
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0]["executor_config"]["model_id"], "model-a");
    assert_eq!(starts[0]["executor_config"]["reasoning_id"], "high");
    assert_eq!(starts[0]["executor_config"]["execution_mode"], "goal");
}

#[tokio::test]
async fn unsupported_initial_settings_report_failed_without_starting_session() {
    let (_directory, remote, dispatch, principal, target, issue, repo) = fixture(false).await;
    let mut input = start_args(&remote, &target, issue, repo).await;
    input["model_id"] = json!("unsupported");
    let receipt = launch::call(&remote, &principal, "start_workspace", input)
        .await
        .unwrap();
    assert_eq!(receipt["status"], "failed");
    assert_eq!(receipt["result"]["code"], "configuration_rejected");
    assert_eq!(receipt["result"]["execution_accepted"], false);
    assert!(dispatch.starts.lock().await.is_empty());
}

#[tokio::test]
async fn disconnected_start_waiter_does_not_cancel_domain_admission() {
    let (_directory, remote, dispatch, principal, target, issue, repo) = fixture(true).await;
    let input = start_args(&remote, &target, issue, repo).await;
    let request: Uuid = serde_json::from_value(input["request_id"].clone()).unwrap();
    let caller = {
        let remote = remote.clone();
        let principal = principal.clone();
        let input = input.clone();
        tokio::spawn(
            async move { launch::call(&remote, &principal, "start_workspace", input).await },
        )
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        dispatch.entered.notified(),
    )
    .await
    .unwrap();
    assert!(
        !caller.is_finished(),
        "initial response waits only for domain admission"
    );
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    dispatch.release.notify_one();
    let receipt = settled_operation(&remote, &principal, target.project_id, request).await;
    assert_eq!(receipt["status"], "succeeded");
    let replay = launch::call(&remote, &principal, "start_workspace", input)
        .await
        .unwrap();
    assert_eq!(
        replay["result"]["agent_run_id"],
        receipt["result"]["agent_run_id"]
    );
    assert_eq!(dispatch.starts.lock().await.len(), 1);
}

#[tokio::test]
async fn repository_discovery_and_merge_admission_use_scoped_exact_heads() {
    let (directory, remote, dispatch, principal, target, issue, repo) = fixture(false).await;
    let listed = launch::call(
        &remote,
        &principal,
        "list_project_repositories",
        json!({"project_id":target.project_id}),
    )
    .await
    .unwrap();
    assert_eq!(listed["items"][0]["id"], json!(repo));
    assert_eq!(listed["items"][0]["integration_member"], true);
    assert!(
        !listed
            .to_string()
            .contains(&directory.path().display().to_string())
    );
    for index in 0..103 {
        git(directory.path(), &["branch", &format!("branch-{index:03}")]);
    }
    let mut args = json!({"project_id":target.project_id,"repository_id":repo,"limit":20});
    let mut count = 0;
    loop {
        let page = launch::call(
            &remote,
            &principal,
            "list_repository_branches",
            args.clone(),
        )
        .await
        .unwrap();
        let items = page["items"].as_array().unwrap();
        assert!(items.len() <= 20);
        count += items.len();
        if page["has_more"] == false {
            break;
        }
        args["cursor"] = page["next_cursor"].clone();
    }
    assert_eq!(count, 105);
    args["cursor"] = json!(format!("{}:main", Uuid::new_v4()));
    assert!(
        launch::call(&remote, &principal, "list_repository_branches", args)
            .await
            .is_err()
    );
    let candidate=launch::call(&remote,&principal,"get_integration_candidate",json!({"project_id":target.project_id,"repository_id":repo,"workspace_id":target.workspace_id,"target_branch":"main"})).await.unwrap();
    let head = git(directory.path(), &["rev-parse", "main"]);
    assert_eq!(candidate["source_commit"], head);
    assert_eq!(candidate["eligibility"], "not_validated");
    let input = json!({"project_id":target.project_id,"request_id":Uuid::new_v4(),"repository_id":repo,"target_branch":"main","expected_target_commit":candidate["target_commit"],"selections":[{"issue_id":issue,"workspace_id":target.workspace_id,"expected_commit":candidate["source_commit"]}]});
    let mut no_merge = principal.clone();
    no_merge.scopes.remove("lvk:merge");
    assert!(
        launch::call(&remote, &no_merge, "start_integration", input.clone())
            .await
            .is_err()
    );
    let receipt = launch::call(&remote, &principal, "start_integration", input.clone())
        .await
        .unwrap();
    assert_eq!(receipt["status"], "succeeded");
    assert_eq!(receipt["result"]["published"], false);
    launch::call(&remote, &principal, "start_integration", input.clone())
        .await
        .unwrap();
    let requests = dispatch.integrations.lock().await;
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["expected_target"], candidate["target_commit"]);
    assert_eq!(
        requests[0]["selections"][0]["expected_commit"],
        candidate["source_commit"]
    );
    assert!(requests[0]["executor_config"].is_null());
    drop(requests);
    let mut bad = input;
    bad["request_id"] = json!(Uuid::new_v4());
    bad["selections"][0]["issue_id"] = json!(Uuid::new_v4());
    assert_eq!(
        launch::call(&remote, &principal, "start_integration", bad)
            .await
            .unwrap()["status"],
        "failed"
    );
    assert_eq!(dispatch.integrations.lock().await.len(), 1);
}

#[tokio::test]
async fn integration_failure_receipts_preserve_rejection_or_uncertainty_on_retry() {
    use crate::routes::integrations::AdmissionFailure;
    let (directory, remote, dispatch, principal, target, issue, repo) = fixture(false).await;
    let head = git(directory.path(), &["rev-parse", "main"]);
    for (failure, status) in [
        (
            AdmissionFailure::Rejected {
                code: "target_changed",
                message: "Target changed",
            },
            "failed",
        ),
        (AdmissionFailure::Uncertain, "uncertain"),
    ] {
        *dispatch.admission_failure.lock().await = Some(failure);
        let input = json!({"project_id":target.project_id,"request_id":Uuid::new_v4(),"repository_id":repo,"target_branch":"main","expected_target_commit":head,"selections":[{"issue_id":issue,"workspace_id":target.workspace_id,"expected_commit":head}]});
        let first = launch::call(&remote, &principal, "start_integration", input.clone())
            .await
            .unwrap();
        assert_eq!(first["status"], status);
        if status == "failed" {
            assert_eq!(first["result"]["integration_accepted"], false);
            assert_eq!(first["result"]["code"], "target_changed");
        }
        let repeated = launch::call(&remote, &principal, "start_integration", input)
            .await
            .unwrap();
        assert_eq!(first, repeated);
    }
    assert_eq!(dispatch.integrations.lock().await.len(), 2);
}

#[tokio::test]
async fn integration_validation_choice_survives_retry_and_reconnection() {
    use std::sync::atomic::Ordering;
    let (directory, remote, dispatch, principal, target, issue, repo) = fixture(false).await;
    let head = git(directory.path(), &["rev-parse", "main"]);
    for default in [false, true] {
        for choice in [
            None,
            Some(Value::Null),
            Some(json!(false)),
            Some(json!(true)),
        ] {
            dispatch.skip_default.store(default, Ordering::SeqCst);
            let mut input = json!({"project_id":target.project_id,"request_id":Uuid::new_v4(),"repository_id":repo,"target_branch":"main","expected_target_commit":head,"selections":[{"issue_id":issue,"workspace_id":target.workspace_id,"expected_commit":head}]});
            if let Some(choice) = &choice {
                input["skip_validation"] = choice.clone();
            }
            let expected = choice.as_ref().and_then(Value::as_bool).unwrap_or(default);
            let first = launch::call(&remote, &principal, "start_integration", input.clone())
                .await
                .unwrap();
            assert_eq!(first["status"], "succeeded");
            assert_eq!(first["result"]["skip_validation"], expected);
            assert_eq!(
                dispatch.integrations.lock().await.last().unwrap()["skip_validation"],
                choice.clone().unwrap_or(Value::Null)
            );
            dispatch.skip_default.store(!default, Ordering::SeqCst);
            let mut reconnected = remote.clone();
            reconnected.process_instance = Uuid::new_v4();
            let replay = launch::call(&reconnected, &principal, "start_integration", input.clone())
                .await
                .unwrap();
            assert_eq!(first, replay);
            for section in ["summary", "validation", "sources"] {
                let read = super::integration_read::call(&reconnected, "get_integration", json!({"project_id":target.project_id,"integration_id":first["result"]["integration_id"],"section":section})).await.unwrap();
                assert_eq!(read["skip_validation"], expected);
                if section == "summary" {
                    assert_eq!(read["validation"]["recorded"], 0);
                    assert!(read["validation"].get("passed").is_none());
                }
            }
            let mut mismatch = input.clone();
            mismatch["skip_validation"] = json!(!expected);
            assert!(
                launch::call(&remote, &principal, "start_integration", mismatch)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("different input")
            );
            if choice.is_none() {
                input["skip_validation"] = Value::Null;
                assert!(
                    launch::call(&remote, &principal, "start_integration", input)
                        .await
                        .unwrap_err()
                        .to_string()
                        .contains("different input")
                );
            }
        }
    }
    for invalid in [json!("true"), json!(0), json!({})] {
        let input = json!({"project_id":target.project_id,"request_id":Uuid::new_v4(),"repository_id":repo,"target_branch":"main","expected_target_commit":head,"selections":[{"issue_id":issue,"workspace_id":target.workspace_id,"expected_commit":head}],"skip_validation":invalid});
        assert!(
            launch::call(&remote, &principal, "start_integration", input)
                .await
                .is_err()
        );
    }
    assert_eq!(dispatch.integrations.lock().await.len(), 8);
}

#[tokio::test]
async fn integration_validation_http_dispatch_and_get_reconnect() {
    let (_, auth, provider) = super::tests::fixture().await;
    let (directory, remote, dispatch, _, target, issue, repo) = fixture(false).await;
    let head = git(directory.path(), &["rev-parse", "main"]);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, super::router(remote, auth))
            .await
            .unwrap();
    });
    let call = |name: &str, args: Value, token: &str| {
        reqwest::Client::new().post(format!("{base}/mcp"))
            .header("host", "lvk.example")
            .header("accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2025-03-26")
            .bearer_auth(token)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}}))
    };
    for default in [false, true] {
        for choice in [
            None,
            Some(Value::Null),
            Some(json!(false)),
            Some(json!(true)),
        ] {
            dispatch
                .skip_default
                .store(default, std::sync::atomic::Ordering::SeqCst);
            let mut input = json!({"project_id":target.project_id,"request_id":Uuid::new_v4(),"repository_id":repo,"target_branch":"main","expected_target_commit":head,"selections":[{"issue_id":issue,"workspace_id":target.workspace_id,"expected_commit":head}]});
            if let Some(choice) = &choice {
                input["skip_validation"] = choice.clone();
            }
            let expected = choice.as_ref().and_then(Value::as_bool).unwrap_or(default);
            let first: Value = call("start_integration", input.clone(), "merge")
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_ne!(first["result"]["isError"], true, "{first}");
            let receipt = &first["result"]["structuredContent"];
            assert_eq!(receipt["result"]["skip_validation"], expected, "{first}");
            dispatch
                .skip_default
                .store(!default, std::sync::atomic::Ordering::SeqCst);
            let get: Value = call("get_integration", json!({"project_id":target.project_id,"integration_id":receipt["result"]["integration_id"],"section":"summary"}), "read-only").send().await.unwrap().json().await.unwrap();
            assert_eq!(
                get["result"]["structuredContent"]["skip_validation"], expected,
                "{get}"
            );
            let replay: Value = call("start_integration", input.clone(), "merge")
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(&replay["result"]["structuredContent"], receipt);
            input["skip_validation"] = json!(!expected);
            let mismatch: Value = call("start_integration", input, "merge")
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(mismatch["result"]["isError"], true, "{mismatch}");
        }
    }
    assert_eq!(dispatch.integrations.lock().await.len(), 8);
    server.abort();
    let _ = server.await;
    provider.abort();
    let _ = provider.await;
}

#[tokio::test]
async fn wiki_admission_is_scoped_durable_and_never_replayed_after_failure() {
    use super::repository_wiki::call;
    let (_directory, remote, dispatch, principal, target, _issue, repo) = fixture(true).await;
    let request = Uuid::new_v4();
    let input = json!({"project_id":target.project_id,"repository_id":repo,"request_id":request,
        "expected_target_branch":"main","expected_source_commit":"a".repeat(40),"from_commit":"b".repeat(40)});
    let mut readonly = principal.clone();
    readonly.scopes.remove("lvk:write");
    assert!(
        call(&remote, &readonly, "sync_repository_wiki", input.clone())
            .await
            .is_err()
    );
    let mut foreign = input.clone();
    foreign["repository_id"] = json!(Uuid::new_v4());
    assert!(
        call(&remote, &principal, "sync_repository_wiki", foreign)
            .await
            .is_err()
    );
    // Even a real association cannot grant access to another connection's Project.
    let foreign_project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'Other Board','FOREIGN')")
        .bind(foreign_project)
        .execute(&remote.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO project_repos(id,project_id,repo_id) VALUES(?,?,?)")
        .bind(Uuid::new_v4())
        .bind(foreign_project)
        .bind(repo)
        .execute(&remote.pool)
        .await
        .unwrap();
    let mut foreign = input.clone();
    foreign["project_id"] = json!(foreign_project);
    assert!(
        call(&remote, &principal, "sync_repository_wiki", foreign)
            .await
            .unwrap_err()
            .to_string()
            .contains("Project is not available")
    );
    assert!(dispatch.wiki_requests.lock().await.is_empty());
    let read_args = json!({"project_id":target.project_id,"repository_id":repo});
    assert_eq!(
        call(&remote, &readonly, "get_repository_wiki", read_args.clone())
            .await
            .unwrap()["status"],
        "stale"
    );
    let first = call(&remote, &principal, "sync_repository_wiki", input.clone())
        .await
        .unwrap();
    dispatch.entered.notified().await;
    let repeat = call(&remote, &principal, "sync_repository_wiki", input.clone())
        .await
        .unwrap();
    assert_eq!(first["operation_id"], repeat["operation_id"]);
    assert_eq!(dispatch.wiki_requests.lock().await.len(), 1);
    assert_eq!(
        dispatch.wiki_requests.lock().await[0]["project_id"],
        json!(target.project_id)
    );
    let result_args =
        json!({"project_id":target.project_id,"repository_id":repo,"request_id":request});
    let pending = call(
        &remote,
        &readonly,
        "get_repository_wiki_sync",
        result_args.clone(),
    )
    .await
    .unwrap();
    assert_eq!(pending["execution"]["wiki_complete"], false);
    dispatch.release.notify_one();
    let settled = settled_operation(&remote, &principal, target.project_id, request).await;
    assert_eq!(settled["status"], "uncertain");
    let reread = call(
        &remote,
        &readonly,
        "get_repository_wiki_sync",
        result_args.clone(),
    )
    .await
    .unwrap();
    assert_eq!(reread["admission"]["operation_id"], first["operation_id"]);
    assert_eq!(reread["execution"]["wiki_complete"], false);
    let replay = call(&remote, &principal, "sync_repository_wiki", input.clone())
        .await
        .unwrap();
    assert_eq!(replay["status"], "uncertain");
    assert_eq!(dispatch.wiki_requests.lock().await.len(), 1);
    let mut changed = input;
    changed["expected_source_commit"] = json!("c".repeat(40));
    assert!(
        call(&remote, &principal, "sync_repository_wiki", changed)
            .await
            .is_err()
    );
    let mut other_actor = principal;
    other_actor.subject = "other".into();
    assert!(
        call(
            &remote,
            &other_actor,
            "get_repository_wiki_sync",
            result_args
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn wiki_accepted_execution_is_not_publication_success() {
    use super::repository_wiki::call;
    let (_directory, remote, dispatch, principal, target, _issue, repo) = fixture(false).await;
    dispatch
        .wiki_success
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let request = Uuid::new_v4();
    let input = json!({"project_id":target.project_id,"repository_id":repo,"request_id":request,
        "expected_target_branch":"main","expected_source_commit":"a".repeat(40)});
    call(&remote, &principal, "sync_repository_wiki", input.clone())
        .await
        .unwrap();
    let settled = settled_operation(&remote, &principal, target.project_id, request).await;
    assert_eq!(settled["status"], "succeeded");
    assert_eq!(settled["result"]["execution_accepted"], true);
    assert_eq!(settled["result"]["wiki_complete"], false);
    assert!(settled["result"]["agent_run_id"].is_string());
    // Missing domain evidence must preserve the receipt and never invent success.
    let read = call(
        &remote,
        &principal,
        "get_repository_wiki_sync",
        json!({"project_id":target.project_id,"repository_id":repo,"request_id":request}),
    )
    .await
    .unwrap();
    assert_eq!(read["admission"]["result"], settled["result"]);
    assert_eq!(read["execution"]["status"], "evidence_unavailable");
    assert_eq!(read["execution"]["wiki_complete"], false);
    let replay = call(&remote, &principal, "sync_repository_wiki", input)
        .await
        .unwrap();
    assert_eq!(replay["result"], settled["result"]);
    assert_eq!(dispatch.wiki_requests.lock().await.len(), 1);
}

#[tokio::test]
async fn new_session_engine_selection_keeps_workspace_and_receipt_identity() {
    let (directory, remote, dispatch, principal, target, _issue, _repo) = fixture(false).await;
    Workspace::update_container_ref(
        &remote.pool,
        target.workspace_id,
        directory.path().to_str().unwrap(),
    )
    .await
    .unwrap();
    let input = json!({"project_id":target.project_id,"workspace_id":target.workspace_id,
        "request_id":Uuid::new_v4(),"engine":"CLAUDE_CODE","model_id":"claude-model","reasoning_id":"high","prompt":"Purpose, decisions and remaining work"});
    let first = launch::call(&remote, &principal, "start_session", input.clone())
        .await
        .unwrap();
    assert_eq!(first["status"], "succeeded");
    let second = launch::call(&remote, &principal, "start_session", input)
        .await
        .unwrap();
    assert_eq!(first["operation_id"], second["operation_id"]);
    let starts = dispatch.starts.lock().await;
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0]["workspace_id"], json!(target.workspace_id));
    assert_eq!(starts[0]["executor_config"]["executor"], "CLAUDE_CODE");
    assert_eq!(starts[0]["executor_config"]["model_id"], "claude-model");
    assert_eq!(starts[0]["executor_config"]["reasoning_id"], "high");
    assert!(starts[0]["executor_config"].get("variant").is_none());
    let sessions = Session::find_by_workspace_id(&remote.pool, target.workspace_id)
        .await
        .unwrap();
    assert!(
        sessions
            .iter()
            .any(|session| session.executor.as_deref() == Some("CLAUDE_CODE"))
    );
    assert!(
        sessions
            .iter()
            .any(|session| session.id == target.session_id)
    );
}

#[tokio::test]
async fn new_session_passes_initial_goal_and_partial_settings() {
    let (directory, remote, dispatch, principal, target, _issue, _repo) = fixture(false).await;
    Workspace::update_container_ref(
        &remote.pool,
        target.workspace_id,
        directory.path().to_str().unwrap(),
    )
    .await
    .unwrap();
    let input = json!({"project_id":target.project_id,"workspace_id":target.workspace_id,
        "request_id":Uuid::new_v4(),"reasoning_id":"high","execution_mode":"goal","goal_token_budget":1234,"prompt":"Start goal"});
    let mut too_long = input.clone();
    too_long["request_id"] = json!(Uuid::new_v4());
    too_long["prompt"] = json!("🌏".repeat(4_000));
    let rejected = launch::call(&remote, &principal, "start_session", too_long)
        .await
        .unwrap();
    assert_eq!(rejected["status"], "failed");
    assert!(
        rejected["result"]["message"]
            .as_str()
            .unwrap()
            .contains("maximum is 4000")
    );
    assert!(dispatch.starts.lock().await.is_empty());
    let receipt = launch::call(&remote, &principal, "start_session", input)
        .await
        .unwrap();
    assert_eq!(receipt["status"], "succeeded");
    let starts = dispatch.starts.lock().await;
    assert_eq!(starts[0]["executor_config"]["reasoning_id"], "high");
    assert_eq!(starts[0]["executor_config"]["execution_mode"], "goal");
    assert_eq!(starts[0]["executor_config"]["goal_token_budget"], 1234);
    assert!(starts[0]["executor_config"].get("model_id").is_none());
}

#[tokio::test]
async fn workspace_engine_selection_does_not_silently_accept_claude_modes() {
    let (_directory, remote, dispatch, principal, target, issue, repo) = fixture(false).await;
    let mut input = start_args(&remote, &target, issue, repo).await;
    input["engine"] = json!("CLAUDE_CODE");
    let rejected = launch::call(&remote, &principal, "start_workspace", input.clone())
        .await
        .unwrap();
    assert_eq!(rejected["status"], "failed");
    assert!(dispatch.starts.lock().await.is_empty());
    input["request_id"] = json!(Uuid::new_v4());
    input.as_object_mut().unwrap().remove("execution_mode");
    input.as_object_mut().unwrap().remove("goal_token_budget");
    let accepted = launch::call(&remote, &principal, "start_workspace", input)
        .await
        .unwrap();
    assert_eq!(accepted["status"], "succeeded");
    assert_eq!(
        dispatch.starts.lock().await[0]["executor_config"]["executor"],
        "CLAUDE_CODE"
    );
}

#[tokio::test]
async fn workflow_defaults_mcp_wraps_the_unchanged_revisioned_service_array() {
    let (_directory, remote, dispatch, mut principal, target, _, _) = fixture(false).await;
    principal.scopes = std::collections::BTreeSet::from(["lvk:read".into()]);
    for saved in [false, true] {
        if saved {
            crate::routes::workflow_presets::save_defaults(
                &remote.pool,
                target.project_id,
                workflow::presets::PresetDefaults {
                    preset: workflow::presets::Preset::InventoryReduce,
                    additions: "keep public contracts".into(),
                    revision: 0,
                },
            )
            .await
            .unwrap();
        }
        let service = crate::routes::workflow_presets::defaults(&remote.pool, target.project_id)
            .await
            .unwrap();
        let result = super::workflow::call(
            &remote,
            &principal,
            json!({"project_id":target.project_id,"action":"defaults"}),
        )
        .await
        .unwrap();
        let mcp = serde_json::to_value(rmcp::model::CallToolResult::structured(result)).unwrap();
        assert!(mcp["structuredContent"].is_object());
        assert_eq!(
            mcp["structuredContent"]["items"],
            serde_json::to_value(&service).unwrap()
        );
        assert_eq!(
            mcp["structuredContent"]["items"].as_array().unwrap().len(),
            3
        );
        let inventory = service
            .iter()
            .find(|v| v.preset == workflow::presets::Preset::InventoryReduce)
            .unwrap();
        assert_eq!(inventory.revision, i64::from(saved));
        let text = mcp["content"][0]["text"].as_str().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap(),
            mcp["structuredContent"]
        );
    }
    assert!(dispatch.starts.lock().await.is_empty());
    assert!(
        super::workflow::call(
            &remote,
            &principal,
            json!({"project_id":Uuid::new_v4(),"action":"defaults"})
        )
        .await
        .is_err()
    );
}
