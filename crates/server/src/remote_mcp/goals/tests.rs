use super::*;
use crate::remote_mcp::{
    runtime_write_tests::{fixture, insert_question_attempt, insert_run},
    tests::settled_operation,
};

async fn seed(pool: &SqlitePool, target: &Target, status: &str) {
    sqlx::query("INSERT INTO agent_run_state(agent_run_id,state_schema_version,reducer_version,last_run_attempt_number,last_event_sequence,state_json) VALUES(?,1,1,1,3,?) ON CONFLICT(agent_run_id) DO UPDATE SET state_json=excluded.state_json,last_event_sequence=last_event_sequence+1")
        .bind(target.agent_run_id).bind(json!({"goal":{"status":status,"objective":"fixture only","tokens_used":20,"time_used_seconds":9,"token_budget":100}}).to_string()).execute(pool).await.unwrap();
}
async fn args(remote: &Remote, target: &Target) -> Value {
    let state = observation(&remote.pool, target).await.unwrap();
    json!({"project_id":target.project_id,"workspace_id":target.workspace_id,"session_id":target.session_id,"agent_run_id":target.agent_run_id,"request_id":Uuid::new_v4(),"expected_revision":state["revision"]})
}
fn action(mut input: Value, name: &str) -> Value {
    input["action"] = json!(name);
    input
}
fn cancellation(mut input: Value) -> Value {
    input.as_object_mut().unwrap().remove("expected_revision");
    input
}
async fn settle(remote: &Remote, principal: &Principal, target: &Target, input: &Value) -> Value {
    settled_operation(
        remote,
        principal,
        target.project_id,
        serde_json::from_value(input["request_id"].clone()).unwrap(),
    )
    .await
}

#[tokio::test]
async fn goal_receipts_wait_for_the_projection_and_are_idempotent() {
    let (remote, runtime, principal, target, _) = fixture().await;
    seed(&remote.pool, &target, "active").await;
    for (index, (name, next_goal)) in [
        ("pause", json!({"goal":{"status":"paused"}})),
        ("clear", json!({})),
    ]
    .into_iter()
    .enumerate()
    {
        let input = action(args(&remote, &target).await, name);
        let publish_projection = async {
            while runtime.calls.lock().await.len() <= index {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            let request = serde_json::from_value(input["request_id"].clone()).unwrap();
            let receipt = remote
                .operations()
                .by_request(&remote.principal_key(&principal), request)
                .await
                .unwrap();
            assert_eq!(receipt.status, "running");
            sqlx::query("UPDATE agent_run_state SET state_json=?,last_event_sequence=last_event_sequence+1 WHERE agent_run_id=?")
                .bind(next_goal.to_string()).bind(target.agent_run_id).execute(&remote.pool).await.unwrap();
        };
        let (a, b, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(
                call(&remote, &principal, "control_goal", input.clone()),
                call(&remote, &principal, "control_goal", input.clone()),
                publish_projection,
            )
        })
        .await
        .unwrap();
        let a = a.unwrap();
        assert_eq!(a["operation_id"], b.unwrap()["operation_id"]);
        assert_eq!(a["status"], "succeeded", "{a}");
        assert_eq!(a["result"]["goal_transition_confirmed"], true);
        assert_eq!(a["result"]["goal_present"], name == "pause");
        assert_eq!(runtime.calls.lock().await.len(), index + 1);
    }
}

