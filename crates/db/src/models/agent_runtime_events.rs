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
    replaced: bool,
}

async fn context(db: &mut SqliteConnection, attempt: Uuid) -> sqlx::Result<Option<Context>> {
    let (run_id, session_id, workspace_id, execution_mode, run_status, replaced): (
        Uuid,
        Uuid,
        Uuid,
        String,
        String,
        bool,
    ) = sqlx::query_as(
        "SELECT r.id, r.session_id, r.workspace_id, COALESCE(r.execution_mode,'unknown'), a.status,
                EXISTS(SELECT 1 FROM agent_run_attempts newer
                        WHERE newer.agent_run_id=r.id AND newer.attempt_number>a.attempt_number)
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
        .map(|scope| Context {
            run,
            scope,
            replaced,
        }))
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
    let Context { mut run, scope, .. } = capture(context(db, attempt).await)?;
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
        let native = if let Some(ctx) = &context
            && !ctx.replaced
            && events.iter().any(|event| match &event.payload {
                Payload::InputRequested { .. }
                | Payload::InputResolved { .. }
                | Payload::ApprovalRequested { .. }
                | Payload::ApprovalResolved { .. } => true,
                Payload::LifecycleChanged { status } => status.is_terminal(),
                _ => false,
            }) {
            NativeRequests::load(db, ctx.run.run_attempt_id).await
        } else {
            NativeRequests::default()
        };
        Self {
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
        let same_attempt = previous.1 == Some(event.run_attempt_id);
        let finished = ctx.replaced || (same_attempt && previous.0.is_terminal());
        let cancelling = same_attempt && previous.0 == Status::Cancelling;
        let detail = match &event.payload {
            // Recoverable provider observations are progress/errors. Only an
            // applied canonical terminal closes this attempt. A subsequent
            // explicit Retry has its own identity and canonical event UUID.
            Payload::LifecycleChanged { status }
                if status.is_terminal() || *status == Status::Cancelling =>
            {
                // Cancelling can overtake the host's already written answer.
                // The host drains its output before recording the terminal.
                if !finished && status.is_terminal() {
                    for detail in self.native.expire_native(&run) {
                        self.facts.push((Uuid::new_v4(), event.timestamp, detail));
                    }
                }
                if !finished && !cancelling {
                    for detail in NativeRequests::expired_async(db, &run).await {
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
                explicit,
                ..
            } => {
                if !self.native.approvals.remove(approval_id) || *explicit != Some(true) {
                    return;
                }
                Detail::ApprovalResolved {
                    kind: "approval".into(),
                    run,
                    approval_id: approval_id.clone(),
                    approved: *approved,
                }
            }
            // The command claimed its answer while the attempt was open.
            // Its successful Steer can commit after another observer closed it.
            Payload::Message { message, .. }
                if message.role == AgentRuntimeMessageRole::User
                    && message
                        .content
                        .ends_with(&format!("\nLVK question answer: {}", message.message_id)) =>
            {
                let Some((attempt, id)) = pending_delivery(db, message.message_id, true).await
                else {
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
            // Both halves of a native exchange can arrive during cancellation.
            // Match the history restored by NativeRequests until the attempt ends.
            _ if finished => return,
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
            _ if cancelling => return,
            Payload::ApprovalRequested { approval_id, .. }
                if self.native.approvals.insert(approval_id.clone()) =>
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
// uncertain. Only the host's send result or the end of the attempt settles it.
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

    fn expire_native(&mut self, run: &Run) -> Vec<Detail> {
        expired_questions(run, BLOCKING, std::mem::take(&mut self.questions))
    }

    async fn expired_async(db: &mut SqliteConnection, run: &Run) -> Vec<Detail> {
        // A reservation is not a claim. Only an actual in-flight answer defers
        // expiration. The last such command to finish owns its resolution.
        let unanswered: Vec<String> = capture(
            sqlx::query_scalar(concat!(
                include_str!("question_commands.sql"),
                ", question_attempts AS (SELECT * FROM agent_run_attempts WHERE id=?) ",
                include_str!("pending_async_questions.sql"),
                "SELECT DISTINCT q.id FROM pending_async_questions q
                  WHERE length(trim(q.title))>0 AND coalesce(q.sending,0)=0"
            ))
            .bind(run.run_attempt_id)
            .fetch_all(db)
            .await,
        );
        expired_questions(run, ASYNC, unanswered)
    }
}

fn expired_questions(run: &Run, kind: &str, ids: impl IntoIterator<Item = String>) -> Vec<Detail> {
    ids.into_iter()
        .map(|id| Detail::QuestionExpired {
            run: run.clone(),
            kind: kind.into(),
            question_ids: vec![id],
        })
        .collect()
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
        && let Some(Context { run, scope, .. }) = capture(context(db, attempt).await)
        && (active(&run) || run.run_status == "cancelling")
    {
        let mut details = NativeRequests::load(db, attempt).await.expire_native(&run);
        if active(&run) {
            details.extend(NativeRequests::expired_async(db, &run).await);
        }
        return details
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

// Read the same evidence for a canonical Steer, its ACK and interrupted
// delivery. This is always called *before* changing the command or history.
// Already delivered answers cannot settle again, even via an explicit retry.
// The current claim is still counted in sending. Only the last failure can
// expire a question, while any one successful delivery can answer it.
async fn pending_delivery(
    db: &mut SqliteConnection,
    command: Uuid,
    success: bool,
) -> Option<(Uuid, String)> {
    capture(sqlx::query_as(concat!(
        include_str!("question_commands.sql"),
        ", delivery AS (SELECT * FROM question_commands WHERE command_id=? AND delivery_status='delivering'),
         question_attempts AS (SELECT a.* FROM agent_run_attempts a JOIN delivery d ON d.run_attempt_id=a.id) ",
        include_str!("pending_async_questions.sql"),
        "SELECT q.run_attempt_id,q.id FROM pending_async_questions q
          JOIN delivery d ON d.question_id=q.id AND d.run_attempt_id=q.run_attempt_id
          WHERE length(trim(q.title))>0 AND (? OR q.sending=1)"
    )).bind(command).bind(success).fetch_optional(db).await)
}

pub(super) async fn command_result(
    pool: &SqlitePool,
    db: &mut SqliteConnection,
    command: Uuid,
    success: bool,
) -> Option<Event> {
    if !domain_events::enabled(pool) {
        return None;
    }
    let (attempt, id) = pending_delivery(db, command, success).await?;
    let Context {
        run,
        scope,
        replaced,
    } = capture(context(db, attempt).await)?;
    if success {
        Some(scope.event(Detail::QuestionAnswered {
            run,
            kind: ASYNC.into(),
            question_ids: vec![id],
        }))
    } else if !active(&run) || replaced {
        Some(scope.event(Detail::QuestionExpired {
            run,
            kind: ASYNC.into(),
            question_ids: vec![id],
        }))
    } else {
        None
    }
}
