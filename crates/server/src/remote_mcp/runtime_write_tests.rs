use std::sync::Arc;

use async_trait::async_trait;
use db::models::{
    session::{CreateSession, Session},
    workspace::{CreateWorkspace, Workspace},
};
use executors::runtime::AgentRunPortCommand;
use serde_json::{Value, json};
use services::services::queued_message::QueuedMessageService;
use sqlx::SqlitePool;
use uuid::Uuid;

use super::{
    Remote,
    auth::Principal,
    questions::{self, Kind},
    runtime_write::{self, Change, RuntimeActions, Target},
    tests::{config, settled_operation},
};
use crate::{
    error::ApiError,
    routes::{agent_runs, sessions::questions as service},
};

#[derive(Clone)]
pub(super) struct FixtureRuntime {
    pool: SqlitePool,
    queue: QueuedMessageService,
    pub(super) calls: Arc<tokio::sync::Mutex<Vec<Value>>>,
    pub(super) fail_after_delivery: Arc<std::sync::atomic::AtomicBool>,
}
impl FixtureRuntime {
    async fn record(&self, run: Uuid, command: Uuid, payload: Value) -> Result<(), ApiError> {
        sqlx::query("INSERT INTO agent_run_commands(command_id,agent_run_id,idempotency_key,command_schema_version,command_envelope,delivery_status) VALUES(?,?,?,1,?,'delivered')")
            .bind(command).bind(run).bind(command.to_string()).bind(json!({"command_id":command,"command":payload}).to_string()).execute(&self.pool).await?;
        self.calls
            .lock()
            .await
            .push(json!({"run":run,"command":command}));
        Ok(())
    }
    #[allow(
        clippy::too_many_arguments,
        reason = "Fixture preserves the same explicit question-delivery boundary as RuntimeActions"
    )]
    async fn answer_impl(
        &self,
        target: Target,
        operation: Uuid,
        question: String,
        answer: String,
        kind: Kind,
        actor: String,
        event: Option<Uuid>,
    ) -> Result<Value, ApiError> {
        match kind {
            Kind::AsyncSpecification => {
                let session = Session::find_by_id(&self.pool, target.session_id)
                    .await?
                    .unwrap();
                let owner = self.clone();
                service::answer_with_dispatch(
                    &self.pool,
                    &self.queue,
                    session,
                    service::AnswerAgentQuestion {
                        request_id: operation,
                        question_id: question,
                        answer,
                        retry_unconfirmed: false,
                    },
                    &actor,
                    |run, identity, command| async move {
                        assert_eq!(run, target.agent_run_id);
                        let AgentRunPortCommand::Steer { content } = command else {
                            panic!("wrong dispatch")
                        };
                        owner
                            .record(
                                run,
                                identity.command_id,
                                json!({"type":"steer","data":{"content":content}}),
                            )
                            .await?;
                        Ok(json!({"accepted":true,"agent_run_id":run}))
                    },
                )
                .await
            }
            Kind::BlockingSpecification => {
                let _guard = self.queue.lock_session(target.session_id).await;
                agent_runs::validate_pending_input_answer(
                    &self.pool,
                    target.workspace_id,
                    target.agent_run_id,
                    operation,
                    (&question, &answer),
                    event,
                )
                .await?;
                self.record(
                    target.agent_run_id,
                    operation,
                    json!({"type":"submit_input","data":{"input_id":question,"content":answer}}),
                )
                .await?;
                Ok(json!({"accepted":true}))
            }
            Kind::Approval => panic!("approvals must never reach dispatch"),
        }
    }
}
#[async_trait]
impl RuntimeActions for FixtureRuntime {
    async fn archive_scripts_settled(&self, _: Uuid) -> Result<bool, ApiError> {
        Ok(true)
    }
    async fn decide_approval(
        &self,
        target: Target,
        operation: Uuid,
        approval: String,
        approved: bool,
        reason: Option<String>,
        event: Uuid,
    ) -> Result<Value, ApiError> {
        let _guard = self.queue.lock_session(target.session_id).await;
        agent_runs::validate_pending_approval(
            &self.pool,
            target.workspace_id,
            target.agent_run_id,
            operation,
            &approval,
            Some(event),
        )
        .await?;
        self.record(target.agent_run_id,operation,json!({"type":"resolve_approval","data":{"approval_id":approval,"approved":approved,"reason":reason}})).await?;
        if self
            .fail_after_delivery
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(ApiError::Conflict("fixture failed after delivery".into()));
        }
        Ok(
            json!({"command_id":operation,"decision_accepted":true,"decision_confirmed":false,"tool_execution_complete":null,"tool_execution_status":"not_observed"}),
        )
    }

    async fn cancel(
        &self,
        run: Uuid,
        request: agent_runs::CancelAgentRunRequest,
    ) -> Result<(), ApiError> {
        if request.force {
            return Err(ApiError::BadRequest("Host is not stalled".into()));
        }
        self.record(
            run,
            request.identity.command_id,
            json!({"type":"cancel","data":{"reason":request.reason}}),
        )
        .await?;
        if self
            .fail_after_delivery
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(ApiError::Conflict("fixture failed after dispatch".into()));
        }
        Ok(())
    }

    async fn goal(
        &self,
        target: Target,
        operation: Uuid,
        action: super::goals::Action,
        revision: String,
    ) -> Result<Value, ApiError> {
        let _guard = self.queue.lock_session(target.session_id).await;
        let finished = super::goals::validate(&self.pool, &target, action, &revision).await?;
        if finished {
            let run = Uuid::new_v4();
            insert_run(&self.pool, target.session_id, target.workspace_id, run).await;
            self.calls
                .lock()
                .await
                .push(json!({"run":run,"command":operation}));
            return Ok(json!({"run_id":run,"execution_accepted":true}));
        }
        self.record(
            target.agent_run_id,
            operation,
            serde_json::to_value(action.command()).unwrap(),
        )
        .await?;
        if self
            .fail_after_delivery
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(ApiError::Conflict("fixture failed after dispatch".into()));
        }
        Ok(
            json!({"run_id":target.agent_run_id,"command_id":operation,"instruction_accepted":true,"termination_confirmed":false}),
        )
    }

    async fn change(
        &self,
        target: Target,
        operation: Uuid,
        prompt: String,
        kind: Change,
    ) -> Result<Value, ApiError> {
        let _guard = self.queue.lock_session(target.session_id).await;
        runtime_write::validate_run(&self.pool, &target, matches!(kind, Change::Continue(_)))
            .await?;
        self.record(
            target.agent_run_id,
            operation,
            json!({"type":"steer","data":{"content":prompt}}),
        )
        .await?;
        if self
            .fail_after_delivery
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(ApiError::Conflict(
                "private diagnostic after dispatch".into(),
            ));
        }
        if matches!(kind, Change::Continue(_)) {
            return Ok(
                json!({"run_id":Uuid::new_v4(),"session_id":target.session_id,"execution_accepted":true}),
            );
        }
        Ok(
            json!({"run_id":target.agent_run_id,"session_id":target.session_id,"command_id":operation}),
        )
    }
    async fn answer(
        &self,
        target: Target,
        operation: Uuid,
        question: String,
        answer: String,
        kind: Kind,
        actor: String,
        event: Option<Uuid>,
    ) -> Result<Value, ApiError> {
        self.answer_impl(target, operation, question, answer, kind, actor, event)
            .await
    }
}

