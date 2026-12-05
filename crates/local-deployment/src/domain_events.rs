//! Selected live events derived from committed AgentRun state.
use std::sync::Arc;

use chrono::{DateTime, Utc};
use executors::runtime::{AgentEventEnvelope, AgentEventPayload, AgentRunStatus};
use futures::future::BoxFuture;
use uuid::Uuid;

pub type DomainEventPublisher =
    Arc<dyn Fn(Vec<DomainEvent>) -> BoxFuture<'static, ()> + Send + Sync>;

pub struct DomainEvent {
    pub run_id: Uuid,
    pub attempt_id: Uuid,
    pub workspace_id: Uuid,
    pub session_id: Uuid,
    pub occurred_at: DateTime<Utc>,
    pub kind: DomainEventKind,
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub enum DomainEventKind {
    Started,
    Finished(AgentRunStatus),
    BlockingQuestion(String),
    NonBlockingQuestion(String),
    QuestionBatch(String),
    Approval(String),
}

impl DomainEvent {
    pub(crate) fn from_committed(
        event: &AgentEventEnvelope,
        workspace_id: Uuid,
        process_started: bool,
    ) -> Option<Self> {
        let kind = match &event.payload {
            AgentEventPayload::LifecycleChanged {
                status: AgentRunStatus::Running,
            } if process_started => DomainEventKind::Started,
            AgentEventPayload::LifecycleChanged { status } if status.is_terminal() => {
                DomainEventKind::Finished(*status)
            }
            AgentEventPayload::InputRequested {
                input_id,
                provider_metadata,
                ..
            } => {
                if provider_metadata
                    .as_ref()
                    .and_then(|metadata| metadata.pointer("/params/isBlocking"))
                    == Some(&serde_json::Value::Bool(false))
                {
                    DomainEventKind::NonBlockingQuestion(input_id.clone())
                } else {
                    DomainEventKind::BlockingQuestion(input_id.clone())
                }
            }
            AgentEventPayload::ApprovalRequested { approval_id, .. } => {
                DomainEventKind::Approval(approval_id.clone())
            }
            AgentEventPayload::ProviderExtension {
                provider_namespace,
                provider_event,
                payload,
            } if provider_namespace == "codex"
                && provider_event == "async_questions"
                && payload["schema_version"].as_u64() == Some(1)
                && payload["questions"]
                    .as_array()
                    .is_some_and(|questions| !questions.is_empty()) =>
            {
                DomainEventKind::QuestionBatch(payload["message_id"].as_str()?.into())
            }
            _ => return None,
        };
        Some(Self {
            run_id: event.agent_run_id,
            attempt_id: event.run_attempt_id,
            workspace_id,
            session_id: event.session_id,
            occurred_at: event.timestamp,
            kind,
        })
    }
}