#[tokio::test]
async fn cancel_run_reports_the_observed_natural_exit_and_keeps_the_goal() {
    let (remote, runtime, principal, target, _) = fixture().await;
    seed(&remote.pool, &target, "active").await;
    let (_, attempt) = insert_question_attempt(&remote.pool, &target).await;
    let input = cancellation(args(&remote, &target).await);
    let exit = async {
        while runtime.calls.lock().await.is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        // Keep the Run active to model a subsequent retry. Only the
        // original Attempt's outcome can satisfy this receipt.
        sqlx::query("UPDATE agent_run_attempts SET status='succeeded' WHERE id=?")
            .bind(attempt)
            .execute(&remote.pool)
            .await
            .unwrap();
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(call(&remote, &principal, "cancel_run", input), exit)
    })
    .await
    .unwrap();
    let result = result.unwrap();
    assert_eq!(result["status"], "succeeded");
    assert_eq!(result["result"]["run_status"], "succeeded");
    assert_eq!(result["result"]["termination_confirmed"], true);
    assert_eq!(result["result"]["run_attempt_id"], json!(attempt));
    assert_eq!(result["result"]["force"], false);
    assert_eq!(result["result"]["instruction_accepted"], false);
    assert_eq!(
        observation(&remote.pool, &target).await.unwrap()["goal_status"],
        "active"
    );

    // The one-shot read after a dispatch error can be Ready as the timer expires.
    let command = serde_json::from_value(result["operation_id"].clone()).unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(150);
    let mut observed = false;
    let late_observation = async {
        let state = run_end(&remote.pool, &target, attempt, Some(command)).await;
        assert!(matches!(state, Observation::Reached(_)));
        observed = true;
        std::thread::sleep(deadline.saturating_duration_since(tokio::time::Instant::now()));
        state
    };
    assert!(
        operations::wait_before_deadline(deadline, late_observation)
            .await
            .is_none()
    );
    assert!(observed);
}

#[tokio::test]
async fn goal_actions_reject_stale_parent_revision_projection_and_permission() {
    let (remote, runtime, mut principal, target, _) = fixture().await;
    seed(&remote.pool, &target, "active").await;
    let input = args(&remote, &target).await;
    principal.scopes.remove("lvk:write");
    assert!(
        call(
            &remote,
            &principal,
            "control_goal",
            action(input.clone(), "pause")
        )
        .await
        .is_err()
    );
    principal.scopes.insert("lvk:write".into());
    seed(&remote.pool, &target, "paused").await;
    call(
        &remote,
        &principal,
        "control_goal",
        action(input.clone(), "pause"),
    )
    .await
    .unwrap();
    assert_eq!(
        settle(&remote, &principal, &target, &input).await["status"],
        "failed"
    );
    let mut wrong = target.clone();
    wrong.session_id = Uuid::new_v4();
    assert!(observation(&remote.pool, &wrong).await.is_err());
    wrong = target.clone();
    wrong.workspace_id = Uuid::new_v4();
    assert!(observation(&remote.pool, &wrong).await.is_err());
    let input = args(&remote, &target).await;
    insert_run(
        &remote.pool,
        target.session_id,
        target.workspace_id,
        Uuid::new_v4(),
    )
    .await;
    call(
        &remote,
        &principal,
        "control_goal",
        action(input.clone(), "resume"),
    )
    .await
    .unwrap();
    assert_eq!(
        settle(&remote, &principal, &target, &input).await["status"],
        "failed"
    );
    assert_eq!(
        observation(&remote.pool, &target).await.unwrap()["is_current_run"],
        false
    );
    assert!(runtime.calls.lock().await.is_empty());
}

#[tokio::test]
async fn goal_transition_matrix_preserves_objective_budget_and_accounts() {
    let (remote, _, _, target, _) = fixture().await;
    for status in [
        "active",
        "paused",
        "blocked",
        "usageLimited",
        "budgetLimited",
        "complete",
    ] {
        seed(&remote.pool, &target, status).await;
        let state = observation(&remote.pool, &target).await.unwrap();
        let revision = state["revision"].as_str().unwrap();
        assert_eq!(
            validate(&remote.pool, &target, Action::Pause, revision)
                .await
                .is_ok(),
            status == "active"
        );
        assert_eq!(
            validate(&remote.pool, &target, Action::Resume, revision)
                .await
                .is_ok(),
            !matches!(status, "active" | "complete")
        );
        assert_eq!(state["tokens_used"], 20);
        assert_eq!(state["token_budget"], 100);
    }
    for action in [Action::Pause, Action::Resume] {
        let AgentRunPortCommand::GoalUpdate {
            objective,
            token_budget,
            ..
        } = action.command()
        else {
            panic!("wrong command")
        };
        assert!(objective.is_none() && token_budget.is_none());
    }
    assert!(matches!(
        Action::Clear.command(),
        AgentRunPortCommand::GoalClear
    ));
}