pub(super) async fn fixture() -> (Remote, Arc<FixtureRuntime>, Principal, Target, Uuid) {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    fixture_with_pool(pool).await
}

pub(super) async fn fixture_with_pool(
    pool: SqlitePool,
) -> (Remote, Arc<FixtureRuntime>, Principal, Target, Uuid) {
    db::run_migrations(&pool).await.unwrap();
    let project = Uuid::from_u128(1);
    let issue = Uuid::new_v4();
    let status = Uuid::new_v4();
    let workspace = Uuid::new_v4();
    let session = Uuid::new_v4();
    let run = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,name) VALUES(?,'runtime test')")
        .bind(project)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order) VALUES(?,?,'Todo','blue',0)").bind(status).bind(project).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) VALUES(?,?,1,'TEST-1',?,'agreed',0)").bind(issue).bind(project).bind(status).execute(&pool).await.unwrap();
    Workspace::create(
        &pool,
        &CreateWorkspace {
            branch: "fixture".into(),
            name: None,
        },
        workspace,
    )
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)",
    )
    .bind(workspace)
    .bind(project)
    .bind(issue)
    .execute(&pool)
    .await
    .unwrap();
    Session::create(
        &pool,
        &CreateSession {
            executor: Some("CODEX".into()),
            name: None,
        },
        session,
        workspace,
    )
    .await
    .unwrap();
    insert_run(&pool, session, workspace, run).await;
    let dispatch = Arc::new(FixtureRuntime {
        pool: pool.clone(),
        queue: QueuedMessageService::new(),
        calls: Default::default(),
        fail_after_delivery: Default::default(),
    });
    let remote = Remote {
        environment: None,
        launch: None,
        pool,
        config: Arc::new(config()),
        process_instance: Uuid::new_v4(),
        runtime: Some(dispatch.clone()),
    };
    let principal = Principal {
        subject: "owner-subject".into(),
        scopes: ["lvk:read".into(), "lvk:write".into()]
            .into_iter()
            .collect(),
    };
    (
        remote,
        dispatch,
        principal,
        Target {
            project_id: project,
            workspace_id: workspace,
            session_id: session,
            agent_run_id: run,
        },
        issue,
    )
}
pub(super) async fn insert_run(pool: &SqlitePool, session: Uuid, workspace: Uuid, run: Uuid) {
    sqlx::query("INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,status,request_envelope) VALUES(?,?,?,?,?,?,1,1,'CODEX:default','codex','shared_workspace','/fixture','running','{}')")
        .bind(run).bind(session).bind(workspace).bind(Uuid::new_v4()).bind(run.to_string()).bind(Uuid::new_v4()).execute(pool).await.unwrap();
}
fn input(target: &Target) -> Value {
    json!({"project_id":target.project_id,"workspace_id":target.workspace_id,"session_id":target.session_id,"agent_run_id":target.agent_run_id,"request_id":Uuid::new_v4()})
}
async fn settle(remote: &Remote, principal: &Principal, target: &Target, args: &Value) -> Value {
    settled_operation(
        remote,
        principal,
        target.project_id,
        serde_json::from_value(args["request_id"].clone()).unwrap(),
    )
    .await
}
pub(super) async fn insert_question_attempt(pool: &SqlitePool, target: &Target) -> (Uuid, Uuid) {
    let turn = Uuid::new_v4();
    let attempt = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO agent_turns(id,agent_run_id,request_id,intent) VALUES(?,?,?,'initial')",
    )
    .bind(turn)
    .bind(target.agent_run_id)
    .bind(Uuid::new_v4())
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,attempt_number,mode,transport,schema_version,payload_version,capability_snapshot,request_envelope,status) VALUES(?,?,?,?,?,1,'launch','stdio_rpc',1,1,'{}','{}','running')").bind(attempt).bind(target.agent_run_id).bind(turn).bind(Uuid::new_v4()).bind(attempt.to_string()).execute(pool).await.unwrap();
    (turn, attempt)
}

pub(super) async fn emit_questions(pool: &SqlitePool, target: &Target) -> String {
    let (turn, attempt) = insert_question_attempt(pool, target).await;
    sqlx::query("INSERT INTO agent_run_state(agent_run_id,state_schema_version,reducer_version,last_run_attempt_number,last_event_sequence,state_json) VALUES(?,1,1,1,3,'{}')").bind(target.agent_run_id).execute(pool).await.unwrap();
    let payloads = [
        json!({"type":"provider_extension","data":{"provider_namespace":"codex","provider_event":"async_questions","payload":{"schema_version":1,"message_id":"msg","questions":[{"title":"Choose a colour","options":["Blue","Green"]}]}}}),
        json!({"type":"input_requested","data":{"input_id":"blocking","prompt":"Choose A or B"}}),
        json!({"type":"approval_requested","data":{"approval_id":"approval","action":"execute"}}),
    ];
    for (n, payload) in payloads.into_iter().enumerate() {
        sqlx::query("INSERT INTO agent_events(event_id,session_id,agent_run_id,turn_id,run_attempt_id,run_attempt_number,sequence,correlation_id,schema_version,payload_version,event_envelope) VALUES(?,?,?,?,?,1,?,?,1,1,?)")
            .bind(Uuid::new_v4()).bind(target.session_id).bind(target.agent_run_id).bind(turn).bind(attempt).bind(n as i64+1).bind(Uuid::new_v4()).bind(json!({"agent_run_id":target.agent_run_id,"session_id":target.session_id,"run_attempt_id":attempt,"event_id":Uuid::new_v4(),"payload":payload}).to_string()).execute(pool).await.unwrap();
    }
    format!("{attempt}:msg:0")
}

pub(super) struct PlanAttempt {
    pool: SqlitePool,
    session_id: Uuid,
    run_id: Uuid,
    turn: Uuid,
    pub(super) id: Uuid,
    sequence: u64,
}

pub(super) async fn plan_attempt(pool: &SqlitePool, target: &Target) -> PlanAttempt {
    use executors::runtime::{RUN_STATE_REDUCER_VERSION, RUN_STATE_SCHEMA_VERSION};
    let (turn, attempt) = insert_question_attempt(pool, target).await;
    let now = chrono::Utc::now();
    let state = json!({
        "state_schema_version":RUN_STATE_SCHEMA_VERSION, "reducer_version":RUN_STATE_REDUCER_VERSION,
        "agent_run_id":target.agent_run_id, "session_id":target.session_id, "turn_id":turn,
        "status":"running", "projection_status":"current",
        "last_run_attempt_number":0, "last_event_sequence":0, "unknown_event_count":0, "updated_at":now
    });
    // No provider event has been projected yet. The first append advances both
    // cursor components from (0, 0) to (1, 1) and supplies the attempt ID.
    sqlx::query("INSERT INTO agent_run_state(agent_run_id,state_schema_version,reducer_version,last_run_attempt_number,last_event_sequence,status,state_json) VALUES(?,?,?,0,0,'running',?)")
        .bind(target.agent_run_id).bind(i64::from(RUN_STATE_SCHEMA_VERSION))
        .bind(i64::from(RUN_STATE_REDUCER_VERSION)).bind(state.to_string()).execute(pool).await.unwrap();
    sqlx::query("UPDATE agent_runs SET execution_mode='plan' WHERE id=?")
        .bind(target.agent_run_id)
        .execute(pool)
        .await
        .unwrap();
    PlanAttempt {
        pool: pool.clone(),
        session_id: target.session_id,
        run_id: target.agent_run_id,
        turn,
        id: attempt,
        sequence: 0,
    }
}

