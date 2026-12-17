use std::sync::Arc;

use async_trait::async_trait;
use db::models::{
    agent_runtime::CommandTarget,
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
        event: CommandTarget,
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
                        retry_of: event.retry_of,
                    },
                    &actor,
                    |run, identity, command, admission| async move {
                        assert_eq!(run, target.agent_run_id);
                        let port = QuestionDeliveryPort {
                            pool: owner.pool.clone(),
                            calls: Default::default(),
                            runs: Default::default(),
                        };
                        port.calls.store(1, std::sync::atomic::Ordering::SeqCst);
                        services::services::agent_runtime::AgentRunCommandService::new(
                            &owner.pool,
                            &port,
                        )
                        .dispatch_targeted(answer_command(run, identity, command), admission)
                        .await
                        .map_err(agent_runs::command_api_error)?;
                        owner
                            .calls
                            .lock()
                            .await
                            .push(json!({"run":run,"command":operation}));
                        Ok(json!({"accepted":true,"agent_run_id":run}))
                    },
                )
                .await
            }
            Kind::BlockingSpecification => {
                let _guard = self.queue.lock_session(target.session_id).await;
                agent_runs::validate_response(
                    &self.pool,
                    target.workspace_id,
                    target.agent_run_id,
                    &AgentRunPortCommand::SubmitInput {
                        input_id: question.clone(),
                        content: answer.clone(),
                    },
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
        event: CommandTarget,
    ) -> Result<Value, ApiError> {
        let _guard = self.queue.lock_session(target.session_id).await;
        agent_runs::validate_response(
            &self.pool,
            target.workspace_id,
            target.agent_run_id,
            &AgentRunPortCommand::ResolveApproval {
                approval_id: approval.clone(),
                approved,
                reason: reason.clone(),
            },
            event,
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
        event: CommandTarget,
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
        hosts: None,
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

async fn blocking_target(pool: &SqlitePool, target: &Target) -> CommandTarget {
    let event:String=sqlx::query_scalar("SELECT json_extract(event_envelope,'$.event_id') FROM agent_events WHERE agent_run_id=? AND json_extract(event_envelope,'$.payload.type')='input_requested'").bind(target.agent_run_id).fetch_one(pool).await.unwrap();
    CommandTarget {
        event: Some(event.parse().unwrap()),
        ..Default::default()
    }
}

pub(super) async fn emit_questions(pool: &SqlitePool, target: &Target) -> String {
    let (turn, attempt) = insert_question_attempt(pool, target).await;
    let state = json!({
        "state_schema_version":executors::runtime::RUN_STATE_SCHEMA_VERSION,
        "reducer_version":executors::runtime::RUN_STATE_REDUCER_VERSION,
        "agent_run_id":target.agent_run_id, "session_id":target.session_id, "turn_id":turn,
        "status":"running", "projection_status":"current", "last_run_attempt_id":attempt,
        "last_run_attempt_number":1, "last_event_sequence":3, "unknown_event_count":0, "updated_at":chrono::Utc::now()
    });
    sqlx::query("INSERT INTO agent_run_state(agent_run_id,state_schema_version,reducer_version,last_run_attempt_number,last_event_sequence,state_json) VALUES(?,1,1,1,3,?)").bind(target.agent_run_id).bind(state.to_string()).execute(pool).await.unwrap();
    let payloads = [
        json!({"type":"provider_extension","data":{"provider_namespace":"codex","provider_event":"async_questions","payload":{"schema_version":1,"message_id":"msg","questions":[{"title":"Choose a colour","options":["Blue","Green"]}]}}}),
        json!({"type":"input_requested","data":{"input_id":"blocking","prompt":"Choose A or B"}}),
        json!({"type":"approval_requested","data":{"approval_id":"approval","action":"execute"}}),
    ];
    for (n, payload) in payloads.into_iter().enumerate() {
        let event_id = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_events(event_id,session_id,agent_run_id,turn_id,run_attempt_id,run_attempt_number,sequence,correlation_id,schema_version,payload_version,event_envelope) VALUES(?,?,?,?,?,1,?,?,1,1,?)")
            .bind(event_id).bind(target.session_id).bind(target.agent_run_id).bind(turn).bind(attempt).bind(n as i64+1).bind(Uuid::new_v4()).bind(json!({"agent_run_id":target.agent_run_id,"session_id":target.session_id,"run_attempt_id":attempt,"event_id":event_id,"payload":payload}).to_string()).execute(pool).await.unwrap();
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

async fn commit_fixture_answer(
    pool: &SqlitePool,
    command: &executors::runtime::AgentRunPortCommandEnvelope,
    attempt: Uuid,
) {
    use db::models::agent_runtime::AgentRunCommandRecord;
    if AgentRunCommandRecord::is_async_answer(pool, command.command_id)
        .await
        .unwrap()
    {
        AgentRunCommandRecord::record_response_message(pool, command, attempt)
            .await
            .unwrap()
            .publish(pool);
    }
}

#[derive(Clone)]
struct QuestionDeliveryPort {
    pool: SqlitePool,
    calls: Arc<std::sync::atomic::AtomicUsize>,
    runs: Arc<tokio::sync::Mutex<Vec<Uuid>>>,
}

#[derive(Clone)]
struct CodexFixturePort {
    pool: SqlitePool,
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
        attempt: Uuid,
    ) -> Result<(), executors::runtime::AgentRunPortError> {
        assert_eq!(command.agent_run_id, self.run);
        let AgentRunPortCommand::Steer { content } = &command.command else {
            panic!("expected question steer")
        };
        self.client
            .send_direct_control(
                executors::executors::provider_adapter::DirectControl::Steer {
                    text: content.clone(),
                },
            )
            .await
            .map_err(|e| executors::runtime::AgentRunPortError::Rejected(e.to_string()))?;
        commit_fixture_answer(&self.pool, &command, attempt).await;
        Ok(())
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
                assert_eq!(text, "Question: Choose a colour\nAnswer: Blue");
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
            pool: remote.pool.clone(),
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
                retry_of: None,
            },
            "fixture",
            |run, identity, command, target| async move {
                AgentRunCommandService::new(&dispatch_pool, &port_ref)
                    .dispatch_targeted(answer_command(run, identity, command), target)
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

fn answer_command(
    run: Uuid,
    identity: agent_runs::AgentRunControlIdentity,
    command: AgentRunPortCommand,
) -> executors::runtime::AgentRunPortCommandEnvelope {
    executors::runtime::AgentRunPortCommandEnvelope {
        schema_version: executors::runtime::AGENT_RUN_COMMAND_SCHEMA_VERSION,
        command_id: identity.command_id,
        idempotency_key: identity.idempotency_key,
        agent_run_id: run,
        correlation_id: identity.correlation_id,
        created_at: identity.created_at,
        command,
    }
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
        attempt: Uuid,
    ) -> Result<(), executors::runtime::AgentRunPortError> {
        self.runs.lock().await.push(command.agent_run_id);
        if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            Err(executors::runtime::AgentRunPortError::Rejected(
                "delivery unknown".into(),
            ))
        } else {
            commit_fixture_answer(&self.pool, &command, attempt).await;
            Ok(())
        }
    }
}

#[tokio::test]
async fn unconfirmed_question_retry_requires_explicit_same_answer_and_active_attempt() {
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
        pool: remote.pool.clone(),
        calls: Default::default(),
        runs: Default::default(),
    };
    let pool = &remote.pool;
    let deliver = |run, identity, command, target| {
        let pool = pool.clone();
        let port = port.clone();
        async move {
            AgentRunCommandService::new(&pool, &port)
                .dispatch_targeted(answer_command(run, identity, command), target)
                .await
                .map_err(|e| ApiError::BadRequest(e.to_string()))?;
            Ok(json!({"accepted":true,"agent_run_id":run}))
        }
    };
    let request = |answer: &str, retry| service::AnswerAgentQuestion {
        request_id: Uuid::new_v4(),
        question_id: question.clone(),
        answer: answer.into(),
        retry_of: retry,
    };
    assert!(
        service::answer_with_dispatch(
            &remote.pool,
            &fixture.queue,
            session.clone(),
            request("Blue", None),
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
    use db::models::agent_runtime::AgentRunCommandRecord;
    assert_eq!(
        AgentRunCommandRecord::close_interrupted(pool)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        AgentRunCommandRecord::close_interrupted(pool)
            .await
            .unwrap(),
        0
    );
    assert_eq!(port.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(
        service::answer_with_dispatch(
            &remote.pool,
            &fixture.queue,
            session.clone(),
            request("Blue", None),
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
            request("Green", Some(original)),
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
            request("Blue", Some(original)),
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
    let retry_request = request("Blue", Some(original));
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
            request("Blue", Some(original)),
            "fixture",
            &deliver
        )
        .await
        .is_err()
    );
}

async fn submit_answer(
    fixture: &FixtureRuntime,
    session: &Session,
    port: &QuestionDeliveryPort,
    request: service::AnswerAgentQuestion,
    actor: &str,
) -> Result<Value, ApiError> {
    let pool = fixture.pool.clone();
    let port = port.clone();
    service::answer_with_dispatch(
        &fixture.pool,
        &fixture.queue,
        session.clone(),
        request,
        actor,
        move |run, identity, command, target| async move {
            services::services::agent_runtime::AgentRunCommandService::new(&pool, &port)
                .dispatch_targeted(answer_command(run, identity, command), target)
                .await
                .map_err(agent_runs::command_api_error)?;
            Ok(json!({"accepted":true}))
        },
    )
    .await
}

#[tokio::test]
async fn answer_id_reserved_by_another_session_returns_conflict() -> anyhow::Result<()> {
    let (remote, fixture, _, target, _) = fixture().await;
    let pool = &remote.pool;
    let question_id = emit_questions(pool, &target).await;
    let session = Session::find_by_id(pool, target.session_id).await?.unwrap();
    let other = Uuid::new_v4();
    let request_id = Uuid::new_v4();
    // A legacy receipt can reserve a globally unique ID without a command.
    sqlx::query("INSERT INTO sessions(id,workspace_id) VALUES(?,?)")
        .bind(other)
        .bind(target.workspace_id)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO agent_question_answers(question_id,session_id,request_id,actor,answer) VALUES('other',?,?,'old','Red')")
        .bind(other).bind(request_id).execute(pool).await?;
    let port = QuestionDeliveryPort {
        pool: remote.pool.clone(),
        calls: Default::default(),
        runs: Default::default(),
    };
    let request = service::AnswerAgentQuestion {
        request_id,
        question_id,
        answer: "Blue".into(),
        retry_of: None,
    };
    let result = submit_answer(&fixture, &session, &port, request, "first").await;
    assert!(matches!(result, Err(ApiError::Conflict(_))));
    assert!(port.runs.lock().await.is_empty());
    let owners: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT session_id,answer FROM agent_question_answers")
            .fetch_all(pool)
            .await?;
    assert_eq!(owners, vec![(other, "Red".into())]);
    Ok(())
}

#[tokio::test]
async fn competing_answer_requests_keep_one_receipt_and_one_delivery() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let url = format!("sqlite://{}/answers.sqlite?mode=rwc", dir.path().display());
    let (remote, fixture, _, target, _) = fixture_with_pool(SqlitePool::connect(&url).await?).await;
    let pool = &remote.pool;
    let question = emit_questions(pool, &target).await;
    let session = Session::find_by_id(pool, target.session_id).await?.unwrap();
    // Start with a receipt left before command registration by a legacy server.
    // The following rounds start with no receipt.
    sqlx::query("INSERT INTO agent_question_answers(question_id,session_id,request_id,actor,answer) VALUES(?,?,?,'old','abandoned')")
        .bind(&question).bind(session.id).bind(Uuid::new_v4()).execute(pool).await?;
    for (same_id, same_answer) in [(true, false), (false, true), (false, false), (true, true)] {
        let a = Uuid::new_v4();
        let b = if same_id { a } else { Uuid::new_v4() };
        let right = if same_answer { "Blue" } else { "Red" };
        let request = |id, answer: &str| service::AnswerAgentQuestion {
            request_id: id,
            question_id: question.clone(),
            answer: answer.into(),
            retry_of: None,
        };
        let port = QuestionDeliveryPort {
            pool: remote.pool.clone(),
            calls: Default::default(),
            runs: Default::default(),
        };
        port.calls.store(1, std::sync::atomic::Ordering::SeqCst);
        // Queue both callers on the same Session lock before either can admit.
        let guard = fixture.queue.lock_session(session.id).await;
        let (blue, other, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(
                biased;
                submit_answer(&fixture, &session, &port, request(a, "Blue"), "first"),
                submit_answer(&fixture, &session, &port, request(b, right), "second"),
                async { drop(guard) }
            )
        })
        .await?;
        let rows: Vec<(Uuid,String,String,String)> = sqlx::query_as(
            "SELECT a.request_id,a.answer,a.actor,json_extract(c.command_envelope,'$.command.data.content')
             FROM agent_question_answers a JOIN agent_run_commands c ON c.command_id=a.request_id
             WHERE a.result IS NOT NULL AND c.delivery_status='delivered' AND c.delivery_attempts=1")
            .fetch_all(pool).await?;
        assert_eq!(rows.len(), 1, "{blue:?}/{other:?}");
        let (winner, answer, actor, content) = &rows[0];
        assert_eq!(
            (*winner, answer.as_str(), actor.as_str()),
            (a, "Blue", "first")
        );
        assert_eq!(port.runs.lock().await.len(), 1);
        assert_eq!(
            content,
            &format!("Question: Choose a colour\nAnswer: {answer}")
        );
        for (id, text, source, outcome) in [(a, "Blue", "first", blue), (b, right, "second", other)]
        {
            let same = id == *winner && text == answer;
            if same {
                assert!(outcome.is_ok());
            } else {
                assert!(matches!(outcome, Err(ApiError::Conflict(_))));
            }
            let replay = service::answer_with_dispatch(
                pool,
                &fixture.queue,
                session.clone(),
                request(id, text),
                source,
                |_, _, _, _| async { panic!("replay must not dispatch") },
            )
            .await;
            assert_eq!(replay.is_ok(), same);
        }
        sqlx::query("DELETE FROM agent_run_commands WHERE command_id=?")
            .bind(winner)
            .execute(pool)
            .await?;
        sqlx::query("DELETE FROM agent_question_answers WHERE request_id=?")
            .bind(winner)
            .execute(pool)
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn stranded_delivering_question_can_only_be_retried_explicitly() -> anyhow::Result<()> {
    let (remote, fixture, _, target, _) = fixture().await;
    let pool = &remote.pool;
    let question = emit_questions(pool, &target).await;
    let session = Session::find_by_id(pool, target.session_id).await?.unwrap();
    let port = QuestionDeliveryPort {
        pool: remote.pool.clone(),
        calls: Default::default(),
        runs: Default::default(),
    };
    let initial = service::AnswerAgentQuestion {
        request_id: Uuid::new_v4(),
        question_id: question.clone(),
        answer: "Blue\0test".into(),
        retry_of: None,
    };
    let first = initial.request_id;
    assert!(
        submit_answer(&fixture, &session, &port, initial, "fixture")
            .await
            .is_err()
    );
    sqlx::query("UPDATE agent_run_commands SET delivery_status='delivering' WHERE command_id=?")
        .bind(first)
        .execute(pool)
        .await?;
    db::models::agent_runtime::AgentRunCommandRecord::close_interrupted(pool).await?;
    let retry = || service::AnswerAgentQuestion {
        request_id: Uuid::new_v4(),
        question_id: question.clone(),
        answer: "Blue\0test".into(),
        retry_of: Some(first),
    };
    let guard = fixture.queue.lock_session(session.id).await;
    let (left, right, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(
            biased;
            submit_answer(&fixture, &session, &port, retry(), "first"),
            submit_answer(&fixture, &session, &port, retry(), "second"),
            async { drop(guard) }
        )
    })
    .await?;
    let deliveries: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_run_commands WHERE retry_of=? AND delivery_status='delivered' AND delivery_attempts=1")
        .bind(first).fetch_one(pool).await?;
    assert_eq!(deliveries, 1, "{left:?} / {right:?}");
    assert!(left.is_ok());
    assert!(matches!(right, Err(ApiError::Conflict(_))));
    assert_eq!(port.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    Ok(())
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
            CommandTarget::default(),
        )
    };
    assert!(matches!(answer(used).await, Err(ApiError::Conflict(_))));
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
async fn mcp_async_answer_can_explicitly_replace_an_unstarted_command() {
    let (remote, runtime, principal, target, _) = fixture().await;
    let question = emit_questions(&remote.pool, &target).await;
    let old = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO agent_question_answers(question_id,session_id,request_id,actor,answer)
                 VALUES(?,?,?,'fixture','Blue')",
    )
    .bind(&question)
    .bind(target.session_id)
    .bind(old)
    .execute(&remote.pool)
    .await
    .unwrap();
    let command = json!({"command_id":old,"command":{"type":"steer","data":{
        "content":"Question: Choose a colour\nAnswer: Blue"
    }}});
    sqlx::query("INSERT INTO agent_run_commands(command_id,agent_run_id,idempotency_key,command_schema_version,command_envelope,question_id)
                 VALUES(?,?,?,1,?,?)")
        .bind(old).bind(target.agent_run_id).bind(old.to_string())
        .bind(command.to_string()).bind(&question).execute(&remote.pool).await.unwrap();
    db::models::agent_runtime::AgentRunCommandRecord::close_interrupted(&remote.pool)
        .await
        .unwrap();
    let mut args = input(&target);
    args.as_object_mut().unwrap().remove("request_id");
    args["question_id"] = json!(question);
    args["kind"] = json!("async_specification");
    let detail = questions::call(&remote, "get_question", args.clone())
        .await
        .unwrap();
    assert_eq!(detail["delivery_status"], "undelivered");
    assert_eq!(detail["retry_of"], json!(old));
    args["answer"] = json!("Blue");
    args["expected_revision"] = detail["revision"].clone();
    for explicit in [false, true] {
        args["request_id"] = json!(Uuid::new_v4());
        if explicit {
            args["retry_of"] = detail["retry_of"].clone();
        }
        for _ in 0..2 {
            runtime_write::call(&remote, &principal, "answer_question", args.clone())
                .await
                .unwrap();
            assert_eq!(
                settle(&remote, &principal, &target, &args).await["status"],
                if explicit { "succeeded" } else { "failed" }
            );
        }
    }
    assert_eq!(runtime.calls.lock().await.len(), 1);
}

#[tokio::test]
async fn ui_and_mcp_deliver_only_the_question_and_verbatim_answer() {
    for mcp in [false, true] {
        let (remote, fixture, principal, target, _) = fixture().await;
        let question = emit_questions(&remote.pool, &target).await;
        let answer = "Blue\n青\0🔵\nLVK question: quoted\nLVK question answer: quoted";
        if mcp {
            let mut args = input(&target);
            args.as_object_mut().unwrap().remove("request_id");
            args["question_id"] = json!(question);
            args["kind"] = json!("async_specification");
            let detail = questions::call(&remote, "get_question", args.clone())
                .await
                .unwrap();
            args["expected_revision"] = detail["revision"].clone();
            args["request_id"] = json!(Uuid::new_v4());
            args["answer"] = json!(answer);
            runtime_write::call(&remote, &principal, "answer_question", args.clone())
                .await
                .unwrap();
            assert_eq!(
                settle(&remote, &principal, &target, &args).await["status"],
                "succeeded"
            );
        } else {
            fixture
                .answer_impl(
                    target.clone(),
                    Uuid::new_v4(),
                    question.clone(),
                    answer.into(),
                    Kind::AsyncSpecification,
                    "local-user".into(),
                    CommandTarget::default(),
                )
                .await
                .unwrap();
        }
        let (body,message,actor):(String,String,String)=sqlx::query_as(
            "SELECT json_extract(c.command_envelope,'$.command.data.content'),json_extract(e.event_envelope,'$.payload.data.message.content'),a.actor
             FROM agent_run_commands c JOIN agent_events e ON e.event_id=c.command_id AND e.run_attempt_id=c.admitted_attempt_id
             JOIN agent_question_answers a ON a.question_id=c.question_id WHERE c.question_id=? AND c.delivery_status='delivered'")
            .bind(&question).fetch_one(&remote.pool).await.unwrap();
        assert_eq!(body, format!("Question: Choose a colour\nAnswer: {answer}"));
        assert_eq!(body, message);
        assert_eq!(
            actor,
            if mcp {
                format!("mcp:{}", remote.principal_key(&principal))
            } else {
                "local-user".to_owned()
            }
        );
        assert!(
            service::pending(&remote.pool, target.session_id)
                .await
                .unwrap()
                .is_empty()
        );
    }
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
            CommandTarget::default(),
        )
    );
    remote_result.unwrap();
    assert!(matches!(direct_result, Ok(_) | Err(ApiError::Conflict(_))));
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
                CommandTarget::default(),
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
        agent_runs::validate_response(
            &remote.pool,
            target.workspace_id,
            target.agent_run_id,
            &AgentRunPortCommand::SubmitInput {
                input_id: "blocking".into(),
                content: "A".into()
            },
            CommandTarget {
                event: Some(Uuid::new_v4()),
                ..Default::default()
            }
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
                blocking_target(&remote.pool, &target).await,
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
            blocking_target(&remote.pool, &target).await,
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
                blocking_target(&remote.pool, &target).await
            )
            .await
            .is_err()
    );
    assert!(dispatch.calls.lock().await.is_empty());
    let mut args = read;
    args["request_id"] = json!(Uuid::new_v4());
    args["expected_revision"] = detail["revision"].clone();
    args["answer"] = json!("incomplete");
    runtime_write::call(&remote, &principal, "answer_question", args.clone())
        .await
        .unwrap();
    let invalid = settle(&remote, &principal, &target, &args).await;
    assert_eq!(invalid["status"], "failed", "{invalid}");
    assert_eq!(invalid["error"]["category"], "validation");
    assert!(invalid["result"].get("command_id").is_none());
    assert!(dispatch.calls.lock().await.is_empty());
    args["request_id"] = json!(Uuid::new_v4());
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
        hosts: None,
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

fn control(
    run: Uuid,
    command: AgentRunPortCommand,
) -> executors::runtime::AgentRunPortCommandEnvelope {
    let id = Uuid::new_v4();
    executors::runtime::AgentRunPortCommandEnvelope {
        agent_run_id: run,
        command_id: id,
        correlation_id: id,
        created_at: chrono::Utc::now(),
        idempotency_key: id.to_string(),
        schema_version: 1,
        command,
    }
}

#[tokio::test]
async fn live_commands_survive_disconnected_callers() -> anyhow::Result<()> {
    held_response(true).await
}

#[tokio::test]
async fn live_commands_require_completion_write() -> anyhow::Result<()> {
    held_response(false).await
}

async fn held_response(disconnect: bool) -> anyhow::Result<()> {
    use db::models::agent_runtime::AgentRunCommandRecord;
    use services::services::agent_runtime::AgentRunCommandService;
    let (remote, _, _, target, _) = fixture().await;
    let pool = &remote.pool;
    emit_questions(pool, &target).await;
    let run = target.agent_run_id;
    let port = QuestionDeliveryPort {
        pool: remote.pool.clone(),
        calls: Default::default(),
        runs: Default::default(),
    };
    for event in service::pending_blocking(pool, target.workspace_id).await? {
        let approval = event["payload"]["type"] == "approval_requested";
        let op = if approval {
            AgentRunPortCommand::ResolveApproval {
                approval_id: "approval".into(),
                approved: true,
                reason: None,
            }
        } else {
            AgentRunPortCommand::SubmitInput {
                input_id: "blocking".into(),
                content: "A".into(),
            }
        };
        let selection = CommandTarget {
            event: serde_json::from_value(event["event_id"].clone())?,
            ..Default::default()
        };
        let command = control(run, op.clone());
        let hold = port.runs.lock().await;
        port.calls.store(1, std::sync::atomic::Ordering::SeqCst);
        let sender = {
            let pool = pool.clone();
            let port = port.clone();
            let command = command.clone();
            let selection = selection.clone();
            tokio::spawn(async move {
                AgentRunCommandService::new(&pool, &port)
                    .dispatch_targeted(command, selection.clone())
                    .await
            })
        };
        let wait = |status: &'static str| {
            let id = command.command_id;
            tokio::time::timeout(std::time::Duration::from_secs(3), async move {
                while !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM agent_run_commands WHERE command_id=? AND delivery_status=?)")
                    .bind(id).bind(status).fetch_one(pool).await.unwrap() {tokio::task::yield_now().await;}
            })
        };
        wait("delivering").await?;
        if !disconnect {
            assert!(
                AgentRunCommandRecord::mark_failed(pool, command.command_id, "interrupted").await?
            );
            drop(hold);
            assert!(sender.await?.is_err());
            continue;
        }
        sender.abort();
        assert!(sender.await.unwrap_err().is_cancelled());
        drop(hold);
        wait("delivered").await?;
        let service = AgentRunCommandService::new(pool, &port);
        service
            .dispatch_targeted(command.clone(), selection.clone())
            .await?;
        let retry = CommandTarget {
            retry_of: Some(command.command_id),
            ..selection.clone()
        };
        assert!(
            service
                .dispatch_targeted(control(run, op), retry)
                .await
                .is_err()
        );
    }
    assert_eq!(port.runs.lock().await.len(), 2);
    Ok(())
}

#[tokio::test]
async fn attempted_legacy_pending_warns_before_another_response() -> anyhow::Result<()> {
    use db::models::agent_runtime::AgentRunCommandRecord;
    let (remote, _, _, target, _) = fixture().await;
    emit_questions(&remote.pool, &target).await;
    for op in [
        AgentRunPortCommand::SubmitInput {
            input_id: "blocking".into(),
            content: "a".into(),
        },
        AgentRunPortCommand::ResolveApproval {
            approval_id: "approval".into(),
            approved: false,
            reason: None,
        },
    ] {
        let old = control(target.agent_run_id, op);
        sqlx::query("INSERT INTO agent_run_commands(command_id,agent_run_id,command_schema_version,command_envelope,idempotency_key,delivery_status,delivery_attempts,last_error)
              VALUES(?,?,1,?,?,'pending',1,'previous diagnostic')")
            .bind(old.command_id).bind(target.agent_run_id).bind(sqlx::types::Json(&old))
            .bind(old.idempotency_key).execute(&remote.pool).await?;
    }
    for n in [2, 0] {
        assert_eq!(
            AgentRunCommandRecord::close_interrupted(&remote.pool).await?,
            n
        );
    }
    let events = service::pending_blocking(&remote.pool, target.workspace_id).await?;
    assert_eq!(events.len(), 2);
    for event in events {
        assert_eq!(event["delivery_status"], "unconfirmed");
        let mut read = input(&target);
        read.as_object_mut().unwrap().remove("request_id");
        let approval = event["payload"]["type"] == "approval_requested";
        read["question_id"] = json!(if approval { "approval" } else { "blocking" });
        read["kind"] = json!(if approval {
            "approval"
        } else {
            "blocking_specification"
        });
        let detail = questions::call(&remote, "get_question", read).await?;
        assert!(
            detail["delivery_note"]
                .as_str()
                .unwrap()
                .contains("duplicate")
        );
    }
    Ok(())
}

#[tokio::test]
async fn startup_and_duplicate_requests_never_dispatch_any_saved_control() {
    use AgentRunPortCommand::*;
    use db::models::agent_runtime::AgentRunCommandRecord;
    use services::services::agent_runtime::AgentRunCommandService;
    let (remote, _, _, target, _) = fixture().await;
    let pool = &remote.pool;
    emit_questions(pool, &target).await;
    let port = QuestionDeliveryPort {
        pool: remote.pool.clone(),
        calls: Default::default(),
        runs: Default::default(),
    };
    let service = AgentRunCommandService::new(pool, &port);
    let mut saved = Vec::new();
    for kind in [
        Cancel {
            reason: "stop".into(),
        },
        InterruptTurn,
        Steer {
            content: "old".into(),
        },
        SubmitInput {
            input_id: "blocking".into(),
            content: "a".into(),
        },
        ResolveApproval {
            approval_id: "approval".into(),
            approved: true,
            reason: None,
        },
        ResolveApproval {
            approval_id: "approval".into(),
            approved: false,
            reason: Some("no".into()),
        },
        GoalUpdate {
            objective: Some("goal".into()),
            status: None,
            token_budget: None,
        },
        GoalClear,
        Retry {
            mode: executors::runtime::RunAttemptMode::Restart,
            run_attempt_id: Uuid::new_v4(),
        },
    ] {
        for (state, count) in [
            ("failed", 106),
            ("pending", 0),
            ("delivering", 1),
            ("delivered", 1),
        ] {
            let command = control(target.agent_run_id, kind.clone());
            sqlx::query("INSERT INTO agent_run_commands(command_id,agent_run_id,command_schema_version,command_envelope,idempotency_key,delivery_status,delivery_attempts,last_error,delivered_at)
              VALUES(?,?,1,?,?,?,?, 'original',CASE WHEN ?='delivered' THEN datetime('now') END)")
              .bind(command.command_id).bind(target.agent_run_id).bind(sqlx::types::Json(&command))
              .bind(&command.idempotency_key).bind(state).bind(count).bind(state).execute(pool).await.unwrap();
            assert_eq!(
                service.dispatch(command.clone()).await.is_ok(),
                state == "delivered"
            );
            saved.push((command, state, count));
        }
    }
    for expected in [18, 0, 0] {
        assert_eq!(
            AgentRunCommandRecord::close_interrupted(pool)
                .await
                .unwrap(),
            expected
        );
        for (command, state, count) in &saved {
            assert_eq!(
                service.dispatch(command.clone()).await.is_ok(),
                *state == "delivered"
            );
            let row = sqlx::query_as::<_, AgentRunCommandRecord>(
                "SELECT * FROM agent_run_commands WHERE command_id=?",
            )
            .bind(command.command_id)
            .fetch_one(pool)
            .await
            .unwrap();
            assert_eq!(row.delivery_attempts, *count);
            assert_eq!(row.delivered_at.is_some(), *state == "delivered");
            assert_eq!(
                row.failure_kind.as_deref(),
                match *state {
                    "pending" => Some("undelivered"),
                    "delivering" => Some("unconfirmed"),
                    _ => None,
                }
            );
            assert!(row.last_error.unwrap().ends_with("original"));
        }
    }
    assert!(port.runs.lock().await.is_empty());
    let fresh = control(
        target.agent_run_id,
        Steer {
            content: "fresh".into(),
        },
    );
    let (a, b) = tokio::join!(
        service.dispatch(fresh.clone()),
        service.dispatch(fresh.clone())
    );
    assert!(a.is_err() && b.is_err());
    assert!(service.dispatch(fresh.clone()).await.is_err());
    assert_eq!(port.runs.lock().await.len(), 1);
    service
        .dispatch(control(target.agent_run_id, fresh.command))
        .await
        .unwrap();
    assert_eq!(port.runs.lock().await.len(), 2);
}

#[tokio::test]
async fn native_retries_require_the_observed_failure_and_exact_event() {
    use db::models::agent_runtime::{AgentRunCommandRecord, CommandAdmission};
    use services::services::agent_runtime::AgentRunCommandService;
    for approved in [None, Some(false), Some(true)] {
        for interrupted in [false, true] {
            let (remote, _, _, target, _) = fixture().await;
            let pool = &remote.pool;
            emit_questions(pool, &target).await;
            let op = match approved {
                None => AgentRunPortCommand::SubmitInput {
                    input_id: "blocking".into(),
                    content: "answer".into(),
                },
                Some(approved) => AgentRunPortCommand::ResolveApproval {
                    approval_id: "approval".into(),
                    approved,
                    reason: None,
                },
            };
            let run = target.agent_run_id;
            let event = service::pending_blocking(pool, target.workspace_id)
                .await
                .unwrap()
                .into_iter()
                .find(|e| (e["payload"]["type"] == "approval_requested") == approved.is_some())
                .unwrap();
            let mut selection = CommandTarget {
                event: serde_json::from_value(event["event_id"].clone()).unwrap(),
                ..Default::default()
            };
            let old = control(run, op.clone());
            let CommandAdmission::New(fresh) =
                AgentRunCommandRecord::admit(pool, &old, selection.clone())
                    .await
                    .unwrap()
            else {
                panic!()
            };
            if interrupted {
                fresh.claim(pool).await.unwrap();
            } else {
                drop(fresh);
            }
            let new = || control(run, op.clone());
            assert!(
                AgentRunCommandRecord::admit(pool, &new(), selection.clone())
                    .await
                    .is_err()
            );
            AgentRunCommandRecord::close_interrupted(pool)
                .await
                .unwrap();
            let current = service::pending_blocking(pool, target.workspace_id)
                .await
                .unwrap()
                .into_iter()
                .find(|e| e["event_id"] == event["event_id"])
                .unwrap();
            assert_eq!(
                current["delivery_status"],
                if interrupted {
                    "unconfirmed"
                } else {
                    "undelivered"
                }
            );
            assert_eq!(current["retry_of"], json!(old.command_id));
            let port = QuestionDeliveryPort {
                pool: remote.pool.clone(),
                calls: Default::default(),
                runs: Default::default(),
            };
            let service = AgentRunCommandService::new(pool, &port);
            assert!(
                service
                    .dispatch_targeted(old.clone(), selection.clone())
                    .await
                    .is_err()
            );
            assert!(
                service
                    .dispatch_targeted(new(), selection.clone())
                    .await
                    .is_err()
            );
            selection.retry_of = Some(old.command_id);
            let (a, b) = tokio::join!(
                service.dispatch_targeted(new(), selection.clone()),
                service.dispatch_targeted(new(), selection.clone())
            );
            assert!(a.is_err() && b.is_err());
            assert_eq!(port.runs.lock().await.len(), 1);
            selection.retry_of = Some(
                sqlx::query_scalar(
                    "SELECT command_id FROM agent_run_commands ORDER BY rowid DESC LIMIT 1",
                )
                .fetch_one(pool)
                .await
                .unwrap(),
            );
            let final_request = new();
            for _ in 0..2 {
                service
                    .dispatch_targeted(final_request.clone(), selection.clone())
                    .await
                    .unwrap();
            }
            let mut changed = final_request.clone();
            changed.command = AgentRunPortCommand::GoalClear;
            assert!(
                service
                    .dispatch_targeted(changed, selection.clone())
                    .await
                    .is_err()
            );
            assert!(
                service
                    .dispatch_targeted(
                        final_request,
                        CommandTarget {
                            event: Some(Uuid::new_v4()),
                            ..selection.clone()
                        }
                    )
                    .await
                    .is_err()
            );
            assert!(
                service
                    .dispatch_targeted(new(), selection.clone())
                    .await
                    .is_err()
            );
            assert_eq!(port.runs.lock().await.len(), 2);
        }
    }
}

// Deployment owns global paths and background monitors. Exercise the real
// Axum handlers and startup boundary in their own empty instance.
#[test]
fn direct_http_response_admission_after_restart() -> anyhow::Result<()> {
    let instance = tempfile::Builder::new().prefix("command-http-").tempdir()?;
    let output = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--ignored",
            "--exact",
            "remote_mcp::runtime_write_tests::isolated_http_command_fixture",
        ])
        .env("LVK_INSTANCE_DIR", instance.path())
        .env(
            "DATABASE_URL",
            format!("sqlite://{}/data/db.v2.sqlite", instance.path().display()),
        )
        .output()?;
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[tokio::test]
#[ignore = "child of direct_http_response_admission_after_restart"]
async fn isolated_http_command_fixture() -> anyhow::Result<()> {
    use axum::{body::Body, http::Request};
    use deployment::Deployment;
    use tower::ServiceExt;
    let dir = std::path::PathBuf::from(std::env::var("LVK_INSTANCE_DIR")?);
    anyhow::ensure!(
        dir.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("command-http-")
            && dir.read_dir()?.next().is_none()
    );
    std::fs::create_dir(dir.join("data"))?;
    let config = services::services::config::Config {
        onboarding_acknowledged: true,
        workspace_dir: Some(dir.join("workspaces").display().to_string()),
        ..Default::default()
    };
    std::fs::write(dir.join("data/config.json"), serde_json::to_vec(&config)?)?;
    let db = db::DBService::new().await?;
    let (_, _, _, target, _) = fixture_with_pool(db.pool.clone()).await;
    emit_questions(&db.pool, &target).await;
    let run = target.agent_run_id;
    let request: executors::runtime::AgentRunRequestEnvelope = serde_json::from_value(json!({
        "schema_version":1,"payload_version":1,"agent_run_id":run,"session_id":target.session_id,
        "request_id":Uuid::new_v4(),"idempotency_key":"fixture","turn_id":Uuid::new_v4(),
        "correlation_id":Uuid::new_v4(),"intent":"initial","runtime_profile_id":"CODEX:default","provider_id":"codex",
        "workspace":{"workspace_id":target.workspace_id,"mode":"shared_workspace","path":"/fixture"},
        "input":{"message_id":Uuid::new_v4(),"role":"user","content":"test"},"created_at":chrono::Utc::now()
    }))?;
    sqlx::query("UPDATE agent_runs SET request_envelope=?")
        .bind(sqlx::types::Json(&request))
        .execute(&db.pool)
        .await?;
    sqlx::query("UPDATE agent_run_state SET state_json=?")
        .bind(sqlx::types::Json(executors::runtime::RunState::pending(
            &request,
        )))
        .execute(&db.pool)
        .await?;
    let mut cases = Vec::new();
    for event in service::pending_blocking(&db.pool, target.workspace_id).await? {
        let (path, kind, status) = if event["payload"]["type"] == "input_requested" {
            (
                "input",
                AgentRunPortCommand::SubmitInput {
                    input_id: "blocking".into(),
                    content: "a".into(),
                },
                "pending",
            )
        } else {
            (
                "approval",
                AgentRunPortCommand::ResolveApproval {
                    approval_id: "approval".into(),
                    approved: true,
                    reason: None,
                },
                "delivering",
            )
        };
        let old = control(run, kind);
        sqlx::query("INSERT INTO agent_run_commands(command_id,agent_run_id,command_schema_version,command_envelope,idempotency_key,delivery_status,delivery_attempts)
            VALUES(?,?,1,?,?,?,?)").bind(old.command_id).bind(run).bind(sqlx::types::Json(&old)).bind(&old.idempotency_key).bind(status).bind(status=="delivering").execute(&db.pool).await?;
        cases.push((path, event["event_id"].as_str().unwrap().to_owned(), old));
    }
    assert_eq!(cases.len(), 2);
    let steer = control(
        run,
        AgentRunPortCommand::Steer {
            content: "first only".into(),
        },
    );
    sqlx::query("INSERT INTO agent_run_commands(command_id,agent_run_id,command_schema_version,command_envelope,idempotency_key,delivery_status,delivery_attempts,last_error)
        VALUES(?,?,1,?,?,'failed',1,'first attempt failed')")
        .bind(steer.command_id).bind(run).bind(sqlx::types::Json(&steer))
        .bind(&steer.idempotency_key).execute(&db.pool).await?;
    db.pool.close().await;
    let shutdown = tokio_util::sync::CancellationToken::new();
    let d = crate::DeploymentImpl::new(shutdown.clone()).await?;
    let app = agent_runs::router(&d).with_state(d.clone());
    for (path, event, old) in cases {
        let response = app
            .clone()
            .oneshot(
                Request::get(format!("/agent-runs/{run}/responses/{event}")).body(Body::empty())?,
            )
            .await?;
        let status: Value =
            serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 10000).await?)?;
        assert_eq!(
            status["data"]["retry_of"],
            json!(old.command_id),
            "{status}"
        );
        assert_eq!(
            status["data"]["delivery_status"],
            if path == "input" {
                "undelivered"
            } else {
                "unconfirmed"
            }
        );
        let post = |body: Value| {
            app.clone().oneshot(
                Request::post(format!("/agent-runs/{run}/{path}"))
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
        };
        let mut body = serde_json::to_value(&old.command)?["data"].clone();
        body["created_at"] = json!(old.created_at);
        body["correlation_id"] = json!(old.correlation_id);
        body["idempotency_key"] = json!(old.idempotency_key);
        body["command_id"] = json!(old.command_id);
        let legacy = post(body.clone()).await?;
        assert_eq!(legacy.status(), 409);
        let text = axum::body::to_bytes(legacy.into_body(), 10000).await?;
        assert!(String::from_utf8_lossy(&text).contains("failed"));
        body["event_id"] = json!(event);
        assert_eq!(post(body.clone()).await?.status(), 409);
        let id = Uuid::new_v4();
        body["command_id"] = json!(id);
        body["idempotency_key"] = json!(id);
        assert_eq!(post(body.clone()).await?.status(), 409);
        body["retry_of"] = json!(old.command_id);
        // No Host exists. The new command alone reaches the port and fails.
        assert!(!post(body.clone()).await?.status().is_success());
        assert_eq!(post(body.clone()).await?.status(), 409);
        if path == "approval" {
            body["approved"] = json!(false)
        } else {
            body["content"] = json!("b")
        }
        assert_eq!(post(body).await?.status(), 409);
        let attempts:i64=sqlx::query_scalar("SELECT delivery_attempts FROM agent_run_commands WHERE command_id=? AND delivery_status='failed'").bind(id).fetch_one(&d.db().pool).await?;
        assert_eq!(attempts, 1);
    }
    // The next Attempt may be reserved before its first projected event.
    let pool = &d.db().pool;
    sqlx::query("UPDATE agent_run_attempts SET status='failed' WHERE agent_run_id=?")
        .bind(run)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,
            attempt_number,mode,transport,schema_version,payload_version,capability_snapshot,request_envelope,status)
        SELECT randomblob(16),agent_run_id,turn_id,randomblob(16),'second',2,'restart',transport,
            schema_version,payload_version,capability_snapshot,request_envelope,'running'
        FROM agent_run_attempts WHERE agent_run_id=? AND attempt_number=1")
        .bind(run).execute(pool).await?;
    assert!(
        service::pending_blocking(pool, target.workspace_id)
            .await?
            .is_empty()
    );
    let body = json!({"command_id":steer.command_id,"idempotency_key":steer.idempotency_key,
        "correlation_id":steer.correlation_id,"created_at":steer.created_at,"content":"first only"});
    for _ in 0..2 {
        let response = app
            .clone()
            .oneshot(
                Request::post(format!("/agent-runs/{run}/steer"))
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))?,
            )
            .await?;
        assert_eq!(response.status(), 409);
        let text = axum::body::to_bytes(response.into_body(), 10000).await?;
        assert!(String::from_utf8_lossy(&text).contains("first attempt failed"));
    }
    let attempts: i64 =
        sqlx::query_scalar("SELECT delivery_attempts FROM agent_run_commands WHERE command_id=?")
            .bind(steer.command_id)
            .fetch_one(pool)
            .await?;
    assert_eq!(attempts, 1);
    // Legacy receipts cannot attest to any explicitly supplied Attempt.
    let post_cancel = |id: Uuid, attempt: Option<Uuid>, reason: &str| {
        let body = json!({"command_id":id,"idempotency_key":id.to_string(),"correlation_id":id,
            "created_at":chrono::Utc::now(),"reason":reason,"run_attempt_id":attempt});
        app.clone().oneshot(
            Request::post(format!("/agent-runs/{run}/cancel"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
    };
    let current: Uuid =
        sqlx::query_scalar("SELECT id FROM agent_run_attempts WHERE attempt_number=2")
            .fetch_one(pool)
            .await?;
    let legacy = control(
        run,
        AgentRunPortCommand::Cancel {
            reason: "stop".into(),
        },
    );
    sqlx::query("INSERT INTO agent_run_commands(command_id,agent_run_id,command_schema_version,command_envelope,idempotency_key,delivery_status,delivery_attempts)
        VALUES(?,?,1,?,?,'delivered',1)").bind(legacy.command_id).bind(run).bind(sqlx::types::Json(&legacy))
        .bind(&legacy.idempotency_key).execute(pool).await?;
    assert_eq!(
        post_cancel(legacy.command_id, None, "stop").await?.status(),
        200
    );
    for attempt in [current, Uuid::new_v4()] {
        assert_eq!(
            post_cancel(legacy.command_id, Some(attempt), "stop")
                .await?
                .status(),
            409
        );
    }

    use db::models::{
        integration::{IntegrationPayload, IntegrationRun},
        workspace_usage::{INTEGRATION, WorkspaceExecutionOwner},
    };
    let owner = request.correlation_id;
    let repo = Uuid::new_v4();
    sqlx::query("INSERT INTO repos(id,path,name,display_name) VALUES(?,'/fixture/no-checkout','fixture','Test')").bind(repo).execute(pool).await?;
    sqlx::query("UPDATE workspaces SET usage='execution_only', execution_owner=? WHERE id=?")
        .bind(sqlx::types::Json(WorkspaceExecutionOwner::new(
            INTEGRATION,
            repo,
            Some(owner),
        )))
        .bind(target.workspace_id)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE agent_runs SET correlation_id=? WHERE id=?")
        .bind(owner)
        .bind(run)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO integration_runs(id,request_key,project_id,repository_id,storage_identity,target_ref,status,workspace_id,session_id,agent_run_id,payload)
        VALUES(?,'fixture',?,?,'fixture','main','integrating',?,?,?,?)")
        .bind(owner).bind(target.project_id).bind(repo).bind(target.workspace_id).bind(target.session_id).bind(run)
        .bind(sqlx::types::Json(IntegrationPayload::default())).execute(pool).await?;
    let id = Uuid::new_v4();
    assert_eq!(
        post_cancel(id, Some(Uuid::new_v4()), "stop")
            .await?
            .status(),
        409
    );
    assert!(!IntegrationRun::find(pool, owner).await?.cancel_requested);
    // No real Host. An unaccepted interrupted cancellation permits a new explicit command.
    let fixed = Uuid::from_u128(run.as_u128() ^ 0x269fcd3f937a48a087adbc4ee766ac0e);
    sqlx::query("INSERT INTO agent_run_commands(command_id,agent_run_id,command_schema_version,command_envelope,idempotency_key,delivery_status,delivery_attempts)
        VALUES(?,?,1,?,?,'pending',0)").bind(fixed).bind(run)
        .bind(sqlx::types::Json(executors::runtime::AgentRunPortCommandEnvelope{
            command_id:fixed,correlation_id:owner,created_at:request.created_at,
            idempotency_key:format!("integration:{owner}:cancel-worker:{run}"),
            ..legacy.clone()
        })).bind(format!("integration:{owner}:cancel-worker:{run}")).execute(pool).await?;
    sqlx::query("UPDATE integration_runs SET cancel_requested=1 WHERE id=?")
        .bind(owner)
        .execute(pool)
        .await?;
    db::models::agent_runtime::AgentRunCommandRecord::close_interrupted(pool).await?;
    let _ = post_cancel(id, Some(current), "stop").await?;
    let changed = post_cancel(id, Some(current), "different").await?.status();
    let saved: Option<Uuid> =
        sqlx::query_scalar("SELECT admitted_attempt_id FROM agent_run_commands WHERE command_id=?")
            .bind(id)
            .fetch_optional(pool)
            .await?;
    // Simulate acceptance followed by a lost receipt and confirmed process exit.
    sqlx::query("UPDATE agent_run_commands SET delivery_status='delivering',delivery_attempts=1 WHERE command_id=?")
        .bind(fixed).execute(pool).await?;
    db::models::agent_runtime::AgentRunCommandRecord::close_interrupted(pool).await?;
    sqlx::query("UPDATE agent_run_attempts SET status='cancelled' WHERE id=?")
        .bind(current)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE agent_runs SET status='cancelled' WHERE id=?")
        .bind(run)
        .execute(pool)
        .await?;
    // Cancel between preparing a worker and registering it. The other
    // ordering (save first) must reach the same terminal state.
    let mut queued = Vec::new();
    for order in [
        "cancel-first",
        "save-first",
        "registered",
        "commit-crossing",
        "disconnected",
    ] {
        let cancel_first = order == "cancel-first";
        let ws = Uuid::new_v4();
        let session = Uuid::new_v4();
        let integration = Uuid::new_v4();
        Workspace::create(
            pool,
            &CreateWorkspace {
                branch: ws.to_string(),
                name: None,
            },
            ws,
        )
        .await?;
        Session::create(
            pool,
            &CreateSession {
                executor: Some("CODEX".into()),
                name: None,
            },
            session,
            ws,
        )
        .await?;
        sqlx::query("INSERT INTO integration_runs(id,request_key,project_id,repository_id,storage_identity,target_ref,status,workspace_id,session_id,payload)
            VALUES(?,?,?,?,'fixture','main','queued',?,?,?)")
            .bind(integration).bind(integration.to_string()).bind(target.project_id).bind(repo).bind(ws).bind(session)
            .bind(sqlx::types::Json(IntegrationPayload::default())).execute(pool).await?;
        sqlx::query("INSERT INTO integration_reservations VALUES('workspace',lower(hex(?)),?)")
            .bind(ws)
            .bind(integration)
            .execute(pool)
            .await?;
        let mut stale = IntegrationRun::find(pool, integration).await?;
        stale.status = "integrating".into();
        stale.payload.executor_config = Some(json!(executors::profile::ExecutorConfig::new(
            executors::executors::BaseCodingAgent::Codex
        )));
        let launch = crate::routes::integrations::support::worker_request(
            &stale,
            dir.display().to_string(),
            "test".into(),
        )?;
        stale.payload.worker_dispatch = Some(serde_json::to_value(&launch)?);
        let AgentRunPortCommand::Create { request, attempt } = launch else {
            unreachable!()
        };
        let worker = request.agent_run_id;
        stale.agent_run_id = Some(worker);
        if !cancel_first {
            stale.save(pool).await?;
        }
        let cancel = crate::routes::integrations::router()
            .with_state(d.clone())
            .oneshot(
                Request::post(format!("/integrations/{integration}/cancel")).body(Body::empty())?,
            );
        let registered = matches!(order, "registered" | "commit-crossing" | "disconnected");
        if registered {
            use db::models::agent_runtime::AgentRunRecord;
            let writer = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect(&std::env::var("DATABASE_URL")?)
                .await?;
            if order == "commit-crossing" {
                // Hold the registering writer at COMMIT. The HTTP reader still
                // sees an empty session until it obtains the SQLite writer.
                let (entered, waiting) = tokio::sync::oneshot::channel();
                let mut entered = Some(entered);
                let (release, resume) = std::sync::mpsc::channel();
                writer
                    .acquire()
                    .await?
                    .lock_handle()
                    .await?
                    .set_commit_hook(move || {
                        if let Some(signal) = entered.take() {
                            let _ = signal.send(());
                            return resume
                                .recv_timeout(std::time::Duration::from_secs(5))
                                .is_ok();
                        }
                        true
                    });
                let registration = tokio::spawn(async move {
                    AgentRunRecord::persist_identity_with_launch(&writer, &request, &attempt, true)
                        .await
                });
                tokio::time::timeout(std::time::Duration::from_secs(5), waiting).await??;
                assert!(AgentRunRecord::find(pool, worker).await?.is_none());
                tokio::pin!(cancel);
                assert!(
                    tokio::time::timeout(std::time::Duration::from_millis(150), &mut cancel)
                        .await
                        .is_err()
                );
                release.send(())?;
                registration.await??;
                assert_eq!(cancel.await?.status(), 200);
            } else {
                AgentRunRecord::persist_identity_with_launch(&writer, &request, &attempt, true)
                    .await?;
                if order == "disconnected" {
                    // Drop the HTTP caller while admission is still waiting for the
                    // writer. The server must finish this same Cancel on its own.
                    let lock = writer.begin_with("BEGIN IMMEDIATE").await?;
                    assert!(
                        tokio::time::timeout(std::time::Duration::from_millis(150), cancel)
                            .await
                            .is_err()
                    );
                    lock.rollback().await?;
                    // Observe acceptance before starting the integration monitor.
                    tokio::time::timeout(std::time::Duration::from_secs(5), async {
                        while !IntegrationRun::find(pool, integration)
                            .await?
                            .cancel_requested
                        {
                            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                        }
                        anyhow::Ok(())
                    })
                    .await??;
                } else {
                    assert_eq!(cancel.await?.status(), 200);
                }
            }
            queued.push((integration, ws, Some(worker)));
            continue;
        }
        assert_eq!(cancel.await?.status(), 200);
        if cancel_first {
            assert!(stale.save(pool).await.is_err());
            assert!(
                IntegrationRun::find(pool, integration)
                    .await?
                    .agent_run_id
                    .is_none()
            );
            // Also exercise recovery of the orphaned ID persisted by older servers.
            sqlx::query(
                "UPDATE integration_runs SET agent_run_id=?,status='cancelling' WHERE id=?",
            )
            .bind(stale.agent_run_id)
            .bind(integration)
            .execute(pool)
            .await?;
        }
        assert!(
            db::models::integration::guard_agent_dispatch(pool, ws, session, integration)
                .await
                .is_err()
        );
        let late = sqlx::query("INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,request_envelope)
            VALUES(?,?,?,?,?,?,1,1,'CODEX','codex','isolated_worktree','/fixture','{}')")
            .bind(stale.agent_run_id).bind(session).bind(ws).bind(Uuid::new_v4())
            .bind(integration.to_string()).bind(integration).execute(pool).await;
        assert!(
            late.unwrap_err()
                .to_string()
                .contains("reserved by formal Integration")
        );
        queued.push((integration, ws, None));
    }
    crate::routes::integrations::spawn_monitor(d.clone());
    for _ in 0..100 {
        let status = IntegrationRun::find(pool, owner).await?.status;
        if status == "cancelled" || status == "blocked" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let status = IntegrationRun::find(pool, owner).await?.status;
    assert_eq!(changed, 409);
    assert_eq!(saved, Some(current));
    assert_eq!(status, "cancelled");
    let attempts: i64 = sqlx::query_scalar(
        "SELECT delivery_attempts FROM agent_run_commands WHERE command_id=?
         AND delivery_status='failed' AND failure_kind='unconfirmed'",
    )
    .bind(fixed)
    .fetch_one(pool)
    .await?;
    assert_eq!(attempts, 1);
    for (integration, ws, worker) in queued {
        for _ in 0..120 {
            if db::models::integration::workspace_owner(pool, ws)
                .await?
                .is_none()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let settled = IntegrationRun::find(pool, integration).await?;
        assert_eq!(settled.status, "cancelled");
        assert!(settled.cancel_requested);
        assert_eq!(settled.agent_run_id, worker);
        if let Some(agent) = worker {
            let rows: Vec<(String, String, i64)> = sqlx::query_as(
                "SELECT r.status,c.delivery_status,c.delivery_attempts
                FROM agent_runs r JOIN agent_run_commands c ON c.agent_run_id=r.id
                WHERE r.id=? AND json_extract(c.command_envelope,'$.command.type')='cancel'",
            )
            .bind(agent)
            .fetch_all(pool)
            .await?;
            assert_eq!(rows, vec![("cancelled".into(), "delivered".into(), 1)]);
        }
        assert_eq!(
            db::models::integration::workspace_owner(pool, ws).await?,
            None
        );
    }
    shutdown.cancel();
    Ok(())
}
