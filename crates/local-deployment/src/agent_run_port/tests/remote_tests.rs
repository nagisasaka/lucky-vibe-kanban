use executors::aph::{AgentCommand, AgentResponse, HostEvent};
use serde_json::Value;
use services::services::remote_workspace::transport::{self, Target, Transport};

use super::*;

struct Journal {
    worker: Uuid,
    attempt: Uuid,
    instance: Uuid,
    events: Vec<HostEvent>,
}

#[async_trait]
impl Transport for Journal {
    async fn online(&self, worker: Uuid) -> bool {
        self.worker == worker
    }
    async fn call(
        &self,
        target: &Target,
        method: &str,
        input: Value,
        _download: Option<&Path>,
        _upload: Option<&Path>,
    ) -> anyhow::Result<Value> {
        assert_eq!(target.worker_id, self.worker);
        assert_eq!(target.attempt_id, Some(self.attempt));
        if matches!(method, "finalize" | "snapshot") {
            anyhow::bail!("simulated collection interruption")
        }
        assert_eq!(method, "agent.call");
        let command: AgentCommand = serde_json::from_value(input)?;
        assert_eq!(command.instance, self.instance);
        let event = match command.operation {
            AgentOperation::Observe { after, .. } => {
                self.events.iter().find(|e| e.sequence > after).cloned()
            }
            AgentOperation::Ack { .. } => None,
            _ => panic!("recovery must not send Launch or controls"),
        };
        Ok(serde_json::to_value(AgentResponse {
            instance: self.instance,
            event,
            error: None,
            stopped: None,
        })?)
    }
}

async fn fixture() -> (HostFixture, Arc<Journal>, Assignment) {
    let fixture = full_prelaunch_fixture().await;
    let (root, port, request, attempt) = &fixture;
    let pool = &port.db.pool;
    let workspace = request.workspace.workspace_id;
    let worker = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO workspace_assignments(workspace_id,worker_id,generation) VALUES(?,?,3)",
    )
    .bind(workspace)
    .bind(worker)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("UPDATE sessions SET assignment_generation=3")
        .execute(pool)
        .await
        .unwrap();
    let assignment = Assignment::find(pool, workspace).await.unwrap().unwrap();
    AgentRunRecord::persist_identity_with_launch(pool, request, attempt, true)
        .await
        .unwrap();
    port.record_starting(request, attempt).await.unwrap();
    let (host, _, events) = replay_fixture(root.path(), request, attempt, 77, 3, true).await;
    let instance = host.host_instance_id.unwrap();
    sqlx::query("UPDATE agent_process_registry SET host_instance_id=?,host_protocol_version=?,launch_requested=0")
        .bind(&instance).bind(i64::from(HOST_PROTOCOL_VERSION)).execute(pool).await.unwrap();
    let journal = Arc::new(Journal {
        worker,
        attempt: attempt.run_attempt_id,
        instance: instance.parse().unwrap(),
        events,
    });
    transport::register(pool, journal.clone());
    (fixture, journal, assignment)
}

