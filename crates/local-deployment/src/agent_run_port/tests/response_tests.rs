use db::models::agent_runtime::{AsyncAnswer, CommandTarget};
use services::services::agent_runtime::AgentRunCommandService;
use tokio::time::{sleep, timeout};

use super::*;
use crate::process_host::{AuthenticatedHostCommand, HostResponse};

#[derive(Clone, Copy, PartialEq)]
enum Response {
    Async,
    Blocking,
    Approval(bool),
}

#[derive(Clone, Copy, PartialEq)]
enum Outcome {
    Accepted,
    Disconnected,
    Expired,
    Replaced,
}

async fn contend(kind: Response, outcome: Outcome) {
    let db = TempDir::new().unwrap();
    let pool = SqlitePoolOptions::new()
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(db.path().join("delivery.sqlite"))
                .create_if_missing(true)
                .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
                .busy_timeout(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    let (root, port, request, attempt) = notification_host_in(prelaunch_in(pool).await).await;
    let pool = &port.db.pool;
    let (_, _, mut page) = replay_fixture(root.path(), &request, &attempt, 123, 0, true).await;
    let mut invalid = page.pop().unwrap();
    invalid.sequence += 1; // a later journal gap must not undo Steer success
    port.apply_host_events(&request, &attempt, page)
        .await
        .unwrap();
    let event = Uuid::new_v4();
    let (payload, control) = match kind {
        Response::Async => (
            AgentEventPayload::ProviderExtension {
                provider_namespace: "codex".into(),
                provider_event: "async_questions".into(),
                payload: serde_json::json!({"schema_version":1,"message_id":"m","questions":[{"title":"Choose"}]}),
            },
            AgentRunPortCommand::Steer {
                content: "Question: Choose\nAnswer: Blue".into(),
            },
        ),
        Response::Blocking => (
            AgentEventPayload::InputRequested {
                input_id: "i".into(),
                prompt: "Choose".into(),
                provider_metadata: None,
            },
            AgentRunPortCommand::SubmitInput {
                input_id: "i".into(),
                content: "Blue".into(),
            },
        ),
        Response::Approval(approved) => (
            AgentEventPayload::ApprovalRequested {
                approval_id: "a".into(),
                tool_call_id: None,
                tool_name: "tool".into(),
            },
            AgentRunPortCommand::ResolveApproval {
                approval_id: "a".into(),
                approved,
                reason: None,
            },
        ),
    };
    port.append_event(&request, &attempt, payload, vec![], Utc::now(), Some(event))
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    sqlx::query("UPDATE agent_process_registry SET host_endpoint=?,host_token='fixture',host_protocol_version=?")
        .bind(listener.local_addr().unwrap().to_string()).bind(i64::from(HOST_PROTOCOL_VERSION)).execute(pool).await.unwrap();
    let (sent, mut notices) = tokio::sync::mpsc::unbounded_channel();
    let _guard = db::domain_events::register(
        pool,
        Arc::new(move |events| {
            for e in events {
                sent.send(e.name()).unwrap();
            }
        }),
    );
    let run = request.agent_run_id;
    let cmd = command(run, control.clone());
    let id = cmd.command_id;
    let mut target = CommandTarget {
        attempt: Some(attempt.run_attempt_id),
        ..Default::default()
    };
    if kind == Response::Async {
        target.answer = Some(AsyncAnswer {
            session_id: request.session_id,
            receipt_id: id,
            question_id: format!("{}:m:0", attempt.run_attempt_id),
            actor: "test".into(),
            answer: "Blue".into(),
        });
    } else {
        target.event = Some(event);
    }
    let admission = AgentRunCommandRecord::admit(pool, &cmd, target.clone())
        .await
        .unwrap();
    let service = AgentRunCommandService::new(pool, &port);
    let mut writer = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let stale = matches!(outcome, Outcome::Expired | Outcome::Replaced);
    let host = async {
        // Exceed the real busy timeout during claim before making a change visible.
        sleep(Duration::from_millis(5500)).await;
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT delivery_status FROM agent_run_commands")
                .fetch_one(&mut *writer)
                .await
                .unwrap(),
            "pending"
        );
        match outcome {
            Outcome::Expired => {
                sqlx::query("UPDATE agent_runs SET status='cancelling'")
                    .execute(&mut *writer)
                    .await
                    .unwrap();
            }
            Outcome::Replaced => {
                sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,attempt_number,mode,transport,schema_version,payload_version,capability_snapshot,request_envelope,status)
                SELECT randomblob(16),agent_run_id,turn_id,randomblob(16),'next',2,mode,transport,1,1,capability_snapshot,request_envelope,'starting' FROM agent_run_attempts").execute(&mut *writer).await.unwrap();
            }
            _ => {}
        }
        writer.commit().await.unwrap();
        if stale {
            return;
        }
        let (mut stream, _) = listener.accept().await.unwrap();
        let frame: AuthenticatedHostCommand = read_json_frame(&mut stream).await.unwrap();
        assert!(matches!(
            frame.command,
            HostCommand::Control { cancel: false, .. }
        ));
        let mut writer = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        if outcome == Outcome::Accepted {
            write_json_frame(
                &mut stream,
                &HostResponse {
                    host_instance_id: Uuid::new_v4(),
                    events: if kind == Response::Async {
                        vec![invalid]
                    } else {
                        vec![]
                    },
                    terminal: false,
                    error: None,
                },
            )
            .await
            .unwrap();
        }
        drop(stream);
        sleep(Duration::from_millis(5500)).await;
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT delivery_status FROM agent_run_commands")
                .fetch_one(&mut *writer)
                .await
                .unwrap(),
            "delivering"
        );
        writer.commit().await.unwrap();
    };
    let ((), result) = timeout(Duration::from_secs(20), async {
        tokio::join!(host, service.deliver_admitted(admission))
    })
    .await
    .unwrap();
    assert_eq!(result.is_ok(), outcome == Outcome::Accepted, "{result:?}");
    let (status, failure, attempts, message): (String, Option<String>, i64, bool) = sqlx::query_as(
        "SELECT delivery_status,failure_kind,delivery_attempts,EXISTS(SELECT 1 FROM agent_events WHERE event_id=command_id)
         FROM agent_run_commands WHERE command_id=?").bind(id).fetch_one(pool).await.unwrap();
    assert_eq!(attempts, i64::from(!stale));
    assert_eq!(
        status,
        if outcome == Outcome::Accepted {
            "delivered"
        } else {
            "failed"
        }
    );
    assert_eq!(
        failure.as_deref(),
        match outcome {
            Outcome::Accepted => None,
            Outcome::Disconnected => Some("unconfirmed"),
            _ => Some("undelivered"),
        }
    );
    if kind == Response::Async {
        assert_eq!(message, outcome == Outcome::Accepted);
        if message {
            assert_eq!(notices.try_recv().unwrap(), "question.answered");
        }
    }
    assert!(notices.try_recv().is_err());
    // Re-reading the original ID never authorizes a send.
    assert_eq!(
        service.dispatch_targeted(cmd, target.clone()).await.is_ok(),
        outcome == Outcome::Accepted
    );
    assert!(
        timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err()
    );
    if outcome == Outcome::Disconnected {
        let retry = command(run, control);
        assert!(
            service
                .dispatch_targeted(retry.clone(), target.clone())
                .await
                .is_err()
        );
        target.retry_of = Some(id);
        let ack = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _: AuthenticatedHostCommand = read_json_frame(&mut stream).await.unwrap();
            write_json_frame(
                &mut stream,
                &HostResponse {
                    host_instance_id: Uuid::new_v4(),
                    events: vec![],
                    terminal: false,
                    error: None,
                },
            )
            .await
            .unwrap();
        };
        let ((), result) = timeout(Duration::from_secs(4), async {
            tokio::join!(ack, service.dispatch_targeted(retry, target))
        })
        .await
        .unwrap();
        result.unwrap();
        if kind == Response::Async {
            assert_eq!(notices.try_recv().unwrap(), "question.answered");
        }
        assert!(notices.try_recv().is_err());
    }
}

#[tokio::test]
async fn busy_claim_rechecks_expiry_and_attempt() {
    tokio::join!(
        contend(Response::Async, Outcome::Expired),
        contend(Response::Blocking, Outcome::Replaced),
        contend(Response::Approval(false), Outcome::Expired)
    );
}

#[tokio::test]
async fn busy_response_retains_success() {
    tokio::join!(
        contend(Response::Async, Outcome::Accepted),
        contend(Response::Blocking, Outcome::Accepted),
        contend(Response::Approval(true), Outcome::Accepted)
    );
}

#[tokio::test]
async fn busy_response_retains_disconnect_until_explicit_retry() {
    tokio::join!(
        contend(Response::Async, Outcome::Disconnected),
        contend(Response::Blocking, Outcome::Disconnected),
        contend(Response::Approval(false), Outcome::Disconnected)
    );
}
