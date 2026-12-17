use std::sync::{Arc, Mutex};

use executors::{
    executors::provider_adapter::{DirectProvider, ProviderStreamScope},
    profile::ExecutionMode,
    runtime::{
        AgentEventPayload as Payload, AgentRunStatus as Status, NativeAuditChannel,
        NativeAuditDirection, NativeAuditFrame,
    },
};
use serde_json::{Value, json};

use super::*;
use crate::domain_events::{self, Event};

struct Fixture {
    pool: SqlitePool,
    request: AgentRunRequestEnvelope,
    attempt: RunAttemptRequest,
    issued: Arc<Mutex<Vec<Event>>>,
    _guard: Arc<domain_events::Registration>,
}

impl Fixture {
    async fn new(mode: ExecutionMode) -> Self {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::run_migrations(&pool).await.unwrap();
        let (project, issue, status, workspace, session) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        sqlx::query("INSERT INTO projects(id,name) VALUES(?,'test')")
            .bind(project)
            .execute(&pool)
            .await
            .unwrap();
        for (id, name, kind, order) in [
            (status, "Ready", "ready", 0),
            (Uuid::new_v4(), "In Progress", "in_progress", 1),
            (Uuid::new_v4(), "In Review", "in_review", 2),
        ] {
            sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order,kind) VALUES(?,?,?,'blue',?,?)")
                .bind(id).bind(project).bind(name).bind(order).bind(kind).execute(&pool).await.unwrap();
        }
        sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) VALUES(?,?,1,'TEST-1',?,'Title',0)").bind(issue).bind(project).bind(status).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO workspaces(id,branch) VALUES(?,'fixture')")
            .bind(workspace)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO sessions(id,workspace_id) VALUES(?,?)")
            .bind(session)
            .bind(workspace)
            .execute(&pool)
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
        let (request, mut attempt) = requests(session, workspace, "notification-test");
        attempt.executor_config.execution_mode = Some(mode);
        let issued: Arc<Mutex<Vec<Event>>> = Default::default();
        let sink = issued.clone();
        let guard = domain_events::register(
            &pool,
            Arc::new(move |events| {
                sink.lock().unwrap().extend(events);
            }),
        );
        AgentRunRecord::persist_identity_before_launch(&pool, &request, &attempt)
            .await
            .unwrap();
        Self {
            pool,
            request,
            attempt,
            issued,
            _guard: guard,
        }
    }

    fn take(&self) -> Vec<Value> {
        std::mem::take(&mut *self.issued.lock().unwrap())
            .iter()
            .map(|event| {
                let data = event.mcp_payload();
                assert!(!data.to_string().contains("secret"));
                assert_eq!(data["issue"]["simple_id"], "TEST-1");
                if event.name() != "issue.status_changed" {
                    assert_eq!(data["run_id"], json!(self.request.agent_run_id));
                    assert_eq!(data["session_id"], json!(self.request.session_id));
                    assert_eq!(
                        data["workspace_id"],
                        json!(self.request.workspace.workspace_id)
                    );
                }
                data
            })
            .collect()
    }

    async fn batch(&self, payloads: Vec<Payload>) {
        let events = payloads
            .into_iter()
            .map(|payload| AgentEventEnvelope {
                payload,
                ..event(&self.request, &self.attempt, 1)
            })
            .collect::<Vec<_>>();
        AgentEventRecord::append_and_project_host_batch(
            &self.pool,
            &events,
            &[],
            &[],
            self.attempt.run_attempt_id,
            events.len() as u64,
            None,
        )
        .await
        .unwrap()
        .publish(&self.pool);
    }

    async fn start(&self) {
        for _ in 0..2 {
            AgentRunRecord::mark_process_started(
                &self.pool,
                self.attempt.run_attempt_id,
                123,
                None,
                None,
                Utc::now(),
            )
            .await
            .unwrap()
            .publish(&self.pool);
        }
        self.batch(vec![Payload::LifecycleChanged {
            status: Status::Running,
        }])
        .await;
    }

    async fn retry(&mut self) {
        self.attempt = RunAttemptRequest {
            run_attempt_id: Uuid::new_v4(),
            attempt_number: self.attempt.attempt_number + 1,
            idempotency_key: Uuid::new_v4().to_string(),
            request_id: Uuid::new_v4(),
            mode: RunAttemptMode::Restart,
            ..self.attempt.clone()
        };
        AgentRunRecord::persist_retry_attempt_before_launch(
            &self.pool,
            &self.request,
            &self.attempt,
        )
        .await
        .unwrap();
    }

    fn frames(&self, payloads: Vec<Value>) -> Vec<AgentEventEnvelope> {
        let provider = DirectProvider::Codex;
        let manifest = NativeAuditManifest {
            audit_schema_version: NATIVE_AUDIT_SCHEMA_VERSION,
            session_id: self.request.session_id,
            agent_run_id: self.request.agent_run_id,
            turn_id: self.request.turn_id,
            run_attempt_id: self.attempt.run_attempt_id,
            run_attempt_number: self.attempt.attempt_number,
            provider_id: "codex".into(),
            runtime_profile_id: self.request.runtime_profile_id.clone(),
            workspace_path: String::new(),
            runtime_version: None,
            protocol_version: None,
            adapter_version: "fixture".into(),
            mapper_version: "fixture".into(),
            frame_count: 0,
            first_sequence: None,
            last_sequence: None,
            final_checksum: None,
            integrity_status: NativeAuditIntegrityStatus::Open,
            created_at: Utc::now(),
            closed_at: None,
            manifest_relative_path: String::new(),
            frames_relative_path: String::new(),
            raw_content_trusted: true,
        };
        let mut scope = ProviderStreamScope::new(provider);
        payloads
            .into_iter()
            .enumerate()
            .flat_map(|(i, value)| {
                let frame = NativeAuditFrame::from_bytes(
                    i as u64 + 1,
                    Utc::now(),
                    NativeAuditDirection::Output,
                    NativeAuditChannel::Stdout,
                    "application/json",
                    self.request.correlation_id,
                    value.to_string().as_bytes(),
                )
                .with_metadata(Some(json!({"provider":"codex"})));
                let mut decoded = provider.decode_native_frame(&frame).unwrap();
                scope.apply(&mut decoded);
                provider
                    .project_provider_event(&decoded, &manifest)
                    .unwrap()
                    .durable_events
            })
            .collect()
    }
}