#[tokio::test]
async fn goal_saved_resume_does_not_double_start() {
    let (remote, runtime, principal, target, _) = fixture().await;
    seed(&remote.pool, &target, "blocked").await;
    sqlx::query("UPDATE agent_runs SET status='cancelled' WHERE id=?")
        .bind(target.agent_run_id)
        .execute(&remote.pool)
        .await
        .unwrap();
    let a = args(&remote, &target).await;
    let b = args(&remote, &target).await;
    let (x, y) = tokio::join!(
        call(
            &remote,
            &principal,
            "control_goal",
            action(a.clone(), "resume")
        ),
        call(
            &remote,
            &principal,
            "control_goal",
            action(b.clone(), "resume")
        )
    );
    x.unwrap();
    y.unwrap();
    let x = settle(&remote, &principal, &target, &a).await;
    let y = settle(&remote, &principal, &target, &b).await;
    assert_eq!(
        [x["status"] == "succeeded", y["status"] == "succeeded"]
            .into_iter()
            .filter(|v| *v)
            .count(),
        1
    );
    assert_eq!(runtime.calls.lock().await.len(), 1);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_runs WHERE session_id=?")
        .bind(target.session_id)
        .fetch_one(&remote.pool)
        .await
        .unwrap();
    assert_eq!(count, 2);
}

#[tokio::test]
async fn uncertain_cancellation_is_never_replayed() {
    let (remote, runtime, principal, target, _) = fixture().await;
    insert_question_attempt(&remote.pool, &target).await;
    seed(&remote.pool, &target, "active").await;
    runtime
        .fail_after_delivery
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let input = args(&remote, &target).await;
    call(
        &remote,
        &principal,
        "cancel_run",
        cancellation(input.clone()),
    )
    .await
    .unwrap();
    assert_eq!(
        settle(&remote, &principal, &target, &input).await["status"],
        "uncertain"
    );
    call(
        &remote,
        &principal,
        "cancel_run",
        cancellation(input.clone()),
    )
    .await
    .unwrap();
    assert_eq!(runtime.calls.lock().await.len(), 1);
}

#[test]
fn goal_catalog_uses_shared_write_scope_and_never_approves_or_marks_success() {
    for tool in tools() {
        assert_eq!(
            crate::remote_mcp::operation_scope(&tool.name),
            if tool.name == "get_goal" {
                None
            } else {
                Some("lvk:write")
            }
        );
        assert!(!matches!(
            tool.name.as_ref(),
            "finish_goal" | "approve_goal" | "start_goal"
        ));
    }
}

