//! Selected live events derived from committed AgentRun state.

use chrono::{DateTime, Utc};
use db::domain_events::{Detail, Event, QuestionSource};
use executors::runtime::AgentRunStatus;
use uuid::Uuid;

pub(super) struct DomainEvent {
    pub(super) run_id: Uuid,
    pub(super) attempt_id: Uuid,
    pub(super) workspace_id: Uuid,
    pub(super) session_id: Uuid,
    pub(super) occurred_at: DateTime<Utc>,
    pub(super) kind: DomainEventKind,
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub(super) enum DomainEventKind {
    Started,
    Finished(AgentRunStatus),
    BlockingQuestion(String),
    NonBlockingQuestion(String),
    QuestionBatch(String),
    Approval(String),
}

impl DomainEvent {
    /// Web Push is a human view of the same committed facts. Non-blocking
    /// native input and an async message batch use different action checks.
    pub(super) fn from_committed(event: &Event) -> Option<Self> {
        use DomainEventKind::*;
        let (run, kind) = match &event.detail {
            Detail::RunStarted { run } => (run, Started),
            Detail::RunSucceeded { run } => (run, Finished(AgentRunStatus::Succeeded)),
            Detail::RunCancelled { run } => (run, Finished(AgentRunStatus::Cancelled)),
            Detail::RunFailed { run } => (
                run,
                Finished(match run.run_status.as_str() {
                    "crashed" => AgentRunStatus::Crashed,
                    "audit_failed" => AgentRunStatus::AuditFailed,
                    _ => AgentRunStatus::Failed,
                }),
            ),
            Detail::QuestionRequested {
                run,
                source,
                question_ids,
                ..
            } => {
                let kind = match source {
                    QuestionSource::Batch(message) => QuestionBatch(message.clone()),
                    QuestionSource::NonBlocking => {
                        NonBlockingQuestion(question_ids.first()?.clone())
                    }
                    QuestionSource::Blocking => BlockingQuestion(question_ids.first()?.clone()),
                };
                (run, kind)
            }
            Detail::ApprovalRequested {
                run, approval_id, ..
            } => (run, Approval(approval_id.clone())),
            _ => return None,
        };
        Some(Self {
            run_id: run.run_id,
            attempt_id: run.run_attempt_id,
            workspace_id: run.workspace_id,
            session_id: run.session_id,
            occurred_at: event.occurred_at,
            kind,
        })
    }
}

#[cfg(test)]
#[test]
fn committed_requests_preserve_push_actionability_without_public_metadata() {
    use db::domain_events::Run;
    let run = Run {
        workspace_id: Uuid::new_v4(),
        session_id: Uuid::new_v4(),
        run_id: Uuid::new_v4(),
        run_attempt_id: Uuid::new_v4(),
        execution_mode: "plan".into(),
        run_status: "running".into(),
    };
    for source in [
        QuestionSource::Blocking,
        QuestionSource::NonBlocking,
        QuestionSource::Batch("private:message".into()),
    ] {
        let event = Event::new(
            Uuid::new_v4(),
            Detail::QuestionRequested {
                run: run.clone(),
                kind: if matches!(source, QuestionSource::Batch(_)) {
                    "async_specification"
                } else {
                    "blocking_specification"
                }
                .into(),
                question_ids: vec!["first".into()],
                source: source.clone(),
            },
        );
        let push = DomainEvent::from_committed(&event).unwrap();
        match (source, push.kind) {
            (QuestionSource::Blocking, DomainEventKind::BlockingQuestion(id))
            | (QuestionSource::NonBlocking, DomainEventKind::NonBlockingQuestion(id)) => {
                assert_eq!(id, "first")
            }
            (QuestionSource::Batch(message), DomainEventKind::QuestionBatch(id)) => {
                assert_eq!(id, message)
            }
            other => panic!("incorrect Push kind: {other:?}"),
        }
        assert!(
            serde_json::to_value(&event)
                .unwrap()
                .get("source")
                .is_none()
        );
        assert!(event.mcp_payload().get("source").is_none());
    }
}