#[tokio::test]
async fn remote_collection_failure_completes_once_and_allows_follow_up() {
    let ((_root, port, request, attempt), journal, assignment) = fixture().await;
    let pool = &port.db.pool;
    let workspace = request.workspace.workspace_id;
    let run = request.agent_run_id;
    let id = attempt.run_attempt_id;
    let mut live = port.subscribe_live_events(run);
    let mut notices = port.subscribe_terminal_events();
    // First two APH records are already in Main. The next poll replays only
    // the missing suffix, keeping the same durable cursor after a restart.
    port.apply_host_events(&request, &attempt, journal.events[..2].to_vec())
        .await
        .unwrap();
    for _ in 2..journal.events.len() {
        assert!(
            port.poll_remote(&request, &attempt, &AttemptObserver::default())
                .await
                .unwrap()
        );
    }
    assert!(
        tokio::time::timeout(Duration::from_secs(1), live.recv())
            .await
            .unwrap()
            .is_ok()
    );
    assert_eq!(
        port.load_host_cursor(&attempt).await.unwrap(),
        journal.events.len() as u64 - 1
    );
    let host = port.host_observation(&attempt).await.unwrap().unwrap();
    assert!(host.collecting);
    assert!(host.pid.is_none() && host.host_endpoint.is_none() && host.host_token.is_none());
    assert!(!port.query(run).await.unwrap().state.status.is_terminal());
    assert!(notices.try_recv().is_err());
    assert!(
        assignment
            .check_next_run(&mut pool.acquire().await.unwrap())
            .await
            .is_err()
    );
    port.finish_collection(workspace, run, id).await.unwrap();
    let error: String = sqlx::query_scalar("SELECT collection_error FROM agent_run_attempts")
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(error.contains("interruption"));
    assert!(port.retry_collection(workspace, id).await.is_err());
    let restarted = LocalAgentRunPort::new(DBService { pool: pool.clone() });
    assert_eq!(
        notices.try_recv().unwrap().status,
        AgentRunStatus::Succeeded
    );
    assert!(restarted.retry_collection(workspace, id).await.is_err());
    assert!(notices.try_recv().is_err());
    assert_eq!(
        restarted.query(run).await.unwrap().state.status,
        AgentRunStatus::Succeeded
    );
    assert_eq!(
        restarted.load_host_cursor(&attempt).await.unwrap(),
        journal.events.len() as u64
    );
    assignment
        .check_next_run(&mut pool.acquire().await.unwrap())
        .await
        .unwrap();
    let retry = command(
        run,
        AgentRunPortCommand::Retry {
            mode: RunAttemptMode::Restart,
            run_attempt_id: Uuid::new_v4(),
        },
    );
    assert!(matches!(
        AgentRunCommandRecord::enqueue(pool, &retry).await,
        Err(db::models::agent_runtime::AgentRuntimePersistenceError::SuccessfulRun)
    ));
}

#[tokio::test]
async fn revocation_keeps_an_already_observed_terminal_result() {
    let ((_root, port, request, attempt), journal, assignment) = fixture().await;
    let mut notices = port.subscribe_terminal_events();
    for _ in 0..journal.events.len() {
        port.poll_remote(&request, &attempt, &AttemptObserver::default())
            .await
            .unwrap();
    }
    assignment.revoke(&port.db.pool).await.unwrap();
    for _ in 0..2 {
        port.abandon_remote(assignment.workspace_id, assignment.generation)
            .await
            .unwrap();
    }
    assert_eq!(
        notices.try_recv().unwrap().status,
        AgentRunStatus::Succeeded
    );
    assert!(notices.try_recv().is_err());
    assert!(assignment.current_collection(&port.db.pool).await.is_err());
}