fn names(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .map(|e| e["event_type"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn provider_retries_have_no_intermediate_terminal_or_second_start() {
    let mut f = Fixture::new(ExecutionMode::Code).await;
    let mut ids = std::collections::HashSet::new();
    for (index, (status, kind, original)) in [
        (Status::Failed, "run.failed", "failed"),
        (Status::Succeeded, "run.succeeded", "succeeded"),
        (Status::Cancelled, "run.cancelled", "cancelled"),
        (Status::Crashed, "run.failed", "crashed"),
        (Status::AuditFailed, "run.failed", "audit_failed"),
    ]
    .into_iter()
    .enumerate()
    {
        if index > 0 {
            f.retry().await;
        }
        f.start().await;
        let events = f.take();
        if index == 0 {
            assert_eq!(names(&events), ["run.started", "issue.status_changed"]);
            assert_eq!(events[1]["issue"]["status"], "in_progress");
        } else {
            assert_eq!(names(&events), ["issue.status_changed"]);
        }
        // Neither a terminal nor the next reservation resolves open requests.
        f.batch(vec![
            Payload::InputRequested {
                input_id: "native".into(),
                prompt: "secret".into(),
                provider_metadata: None,
            },
            Payload::ProviderExtension {
                provider_namespace: "codex".into(),
                provider_event: "async_questions".into(),
                payload: json!({"schema_version":1,"message_id":"batch","questions":[{"title":"first"},{"title":"second"}]}),
            },
        ]).await;
        assert_eq!(
            names(&f.take()),
            ["question.requested", "question.requested"]
        );
        let mut frames = vec![
            json!({"result":{"thread":{"id":"root"}}}),
            json!({"method":"error","params":{"threadId":"root","error":{"message":"secret","codexErrorInfo":"responseStreamDisconnected"},"willRetry":true}}),
            json!({"method":"error","params":{"threadId":"root","error":{"message":"secret","codexErrorInfo":"responseStreamDisconnected"},"willRetry":true}}),
        ];
        if status != Status::Cancelled {
            frames.push(json!({"method":"turn/completed","params":{"threadId":"root","turn":{"id":"turn","status":if status==Status::Succeeded{"completed"}else{"failed"},"error":{"message":"secret","codexErrorInfo":"responseStreamDisconnected"}}}}));
        }
        let progress = f.frames(frames);
        assert!(progress.len() >= 2);
        AgentEventRecord::append_and_project_host_batch(
            &f.pool,
            &progress,
            &[],
            &[],
            f.attempt.run_attempt_id,
            5,
            None,
        )
        .await
        .unwrap()
        .publish(&f.pool);
        assert!(f.take().is_empty());
        let terminal = AgentEventEnvelope {
            payload: Payload::LifecycleChanged { status },
            ..event(&f.request, &f.attempt, 1)
        };
        let retry_regression = event(&f.request, &f.attempt, 2);
        let repeat = AgentEventEnvelope {
            event_id: Uuid::new_v4(),
            ..terminal.clone()
        };
        let batch = [terminal.clone(), retry_regression, repeat];
        for _ in 0..2 {
            AgentEventRecord::append_and_project_host_batch(
                &f.pool,
                &batch,
                &[],
                &[],
                f.attempt.run_attempt_id,
                8,
                None,
            )
            .await
            .unwrap()
            .publish(&f.pool);
        }
        let events = f.take();
        assert_eq!(names(&events), ["issue.status_changed", kind]);
        assert_eq!(events[0]["issue"]["status"], "in_review");
        assert_eq!(events[1]["event_id"], json!(terminal.event_id));
        assert!(ids.insert(terminal.event_id));
        assert_eq!(events[1]["run_attempt_id"], json!(f.attempt.run_attempt_id));
        assert_eq!(events[1]["run_status"], original);
        assert_eq!(events[1]["execution_mode"], "code");
    }
}

#[tokio::test]
async fn launch_failure_and_first_real_start_with_rollback_and_replay() {
    let mut f = Fixture::new(ExecutionMode::Plan).await;
    let terminal = AgentEventEnvelope {
        payload: Payload::LifecycleChanged {
            status: Status::Failed,
        },
        ..event(&f.request, &f.attempt, 1)
    };
    let conflicting = AgentEventEnvelope {
        payload: Payload::LifecycleChanged {
            status: Status::Succeeded,
        },
        ..terminal.clone()
    };
    assert!(
        AgentEventRecord::append_and_project_host_batch(
            &f.pool,
            &[terminal.clone(), conflicting],
            &[],
            &[],
            f.attempt.run_attempt_id,
            2,
            None
        )
        .await
        .is_err()
    );
    assert!(f.take().is_empty());
    AgentEventRecord::append_and_project(&f.pool, &terminal)
        .await
        .unwrap()
        .publish(&f.pool);
    assert_eq!(
        AgentEventRecord::append_and_project(&f.pool, &terminal)
            .await
            .unwrap()
            .publish(&f.pool),
        ReducerApply::Duplicate
    );
    let events = f.take();
    assert_eq!(names(&events), ["run.failed"]);
    assert_eq!(events[0]["event_id"], json!(terminal.event_id));
    f.retry().await;
    f.start().await;
    let events = f.take();
    assert_eq!(names(&events), ["run.started", "issue.status_changed"]);
    assert_eq!(events[0]["run_attempt_id"], json!(f.attempt.run_attempt_id));
}

#[tokio::test]
async fn one_event_per_request_answer_or_expiry_and_only_explicit_approval_outcomes() {
    let f = Fixture::new(ExecutionMode::Plan).await;
    f.start().await;
    f.take();
    let frames = f.frames(vec![
        json!({"type":"input_requested","input_id":"single","prompt":"secret"}),
        json!({"type":"input_requested","input_id":"group","prompt":"secret","provider_metadata":{"params":{"questions":[{"id":"a"},{"id":"b"}],"isBlocking":false}}}),
        json!({"type":"approval_requested","approval_id":"allow","tool_name":"secret"}),
        json!({"type":"approval_resolved","approval_id":"allow","approved":true,"explicit":true}),
        json!({"type":"approval_requested","approval_id":"deny","tool_name":"secret"}),
        json!({"type":"approval_resolved","approval_id":"deny","approved":false,"reason":"secret","explicit":true}),
        json!({"type":"approval_requested","approval_id":"timeout","tool_name":"secret"}),
        json!({"type":"approval_resolved","approval_id":"timeout","approved":false,"explicit":false}),
    ]);
    AgentEventRecord::append_and_project_host_batch(
        &f.pool,
        &frames,
        &[],
        &[],
        f.attempt.run_attempt_id,
        8,
        None,
    )
    .await
    .unwrap()
    .publish(&f.pool);
    let events = f.take();
    assert_eq!(
        names(&events),
        [
            "question.requested",
            "question.requested",
            "approval.requested",
            "approval.resolved",
            "approval.requested",
            "approval.resolved",
            "approval.requested"
        ]
    );
    assert_eq!(events[0]["question_ids"], json!(["single"]));
    assert_eq!(events[1]["question_ids"], json!(["group"]));
    assert_ne!(events[0]["event_id"], events[1]["event_id"]);
    assert_eq!(events[1]["execution_mode"], "plan");
    assert_eq!(events[1]["kind"], "blocking_specification");
    assert_eq!(events[3]["approved"], true);
    assert_eq!(events[5]["approved"], false);
    assert_eq!(events[5]["kind"], "approval");
    f.batch(vec![
        Payload::InputResolved {
            input_id: "single".into(),
            answered: true,
        },
        Payload::InputResolved {
            input_id: "single".into(),
            answered: true,
        },
        Payload::InputResolved {
            input_id: "group".into(),
            answered: false,
        },
        Payload::InputRequested {
            input_id: "open".into(),
            prompt: "secret".into(),
            provider_metadata: None,
        },
        Payload::LifecycleChanged {
            status: Status::Cancelling,
        },
        Payload::LifecycleChanged {
            status: Status::Cancelled,
        },
    ])
    .await;
    let events = f.take();
    assert_eq!(
        names(&events),
        [
            "issue.status_changed",
            "question.answered",
            "question.expired",
            "question.requested",
            "run.cancelled"
        ]
    );
    assert_eq!(events[1]["question_ids"], json!(["single"]));
    assert_eq!(events[2]["question_ids"], json!(["group"]));
    assert_eq!(events[3]["question_ids"], json!(["open"]));
}

#[tokio::test]
async fn async_batch_matches_delivered_questions_by_id() {
    let f = Fixture::new(ExecutionMode::Plan).await;
    f.start().await;
    f.take();
    let frames = f.frames(vec![
        json!({"result":{"thread":{"id":"root"}}}),
        json!({"method":"item/completed","params":{"threadId":"root","turnId":"turn","item":{"type":"agentMessage","id":"message","text":"secret","delivery":"async","questions":[{"title":"secret"},{"title":"secret"},{"title":"secret"}]}}}),
    ]);
    AgentEventRecord::append_and_project_host_batch(
        &f.pool,
        &frames,
        &[],
        &[],
        f.attempt.run_attempt_id,
        2,
        None,
    )
    .await
    .unwrap()
    .publish(&f.pool);
    let events = f.take();
    assert_eq!(names(&events), ["question.requested"]);
    assert_eq!(events[0]["kind"], "async_specification");
    let ids = events[0]["question_ids"].as_array().unwrap();
    assert_eq!(ids.len(), 3);
    let mut delayed = None;
    for (i, id) in ids.iter().enumerate() {
        let id = id.as_str().unwrap();
        assert!(id.starts_with(&f.attempt.run_attempt_id.to_string()));
        assert!(id.ends_with(&format!(":{i}")));
        let command_id = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_question_answers(question_id,session_id,request_id,actor,answer) VALUES(?,?,?,'actor','secret')")
            .bind(id).bind(f.request.session_id).bind(command_id).execute(&f.pool).await.unwrap();
        let content = format!("secret\nLVK question: {id}\nLVK question answer: {command_id}");
        let command = AgentRunPortCommandEnvelope {
            schema_version: 1,
            command_id,
            idempotency_key: format!("question:{id}:{command_id}"),
            agent_run_id: f.request.agent_run_id,
            correlation_id: command_id,
            created_at: Utc::now(),
            command: AgentRunPortCommand::Steer {
                content: content.clone(),
            },
        };
        AgentRunCommandRecord::enqueue(&f.pool, &command)
            .await
            .unwrap();
        AgentRunCommandRecord::claim(&f.pool, command_id)
            .await
            .unwrap();
        assert!(f.take().is_empty());
        if i == 2 {
            delayed = Some(command_id);
            continue;
        }
        let command_id = if i == 1 {
            AgentRunCommandRecord::mark_failed(&f.pool, command_id, "unconfirmed")
                .await
                .unwrap();
            assert!(f.take().is_empty());
            let retry = Uuid::new_v4();
            let retry_command = AgentRunPortCommandEnvelope {
                command_id: retry,
                idempotency_key: format!("question:{id}:{retry}"),
                command: AgentRunPortCommand::Steer {
                    content: format!(
                        "secret\0青\nLVK question: {id}\nLVK question answer: {retry}"
                    ),
                },
                ..command
            };
            AgentRunCommandRecord::admit(
                &f.pool,
                &retry_command,
                CommandTarget {
                    retry_of: Some(command_id),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            AgentRunCommandRecord::claim(&f.pool, retry).await.unwrap();
            assert!(f.take().is_empty());
            retry
        } else {
            f.batch(vec![Payload::Message {
                message: CanonicalMessage {
                    message_id: command_id,
                    role: AgentRuntimeMessageRole::User,
                    content,
                },
                final_output: false,
            }])
            .await;
            assert_eq!(f.issued.lock().unwrap().len(), 1);
            command_id
        };
        assert!(
            AgentRunCommandRecord::mark_delivered(&f.pool, command_id)
                .await
                .unwrap()
        );
        assert!(
            !AgentRunCommandRecord::mark_delivered(&f.pool, command_id)
                .await
                .unwrap()
        );
        let events = f.take();
        assert_eq!(names(&events), ["question.answered"]);
        assert_eq!(events[0]["question_ids"], json!([id]));
    }
    assert!(f.take().is_empty());
    f.batch(vec![Payload::LifecycleChanged {
        status: Status::Succeeded,
    }])
    .await;
    let events = f.take();
    assert_eq!(names(&events), ["issue.status_changed", "run.succeeded"]);
    assert!(
        AgentRunCommandRecord::mark_delivered(&f.pool, delayed.unwrap())
            .await
            .unwrap()
    );
    let events = f.take();
    assert_eq!(names(&events), ["question.answered"]);
    assert_eq!(events[0]["question_ids"], json!([ids[2]]));
}

#[tokio::test]
async fn replacement_does_not_expire_open_questions_or_replay_unowned_starts() {
    let mut f = Fixture::new(ExecutionMode::Plan).await;
    let workspace = f.request.workspace.workspace_id;
    let issue = domain_events::workspace_issue(&mut f.pool.acquire().await.unwrap(), workspace)
        .await
        .unwrap()
        .unwrap();
    unlink_workspace_from_issue(&f.pool, workspace)
        .await
        .unwrap();
    f.start().await;
    assert!(f.take().is_empty());

    sqlx::query(
        "INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)",
    )
    .bind(workspace)
    .bind(issue.project_id)
    .bind(issue.issue_id)
    .execute(&f.pool)
    .await
    .unwrap();
    f.start().await;
    assert!(!names(&f.take()).contains(&"run.started"));
    f.batch(vec![Payload::InputRequested {
        input_id: "unanswered".into(),
        prompt: "secret".into(),
        provider_metadata: None,
    }])
    .await;
    assert_eq!(names(&f.take()), ["question.requested"]);
    f.retry().await;
    AgentRunRecord::persist_retry_attempt_before_launch(&f.pool, &f.request, &f.attempt)
        .await
        .unwrap();
    assert!(f.take().is_empty());
}

#[tokio::test]
async fn cancellation_keeps_individual_question_and_approval_outcomes_across_pages() {
    for page_size in [1, usize::MAX] {
        let f = Fixture::new(ExecutionMode::Code).await;
        f.start().await;
        f.take();
        let mut exchange = vec![Payload::LifecycleChanged {
            status: Status::Cancelling,
        }];
        exchange.extend(f.frames(vec![
            json!({"type":"input_requested","input_id":"delivered"}),
            json!({"type":"input_requested","input_id":"closed"}),
            json!({"type":"input_requested","input_id":"unknown"}),
            json!({"type":"input_requested","input_id":"open"}),
            json!({"type":"approval_requested","approval_id":"allow"}),
            json!({"type":"approval_requested","approval_id":"deny"}),
            json!({"type":"approval_requested","approval_id":"timeout"}),
            json!({"type":"approval_requested","approval_id":"missing"}),
            json!({"type":"input_resolved","input_id":"delivered","answered":true}),
            json!({"type":"input_resolved","input_id":"closed","answered":false}),
            json!({"type":"input_resolved","input_id":"unknown"}),
            json!({"type":"approval_resolved","approval_id":"allow","approved":true,"explicit":true}),
            json!({"type":"approval_resolved","approval_id":"deny","approved":false,"explicit":true}),
            json!({"type":"approval_resolved","approval_id":"timeout","approved":false,"explicit":false}),
            json!({"type":"approval_resolved","approval_id":"missing","explicit":true}),
        ]).into_iter().map(|e| e.payload));
        exchange.push(Payload::LifecycleChanged {
            status: Status::Cancelled,
        });
        for page in exchange.chunks(page_size) {
            f.batch(page.to_vec()).await;
        }
        let events = f.take();
        let facts = events
            .iter()
            .filter(|e| e["event_type"] != "issue.status_changed")
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(
            names(&facts),
            [
                "question.requested",
                "question.requested",
                "question.requested",
                "question.requested",
                "approval.requested",
                "approval.requested",
                "approval.requested",
                "approval.requested",
                "question.answered",
                "question.expired",
                "approval.resolved",
                "approval.resolved",
                "run.cancelled"
            ]
        );
        assert!(facts[..12].iter().all(|e| e["run_status"] == "cancelling"));
        assert_eq!(facts[8]["question_ids"], json!(["delivered"]));
        assert_eq!(facts[9]["question_ids"], json!(["closed"]));
        assert_eq!(facts[10]["approval_id"], "allow");
        assert_eq!(facts[10]["approved"], true);
        assert_eq!(facts[11]["approval_id"], "deny");
        assert_eq!(facts[11]["approved"], false);
    }
}

impl Fixture {
    async fn reserve_answer(&self) -> (String, AgentRunPortCommandEnvelope) {
        self.start().await;
        self.take();
        self.batch(vec![Payload::ProviderExtension {
            provider_namespace: "codex".into(),
            provider_event: "async_questions".into(),
            payload: json!({"schema_version":1,"message_id":Uuid::new_v4(),"questions":[{"title":"secret"}]}),
        }]).await;
        let requested = self.take();
        let id = requested[0]["question_ids"][0].as_str().unwrap().to_owned();
        let command_id = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_question_answers(question_id,session_id,request_id,actor,answer) VALUES(?,?,?,'actor','secret')")
            .bind(&id).bind(self.request.session_id).bind(command_id).execute(&self.pool).await.unwrap();
        let command = AgentRunPortCommandEnvelope {
            schema_version: 1,
            command_id,
            idempotency_key: format!("question:{id}:{command_id}"),
            agent_run_id: self.request.agent_run_id,
            correlation_id: command_id,
            created_at: Utc::now(),
            command: AgentRunPortCommand::Steer {
                content: format!("secret\nLVK question: {id}\nLVK question answer: {command_id}"),
            },
        };
        AgentRunCommandRecord::enqueue(&self.pool, &command)
            .await
            .unwrap();
        (id, command)
    }

    async fn record_steer(&self, command: &AgentRunPortCommandEnvelope, sequence: u64) {
        let AgentRunPortCommand::Steer { content } = &command.command else {
            unreachable!()
        };
        let message = AgentEventEnvelope {
            event_id: command.command_id,
            timestamp: command.created_at,
            payload: Payload::Message {
                message: CanonicalMessage {
                    message_id: command.command_id,
                    role: AgentRuntimeMessageRole::User,
                    content: content.clone(),
                },
                final_output: false,
            },
            ..event(&self.request, &self.attempt, sequence)
        };
        for _ in 0..2 {
            AgentEventRecord::append_and_project(&self.pool, &message)
                .await
                .unwrap()
                .publish(&self.pool);
        }
    }
}

#[tokio::test]
async fn late_answer_evidence_closes_a_retry_waiting_for_host_access() {
    let f = Fixture::new(ExecutionMode::Plan).await;
    let (id, original) = f.reserve_answer().await;
    AgentRunCommandRecord::claim(&f.pool, original.command_id)
        .await
        .unwrap();
    AgentRunCommandRecord::close_interrupted(&f.pool)
        .await
        .unwrap();
    let retry = Uuid::new_v4();
    let command = AgentRunPortCommandEnvelope {
        command_id: retry,
        idempotency_key: format!("question:{id}:{retry}"),
        command: AgentRunPortCommand::Steer {
            content: format!("secret\nLVK question: {id}\nLVK question answer: {retry}"),
        },
        ..original.clone()
    };
    AgentRunCommandRecord::admit(
        &f.pool,
        &command,
        CommandTarget {
            retry_of: Some(original.command_id),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    AgentRunCommandRecord::claim(&f.pool, retry).await.unwrap();
    for available in [true, false] {
        if !available {
            f.record_steer(&original, 3).await;
        }
        let mut conn = f.pool.acquire().await.unwrap();
        assert_eq!(
            AgentRunCommandRecord::pending_async_delivery(&mut conn, retry)
                .await
                .unwrap()
                .is_some(),
            available
        );
    }
}

#[tokio::test]
async fn async_delivery_and_close_resolve_once_in_either_order() {
    #[derive(Debug, PartialEq)]
    enum Evidence {
        Steer,
        Ack,
        Failed,
        LostAck,
    }
    use Evidence::*;
    for (status, close_first, evidence) in [
        (Status::Succeeded, false, Steer),
        (Status::Succeeded, true, Steer),
        (Status::Succeeded, true, Failed),
        (Status::Failed, false, Failed),
        (Status::Failed, true, LostAck),
        (Status::Cancelling, true, Steer),
        (Status::Cancelling, true, Failed),
        (Status::Cancelled, true, Ack),
        (Status::Cancelled, false, Failed),
    ] {
        let f = Fixture::new(ExecutionMode::Plan).await;
        let (id, command) = f.reserve_answer().await;
        let key = command.command_id;
        AgentRunCommandRecord::claim(&f.pool, key).await.unwrap();
        let close = Payload::LifecycleChanged { status };
        if close_first {
            f.batch(vec![close.clone()]).await;
            assert!(
                f.issued
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|e| !e.name().starts_with("question."))
            );
        }
        if matches!(evidence, Steer | LostAck) {
            f.record_steer(&command, if close_first { 4 } else { 3 })
                .await;
        }
        match evidence {
            Steer | Ack => assert!(
                AgentRunCommandRecord::mark_delivered(&f.pool, key)
                    .await
                    .unwrap()
            ),
            Failed | LostAck => assert!(
                AgentRunCommandRecord::mark_failed(&f.pool, key, "unconfirmed")
                    .await
                    .unwrap()
            ),
        }
        if !close_first {
            f.batch(vec![close]).await;
        }
        if status == Status::Cancelling {
            f.batch(vec![Payload::LifecycleChanged {
                status: Status::Cancelled,
            }])
            .await;
        }
        assert!(
            !AgentRunCommandRecord::mark_delivered(&f.pool, key)
                .await
                .unwrap()
        );
        assert!(
            !AgentRunCommandRecord::mark_failed(&f.pool, key, "duplicate")
                .await
                .unwrap()
        );
        let items = f.take();
        let names = names(&items);
        assert_eq!(names.iter().filter(|n| n.starts_with("run.")).count(), 1);
        let questions: Vec<_> = items
            .iter()
            .filter(|e| e["event_type"].as_str().unwrap().starts_with("question."))
            .collect();
        if evidence == Failed {
            assert!(questions.is_empty());
        } else {
            assert_eq!(questions.len(), 1);
            assert_eq!(questions[0]["question_ids"], json!([id]));
            assert_eq!(questions[0]["event_type"], "question.answered");
        }
    }
}

#[tokio::test]
async fn async_answer_is_bound_to_its_attempt_even_after_replacement() {
    for (claimed, delivered) in [(false, false), (true, false), (true, true)] {
        let mut f = Fixture::new(ExecutionMode::Plan).await;
        let (id, command) = f.reserve_answer().await;
        let key = command.command_id;
        let attempt = f.attempt.run_attempt_id;
        if claimed {
            AgentRunCommandRecord::claim(&f.pool, key).await.unwrap();
        }
        f.retry().await;
        if !claimed {
            assert!(AgentRunCommandRecord::claim(&f.pool, key).await.is_err());
        } else {
            assert!(f.take().is_empty());
            if delivered {
                assert!(
                    AgentRunCommandRecord::mark_delivered(&f.pool, key)
                        .await
                        .unwrap()
                );
            } else {
                assert!(
                    AgentRunCommandRecord::mark_failed(&f.pool, key, "interrupted")
                        .await
                        .unwrap()
                );
            }
        }
        let events = f.take();
        if delivered {
            assert_eq!(names(&events), ["question.answered"]);
            assert_eq!(events[0]["question_ids"], json!([id]));
            assert_eq!(events[0]["run_attempt_id"], json!(attempt));
        } else {
            assert!(events.is_empty());
        }
        f.start().await;
        f.batch(vec![Payload::LifecycleChanged {
            status: Status::Succeeded,
        }])
        .await;
        assert!(!names(&f.take()).iter().any(|n| n.starts_with("question.")));
    }
}