#[tokio::test]
async fn goal_missing_degraded_archived_and_wrong_project_are_rejected() {
    let (remote, runtime, principal, target, _) = fixture().await;
    assert!(
        validate(&remote.pool, &target, Action::Resume, "")
            .await
            .is_err()
    );
    seed(&remote.pool, &target, "blocked").await;
    let revision = observation(&remote.pool, &target).await.unwrap()["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    sqlx::query("UPDATE agent_run_state SET projection_status='rebuilding' WHERE agent_run_id=?")
        .bind(target.agent_run_id)
        .execute(&remote.pool)
        .await
        .unwrap();
    assert!(
        validate(&remote.pool, &target, Action::Resume, &revision)
            .await
            .is_err()
    );
    sqlx::query("UPDATE agent_run_state SET projection_status='current' WHERE agent_run_id=?")
        .bind(target.agent_run_id)
        .execute(&remote.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE workspaces SET archived=1 WHERE id=?")
        .bind(target.workspace_id)
        .execute(&remote.pool)
        .await
        .unwrap();
    assert!(
        validate(&remote.pool, &target, Action::Resume, &revision)
            .await
            .is_err()
    );
    let mut input = args(&remote, &target).await;
    input["project_id"] = json!(Uuid::new_v4());
    assert!(
        call(&remote, &principal, "control_goal", action(input, "resume"))
            .await
            .is_err()
    );
    assert!(runtime.calls.lock().await.is_empty());
}

#[test]
fn goal_resume_keeps_saved_configuration_and_does_not_auto_approve() {
    for permission in ["AUTO", "SUPERVISED"] {
        let input = json!({"executor":"CODEX","execution_mode":"code","permission_policy":permission,"model_id":"saved-model","goal_token_budget":100});
        let config: ExecutorConfig = serde_json::from_value(input).unwrap();
        let original = config.clone();
        let resumed = resume_config(config).unwrap();
        assert_eq!(resumed.execution_mode, Some(ExecutionMode::Goal));
        assert_eq!(resumed.permission_policy, original.permission_policy);
        assert_eq!(resumed.model_id, original.model_id);
        assert_eq!(resumed.goal_token_budget, original.goal_token_budget);
    }
    let plan =
        serde_json::from_value(json!({"executor":"CODEX","permission_policy":"PLAN"})).unwrap();
    assert!(resume_config(plan).is_err());
    let config: ExecutorConfig = serde_json::from_value(json!({"executor":"CLAUDE_CODE"})).unwrap();
    assert!(resume_config(config).is_err());
}

#[test]
fn real_follow_up_rejects_stale_model_continuation_before_creating_a_run() -> anyhow::Result<()> {
    let instance = tempfile::Builder::new()
        .prefix("goal-mcp-fixture-")
        .tempdir()?;
    let output = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--ignored",
            "--exact",
            "remote_mcp::goals::tests::goal_real_dispatch_releases_lock_and_rejects_missing_provider_binding",
        ])
        .env("LVK_INSTANCE_DIR", instance.path())
        .env(
            "DATABASE_URL",
            format!("sqlite://{}/data/db.v2.sqlite", instance.path().display()),
        )
        .env("LVK_GOAL_TEST_CODEX_DISABLED", "1")
        .output()?;
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{}
{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

/// Uses the actual Deployment/Session services, not FixtureRuntime::goal.
/// Run alone: Deployment owns instance-global paths and background services.
#[tokio::test]
#[ignore = "requires an empty goal-mcp-fixture-* LVK_INSTANCE_DIR; run alone with Codex disabled"]
async fn goal_real_dispatch_releases_lock_and_rejects_missing_provider_binding()
-> anyhow::Result<()> {
    use std::{path::PathBuf, time::Duration};

    use services::services::config::Config;

    use crate::remote_mcp::runtime_write_tests::{emit_questions, fixture_with_pool};

    let instance = PathBuf::from(std::env::var("LVK_INSTANCE_DIR")?);
    anyhow::ensure!(instance.is_absolute());
    anyhow::ensure!(
        instance
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("goal-mcp-fixture-")
    );
    anyhow::ensure!(
        instance.read_dir()?.next().is_none(),
        "Use a fresh empty fixture instance"
    );
    anyhow::ensure!(std::env::var("LVK_GOAL_TEST_CODEX_DISABLED").as_deref() == Ok("1"));
    std::fs::create_dir_all(instance.join("data"))?;
    let config = Config {
        onboarding_acknowledged: true,
        workspace_dir: Some(instance.join("workspaces").to_string_lossy().into()),
        ..Default::default()
    };
    std::fs::write(
        instance.join("data/config.json"),
        serde_json::to_vec(&config)?,
    )?;
    std::fs::write(
        instance.join("data/profiles.json"),
        json!({"executors":{"CODEX":{"DEFAULT":{"CODEX":{
            "base_command_override": instance.join("no-provider-in-this-fixture")
        }}}}})
        .to_string(),
    )?;
    let shutdown = tokio_util::sync::CancellationToken::new();
    let deployment = DeploymentImpl::new(shutdown.clone()).await?;
    let pool = &deployment.db().pool;
    let (mut remote, _, principal, target, _) = fixture_with_pool(pool.clone()).await;
    // A real saved launch configuration, but deliberately no provider binding.
    emit_questions(pool, &target).await;
    seed(pool, &target, "blocked").await;
    sqlx::query("UPDATE agent_runs SET status='cancelled' WHERE id=?")
        .bind(target.agent_run_id)
        .execute(pool)
        .await?;
    sqlx::query(
        "UPDATE agent_run_attempts SET status='cancelled',request_envelope=? WHERE agent_run_id=?",
    )
    .bind(json!({"executor_config":ExecutorConfig::new(BaseCodingAgent::Codex)}).to_string())
    .bind(target.agent_run_id)
    .execute(pool)
    .await?;
    let folder = instance.join("direct-folder");
    std::fs::create_dir(&folder)?;
    sqlx::query("UPDATE workspaces SET workspace_kind='direct_folder',container_ref=? WHERE id=?")
        .bind(folder.to_string_lossy().as_ref())
        .bind(target.workspace_id)
        .execute(pool)
        .await?;
    let before = observation(pool, &target).await?;
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        dispatch(
            &deployment,
            target.clone(),
            Uuid::new_v4(),
            Action::Resume,
            before["revision"].as_str().unwrap().to_owned(),
        ),
    )
    .await
    .expect("dispatch must release its lock before follow_up_checked reacquires it");
    assert!(
        matches!(result, Err(ApiError::Conflict(ref message)) if message == "Saved Goal resume requires an existing provider session binding"),
        "expected the real shared-path rejection, got {result:?}"
    );
    // Both nested Session admission scopes must have released their lock.
    let guard = tokio::time::timeout(
        Duration::from_secs(1),
        deployment
            .queued_message_service()
            .lock_session(target.session_id),
    )
    .await?;
    drop(guard);
    use db::models::scratch::DraftFollowUpData;
    use executors::runtime::{PROVIDER_SESSION_REFERENCE_SCHEMA_VERSION, ProviderSessionReference};

    use crate::remote_mcp::runtime_write::{Change, ExistingRuntime, RuntimeActions};
    let executor_config = ExecutorConfig::new(BaseCodingAgent::Codex);
    let runtime = ExistingRuntime(deployment.clone());
    let other_folder = instance.join("other-direct-folder");
    std::fs::create_dir(&other_folder)?;
    let original = ProviderSessionReference {
        schema_version: PROVIDER_SESSION_REFERENCE_SCHEMA_VERSION,
        provider_id: "codex".into(),
        runtime_profile_id: "CODEX".into(),
        provider_session_id: "original-native".into(),
        observed_at: chrono::Utc::now(),
        metadata: None,
    };

    // Prepare against the original state, then change it while the follow-up
    // waits on the same Session lock used for acceptance.
    for changed_cwd in [false, true] {
        sqlx::query("INSERT INTO agent_provider_sessions(id,session_id,schema_version,provider_id,runtime_profile_id,provider_session_id,session_reference,observed_at) VALUES(?,?,1,'codex','CODEX',?,?,?)")
            .bind(Uuid::new_v4()).bind(target.session_id).bind(&original.provider_session_id)
            .bind(sqlx::types::Json(&original)).bind(original.observed_at)
            .execute(pool).await?;
        let prepared =
            sessions::ModelContinuation::check(pool, target.session_id, &executor_config, &folder)
                .await?;
        let guard = deployment
            .queued_message_service()
            .lock_session(target.session_id)
            .await;
        let change = runtime.change(
            target.clone(),
            Uuid::new_v4(),
            "Do not launch a new Run".into(),
            Change::PreparedContinue(executor_config.clone(), Some(Box::new(prepared))),
        );
        tokio::pin!(change);
        tokio::select! {
            biased;
            result = &mut change => panic!("Follow-up bypassed the Session lock: {result:?}"),
            () = std::future::ready(()) => {}
        }
        if changed_cwd {
            sqlx::query("UPDATE workspaces SET container_ref=? WHERE id=?")
                .bind(other_folder.to_string_lossy().as_ref())
                .bind(target.workspace_id)
                .execute(pool)
                .await?;
        } else {
            let mut replacement = original.clone();
            replacement.provider_session_id = "different-native".into();
            sqlx::query("UPDATE agent_provider_sessions SET provider_session_id=?,session_reference=? WHERE session_id=?")
                .bind(&replacement.provider_session_id).bind(sqlx::types::Json(&replacement))
                .bind(target.session_id).execute(pool).await?;
        }
        drop(guard);
        let rejected = tokio::time::timeout(Duration::from_secs(10), change).await?;
        assert!(
            matches!(
                rejected,
                Err(ApiError::FollowUpRejected(
                    "Workspace path or native conversation changed; inspect the Session before continuing"
                ))
            ),
            "changed_cwd={changed_cwd}: {rejected:?}"
        );
        let run_count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM agent_runs WHERE session_id=?")
                .bind(target.session_id)
                .fetch_one(pool)
                .await?;
        assert_eq!(
            run_count, 1,
            "changed_cwd={changed_cwd}: a new Run was created"
        );
        sqlx::query("DELETE FROM agent_provider_sessions WHERE session_id=?")
            .bind(target.session_id)
            .execute(pool)
            .await?;
        sqlx::query("UPDATE workspaces SET container_ref=? WHERE id=?")
            .bind(folder.to_string_lossy().as_ref())
            .bind(target.workspace_id)
            .execute(pool)
            .await?;
    }

    // A queue appearing after settings preparation still blocks admission.
    deployment.queued_message_service().queue_message(
        target.session_id,
        DraftFollowUpData {
            graph_snapshot_id: None,
            message: "Keep the original queued follow-up".into(),
            executor_config: executor_config.clone(),
            selected_skills: None,
        },
    );
    let rejected = runtime
        .change(
            target.clone(),
            Uuid::new_v4(),
            "Do not dispatch".into(),
            Change::PreparedContinue(executor_config, None),
        )
        .await;
    assert!(
        matches!(
            rejected,
            Err(ApiError::FollowUpRejected(sessions::FOLLOW_UP_QUEUE_EXISTS))
        ),
        "{rejected:?}"
    );
    assert!(
        deployment
            .queued_message_service()
            .has_queued(target.session_id)
    );
    for (table, expected) in [
        ("agent_runs", 1),
        ("agent_run_attempts", 1),
        ("agent_run_commands", 0),
        ("agent_process_registry", 0),
        ("execution_processes", 0),
        ("agent_provider_sessions", 0),
    ] {
        let count: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
                .fetch_one(pool)
                .await?;
        assert_eq!(count, expected, "unexpected side effect in {table}");
    }
    let after = observation(pool, &target).await?;
    assert_eq!(after["run_status"], "cancelled");
    assert_eq!(after["goal_status"], "blocked");
    assert_eq!(after["revision"], before["revision"]);
    // Exercise real MCP read/force admission under the lock an in-flight
    // approval holds. No live Host or real subscription is needed.
    remote.runtime = Some(std::sync::Arc::new(runtime));
    let _guard = deployment
        .queued_message_service()
        .lock_session(target.session_id)
        .await;
    sqlx::query("INSERT INTO agent_process_registry(id,run_attempt_id) SELECT ?,id FROM agent_run_attempts WHERE agent_run_id=?")
        .bind(Uuid::new_v4()).bind(target.agent_run_id).execute(pool).await?;
    let attempt: Uuid =
        sqlx::query_scalar("SELECT id FROM agent_run_attempts WHERE agent_run_id=?")
            .bind(target.agent_run_id)
            .fetch_one(pool)
            .await?;
    for status in ["running", "cancelling"] {
        sqlx::query("UPDATE agent_runs SET status=? WHERE id=?")
            .bind(status)
            .bind(target.agent_run_id)
            .execute(pool)
            .await?;
        sqlx::query("UPDATE agent_run_attempts SET status=? WHERE id=?")
            .bind(status)
            .bind(attempt)
            .execute(pool)
            .await?;
        if status == "cancelling" {
            sqlx::query(
                "UPDATE agent_events SET created_at=datetime('now','-1 minute'), event_envelope=? WHERE run_attempt_id=? AND sequence=3",
            )
            .bind(
                json!({"payload":{"type":"lifecycle_changed","data":{"status":"cancelling"}}})
                .to_string(),
            )
            .bind(attempt)
            .execute(pool)
            .await?;
        }
        let detail = crate::remote_mcp::runtime_read::call(&remote, "get_run", json!({
            "project_id":target.project_id,"workspace_id":target.workspace_id,"agent_run_id":target.agent_run_id
        })).await?;
        assert_eq!(detail["host"]["run_attempt_id"], json!(attempt));
        assert_eq!(
            detail["host"]["cancellation_stalled"],
            status == "cancelling"
        );
        assert_eq!(detail["host"]["force_allowed"], false);
        let mut input = cancellation(args(&remote, &target).await);
        input["force"] = json!(true);
        let response = tokio::time::timeout(
            Duration::from_secs(3),
            call(&remote, &principal, "cancel_run", input),
        )
        .await??;
        assert_eq!(response["status"], "failed", "{response}");
        assert_eq!(response["result"]["code"], "force_stop_rejected");
        assert!(matches!(
            run_end(pool, &target, attempt, None).await,
            Observation::Pending(_)
        ));
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM agent_run_commands")
            .fetch_one(pool)
            .await?,
        0
    );
    shutdown.cancel();
    Ok(())
}

#[tokio::test]
#[ignore = "requires an isolated goal-mcp-fixture-* instance and an authenticated Codex provider"]
async fn isolated_codex_goal_survives_run_cancel_and_can_resume_and_clear() -> anyhow::Result<()> {
    use std::{path::PathBuf, sync::Arc, time::Duration};

    use anyhow::Context;
    use db::models::session::CreateSession;
    use services::services::config::Config;

    use crate::remote_mcp::runtime_write_tests::fixture_with_pool;

    let instance = PathBuf::from(std::env::var("LVK_INSTANCE_DIR")?);
    ensure!(
        instance.is_absolute()
            && instance
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("goal-mcp-fixture-"))
    );
    ensure!(
        instance.read_dir()?.next().is_none(),
        "Use a fresh empty fixture instance"
    );
    let folder = instance.join("direct-folder");
    std::fs::create_dir_all(instance.join("data"))?;
    std::fs::create_dir(&folder)?;
    let config = Config {
        onboarding_acknowledged: true,
        workspace_dir: Some(instance.join("workspaces").to_string_lossy().into_owned()),
        ..Default::default()
    };
    std::fs::write(
        instance.join("data/config.json"),
        serde_json::to_vec(&config)?,
    )?;
    let shutdown = tokio_util::sync::CancellationToken::new();
    let _shutdown = shutdown.clone().drop_guard();
    let deployment = DeploymentImpl::new(shutdown).await?;
    let pool = &deployment.db().pool;
    let (mut remote, _, principal, mut target, _) = fixture_with_pool(pool.clone()).await;
    remote.runtime = Some(Arc::new(super::super::runtime_write::ExistingRuntime(
        deployment.clone(),
    )));
    // The fixture's synthetic Run is unrelated to the real provider Session.
    sqlx::query("UPDATE agent_runs SET status='succeeded' WHERE id=?")
        .bind(target.agent_run_id)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE workspaces SET workspace_kind='direct_folder',container_ref=? WHERE id=?")
        .bind(folder.to_string_lossy().as_ref())
        .bind(target.workspace_id)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM local_workspace_links WHERE workspace_id=?")
        .bind(target.workspace_id)
        .execute(pool)
        .await?;
    target.project_id = Uuid::nil();
    let session = Session::create(
        pool,
        &CreateSession {
            executor: Some("CODEX".into()),
            name: Some("Isolated Goal confirmation".into()),
        },
        Uuid::new_v4(),
        target.workspace_id,
    )
    .await?;
    target.session_id = session.id;
    let mut config = ExecutorConfig::new(BaseCodingAgent::Codex);
    config.execution_mode = Some(ExecutionMode::Goal);
    let launch_at = tokio::time::Instant::now();
    let first = sessions::start_coding_agent_execution_for_session(&deployment, session,
        "Verify a long arithmetic example in chat only. Count from 1 to 300, annotate each number with its square, and only mark complete after the full list. Do not use any tools or modify files.".into(),
        None, config, None, None).await?;
    target.agent_run_id = first.agent_run_id;

    async fn active_goal(pool: &SqlitePool, target: &Target) -> anyhow::Result<()> {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let state = observation(pool, target).await?;
                ensure!(
                    state["run_terminal"] == false,
                    "Codex exited before an active Goal was observed: {state}"
                );
                if state["goal_status"] == "active" && state["state_projection_status"] == "current"
                {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .context("Waiting for an active Codex Goal")?
    }

    let verified = async {
        active_goal(pool, &target).await?;
        println!(
            "real Codex initial launch to active Goal: {:?}",
            launch_at.elapsed()
        );
        let stop_at = tokio::time::Instant::now();
        let result = call(
            &remote,
            &principal,
            "cancel_run",
            cancellation(args(&remote, &target).await),
        )
        .await?;
        ensure!(
            result["result"]["termination_confirmed"] == true
                && result["result"]["run_status"] == "cancelled",
            "{result}"
        );
        println!("real Codex Run cancellation: {:?}", stop_at.elapsed());
        ensure!(observation(pool, &target).await?["goal_present"] == true);
        let resume_at = tokio::time::Instant::now();
        let result = call(
            &remote,
            &principal,
            "control_goal",
            action(args(&remote, &target).await, "resume"),
        )
        .await?;
        ensure!(
            result["result"]["execution_accepted"] == true
                && result["result"]["session_id"] == json!(target.session_id),
            "{result}"
        );
        println!(
            "real Codex saved Goal resume admission: {:?}",
            resume_at.elapsed()
        );
        target.agent_run_id = serde_json::from_value(result["result"]["run_id"].clone())?;
        ensure!(target.agent_run_id != first.agent_run_id);
        active_goal(pool, &target).await?;
        let clear_at = tokio::time::Instant::now();
        let result = call(
            &remote,
            &principal,
            "control_goal",
            action(args(&remote, &target).await, "clear"),
        )
        .await?;
        ensure!(
            result["result"]["goal_transition_confirmed"] == true
                && result["result"]["goal_present"] == false,
            "{result}"
        );
        println!("real Codex Goal clearance: {:?}", clear_at.elapsed());
        anyhow::Ok(())
    }
    .await;
    // Leave no provider Run active in the test instance, including on failure.
    if let Ok(state) = observation(pool, &target).await
        && state["run_terminal"] == false
    {
        let _ = call(
            &remote,
            &principal,
            "cancel_run",
            cancellation(args(&remote, &target).await),
        )
        .await;
    }
    verified
}
