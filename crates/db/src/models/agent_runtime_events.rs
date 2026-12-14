//! Public Run facts are collected inside the writer's snapshot and released
//! only after its commit. Capture is best effort and never changes projection.
use chrono::{DateTime, Utc};
use executors::runtime::{
    AgentEventEnvelope, AgentEventPayload as Payload, AgentRunStatus as Status,
    AgentRuntimeMessageRole, ReducerApply,
};
use sqlx::{SqliteConnection, SqlitePool};
use uuid::Uuid;

use crate::domain_events::{self, Detail, Event, Run, Scope, capture};

const BLOCKING: &str = "blocking_specification";
const ASYNC: &str = "async_specification";

async fn context(db: &mut SqliteConnection, attempt: Uuid) -> sqlx::Result<Option<(Run, Scope)>> {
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
        .map(|scope| (run, scope)))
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
    let (mut run, scope) = capture(context(db, attempt).await)?;
    let started: bool = capture(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent_run_attempts a JOIN agent_process_registry p ON p.run_attempt_id=a.id
          WHERE a.agent_run_id=? AND p.process_started_at IS NOT NULL)"
    ).bind(run.run_id).fetch_optional(db).await)?;
    if started {
        return None;
    }
    run.run_status = "running".into();
    let mut event = scope.event(Detail::RunStarted { run });
    event.occurred_at = at;
    Some(event)
}

pub(super) struct Projection {
    context: Option<(Run, Scope)>,
    facts: Vec<(Uuid, DateTime<Utc>, Detail)>,
}

