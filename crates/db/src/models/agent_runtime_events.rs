//! Public Run facts are collected inside the writer's snapshot and released
//! only after its commit. Capture is best effort and never changes projection.
use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use executors::runtime::{
    AgentEventEnvelope, AgentEventPayload as Payload, AgentRunStatus as Status,
    AgentRuntimeMessageRole, ReducerApply,
};
use sqlx::{SqliteConnection, SqlitePool};
use uuid::Uuid;

use crate::domain_events::{self, Detail, Event, QuestionSource, Run, Scope, capture};

const BLOCKING: &str = "blocking_specification";
const ASYNC: &str = "async_specification";

struct Context {
    run: Run,
    scope: Scope,
}

async fn context(db: &mut SqliteConnection, attempt: Uuid) -> sqlx::Result<Option<Context>> {
    let (run_id, session_id, workspace_id, execution_mode, run_status): (
        Uuid,
        Uuid,
        Uuid,
        String,
        String,
    ) = sqlx::query_as(
        "SELECT r.id, r.session_id, r.workspace_id, COALESCE(r.execution_mode,'unknown'), a.status
          FROM agent_runs r JOIN agent_run_attempts a ON a.agent_run_id = r.id WHERE a.id = ?",
    )
    .bind(attempt)
    .fetch_one(&mut *db)
    .await?;
    let run = Run {
        run_id,
        session_id,
        workspace_id,
        run_attempt_id: attempt,
        execution_mode,
        run_status,
    };
    Ok(domain_events::workspace_scope(db, workspace_id)
        .await?
        .map(|scope| Context { run, scope }))
}

// A provider's repeated Running transitions are not process starts. This check
// runs under the same writer lock as the first durable Host Started receipt,
// including when the initial launch failed before spawning a child.
pub(super) async fn first_start(
    pool: &SqlitePool,
    db: &mut SqliteConnection,
    attempt: Uuid,
    at: DateTime<Utc>,
) -> Option<Event> {
    if !domain_events::enabled(pool) {
        return None;
    }
    let Context { mut run, scope } = capture(context(db, attempt).await)?;
    let started: bool = capture(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent_run_attempts a JOIN agent_process_registry p ON p.run_attempt_id=a.id
          WHERE a.agent_run_id=? AND p.process_started_at IS NOT NULL)"
    ).bind(run.run_id).fetch_optional(db).await)?;
    if started {
        return None;
    }
    // Started is an observation, even when the cancellation was committed first.
    if run.run_status != "cancelling" {
        run.run_status = "running".into();
    }
    let mut event = scope.event(Detail::RunStarted { run });
    event.occurred_at = at;
    Some(event)
}

pub(super) struct Projection {
    pub(super) board_moved: bool,
    native: NativeRequests,
    context: Option<Context>,
    facts: Vec<(Uuid, DateTime<Utc>, Detail)>,
}

impl Projection {
    pub(super) async fn new(
        pool: &SqlitePool,
        db: &mut SqliteConnection,
        events: &[AgentEventEnvelope],
    ) -> Self {
        let native_request = |event: &AgentEventEnvelope| {
            matches!(
                event.payload,
                Payload::InputRequested { .. }
                    | Payload::InputResolved { .. }
                    | Payload::ApprovalRequested { .. }
                    | Payload::ApprovalResolved { .. }
            )
        };
        let candidate = events.iter().find(|event| match &event.payload {
            Payload::Message { message, .. } => {
                message.role == AgentRuntimeMessageRole::User
                    && message.content.contains("\nLVK question answer: ")
            }
            Payload::ProviderExtension { provider_event, .. } => {
                provider_event == "async_questions"
            }
            Payload::LifecycleChanged { .. } => true,
            _ => native_request(event),
        });
        let context = if let Some(event) = candidate
            && domain_events::enabled(pool)
        {
            capture(context(db, event.run_attempt_id).await)
        } else {
            None
        };
        let native = if let Some(ctx) = &context
            && events.iter().any(native_request)
        {
            NativeRequests::load(db, ctx.run.run_attempt_id).await
        } else {
            NativeRequests::default()
        };
        Self {
            board_moved: false,
            context,
            native,
            facts: Vec::new(),
        }
    }