impl PlanAttempt {
    pub(super) async fn append(&mut self, payload: executors::runtime::AgentEventPayload) {
        use db::models::agent_runtime::AgentEventRecord;
        use executors::runtime::{
            AGENT_EVENT_PAYLOAD_VERSION, AGENT_EVENT_SCHEMA_VERSION, AgentEventEnvelope,
        };
        self.sequence += 1;
        let event = AgentEventEnvelope {
            schema_version: AGENT_EVENT_SCHEMA_VERSION,
            payload_version: AGENT_EVENT_PAYLOAD_VERSION,
            event_id: Uuid::new_v4(),
            session_id: self.session_id,
            agent_run_id: self.run_id,
            turn_id: self.turn,
            run_attempt_id: self.id,
            run_attempt_number: 1,
            sequence: self.sequence,
            correlation_id: Uuid::new_v4(),
            timestamp: chrono::Utc::now(),
            native_refs: vec![],
            payload,
        };
        AgentEventRecord::append_and_project(&self.pool, &event)
            .await
            .unwrap()
            .publish(&self.pool);
    }
}

#[tokio::test]
async fn public_notifications_reference_the_existing_get_question_answer_units() {
    use db::domain_events;
    use executors::runtime::AgentEventPayload;
    let (remote, _, _, target, _) = fixture().await;
    let pool = &remote.pool;
    let mut attempt = plan_attempt(pool, &target).await;
    let events: Arc<std::sync::Mutex<Vec<domain_events::Event>>> = Default::default();
    let output = events.clone();
    let _guard = domain_events::register(
        pool,
        Arc::new(move |batch| {
            output.lock().unwrap().extend(batch);
        }),
    );
    let requests = [
        AgentEventPayload::InputRequested {
            input_id: "first".into(),
            prompt: "secret".into(),
            provider_metadata: None,
        },
        AgentEventPayload::InputRequested {
            input_id: "native".into(),
            prompt: "secret".into(),
            provider_metadata: Some(
                json!({"params":{"isBlocking":false,"questions":[{"id":"inner-1"},{"id":"inner-2"}]}}),
            ),
        },
        AgentEventPayload::ProviderExtension {
            provider_namespace: "codex".into(),
            provider_event: "async_questions".into(),
            payload: json!({"schema_version":1,"message_id":"batch","questions":[{"title":"secret A"},{"title":"secret B"},{"title":"secret C"}]}),
        },
        AgentEventPayload::ApprovalRequested {
            approval_id: "approval".into(),
            tool_name: "secret".into(),
            tool_call_id: None,
        },
    ];
    for request in requests {
        attempt.append(request).await;
    }
    let events = std::mem::take(&mut *events.lock().unwrap());
    assert_eq!(events.len(), 4);
    for (i, event) in events.into_iter().enumerate() {
        let data = event.mcp_payload();
        assert!(!data.to_string().contains("secret"));
        assert_eq!(data["execution_mode"], "plan");
        let ids = if i == 3 {
            assert_eq!(event.name(), "approval.requested");
            vec![data["approval_id"].clone()]
        } else {
            assert_eq!(event.name(), "question.requested");
            data["question_ids"].as_array().unwrap().clone()
        };
        assert_eq!(ids.len(), [1, 1, 3, 1][i]);
        for (ordinal, id) in ids.into_iter().enumerate() {
            let mut input = json!({"run_id":data["run_id"],"kind":data["kind"],"question_id":id});
            super::run_input::resolve(&remote, "get_question", &mut input)
                .await
                .unwrap();
            let result = questions::call(&remote, "get_question", input)
                .await
                .unwrap();
            assert_eq!(result["question_id"], id);
            let content: Value = serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
            if i == 1 {
                assert_eq!(
                    content["provider_metadata"]["params"]["questions"]
                        .as_array()
                        .unwrap()
                        .len(),
                    2
                );
            } else if i == 2 {
                assert_eq!(
                    content["title"],
                    ["secret A", "secret B", "secret C"][ordinal]
                );
            }
        }
    }
}

#[derive(Clone)]
struct QuestionDeliveryPort {
    calls: Arc<std::sync::atomic::AtomicUsize>,
    runs: Arc<tokio::sync::Mutex<Vec<Uuid>>>,
}

#[derive(Clone)]
struct CodexFixturePort {
    client: Arc<executors::executors::codex::client::AppServerClient>,
    run: Uuid,
}

#[async_trait]
impl executors::runtime::AgentRunPort for CodexFixturePort {
    async fn create(
        &self,
        _: executors::runtime::AgentRunRequestEnvelope,
        _: executors::runtime::RunAttemptRequest,
    ) -> Result<Uuid, executors::runtime::AgentRunPortError> {
        unreachable!()
    }
    async fn query(
        &self,
        _: Uuid,
    ) -> Result<executors::runtime::AgentRunPortSnapshot, executors::runtime::AgentRunPortError>
    {
        unreachable!()
    }
    async fn subscribe(
        &self,
        _: Uuid,
    ) -> Result<executors::runtime::AgentEventStream, executors::runtime::AgentRunPortError> {
        unreachable!()
    }
    async fn control(
        &self,
        command: executors::runtime::AgentRunPortCommandEnvelope,
        _: Uuid,
    ) -> Result<(), executors::runtime::AgentRunPortError> {
        assert_eq!(command.agent_run_id, self.run);
        let AgentRunPortCommand::Steer { content } = command.command else {
            panic!("expected question steer")
        };
        self.client
            .send_direct_control(
                executors::executors::provider_adapter::DirectControl::Steer { text: content },
            )
            .await
            .map(|_| ())
            .map_err(|e| executors::runtime::AgentRunPortError::Rejected(e.to_string()))
    }
}

#[test]
#[ignore = "stdio child for blocked_goal_question_crosses_server_delivery_boundary"]
fn blocked_question_stdio_fixture() {
    use std::io::{BufRead, Write};
    let goal = |status| json!({"threadId":"thread-1","objective":"fixture goal","status":status,"tokenBudget":1000,"tokensUsed":0,"timeUsedSeconds":0,"createdAt":1,"updatedAt":2});
    for line in std::io::stdin().lock().lines() {
        let request: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let response = match request["method"].as_str().unwrap() {
            "thread/goal/set" => json!({"id":request["id"],"result":{"goal":goal("active")}}),
            "thread/goal/get" => {
                println!(
                    "{}",
                    json!({"method":"thread/goal/updated","params":{"threadId":"thread-1","goal":goal("blocked")}})
                );
                json!({"id":request["id"],"result":{"goal":goal("blocked")}})
            }
            "turn/start" => {
                assert_eq!(request["params"]["threadId"], "thread-1");
                let text = request["params"]["input"][0]["text"].as_str().unwrap();
                assert!(text.contains("Question: Choose a colour\nAnswer: Blue"));
                json!({"id":request["id"],"result":{"turn":{"id":"answer-turn","items":[],"status":"inProgress","error":null}}})
            }
            "turn/steer" => {
                assert_eq!(request["params"]["threadId"], "thread-1");
                assert_eq!(request["params"]["expectedTurnId"], "answer-turn");
                assert_eq!(request["params"]["input"][0]["text"], "ordinary message");
                json!({"id":request["id"],"result":{"turnId":"answer-turn"}})
            }
            other => panic!("unexpected RPC {other}"),
        };
        println!("{response}");
        std::io::stdout().flush().unwrap();
    }
}