impl Projection {
    pub(super) async fn new(
        pool: &SqlitePool,
        db: &mut SqliteConnection,
        events: &[AgentEventEnvelope],
    ) -> Self {
        let candidate = events.iter().find(|event| match &event.payload {
            Payload::Message { message, .. } => {
                message.role == AgentRuntimeMessageRole::User
                    && message.content.contains("\nLVK question answer: ")
            }
            Payload::ProviderExtension { provider_event, .. } => {
                provider_event == "async_questions"
            }
            Payload::InputRequested { .. }
            | Payload::InputResolved { .. }
            | Payload::ApprovalRequested { .. }
            | Payload::ApprovalResolved { .. }
            | Payload::LifecycleChanged { .. } => true,
            _ => false,
        });
        let context = if let Some(event) = candidate
            && domain_events::enabled(pool)
        {
            capture(context(db, event.run_attempt_id).await)
        } else {
            None
        };
        Self {
            context,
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
        let Some((base, _)) = &self.context else {
            return;
        };
        let run = Run {
            run_status: super::enum_string("run_status", status).expect("unit variant"),
            ..base.clone()
        };
        let already_closed = previous.1 == Some(event.run_attempt_id)
            && (previous.0.is_terminal() || previous.0 == Status::Cancelling);
        let detail = match &event.payload {
            // Recoverable provider observations are progress/errors. Only an
            // applied canonical terminal closes this attempt. A subsequent
            // explicit Retry has its own identity and canonical event UUID.
            Payload::LifecycleChanged { status }
                if status.is_terminal() || *status == Status::Cancelling =>
            {
                if !already_closed {
                    for detail in expired(db, &run).await {
                        self.facts.push((Uuid::new_v4(), event.timestamp, detail));
                    }
                }
                match status {
                    Status::Succeeded => Detail::RunSucceeded { run },
                    Status::Cancelled => Detail::RunCancelled { run },
                    Status::Failed | Status::Crashed | Status::AuditFailed => {
                        Detail::RunFailed { run }
                    }
                    _ => return,
                }
            }
            Payload::ApprovalResolved {
                approval_id,
                approved,
                explicit: Some(true),
                ..
            } if pending_native(db, &run, true).await.contains(approval_id) => {
                Detail::ApprovalResolved {
                    kind: "approval".into(),
                    run,
                    approval_id: approval_id.clone(),
                    approved: *approved,
                }
            }
            _ if already_closed => return,
            Payload::InputRequested { input_id, .. }
                if !pending_native(db, &run, false).await.contains(input_id) =>
            {
                Detail::QuestionRequested {
                    run,
                    kind: BLOCKING.into(),
                    question_ids: vec![input_id.clone()],
                }
            }
            Payload::InputResolved { input_id, answered }
                if pending_native(db, &run, false).await.contains(input_id) =>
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
                if !pending_native(db, &run, true).await.contains(approval_id) =>
            {
                Detail::ApprovalRequested {
                    kind: "approval".into(),
                    run,
                    approval_id: approval_id.clone(),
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
                    question_ids,
                }
            }
            Payload::Message { message, .. }
                if message.role == AgentRuntimeMessageRole::User
                    && message
                        .content
                        .ends_with(&format!("\nLVK question answer: {}", message.message_id)) =>
            {
                let Some(id) = delivered_question(db, message.message_id, Some(&run)).await else {
                    return;
                };
                if !message.content.ends_with(&format!(
                    "\nLVK question: {id}\nLVK question answer: {}",
                    message.message_id
                )) {
                    return;
                }
                Detail::QuestionAnswered {
                    run,
                    kind: ASYNC.into(),
                    question_ids: vec![id],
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
        let Some((_, mut scope)) = self.context else {
            return Vec::new();
        };
        let mut events = domain_events::status_change(db, scope.issue.clone()).await;
        if let Some(event) = events.first() {
            scope.issue.clone_from(&event.issue);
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

// A submitted command can hide a question in the UI while dispatch is
// uncertain. Only the waiter's actual resolution settles it for publication.
async fn pending_native(db: &mut SqliteConnection, run: &Run, approval: bool) -> Vec<String> {
    let (requested, resolved, key) = if approval {
        (
            "approval_requested",
            "approval_resolved",
            "$.payload.data.approval_id",
        )
    } else {
        (
            "input_requested",
            "input_resolved",
            "$.payload.data.input_id",
        )
    };
    capture(
        sqlx::query_scalar(
            "SELECT json_extract(event_envelope, ?1) AS request_id FROM agent_events
             WHERE run_attempt_id=?2 AND json_extract(event_envelope,'$.payload.type') IN (?3,?4)
             GROUP BY request_id
             HAVING MAX(sequence) FILTER (WHERE json_extract(event_envelope,'$.payload.type')=?3)
                  > COALESCE(MAX(sequence) FILTER (WHERE json_extract(event_envelope,'$.payload.type')=?4),0)",
        )
        .bind(key)
        .bind(run.run_attempt_id)
        .bind(requested)
        .bind(resolved)
        .fetch_all(db)
        .await,
    )
}

async fn pending_async(db: &mut SqliteConnection, attempt: Uuid) -> Vec<String> {
    capture(
        sqlx::query_scalar(concat!(
            include_str!("question_commands.sql"),
            ", question_attempts AS (SELECT * FROM agent_run_attempts WHERE id=?) ",
            include_str!("pending_async_questions.sql"),
            "SELECT DISTINCT id FROM pending_async_questions WHERE length(trim(title))>0"
        ))
        .bind(attempt)
        .fetch_all(db)
        .await,
    )
}

async fn expired(db: &mut SqliteConnection, run: &Run) -> Vec<Detail> {
    let mut details = Vec::new();
    for (kind, ids) in [
        (BLOCKING, pending_native(db, run, false).await),
        (ASYNC, pending_async(db, run.run_attempt_id).await),
    ] {
        for id in ids {
            details.push(Detail::QuestionExpired {
                run: run.clone(),
                kind: kind.into(),
                question_ids: vec![id],
            });
        }
    }
    details
}

pub(super) async fn replaced(
    pool: &SqlitePool,
    db: &mut SqliteConnection,
    run_id: Uuid,
) -> Vec<Event> {
    if !domain_events::enabled(pool) {
        return Vec::new();
    }
    let attempt = capture(
        sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM agent_run_attempts WHERE agent_run_id=? ORDER BY attempt_number DESC LIMIT 1"
        ).bind(run_id).fetch_optional(&mut *db).await
    );
    if let Some(attempt) = attempt
        && let Some((run, scope)) = capture(context(db, attempt).await)
        && active(&run)
    {
        return expired(db, &run)
            .await
            .into_iter()
            .map(|detail| scope.event(detail))
            .collect();
    }
    Vec::new()
}

fn active(run: &Run) -> bool {
    matches!(
        run.run_status.as_str(),
        "pending" | "starting" | "running" | "awaiting_input" | "awaiting_approval"
    )
}

async fn delivered_question(
    db: &mut SqliteConnection,
    command: Uuid,
    expected: Option<&Run>,
) -> Option<String> {
    let (id, run_id): (String, Uuid) = capture(
        sqlx::query_as(concat!(
            include_str!("question_commands.sql"),
            "SELECT question_id, agent_run_id FROM question_commands
             WHERE command_id=? AND delivery_status='delivering'"
        ))
        .bind(command)
        .fetch_optional(&mut *db)
        .await,
    )?;
    let attempt: Uuid = id.split(':').next()?.parse().ok()?;
    if expected.is_some_and(|run| run.run_attempt_id != attempt || run.run_id != run_id)
        || !pending_async(db, attempt).await.contains(&id)
    {
        return None;
    }
    Some(id)
}

pub(super) async fn command_ack(
    pool: &SqlitePool,
    db: &mut SqliteConnection,
    command: Uuid,
) -> Option<Event> {
    if !domain_events::enabled(pool) {
        return None;
    }
    let id = delivered_question(db, command, None).await?;
    let attempt: Uuid = id.split(':').next()?.parse().ok()?;
    let (run, scope) = capture(context(db, attempt).await)?;
    active(&run).then(|| {
        scope.event(Detail::QuestionAnswered {
            run,
            kind: ASYNC.into(),
            question_ids: vec![id],
        })
    })
}