    // Inspect immediately before each INSERT, so prior events in the batch
    // are visible but duplicate commands and later ACKs cannot resolve twice.
    pub(super) async fn observe(
        &mut self,
        db: &mut SqliteConnection,
        event: &AgentEventEnvelope,
        status: Status,
        previous: (Status, Option<Uuid>),
        applied: ReducerApply,
    ) {
        if !matches!(
            applied,
            ReducerApply::Applied | ReducerApply::AppliedDegraded
        ) {
            return;
        }
        let Some(ctx) = &self.context else {
            return;
        };
        let run = Run {
            run_status: super::enum_string("run_status", status).expect("unit variant"),
            ..ctx.run.clone()
        };
        let detail = match &event.payload {
            // The command claimed its answer while the attempt was open.
            // Its successful Steer can commit after another observer closed it.
            Payload::Message { message, .. }
                if message.role == AgentRuntimeMessageRole::User
                    && message
                        .content
                        .ends_with(&format!("\nLVK question answer: {}", message.message_id)) =>
            {
                let Some((attempt, id)) = pending_delivery(db, message.message_id).await else {
                    return;
                };
                if attempt != run.run_attempt_id
                    || !message.content.ends_with(&format!(
                        "\nLVK question: {id}\nLVK question answer: {}",
                        message.message_id
                    ))
                {
                    return;
                }
                Detail::QuestionAnswered {
                    run,
                    kind: ASYNC.into(),
                    question_ids: vec![id],
                }
            }
            // Match the history restored between pages. A cancellation request
            // does not close native inputs or approvals.
            _ if previous.1 == Some(event.run_attempt_id) && previous.0.is_terminal() => return,
            Payload::LifecycleChanged { .. } => match status {
                Status::Succeeded => Detail::RunSucceeded { run },
                Status::Cancelled => Detail::RunCancelled { run },
                Status::Failed | Status::Crashed | Status::AuditFailed => Detail::RunFailed { run },
                _ => return,
            },
            Payload::InputRequested {
                input_id,
                provider_metadata,
                ..
            } if self.native.questions.insert(input_id.clone()) => Detail::QuestionRequested {
                run,
                kind: BLOCKING.into(),
                source: if provider_metadata
                    .as_ref()
                    .and_then(|v| v.pointer("/params/isBlocking"))
                    == Some(&serde_json::Value::Bool(false))
                {
                    QuestionSource::NonBlocking
                } else {
                    QuestionSource::Blocking
                },
                question_ids: vec![input_id.clone()],
            },
            Payload::InputResolved { input_id, answered }
                if self.native.questions.remove(input_id) =>
            {
                let question_ids = vec![input_id.clone()];
                let kind = BLOCKING.into();
                if *answered {
                    Detail::QuestionAnswered {
                        run,
                        kind,
                        question_ids,
                    }
                } else {
                    Detail::QuestionExpired {
                        run,
                        kind,
                        question_ids,
                    }
                }
            }
            Payload::ApprovalRequested { approval_id, .. }
                if self.native.approvals.insert(approval_id.clone()) =>
            {
                Detail::ApprovalRequested {
                    kind: "approval".into(),
                    run,
                    approval_id: approval_id.clone(),
                }
            }
            Payload::ApprovalResolved {
                approval_id,
                approved,
                explicit,
                ..
            } if self.native.approvals.remove(approval_id) && *explicit == Some(true) => {
                Detail::ApprovalResolved {
                    kind: "approval".into(),
                    run,
                    approval_id: approval_id.clone(),
                    approved: *approved,
                }
            }
            Payload::ProviderExtension {
                provider_namespace,
                provider_event,
                payload,
            } if provider_namespace == "codex"
                && provider_event == "async_questions"
                && payload["schema_version"] == 1 =>
            {
                let (Some(message), Some(questions)) = (
                    payload["message_id"].as_str(),
                    payload["questions"].as_array(),
                ) else {
                    return;
                };
                let question_ids: Vec<_> = questions
                    .iter()
                    .enumerate()
                    .filter(|(_, q)| {
                        q["title"]
                            .as_str()
                            .is_some_and(|title| !title.trim().is_empty())
                    })
                    .map(|(n, _)| format!("{}:{message}:{n}", run.run_attempt_id))
                    .collect();
                if question_ids.is_empty() {
                    return;
                }
                Detail::QuestionRequested {
                    run,
                    kind: ASYNC.into(),
                    source: QuestionSource::Batch(message.into()),
                    question_ids,
                }
            }
            _ => return,
        };
        // A successful Steer is recorded with the command creation time for
        // idempotent replay. Its delivery occurred only now, after host I/O.
        let at = if matches!(event.payload, Payload::Message { .. }) {
            Utc::now()
        } else {
            event.timestamp
        };
        self.facts.push((event.event_id, at, detail));
    }