#[tokio::test]
async fn blocked_goal_question_crosses_server_delivery_boundary() {
    use executors::{
        executors::codex::{
            client::{AppServerClient, LogWriter},
            jsonrpc::{ExitSignalSender, JsonRpcPeer},
        },
        profile::ExecutionMode,
    };
    use services::services::agent_runtime::AgentRunCommandService;
    use tokio_util::sync::CancellationToken;
    let (remote, fixture, _, target, _) = fixture().await;
    let question = emit_questions(&remote.pool, &target).await;
    let session = Session::find_by_id(&remote.pool, target.session_id)
        .await
        .unwrap()
        .unwrap();
    let cancel = CancellationToken::new();
    let client = AppServerClient::new(
        LogWriter::new(tokio::io::sink()),
        None,
        false,
        ExecutionMode::Goal,
        None,
        None,
        cancel.clone(),
    );
    client.register_session("thread-1").await.unwrap();
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "remote_mcp::runtime_write_tests::blocked_question_stdio_fixture",
            "--ignored",
            "--nocapture",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let (exit_tx, _) = tokio::sync::oneshot::channel();
    client.connect(JsonRpcPeer::spawn(
        child.stdin.take().unwrap(),
        child.stdout.take().unwrap(),
        client.clone(),
        ExitSignalSender::new(exit_tx),
        cancel.clone(),
    ));
    let exercise = async {
        client
            .start_goal("thread-1".into(), "fixture goal".into())
            .await
            .unwrap();
        client.thread_goal_get("thread-1".into()).await.unwrap();
        let port = CodexFixturePort {
            client,
            run: target.agent_run_id,
        };
        let operation = Uuid::new_v4();
        let pool = &remote.pool;
        let port_ref = port.clone();
        let dispatch_pool = pool.clone();
        service::answer_with_dispatch(
            &remote.pool,
            &fixture.queue,
            session,
            service::AnswerAgentQuestion {
                request_id: operation,
                question_id: question,
                answer: "Blue".into(),
                retry_unconfirmed: false,
            },
            "fixture",
            |run, identity, command| async move {
                AgentRunCommandService::new(&dispatch_pool, &port_ref)
                    .dispatch(executors::runtime::AgentRunPortCommandEnvelope {
                        schema_version: executors::runtime::AGENT_RUN_COMMAND_SCHEMA_VERSION,
                        command_id: identity.command_id,
                        idempotency_key: identity.idempotency_key,
                        agent_run_id: run,
                        correlation_id: identity.correlation_id,
                        created_at: identity.created_at,
                        command,
                    })
                    .await
                    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
                Ok(json!({"accepted":true,"agent_run_id":run}))
            },
        )
        .await
        .unwrap();
        let status: String =
            sqlx::query_scalar("SELECT delivery_status FROM agent_run_commands WHERE command_id=?")
                .bind(operation)
                .fetch_one(&remote.pool)
                .await
                .unwrap();
        assert_eq!(status, "delivered");
        let normal_id = Uuid::new_v4();
        AgentRunCommandService::new(pool, &port)
            .dispatch(executors::runtime::AgentRunPortCommandEnvelope {
                schema_version: executors::runtime::AGENT_RUN_COMMAND_SCHEMA_VERSION,
                command_id: normal_id,
                idempotency_key: format!("ordinary:{normal_id}"),
                agent_run_id: target.agent_run_id,
                correlation_id: normal_id,
                created_at: chrono::Utc::now(),
                command: AgentRunPortCommand::Steer {
                    content: "ordinary message".into(),
                },
            })
            .await
            .unwrap();
        let normal_status: String =
            sqlx::query_scalar("SELECT delivery_status FROM agent_run_commands WHERE command_id=?")
                .bind(normal_id)
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(normal_status, "delivered");
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), exercise)
        .await
        .unwrap();
    cancel.cancel();
    child.kill().await.ok();
    child.wait().await.ok();
}

#[async_trait]
impl executors::runtime::AgentRunPort for QuestionDeliveryPort {
    async fn create(
        &self,
        _: executors::runtime::AgentRunRequestEnvelope,
        _: executors::runtime::RunAttemptRequest,
    ) -> Result<Uuid, executors::runtime::AgentRunPortError> {
        unreachable!()
    }
    async fn query(
        &self,
        _: Uuid,
    ) -> Result<executors::runtime::AgentRunPortSnapshot, executors::runtime::AgentRunPortError>
    {
        unreachable!()
    }
    async fn subscribe(
        &self,
        _: Uuid,
    ) -> Result<executors::runtime::AgentEventStream, executors::runtime::AgentRunPortError> {
        unreachable!()
    }
    async fn control(
        &self,
        command: executors::runtime::AgentRunPortCommandEnvelope,
        _: Uuid,
    ) -> Result<(), executors::runtime::AgentRunPortError> {
        self.runs.lock().await.push(command.agent_run_id);
        if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            Err(executors::runtime::AgentRunPortError::Rejected(
                "delivery unknown".into(),
            ))
        } else {
            Ok(())
        }
    }
}