#[tokio::test]
async fn revoked_worker_replay_is_fenced_and_explicit_rescue_marks_crashed() {
    let ((_root, port, request, attempt), journal, assignment) = fixture().await;
    let workspace = request.workspace.workspace_id;
    assert!(port.abandon_remote(workspace, 3).await.is_err());
    assignment.revoke(&port.db.pool).await.unwrap();
    assert!(
        port.poll_remote(&request, &attempt, &AttemptObserver::default())
            .await
            .is_err()
    );
    assert!(
        port.apply_host_events(&request, &attempt, journal.events[..2].to_vec())
            .await
            .is_err()
    );
    assert_eq!(port.load_host_cursor(&attempt).await.unwrap(), 0);
    assert!(port.abandon_remote(workspace, 4).await.is_err());
    port.abandon_remote(workspace, 3).await.unwrap();
    assert_eq!(
        port.query(request.agent_run_id).await.unwrap().state.status,
        AgentRunStatus::Crashed
    );
    assert!(
        port.retry_collection(workspace, attempt.run_attempt_id)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn successful_local_run_rejects_new_attempt_before_reservation() {
    let (_root, port, request, attempt) = full_prelaunch_fixture().await;
    let pool = &port.db.pool;
    AgentRunRecord::persist_identity_before_launch(pool, &request, &attempt)
        .await
        .unwrap();
    port.record_starting(&request, &attempt).await.unwrap();
    port.append_lifecycle(&request, &attempt, AgentRunStatus::Succeeded)
        .await
        .unwrap();
    let retry = RunAttemptRequest {
        run_attempt_id: Uuid::new_v4(),
        request_id: Uuid::new_v4(),
        attempt_number: 2,
        mode: RunAttemptMode::Restart,
        idempotency_key: "success-retry".into(),
        ..attempt
    };
    assert!(matches!(
        AgentRunRecord::persist_retry_attempt_before_launch(pool, &request, &retry).await,
        Err(db::models::agent_runtime::AgentRuntimePersistenceError::SuccessfulRun)
    ));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM agent_run_attempts")
            .fetch_one(pool)
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn rescue_after_cancelled_retry_releases_the_new_reservation_and_running_scripts_only() {
    let ((_root, port, request, attempt), journal, assignment) = fixture().await;
    let pool = &port.db.pool;
    let workspace = assignment.workspace_id;
    let mut notices = port.subscribe_terminal_events();
    port.append_lifecycle(&request, &attempt, AgentRunStatus::Cancelling)
        .await
        .unwrap();
    for _ in &journal.events {
        assert!(
            port.poll_remote(&request, &attempt, &AttemptObserver::default())
                .await
                .unwrap()
        );
    }
    let retry = RunAttemptRequest {
        run_attempt_id: Uuid::new_v4(),
        request_id: Uuid::new_v4(),
        attempt_number: 2,
        mode: RunAttemptMode::Restart,
        idempotency_key: "cancel-retry".into(),
        ..attempt.clone()
    };
    assert!(
        AgentRunRecord::persist_retry_attempt_before_launch(pool, &request, &retry)
            .await
            .is_err()
    );
    port.finish_collection(workspace, request.agent_run_id, attempt.run_attempt_id)
        .await
        .unwrap();
    assert_eq!(
        notices.try_recv().unwrap().status,
        AgentRunStatus::Cancelled
    );
    AgentRunRecord::persist_retry_attempt_before_launch(pool, &request, &retry)
        .await
        .unwrap();
    let target = port.remote_target(&retry).await.unwrap().unwrap();
    assert_eq!(target.attempt_id, Some(retry.run_attempt_id));
    assert_eq!(target.generation, 3);
    for (reason, status) in [
        ("devserver", "running"),
        ("setupscript", "running"),
        ("cleanupscript", "completed"),
    ] {
        sqlx::query(
            "INSERT INTO execution_processes(id,session_id,run_reason,status) VALUES(?,?,?,?)",
        )
        .bind(Uuid::new_v4())
        .bind(request.session_id)
        .bind(reason)
        .bind(status)
        .execute(pool)
        .await
        .unwrap();
    }
    let busy = async || {
        services::services::workspace_lifecycle::has_active_writers(
            &mut pool.acquire().await.unwrap(),
            workspace,
        )
        .await
        .unwrap()
    };
    assert!(busy().await);
    assignment.revoke(pool).await.unwrap();
    port.abandon_remote(workspace, 3).await.unwrap();
    port.abandon_remote(workspace, 3).await.unwrap();
    assert!(!busy().await);
    assert!(port.remote_target(&retry).await.is_err());
    assert!(notices.try_recv().unwrap().status.is_terminal());
    let scripts: Vec<String> =
        sqlx::query_scalar("SELECT status FROM execution_processes ORDER BY run_reason")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(scripts, ["completed", "failed", "failed"]);
    let statuses: Vec<String> =
        sqlx::query_scalar("SELECT status FROM agent_run_attempts ORDER BY attempt_number")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(statuses, ["cancelled", "crashed"]);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM workspace_collections")
            .fetch_one(pool)
            .await
            .unwrap(),
        0
    );
}