    pub(super) async fn finish(self, db: &mut SqliteConnection) -> Vec<Event> {
        let Some(Context { mut scope, .. }) = self.context else {
            return Vec::new();
        };
        let mut events = Vec::new();
        if !self.board_moved && self.facts.is_empty() {
            return events;
        }
        if let Some(old) = scope.issue.take() {
            // Triggers may move a generated card. Only a Board transition
            // produces a status notification, but all facts use the saved status.
            let Some(current) = capture(domain_events::issue(db, old.issue_id).await) else {
                return events;
            };
            if self.board_moved {
                events.extend(
                    current
                        .clone()
                        .internal_status_change_from(db, old.status_id)
                        .await,
                );
            }
            scope.issue = Some(current);
        }
        events.extend(self.facts.into_iter().map(|(id, at, detail)| {
            let mut event = scope.event(detail);
            event.event_id = id;
            event.occurred_at = at;
            event
        }));
        events
    }
}

// A submitted command can hide a question in the UI before delivery.
// Match individual requests with their recorded outcomes across journal pages.
#[derive(Default)]
struct NativeRequests {
    questions: BTreeSet<String>,
    approvals: BTreeSet<String>,
}

impl NativeRequests {
    async fn load(db: &mut SqliteConnection, attempt: Uuid) -> Self {
        let rows: Vec<(String, String)> = capture(
            sqlx::query_as(
                "SELECT json_extract(event_envelope,'$.payload.type'),
                    coalesce(json_extract(event_envelope,'$.payload.data.input_id'),
                             json_extract(event_envelope,'$.payload.data.approval_id'))
               FROM agent_events WHERE run_attempt_id=?
                AND json_extract(event_envelope,'$.payload.type') IN
                    ('input_requested','input_resolved','approval_requested','approval_resolved')
               ORDER BY sequence",
            )
            .bind(attempt)
            .fetch_all(db)
            .await,
        );
        let mut open = Self::default();
        for (kind, id) in rows {
            match kind.as_str() {
                "input_requested" => open.questions.insert(id),
                "input_resolved" => open.questions.remove(&id),
                "approval_requested" => open.approvals.insert(id),
                "approval_resolved" => open.approvals.remove(&id),
                _ => unreachable!(),
            };
        }
        open
    }
}

pub(super) async fn claim_allowed(db: &mut SqliteConnection, command: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar(concat!(
        include_str!("question_commands.sql"),
        "SELECT NOT EXISTS(
            SELECT 1 FROM question_commands c JOIN agent_run_attempts a ON a.id=c.run_attempt_id
            WHERE c.command_id=? AND (
                a.status NOT IN ('pending','starting','running','awaiting_input','awaiting_approval')
                OR EXISTS(SELECT 1 FROM agent_run_attempts newer
                           WHERE newer.agent_run_id=a.agent_run_id AND newer.attempt_number>a.attempt_number)))"
    )).bind(command).fetch_one(db).await
}

// The first durable success can be the canonical Steer or its delivery ACK.
// Inspect the same snapshot before either write to avoid a second notification.
async fn pending_delivery(db: &mut SqliteConnection, command: Uuid) -> Option<(Uuid, String)> {
    capture(sqlx::query_as(concat!(
        include_str!("question_commands.sql"),
        ", delivery AS (SELECT * FROM question_commands WHERE command_id=? AND delivery_status='delivering'),
         question_attempts AS (SELECT a.* FROM agent_run_attempts a JOIN delivery d ON d.run_attempt_id=a.id) ",
        include_str!("pending_async_questions.sql"),
        "SELECT q.run_attempt_id,q.id FROM pending_async_questions q
          JOIN delivery d ON d.question_id=q.id AND d.run_attempt_id=q.run_attempt_id
          WHERE length(trim(q.title))>0"
    )).bind(command).fetch_optional(db).await)
}

pub(super) async fn command_result(
    pool: &SqlitePool,
    db: &mut SqliteConnection,
    command: Uuid,
) -> Option<Event> {
    if !domain_events::enabled(pool) {
        return None;
    }
    let (attempt, id) = pending_delivery(db, command).await?;
    let Context { run, scope } = capture(context(db, attempt).await)?;
    Some(scope.event(Detail::QuestionAnswered {
        run,
        kind: ASYNC.into(),
        question_ids: vec![id],
    }))
}