#[tokio::test]
async fn unconfirmed_question_retry_requires_explicit_same_answer_and_active_attempt() {
    use executors::runtime::{AGENT_RUN_COMMAND_SCHEMA_VERSION, AgentRunPortCommandEnvelope};
    use services::services::agent_runtime::AgentRunCommandService;
    let (remote, fixture, _, target, _) = fixture().await;
    let question = emit_questions(&remote.pool, &target).await;
    sqlx::query("INSERT INTO agent_process_registry(id,run_attempt_id) SELECT randomblob(16),id FROM agent_run_attempts WHERE agent_run_id=?")
        .bind(target.agent_run_id).execute(&remote.pool).await.unwrap();
    let session = Session::find_by_id(&remote.pool, target.session_id)
        .await
        .unwrap()
        .unwrap();
    let port = QuestionDeliveryPort {
        calls: Default::default(),
        runs: Default::default(),
    };
    let pool = &remote.pool;
    let deliver = |run, identity: agent_runs::AgentRunControlIdentity, command| {
        let pool = pool.clone();
        let port = port.clone();
        async move {
            AgentRunCommandService::new(&pool, &port)
                .dispatch(AgentRunPortCommandEnvelope {
                    schema_version: AGENT_RUN_COMMAND_SCHEMA_VERSION,
                    command_id: identity.command_id,
                    idempotency_key: identity.idempotency_key,
                    agent_run_id: run,
                    correlation_id: identity.correlation_id,
                    created_at: identity.created_at,
                    command,
                })
                .await
                .map_err(|e| ApiError::BadRequest(e.to_string()))?;
            Ok(json!({"accepted":true,"agent_run_id":run}))
        }
    };
    let request = |answer: &str, retry| service::AnswerAgentQuestion {
        request_id: Uuid::new_v4(),
        question_id: question.clone(),
        answer: answer.into(),
        retry_unconfirmed: retry,
    };
    assert!(
        service::answer_with_dispatch(
            &remote.pool,
            &fixture.queue,
            session.clone(),
            request("Blue", false),
            "fixture",
            &deliver
        )
        .await
        .is_err()
    );
    let original: Uuid =
        sqlx::query_scalar("SELECT request_id FROM agent_question_answers WHERE question_id=?")
            .bind(&question)
            .fetch_one(&remote.pool)
            .await
            .unwrap();
    sqlx::query("UPDATE agent_run_commands SET delivery_status='delivering' WHERE command_id=?")
        .bind(original)
        .execute(&remote.pool)
        .await
        .unwrap();
    let report = AgentRunCommandService::new(&remote.pool, &port)
        .reconcile_startup()
        .await
        .unwrap();
    assert_eq!(report.delivered, 0);
    assert_eq!(report.recovered_inflight, 1);
    assert_eq!(port.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    // A crash before the first claim can also leave a question pending.
    sqlx::query("UPDATE agent_run_commands SET delivery_status='pending' WHERE command_id=?")
        .bind(original)
        .execute(&remote.pool)
        .await
        .unwrap();
    let pending_report = AgentRunCommandService::new(&remote.pool, &port)
        .reconcile_startup()
        .await
        .unwrap();
    assert_eq!(pending_report.delivered, 0);
    assert_eq!(port.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    let other = Uuid::new_v4();
    db::models::agent_runtime::AgentRunCommandRecord::enqueue(
        &remote.pool,
        &AgentRunPortCommandEnvelope {
            schema_version: AGENT_RUN_COMMAND_SCHEMA_VERSION,
            command_id: other,
            idempotency_key: format!("approval:{other}"),
            agent_run_id: target.agent_run_id,
            correlation_id: other,
            created_at: chrono::Utc::now(),
            command: AgentRunPortCommand::ResolveApproval {
                approval_id: "fixture".into(),
                approved: false,
                reason: None,
            },
        },
    )
    .await
    .unwrap();
    let queued = db::models::agent_runtime::AgentRunCommandRecord::startup_deliveries(&remote.pool)
        .await
        .unwrap();
    assert!(queued.iter().any(|(id, _)| *id == other));
    assert!(!queued.iter().any(|(id, _)| *id == original));
    assert!(
        service::answer_with_dispatch(
            &remote.pool,
            &fixture.queue,
            session.clone(),
            request("Blue", false),
            "fixture",
            &deliver
        )
        .await
        .is_err()
    );
    assert!(
        service::answer_with_dispatch(
            &remote.pool,
            &fixture.queue,
            session.clone(),
            request("Green", true),
            "fixture",
            &deliver
        )
        .await
        .is_err()
    );
    sqlx::query("UPDATE agent_run_attempts SET status='succeeded' WHERE agent_run_id=?")
        .bind(target.agent_run_id)
        .execute(&remote.pool)
        .await
        .unwrap();
    assert!(
        service::answer_with_dispatch(
            &remote.pool,
            &fixture.queue,
            session.clone(),
            request("Blue", true),
            "fixture",
            &deliver
        )
        .await
        .is_err()
    );
    sqlx::query("UPDATE agent_run_attempts SET status='running' WHERE agent_run_id=?")
        .bind(target.agent_run_id)
        .execute(&remote.pool)
        .await
        .unwrap();
    let retry_request = request("Blue", true);
    let retry_id = retry_request.request_id;
    service::answer_with_dispatch(
        &remote.pool,
        &fixture.queue,
        session.clone(),
        retry_request,
        "fixture",
        &deliver,
    )
    .await
    .unwrap();
    let preserved: Uuid =
        sqlx::query_scalar("SELECT request_id FROM agent_question_answers WHERE question_id=?")
            .bind(&question)
            .fetch_one(&remote.pool)
            .await
            .unwrap();
    assert_eq!(preserved, original);
    assert_eq!(
        runtime_write::accepted_question_command(&remote.pool, &target, &question)
            .await
            .unwrap(),
        retry_id
    );
    assert_eq!(
        *port.runs.lock().await,
        vec![target.agent_run_id, target.agent_run_id]
    );
    assert!(
        service::answer_with_dispatch(
            &remote.pool,
            &fixture.queue,
            session,
            request("Blue", true),
            "fixture",
            &deliver
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn stranded_delivering_question_can_only_be_retried_explicitly() {
    use executors::runtime::{AGENT_RUN_COMMAND_SCHEMA_VERSION, AgentRunPortCommandEnvelope};
    use services::services::agent_runtime::AgentRunCommandService;
    let (remote, fixture, _, target, _) = fixture().await;
    let question = emit_questions(&remote.pool, &target).await;
    let session = Session::find_by_id(&remote.pool, target.session_id)
        .await
        .unwrap()
        .unwrap();
    let port = QuestionDeliveryPort {
        calls: Default::default(),
        runs: Default::default(),
    };
    let pool = &remote.pool;
    let deliver = |run, identity: agent_runs::AgentRunControlIdentity, command| {
        let pool = pool.clone();
        let port = port.clone();
        async move {
            AgentRunCommandService::new(&pool, &port)
                .dispatch(AgentRunPortCommandEnvelope {
                    schema_version: AGENT_RUN_COMMAND_SCHEMA_VERSION,
                    command_id: identity.command_id,
                    idempotency_key: identity.idempotency_key,
                    agent_run_id: run,
                    correlation_id: identity.correlation_id,
                    created_at: identity.created_at,
                    command,
                })
                .await
                .map_err(|e| ApiError::BadRequest(e.to_string()))?;
            Ok(json!({"accepted":true}))
        }
    };
    let initial = service::AnswerAgentQuestion {
        request_id: Uuid::new_v4(),
        question_id: question.clone(),
        answer: "Blue\0test".into(),
        retry_unconfirmed: false,
    };
    let first = initial.request_id;
    assert!(
        service::answer_with_dispatch(
            pool,
            &fixture.queue,
            session.clone(),
            initial,
            "fixture",
            &deliver
        )
        .await
        .is_err()
    );
    sqlx::query("UPDATE agent_run_commands SET delivery_status='delivering' WHERE command_id=?")
        .bind(first)
        .execute(pool)
        .await
        .unwrap();
    let retry = service::AnswerAgentQuestion {
        request_id: Uuid::new_v4(),
        question_id: question,
        answer: "Blue\0test".into(),
        retry_unconfirmed: true,
    };
    service::answer_with_dispatch(pool, &fixture.queue, session, retry, "fixture", &deliver)
        .await
        .unwrap();
    assert_eq!(port.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[tokio::test]
async fn runtime_changes_pin_parent_ids_current_run_and_lifecycle() {
    let (remote, dispatch, principal, target, _) = fixture().await;
    let mut args = input(&target);
    args["prompt"] = json!("Make the agreed adjustment");
    let mut ro = principal.clone();
    ro.scopes.remove("lvk:write");
    assert!(
        runtime_write::call(&remote, &ro, "steer_run", args.clone())
            .await
            .is_err()
    );
    let (a, b) = tokio::join!(
        runtime_write::call(&remote, &principal, "steer_run", args.clone()),
        runtime_write::call(&remote, &principal, "steer_run", args.clone())
    );
    assert_eq!(a.unwrap()["operation_id"], b.unwrap()["operation_id"]);
    assert_eq!(
        settle(&remote, &principal, &target, &args).await["status"],
        "succeeded"
    );
    assert_eq!(dispatch.calls.lock().await.len(), 1);
    let mut stale = args.clone();
    stale["request_id"] = json!(Uuid::new_v4());
    runtime_write::call(&remote, &principal, "continue_session", stale.clone())
        .await
        .unwrap();
    assert_eq!(
        settle(&remote, &principal, &target, &stale).await["status"],
        "failed"
    );
    sqlx::query("UPDATE agent_runs SET status='succeeded' WHERE id=?")
        .bind(target.agent_run_id)
        .execute(&remote.pool)
        .await
        .unwrap();
    stale["request_id"] = json!(Uuid::new_v4());
    runtime_write::call(&remote, &principal, "continue_session", stale.clone())
        .await
        .unwrap();
    assert_eq!(
        settle(&remote, &principal, &target, &stale).await["status"],
        "succeeded"
    );
    // A direct new UI run invalidates the previous selected run.
    insert_run(
        &remote.pool,
        target.session_id,
        target.workspace_id,
        Uuid::new_v4(),
    )
    .await;
    stale["request_id"] = json!(Uuid::new_v4());
    runtime_write::call(&remote, &principal, "continue_session", stale.clone())
        .await
        .unwrap();
    assert_eq!(
        settle(&remote, &principal, &target, &stale).await["status"],
        "failed"
    );
    assert_eq!(dispatch.calls.lock().await.len(), 2);
    stale["request_id"] = json!(Uuid::new_v4());
    stale["session_id"] = json!(Uuid::new_v4());
    runtime_write::call(&remote, &principal, "steer_run", stale.clone())
        .await
        .unwrap();
    assert_eq!(
        settle(&remote, &principal, &target, &stale).await["status"],
        "failed"
    );
    stale["project_id"] = json!(Uuid::from_u128(2));
    assert!(
        runtime_write::call(&remote, &principal, "steer_run", stale)
            .await
            .is_err()
    );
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
async fn unrelated_steer_uuid_collision_releases_question_for_a_fresh_request() {
    let (remote, dispatch, _, target, _) = fixture().await;
    let question = emit_questions(&remote.pool, &target).await;
    let used = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO agent_run_commands(command_id,agent_run_id,idempotency_key,
         command_schema_version,command_envelope,delivery_status) VALUES(?,?,?,1,?,'delivered')",
    )
    .bind(used)
    .bind(target.agent_run_id)
    .bind(format!("ordinary:{used}"))
    .bind(
        json!({"command_id":used,"command":{"type":"steer","data":{"content":"unrelated"}}})
            .to_string(),
    )
    .execute(&remote.pool)
    .await
    .unwrap();
    let answer = |id| {
        dispatch.answer_impl(
            target.clone(),
            id,
            question.clone(),
            "Blue".into(),
            Kind::AsyncSpecification,
            "local-user".into(),
            None,
        )
    };
    assert!(matches!(answer(used).await, Err(ApiError::Database(error))
        if error.as_database_error().is_some_and(|e| e.is_unique_violation())));
    let reserved: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent_question_answers WHERE question_id=?)",
    )
    .bind(&question)
    .fetch_one(&remote.pool)
    .await
    .unwrap();
    assert!(!reserved);
    let fresh = Uuid::new_v4();
    answer(fresh).await.unwrap();
    assert_eq!(
        runtime_write::accepted_question_command(&remote.pool, &target, &question)
            .await
            .unwrap(),
        fresh
    );
    assert_eq!(dispatch.calls.lock().await.len(), 1);
}

#[tokio::test]
async fn question_answers_share_real_reservations_and_reject_direct_duplicates() {
    let (remote, dispatch, principal, target, _) = fixture().await;
    let question = emit_questions(&remote.pool, &target).await;
    let mut read = input(&target);
    read.as_object_mut().unwrap().remove("request_id");
    read["question_id"] = json!(question);
    read["kind"] = json!("async_specification");
    let detail = questions::call(&remote, "get_question", read.clone())
        .await
        .unwrap();
    let mut args = read.clone();
    args["request_id"] = json!(Uuid::new_v4());
    args["expected_revision"] = detail["revision"].clone();
    args["answer"] = json!("Blue");
    // Race a direct UI answer against the remote operation. Both reach the real
    // answer service; only its final delivery boundary is replaced here.
    let (remote_result, direct_result) = tokio::join!(
        runtime_write::call(&remote, &principal, "answer_question", args.clone()),
        dispatch.answer_impl(
            target.clone(),
            Uuid::new_v4(),
            question.clone(),
            "Blue".into(),
            Kind::AsyncSpecification,
            "local-user".into(),
            None,
        )
    );
    remote_result.unwrap();
    direct_result.unwrap();
    let receipt = settle(&remote, &principal, &target, &args).await;
    assert!(matches!(
        receipt["status"].as_str(),
        Some("succeeded" | "failed")
    ));
    assert_eq!(dispatch.calls.lock().await.len(), 1);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_question_answers")
        .fetch_one(&remote.pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    assert!(
        dispatch
            .answer_impl(
                target.clone(),
                Uuid::new_v4(),
                question,
                "Green".into(),
                Kind::AsyncSpecification,
                "local-user".into(),
                None,
            )
            .await
            .is_err()
    );
    args["request_id"] = json!(Uuid::new_v4());
    runtime_write::call(&remote, &principal, "answer_question", args.clone())
        .await
        .unwrap();
    assert_eq!(
        settle(&remote, &principal, &target, &args).await["status"],
        "failed"
    );
    // Both entry points use the canonical blocking-input guard. A different
    // operation key cannot answer an already delivered input a second time.
    read["question_id"] = json!("blocking");
    read["kind"] = json!("blocking_specification");
    let detail = questions::call(&remote, "get_question", read.clone())
        .await
        .unwrap();
    assert!(
        agent_runs::validate_pending_input(
            &remote.pool,
            target.workspace_id,
            target.agent_run_id,
            Uuid::new_v4(),
            "blocking",
            Some(Uuid::new_v4())
        )
        .await
        .is_err()
    );
    let mut blocking = read;
    blocking["request_id"] = json!(Uuid::new_v4());
    blocking["expected_revision"] = detail["revision"].clone();
    blocking["answer"] = json!("A");
    runtime_write::call(&remote, &principal, "answer_question", blocking.clone())
        .await
        .unwrap();
    assert_eq!(
        settle(&remote, &principal, &target, &blocking).await["status"],
        "succeeded"
    );
    assert!(
        dispatch
            .answer_impl(
                target.clone(),
                Uuid::new_v4(),
                "blocking".into(),
                "B".into(),
                Kind::BlockingSpecification,
                "local-user".into(),
                None,
            )
            .await
            .is_err()
    );
    assert_eq!(dispatch.calls.lock().await.len(), 2);
    blocking["request_id"] = json!(Uuid::new_v4());
    blocking["kind"] = json!("approval");
    assert!(
        runtime_write::call(&remote, &principal, "answer_question", blocking)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn directly_answered_plan_question_disappears_from_mcp_without_a_new_run() {
    let (remote, dispatch, principal, target, _) = fixture().await;
    emit_questions(&remote.pool, &target).await;
    sqlx::query("UPDATE agent_runs SET execution_mode='plan',status='awaiting_input' WHERE id=?")
        .bind(target.agent_run_id)
        .execute(&remote.pool)
        .await
        .unwrap();
    let read = json!({"project_id":target.project_id,"workspace_id":target.workspace_id,
        "session_id":target.session_id,"agent_run_id":target.agent_run_id,
        "question_id":"blocking","kind":"blocking_specification"});
    let detail = questions::call(&remote, "get_question", read.clone())
        .await
        .unwrap();

    dispatch
        .answer_impl(
            target.clone(),
            Uuid::new_v4(),
            "blocking".into(),
            "A".into(),
            Kind::BlockingSpecification,
            "local-user".into(),
            None,
        )
        .await
        .unwrap();
    assert!(
        questions::call(&remote, "get_question", read.clone())
            .await
            .is_err()
    );
    let pending = questions::call(
        &remote,
        "list_questions",
        json!({"project_id":target.project_id,
        "workspace_id":target.workspace_id,"session_id":target.session_id}),
    )
    .await
    .unwrap();
    assert!(
        pending["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|q| q["question_id"] != "blocking")
    );
    let mut stale = read;
    stale["request_id"] = json!(Uuid::new_v4());
    stale["expected_revision"] = detail["revision"].clone();
    stale["answer"] = json!("B");
    if runtime_write::call(&remote, &principal, "answer_question", stale.clone())
        .await
        .is_ok()
    {
        assert_eq!(
            settle(&remote, &principal, &target, &stale).await["status"],
            "failed"
        );
    }
    assert_eq!(dispatch.calls.lock().await.len(), 1);
    let modes: Vec<String> =
        sqlx::query_scalar("SELECT execution_mode FROM agent_runs WHERE session_id=?")
            .bind(target.session_id)
            .fetch_all(&remote.pool)
            .await
            .unwrap();
    assert_eq!(modes, ["plan"]);
}

#[tokio::test]
async fn native_question_content_is_checked_before_ui_or_mcp_reservation() {
    let (remote, dispatch, principal, target, _) = fixture().await;
    emit_questions(&remote.pool, &target).await;
    let metadata = json!({"id":73,"method":"item/tool/requestUserInput","params":{
        "threadId":"root","turnId":"turn","itemId":"native-item","isBlocking":true,
        "questions":[{"id":"q1","header":"One","question":"Same?","options":null},
                     {"id":"q2","header":"Two","question":"Same?","options":null}]}});
    sqlx::query("UPDATE agent_events SET event_envelope=json_set(event_envelope,'$.payload.data.provider_metadata',json(?)) WHERE json_extract(event_envelope,'$.payload.type')='input_requested'")
        .bind(metadata.to_string()).execute(&remote.pool).await.unwrap();
    let mut read = input(&target);
    read.as_object_mut().unwrap().remove("request_id");
    read["question_id"] = json!("blocking");
    read["kind"] = json!("blocking_specification");
    let detail = questions::call(&remote, "get_question", read.clone())
        .await
        .unwrap();
    assert!(detail.to_string().contains("native-item"));
    assert!(
        dispatch
            .answer_impl(
                target.clone(),
                Uuid::new_v4(),
                "blocking".into(),
                "incomplete".into(),
                Kind::BlockingSpecification,
                "local-user".into(),
                None
            )
            .await
            .is_err()
    );
    assert!(dispatch.calls.lock().await.is_empty());
    let mut args = read;
    args["request_id"] = json!(Uuid::new_v4());
    args["expected_revision"] = detail["revision"].clone();
    args["answer"] = json!(
        json!({"answers":[{"question":"q1","answer":["A"]},{"question":"q2","answer":["B"]}]})
            .to_string()
    );
    runtime_write::call(&remote, &principal, "answer_question", args.clone())
        .await
        .unwrap();
    assert_eq!(
        settle(&remote, &principal, &target, &args).await["status"],
        "succeeded"
    );
    assert_eq!(dispatch.calls.lock().await.len(), 1);
    // Same receipt retries reuse its result; another request cannot answer it.
    runtime_write::call(&remote, &principal, "answer_question", args.clone())
        .await
        .unwrap();
    assert_eq!(dispatch.calls.lock().await.len(), 1);
    args["request_id"] = json!(Uuid::new_v4());
    runtime_write::call(&remote, &principal, "answer_question", args.clone())
        .await
        .unwrap();
    assert_eq!(
        settle(&remote, &principal, &target, &args).await["status"],
        "failed"
    );
}

#[tokio::test]
async fn delivered_command_with_lost_domain_response_is_uncertain_and_never_replayed() {
    let (remote, dispatch, principal, target, _) = fixture().await;
    dispatch
        .fail_after_delivery
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let mut args = input(&target);
    args["prompt"] = json!("Agreed adjustment");
    runtime_write::call(&remote, &principal, "steer_run", args.clone())
        .await
        .unwrap();
    let receipt = settle(&remote, &principal, &target, &args).await;
    assert_eq!(receipt["status"], "uncertain");
    assert!(!receipt.to_string().contains("private diagnostic"));
    let replay = runtime_write::call(&remote, &principal, "steer_run", args)
        .await
        .unwrap();
    assert_eq!(replay["operation_id"], receipt["operation_id"]);
    assert_eq!(replay["status"], "uncertain");
    assert_eq!(dispatch.calls.lock().await.len(), 1);
    let commands=super::activity::call(&remote,"list_run_commands",json!({"project_id":target.project_id,"workspace_id":target.workspace_id,"agent_run_id":target.agent_run_id})).await.unwrap();
    assert_eq!(commands["items"][0]["delivery_status"], "delivered");
}

#[tokio::test]
async fn reopened_database_preserves_work_questions_and_uncertain_operation_identity() {
    let directory = tempfile::tempdir().unwrap();
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(directory.path().join("restart.sqlite"))
        .create_if_missing(true);
    let pool = SqlitePool::connect_with(options.clone()).await.unwrap();
    let (remote, dispatch, principal, target, issue) = fixture_with_pool(pool).await;
    let question = emit_questions(&remote.pool, &target).await;
    let request = Uuid::new_v4();
    let store = remote.operations();
    let (receipt, acquired) = store
        .admit(
            &remote.principal_key(&principal),
            request,
            target.project_id,
            "steer_run",
            &json!({"prompt":"accepted before interruption"}),
            &json!({"workspace_id":target.workspace_id,"agent_run_id":target.agent_run_id}),
        )
        .await
        .unwrap();
    assert!(acquired);
    assert!(store.start(receipt.id).await.unwrap());
    let config = remote.config.clone();
    let old_process = remote.process_instance;
    drop(store);
    drop(dispatch);
    remote.pool.close().await;
    drop(remote);

    // New adapter generation and a newly opened file-backed DB, with no runtime
    // dispatcher installed: these reads cannot resume or create model work.
    let restarted = Remote {
        environment: None,
        pool: SqlitePool::connect_with(options).await.unwrap(),
        process_instance: Uuid::new_v4(),
        config,
        runtime: None,
        launch: None,
    };
    assert_ne!(restarted.process_instance, old_process);
    let work = super::read::call(
        &restarted,
        "list_workspaces",
        json!({"project_id":target.project_id,"issue_id":issue}),
    )
    .await
    .unwrap();
    assert_eq!(work["items"].as_array().unwrap().len(), 1);
    assert_eq!(work["items"][0]["id"], json!(target.workspace_id));
    let runs = super::runtime_read::call(
        &restarted,
        "list_runs",
        json!({"project_id":target.project_id,"workspace_id":target.workspace_id}),
    )
    .await
    .unwrap();
    assert_eq!(runs["items"][0]["id"], json!(target.agent_run_id));
    assert_eq!(runs["items"][0]["status"], "running");
    let questions = questions::call(&restarted, "list_questions",
        json!({"project_id":target.project_id,"workspace_id":target.workspace_id,"session_id":target.session_id})).await.unwrap();
    assert!(
        questions["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["question_id"] == question
                && item["run_id"] == json!(target.agent_run_id))
    );
    let operation = super::issue_write::call(
        &restarted,
        &principal,
        "get_operation",
        json!({"project_id":target.project_id,"request_id":request}),
    )
    .await
    .unwrap();
    assert_eq!(operation["status"], "uncertain");
    assert_eq!(operation["operation_id"], json!(receipt.id));
    assert_eq!(
        operation["targets"]["workspace_id"],
        json!(target.workspace_id)
    );
    for (table, expected) in [
        ("agent_runs", 1),
        ("remote_mcp_operations", 1),
        ("agent_run_commands", 0),
    ] {
        let count: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
                .fetch_one(&restarted.pool)
                .await
                .unwrap();
        assert_eq!(count, expected, "{table}");
    }
    restarted.pool.close().await;
}

#[tokio::test]
async fn continuation_overrides_are_bound_to_receipt_and_never_steered() {
    let (remote, dispatch, principal, target, _) = fixture().await;
    let mut args = input(&target);
    args["prompt"] = json!("Continue the agreed work");
    args["overrides"] = json!({"execution_mode":"review", "model_id":"candidate"});
    assert!(
        runtime_write::call(&remote, &principal, "steer_run", args.clone())
            .await
            .is_err()
    );
    assert!(dispatch.calls.lock().await.is_empty());
    sqlx::query("UPDATE agent_runs SET status='succeeded' WHERE id=?")
        .bind(target.agent_run_id)
        .execute(&remote.pool)
        .await
        .unwrap();
    let accepted = runtime_write::call(&remote, &principal, "continue_session", args.clone())
        .await
        .unwrap();
    assert_eq!(accepted["status"], "succeeded");
    assert_eq!(accepted["result"]["execution_accepted"], true);
    assert!(accepted["result"]["run_id"].is_string());
    assert_eq!(
        settle(&remote, &principal, &target, &args).await["status"],
        "succeeded"
    );
    let replay = runtime_write::call(&remote, &principal, "continue_session", args.clone())
        .await
        .unwrap();
    assert_eq!(accepted["operation_id"], replay["operation_id"]);
    for changed in [
        json!({"execution_mode":"review"}),
        json!({"execution_mode":"review","model_id":null}),
    ] {
        args["overrides"] = changed;
        assert!(
            runtime_write::call(&remote, &principal, "continue_session", args.clone())
                .await
                .is_err()
        );
    }
    args["overrides"] = json!({"execution_mode":null});
    assert!(
        runtime_write::call(&remote, &principal, "continue_session", args.clone())
            .await
            .is_err()
    );
    assert_eq!(dispatch.calls.lock().await.len(), 1);
    args["request_id"] = json!(Uuid::new_v4());
    runtime_write::call(&remote, &principal, "continue_session", args.clone())
        .await
        .unwrap();
    assert_eq!(
        settle(&remote, &principal, &target, &args).await["status"],
        "succeeded"
    );
    assert_eq!(dispatch.calls.lock().await.len(), 2);
    for overrides in [json!(null), json!({"reasoning_id":{"action":"reset"}})] {
        args["request_id"] = json!(Uuid::new_v4());
        args["overrides"] = overrides;
        assert!(
            runtime_write::call(&remote, &principal, "continue_session", args.clone())
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn native_adopted_execution_settings_explain_fixed_identity_without_discovery() {
    let (remote, _dispatch, _principal, target, _) = fixture().await;
    sqlx::query("UPDATE workspaces SET container_ref='/fixture' WHERE id=?")
        .bind(target.workspace_id)
        .execute(&remote.pool)
        .await
        .unwrap();
    let config = executors::profile::ExecutorConfig {
        // Deliberately missing profile: adopted settings must not attempt discovery.
        variant: Some("ABSENT_PROFILE".into()),
        reasoning_id: Some("high".into()),
        ..executors::profile::ExecutorConfig::new(executors::executors::BaseCodingAgent::Codex)
    };
    let reference = executors::runtime::ProviderSessionReference {
        schema_version: executors::runtime::PROVIDER_SESSION_REFERENCE_SCHEMA_VERSION,
        provider_id: "codex".into(),
        runtime_profile_id: "CODEX:ABSENT_PROFILE".into(),
        provider_session_id: "native-adopted-fixture".into(),
        observed_at: chrono::Utc::now(),
        metadata: Some(
            json!({"source":"native_adopted","profile_context":{"executor_config":config}}),
        ),
    };
    sqlx::query("INSERT INTO agent_provider_sessions(id,session_id,schema_version,provider_id,runtime_profile_id,provider_session_id,session_reference,observed_at) VALUES(?,?,1,'codex','CODEX:ABSENT_PROFILE','native-adopted-fixture',?,?)")
        .bind(Uuid::new_v4()).bind(target.session_id)
        .bind(sqlx::types::Json(reference)).bind(chrono::Utc::now())
        .execute(&remote.pool).await.unwrap();
    let mut args =
        json!({"scope":"session","session_id":target.session_id,"include_capabilities":true});
    assert!(
        crate::routes::sessions::ModelContinuation::check(
            &remote.pool,
            target.session_id,
            &config,
            std::path::Path::new("/fixture")
        )
        .await
        .is_err()
    );
    let actual = super::runtime_read::call(&remote, "get_settings", args.clone())
        .await
        .unwrap();
    args["session_id"] = json!(Uuid::new_v4());
    assert!(
        super::runtime_read::call(&remote, "get_settings", args)
            .await
            .is_err()
    );
    assert!(actual["capabilities"].is_null());
    assert_eq!(actual["native_adopted"], true);
    assert_eq!(actual["settings_change_allowed"], false);
    assert_eq!(actual["native_session_id"], "native-adopted-fixture");
    assert!(
        actual["settings_change_reason"]
            .as_str()
            .unwrap()
            .contains("new Session")
    );
    assert_eq!(actual["executor_config"], json!(config));
    assert_eq!(actual["provider_settings_verified"], false);
}
