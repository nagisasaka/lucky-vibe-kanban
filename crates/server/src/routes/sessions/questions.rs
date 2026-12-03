//! Durable answers to Codex's nonblocking questions. Both the Workspace UI and
//! external MCP use this client of existing steering/follow-up paths.
use axum::{Extension, Json, extract::State};
use db::models::session::Session;
use deployment::Deployment;
use executors::runtime::AgentRunPortCommand;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use ts_rs::TS;
use uuid::Uuid;

use crate::{DeploymentImpl, error::ApiError, routes::agent_runs};

#[derive(Debug, Serialize, Deserialize, TS)]
pub struct PendingAgentQuestion {
    pub id: String,
    pub session_id: Uuid,
    pub agent_run_id: Uuid,
    pub workspace_id: Uuid,
    pub title: String,
    pub options: Vec<String>,
    pub delivery_status: Option<String>,
}

#[derive(Debug, Deserialize, TS)]
pub struct AnswerAgentQuestion {
    pub request_id: Uuid,
    pub question_id: String,
    pub answer: String,
    #[serde(default)]
    pub retry_unconfirmed: bool,
}

#[derive(sqlx::FromRow)]
struct AsyncQuestionRow {
    id: String,
    agent_run_id: Uuid,
    workspace_id: Uuid,
    title: String,
    options: String,
    request_id: Option<Uuid>,
}

async fn pending_snapshot(
    pool: &SqlitePool,
    session: Uuid,
    batch: Option<(Uuid, Uuid, &str)>,
) -> Result<Vec<AsyncQuestionRow>, ApiError> {
    let (run, attempt, message) = match batch {
        Some((run, attempt, message)) => (Some(run), Some(attempt), Some(message)),
        None => (None, None, None),
    };
    // Observe the latest attempt, its lifecycle, and both answer formats in
    // the same SQLite statement. A Push check uses no earlier question list.
    Ok(sqlx::query_as(
        "WITH candidates AS (
            SELECT e.agent_run_id, e.session_id, r.workspace_id, e.created_at, q.key AS ordinal,
                lower(substr(hex(a.id),1,8)||'-'||substr(hex(a.id),9,4)||'-'||
                substr(hex(a.id),13,4)||'-'||substr(hex(a.id),17,4)||'-'||
                substr(hex(a.id),21,12)) || ':' ||
                    json_extract(e.event_envelope,'$.payload.data.payload.message_id') || ':' || q.key AS id,
                CASE WHEN q.type='object' THEN CASE WHEN json_type(q.value,'$.title')='text'
                     THEN json_extract(q.value,'$.title') END END AS title,
                CASE WHEN q.type='object' THEN CASE WHEN json_type(q.value,'$.options')='array'
                     THEN json_extract(q.value,'$.options') ELSE '[]' END ELSE '[]' END AS options
            FROM agent_events e
            JOIN agent_runs r ON r.id=e.agent_run_id
            JOIN agent_run_attempts a ON a.id=e.run_attempt_id AND a.agent_run_id=r.id
            JOIN json_each(e.event_envelope,'$.payload.data.payload.questions') q
            WHERE e.session_id=?
              AND (? IS NULL OR (r.id=? AND a.id=? AND
                   json_extract(e.event_envelope,'$.payload.data.payload.message_id')=?))
              AND r.status IN ('pending','starting','running','awaiting_input','awaiting_approval')
              AND a.status IN ('pending','starting','running','awaiting_input','awaiting_approval')
              AND NOT EXISTS(SELECT 1 FROM agent_run_attempts newer
                             WHERE newer.agent_run_id=r.id AND newer.attempt_number>a.attempt_number)
              AND json_extract(e.event_envelope,'$.payload.type')='provider_extension'
              AND json_extract(e.event_envelope,'$.payload.data.provider_namespace')='codex'
              AND json_extract(e.event_envelope,'$.payload.data.provider_event')='async_questions'
              AND json_extract(e.event_envelope,'$.payload.data.payload.schema_version')=1
              AND json_type(e.event_envelope,'$.payload.data.payload.message_id')='text'
              AND json_type(e.event_envelope,'$.payload.data.payload.questions')='array'
         ), questions AS (
            SELECT *, 'Question: ' || title || char(10) || 'Answer: ' AS legacy_prefix,
                char(10) || 'LVK question answer: ' AS request_marker,
                char(10) || 'LVK question: ' || id AS question_marker
            FROM candidates WHERE title IS NOT NULL
         ), answer_messages AS (
            SELECT created_at, json_extract(event_envelope,'$.payload.data.message.content') AS content
            FROM agent_events WHERE session_id=?
              AND json_extract(event_envelope,'$.payload.type')='message'
              AND json_extract(event_envelope,'$.payload.data.message.role')='user'
            UNION ALL
            SELECT created_at, json_extract(request_envelope,'$.input.content')
            FROM agent_runs WHERE session_id=?
         )
         SELECT q.id,q.agent_run_id,q.workspace_id,q.title,q.options,a.request_id
         FROM questions q
         LEFT JOIN agent_question_answers a ON a.question_id=q.id AND a.session_id=q.session_id
         WHERE a.result IS NULL
           AND NOT EXISTS(
             SELECT 1 FROM agent_run_commands c
             WHERE a.request_id IS NOT NULL AND c.delivery_status='delivered'
               AND (c.command_id=a.request_id OR c.idempotency_key='question:' || q.id
                    OR substr(c.idempotency_key,1,length(q.id)+10)='question:' || q.id || ':')
           )
           AND NOT EXISTS(
             SELECT 1
             FROM answer_messages m
             WHERE m.created_at>=q.created_at AND CASE
               -- Identified answers end with the question ID and request UUID.
               -- A title can only identify an older answer with no such trailer.
               WHEN substr(m.content,-length(q.request_marker)-36,length(q.request_marker))=q.request_marker
               THEN substr(m.content,-length(q.request_marker)-36-length(q.question_marker),length(q.question_marker))
                    =q.question_marker
               ELSE substr(m.content,1,length(q.legacy_prefix))=q.legacy_prefix
             END
           )
         ORDER BY q.created_at,q.ordinal",
    )
    .bind(session)
    .bind(run)
    .bind(run)
    .bind(attempt)
    .bind(message)
    .bind(session)
    .bind(session)
    .fetch_all(pool)
    .await?)
}

pub(crate) async fn pending_batch(
    pool: &SqlitePool,
    session: Uuid,
    run: Uuid,
    attempt: Uuid,
    message: &str,
) -> Result<bool, ApiError> {
    reconcile_answers(pool, session).await?;
    Ok(
        pending_snapshot(pool, session, Some((run, attempt, message)))
            .await?
            .iter()
            .any(|question| !question.title.trim().is_empty()),
    )
}

pub(crate) async fn pending(
    pool: &SqlitePool,
    session: Uuid,
) -> Result<Vec<PendingAgentQuestion>, ApiError> {
    reconcile_answers(pool, session).await?;
    let mut result = Vec::new();
    for question in pending_snapshot(pool, session, None).await? {
        if question.title.trim().is_empty() {
            continue;
        }
        let delivery_status = match question.request_id {
            Some(request) => pending_delivery_status(pool, session, request).await?,
            None => None,
        };
        let options: Vec<Value> = serde_json::from_str(&question.options)
            .map_err(|_| ApiError::BadRequest("Invalid question options".into()))?;
        result.push(PendingAgentQuestion {
            id: question.id,
            session_id: session,
            agent_run_id: question.agent_run_id,
            workspace_id: question.workspace_id,
            title: question.title,
            delivery_status,
            options: options
                .into_iter()
                .filter_map(|option| option.as_str().map(str::to_owned))
                .collect(),
        });
    }
    Ok(result)
}

pub async fn list(
    Extension(session): Extension<Session>,
    State(deployment): State<DeploymentImpl>,
) -> Result<Json<utils::response::ApiResponse<Vec<PendingAgentQuestion>>>, ApiError> {
    Ok(Json(utils::response::ApiResponse::success(
        pending(&deployment.db().pool, session.id).await?,
    )))
}

pub async fn submit(
    Extension(session): Extension<Session>,
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<AnswerAgentQuestion>,
) -> Result<Json<utils::response::ApiResponse<Value>>, ApiError> {
    let result = answer(&deployment, session, request, "local-user").await?;
    Ok(Json(utils::response::ApiResponse::success(result)))
}

pub(crate) async fn answer(
    deployment: &DeploymentImpl,
    session: Session,
    request: AnswerAgentQuestion,
    actor: &str,
) -> Result<Value, ApiError> {
    answer_with_dispatch(
        &deployment.db().pool,
        deployment.queued_message_service(),
        session,
        request,
        actor,
        |run, identity, command| async move {
            let response = agent_runs::dispatch_control(deployment, run, identity, command).await?;
            Ok(json!({"accepted":true,"agent_run_id":run,"state":response.0.into_data()}))
        },
    )
    .await
}

/// The same durable answer admission is used by UI and remote MCP.
/// Dispatch is the only injectable boundary; reservation and lifecycle checks
/// always use the canonical database and Session lock.
pub(crate) async fn answer_with_dispatch<F, Fut>(
    pool: &SqlitePool,
    queue: &services::services::queued_message::QueuedMessageService,
    session: Session,
    request: AnswerAgentQuestion,
    actor: &str,
    dispatch: F,
) -> Result<Value, ApiError>
where
    F: FnOnce(Uuid, agent_runs::AgentRunControlIdentity, AgentRunPortCommand) -> Fut,
    Fut: std::future::Future<Output = Result<Value, ApiError>>,
{
    if request.answer.trim().is_empty() || request.answer.len() > 32_000 {
        return Err(ApiError::BadRequest(
            "Answer must contain 1–32000 bytes".into(),
        ));
    }
    let session_id = session.id;
    let _lock = queue.lock_session(session_id).await;
    // Reconcile under the same lock as delivery. GET/list must never release a
    // reservation while its sender is still between reservation and dispatch.
    reconcile_answers(pool, session_id).await?;
    release_unstarted_answer(pool, session_id, &request.question_id).await?;
    let existing: Option<(Uuid, String, Option<String>, Uuid)> = sqlx::query_as(
        "SELECT session_id,answer,result,request_id FROM agent_question_answers WHERE question_id=?",
    )
    .bind(&request.question_id)
    .fetch_optional(pool)
    .await?;
    if let Some((answer_session_id, answer, result, previous_request)) = &existing {
        if *answer_session_id != session_id || answer.trim() != request.answer.trim() {
            return Err(ApiError::Conflict("Question already has an answer".into()));
        }
        if !request.retry_unconfirmed {
            return result.as_ref().map(|s|serde_json::from_str(s).map_err(|_|ApiError::Conflict("Unreadable answer receipt".into()))).unwrap_or_else(||Err(ApiError::Conflict("Answer delivery is unconfirmed. Inspect the Session before explicitly retrying.".into())));
        }
        if result.is_some() || *previous_request == request.request_id {
            return Err(ApiError::Conflict(
                "Only an unconfirmed answer can be retried with a new request".into(),
            ));
        }
        let status = question_command_status(pool, &request.question_id, *previous_request).await?;
        // Holding the Session lock means the original answer handler is no
        // longer running here. A stranded delivering command is uncertain as
        // well; the explicit retry may duplicate a still-finishing host write.
        if !matches!(status.as_deref(), Some("failed" | "pending" | "delivering")) {
            return Err(ApiError::Conflict(
                "Answer delivery cannot be retried".into(),
            ));
        }
    } else if request.retry_unconfirmed {
        return Err(ApiError::Conflict(
            "There is no unconfirmed answer to retry".into(),
        ));
    }
    if queue.has_queued(session_id) {
        return Err(ApiError::Conflict(
            "Resume or clear the queued follow-up first".into(),
        ));
    }
    let question = pending(pool, session_id)
        .await?
        .into_iter()
        .find(|q| q.id == request.question_id)
        .ok_or_else(|| {
            ApiError::Conflict(
                "Question has expired, has already been answered, or does not belong to this Session".into(),
            )
        })?;
    // Always steer the run which asked. Never start a follow-up or redirect a
    // late answer to a different run; dispatch revalidates lifecycle as well.
    let run_id = question.agent_run_id;
    if existing.is_none() {
        sqlx::query("INSERT INTO agent_question_answers(question_id,session_id,request_id,actor,answer) VALUES(?,?,?,?,?)").bind(&request.question_id).bind(session_id).bind(request.request_id).bind(actor).bind(&request.answer).execute(pool).await?;
    }
    let content = format!(
        "Question: {}\nAnswer: {}\n\nLVK question: {}\nLVK question answer: {}",
        question.title,
        request.answer.trim(),
        question.id,
        request.request_id
    );
    let delivery: Result<Value, ApiError> = async {
        dispatch(
            run_id,
            agent_runs::AgentRunControlIdentity {
                command_id: request.request_id,
                idempotency_key: format!("question:{}:{}", request.question_id, request.request_id),
                correlation_id: request.request_id,
                created_at: chrono::Utc::now(),
            },
            AgentRunPortCommand::Steer { content },
        )
        .await
    }
    .await;
    let result = match delivery {
        Ok(result) => result,
        Err(error) => {
            // A validation/database failure before dispatch is safe to retry.
            // Once a command or run exists, preserve the receipt: an error may
            // have happened after delivery. Only an explicit retry may duplicate it.
            if existing.is_none() {
                release_unstarted_answer(pool, session_id, &request.question_id).await?;
            }
            return Err(error);
        }
    };
    sqlx::query("UPDATE agent_question_answers SET result=? WHERE question_id=?")
        .bind(result.to_string())
        .bind(&request.question_id)
        .execute(pool)
        .await?;
    Ok(result)
}

// The historical "Astra operation" marker is a persisted question-answer receipt
// identity shared by UI and MCP. Recognise it alongside the new marker so upgrades
// cannot redeliver answers.
// A reservation alone must not disable the UI forever after a pre-dispatch
// failure. Reading this status never releases an in-flight reservation: submit
// still serializes with its sender and rechecks dispatch evidence under the lock.
async fn pending_delivery_status(
    pool: &SqlitePool,
    session: Uuid,
    request: Uuid,
) -> Result<Option<String>, ApiError> {
    let started: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent_run_commands WHERE command_id=?)
         OR EXISTS(SELECT 1 FROM agent_runs WHERE session_id=? AND (instr(request_envelope,?)>0 OR instr(request_envelope,?)>0))",
    )
    .bind(request)
    .bind(session)
    .bind(format!("LVK question answer: {request}"))
    .bind(format!("Astra operation: {request}"))
    .fetch_one(pool)
    .await?;
    Ok(started.then(|| "unconfirmed".to_owned()))
}

/// Caller must hold the session queue lock across this check and dispatch.
async fn release_unstarted_answer(
    pool: &SqlitePool,
    session: Uuid,
    question: &str,
) -> Result<(), ApiError> {
    let request: Option<Uuid> = sqlx::query_scalar(
        "SELECT request_id FROM agent_question_answers WHERE session_id=? AND question_id=? AND result IS NULL",
    ).bind(session).bind(question).fetch_optional(pool).await?;
    if let Some(request) = request {
        sqlx::query(
            "DELETE FROM agent_question_answers WHERE session_id=? AND question_id=? AND result IS NULL
             AND NOT EXISTS(SELECT 1 FROM agent_run_commands WHERE command_id=?)
             AND NOT EXISTS(SELECT 1 FROM agent_runs WHERE session_id=? AND (instr(request_envelope,?)>0 OR instr(request_envelope,?)>0))",
        ).bind(session).bind(question).bind(request).bind(session)
            .bind(format!("LVK question answer: {request}"))
            .bind(format!("Astra operation: {request}"))
            .execute(pool).await?;
    }
    Ok(())
}

async fn reconcile_answers(pool: &SqlitePool, session: Uuid) -> Result<(), ApiError> {
    let receipts:Vec<(String,Uuid)>=sqlx::query_as("SELECT question_id,request_id FROM agent_question_answers WHERE session_id=? AND result IS NULL").bind(session).fetch_all(pool).await?;
    for (question, request) in receipts {
        let command = question_command_status(pool, &question, request).await?;
        let run: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM agent_runs WHERE session_id=? AND (instr(request_envelope,?)>0 OR instr(request_envelope,?)>0) LIMIT 1",
        )
        .bind(session)
        .bind(format!("LVK question answer: {request}"))
        .bind(format!("Astra operation: {request}"))
        .fetch_optional(pool)
        .await?;
        if command.as_deref() == Some("delivered") || run.is_some() {
            let result = json!({"accepted":true,"reconciled":true,"agent_run_id":run,"command_delivery":command,"completion_unverified":true});
            sqlx::query(
                "UPDATE agent_question_answers SET result=? WHERE question_id=? AND result IS NULL",
            )
            .bind(result.to_string())
            .bind(question)
            .execute(pool)
            .await?;
        }
    }
    Ok(())
}

// Keep the original receipt stable across retries. Every subsequent command
// has a distinct key under the same question, so a crash before or after a
// retry dispatch cannot erase the original uncertainty or hide a confirmed
// later delivery. An in-flight attempt takes precedence over failed attempts.
async fn question_command_status(
    pool: &SqlitePool,
    question: &str,
    original: Uuid,
) -> Result<Option<String>, ApiError> {
    let legacy = format!("question:{question}");
    let prefix = format!("{legacy}:");
    Ok(sqlx::query_scalar("SELECT delivery_status FROM agent_run_commands WHERE command_id=? OR idempotency_key=? OR substr(idempotency_key,1,length(?))=? ORDER BY CASE delivery_status WHEN 'delivered' THEN 0 WHEN 'delivering' THEN 1 ELSE 2 END LIMIT 1")
        .bind(original).bind(legacy).bind(&prefix).bind(&prefix).fetch_optional(pool).await?)
}

/// Shared projection of unresolved canonical questions and approvals. No inference.
pub(crate) async fn pending_blocking<'e>(
    pool: impl sqlx::Executor<'e, Database = sqlx::Sqlite>,
    workspace_id: Uuid,
) -> anyhow::Result<Vec<Value>> {
    let questions:Vec<String> = sqlx::query_scalar("SELECT e.event_envelope FROM agent_events e JOIN agent_runs r ON r.id=e.agent_run_id JOIN agent_run_state s ON s.agent_run_id=r.id JOIN agent_run_attempts a ON a.id=e.run_attempt_id AND a.agent_run_id=r.id WHERE r.workspace_id=? AND a.status IN ('pending','starting','running','awaiting_input','awaiting_approval') AND NOT EXISTS(SELECT 1 FROM agent_run_attempts newer WHERE newer.agent_run_id=r.id AND newer.attempt_number>a.attempt_number) AND e.run_attempt_number=s.last_run_attempt_number AND r.status NOT IN ('succeeded','failed','cancelled','crashed','audit_failed') AND json_extract(e.event_envelope,'$.payload.type') IN ('input_requested','approval_requested') AND NOT EXISTS(SELECT 1 FROM agent_events x WHERE x.agent_run_id=e.agent_run_id AND x.run_attempt_number=e.run_attempt_number AND x.sequence>e.sequence AND json_extract(x.event_envelope,'$.payload.type') IN ('input_resolved','approval_resolved') AND (json_extract(x.event_envelope,'$.payload.data.input_id')=json_extract(e.event_envelope,'$.payload.data.input_id') OR json_extract(x.event_envelope,'$.payload.data.approval_id')=json_extract(e.event_envelope,'$.payload.data.approval_id'))) AND NOT EXISTS(SELECT 1 FROM agent_run_commands c WHERE c.agent_run_id=e.agent_run_id AND c.created_at>=e.created_at AND json_extract(c.command_envelope,'$.command.type')='submit_input' AND json_extract(c.command_envelope,'$.command.data.input_id')=json_extract(e.event_envelope,'$.payload.data.input_id')) AND NOT EXISTS(SELECT 1 FROM agent_run_commands c WHERE c.agent_run_id=e.agent_run_id AND json_extract(c.command_envelope,'$.command.type')='resolve_approval' AND json_extract(c.command_envelope,'$.command.data.approval_id')=json_extract(e.event_envelope,'$.payload.data.approval_id')) ORDER BY e.created_at").bind(workspace_id).fetch_all(pool).await?;
    Ok(questions
        .into_iter()
        .map(|s| serde_json::from_str(&s))
        .collect::<Result<Vec<_>, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn database() -> SqlitePool {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_runs (id BLOB, session_id BLOB, status TEXT, request_envelope TEXT, created_at TEXT, workspace_id BLOB);
             CREATE TABLE agent_run_attempts (id BLOB, agent_run_id BLOB, attempt_number INTEGER, status TEXT);
             CREATE TABLE agent_events (run_attempt_id BLOB, agent_run_id BLOB, session_id BLOB, event_envelope TEXT, created_at TEXT);
             CREATE TABLE agent_run_commands (command_id BLOB, delivery_status TEXT, idempotency_key TEXT);
             CREATE TABLE agent_question_answers (question_id TEXT PRIMARY KEY, session_id BLOB, request_id BLOB, result TEXT);",
        ).execute(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn later_confirmed_retry_reconciles_the_original_receipt() {
        let pool = database().await;
        let session = Uuid::new_v4();
        let original = Uuid::new_v4();
        let retry = Uuid::new_v4();
        let question = "attempt:message:0";
        sqlx::query("INSERT INTO agent_question_answers VALUES(?,?,?,NULL)")
            .bind(question)
            .bind(session)
            .bind(original)
            .execute(&pool)
            .await
            .unwrap();
        for (id, status) in [(original, "failed"), (retry, "delivered")] {
            sqlx::query("INSERT INTO agent_run_commands VALUES(?,?,?)")
                .bind(id)
                .bind(status)
                .bind(format!("question:{question}:{id}"))
                .execute(&pool)
                .await
                .unwrap();
        }
        reconcile_answers(&pool, session).await.unwrap();
        let (stored, result): (Uuid, Option<String>) = sqlx::query_as(
            "SELECT request_id,result FROM agent_question_answers WHERE question_id=?",
        )
        .bind(question)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stored, original);
        assert!(result.unwrap().contains("reconciled"));
    }

    #[tokio::test]
    async fn questions_expire_with_their_originating_attempt_without_erasing_history() {
        let pool = database().await;
        let session = Uuid::new_v4();
        let run = Uuid::new_v4();
        let attempt = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_runs VALUES(?,?,'running','{}','2026-10-10',?)")
            .bind(run)
            .bind(session)
            .bind(Uuid::new_v4())
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO agent_run_attempts VALUES(?,?,1,'running')")
            .bind(attempt)
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        let envelope = json!({"payload":{"type":"provider_extension","data":{
            "provider_namespace":"codex","provider_event":"async_questions",
            "payload":{"schema_version":1,"message_id":"question-message",
                "questions":[{"title":"Which color?","options":["Blue"]}]}
        }}});
        sqlx::query("INSERT INTO agent_events VALUES(?,?,?,?, '2026-10-10')")
            .bind(attempt)
            .bind(run)
            .bind(session)
            .bind(envelope.to_string())
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(pending(&pool, session).await.unwrap().len(), 1);
        assert!(pending(&pool, Uuid::new_v4()).await.unwrap().is_empty());
        for status in [
            "pending",
            "starting",
            "running",
            "awaiting_input",
            "awaiting_approval",
            "cancelling",
            "succeeded",
            "failed",
            "cancelled",
            "crashed",
            "audit_failed",
        ] {
            let active = matches!(
                status,
                "pending" | "starting" | "running" | "awaiting_input" | "awaiting_approval"
            );
            sqlx::query("UPDATE agent_runs SET status=?")
                .bind(status)
                .execute(&pool)
                .await
                .unwrap();
            assert_eq!(
                pending(&pool, session).await.unwrap().len(),
                usize::from(active),
                "run {status}"
            );
            sqlx::query("UPDATE agent_runs SET status='running'")
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("UPDATE agent_run_attempts SET status=?")
                .bind(status)
                .execute(&pool)
                .await
                .unwrap();
            assert_eq!(
                pending(&pool, session).await.unwrap().len(),
                usize::from(active),
                "attempt {status}"
            );
            sqlx::query("UPDATE agent_run_attempts SET status='running'")
                .execute(&pool)
                .await
                .unwrap();
        }
        // Even an incompletely updated old attempt cannot resurface on retry.
        sqlx::query("INSERT INTO agent_run_attempts VALUES(?,?,2,'running')")
            .bind(Uuid::new_v4())
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        assert!(pending(&pool, session).await.unwrap().is_empty());
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_events")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 1);

        // A new conversation turn exposes only its own questions.
        sqlx::query("UPDATE agent_runs SET status='succeeded'")
            .execute(&pool)
            .await
            .unwrap();
        let next_run = Uuid::new_v4();
        let next_attempt = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_runs VALUES(?,?,'running','{}','2026-10-11',?)")
            .bind(next_run)
            .bind(session)
            .bind(Uuid::new_v4())
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO agent_run_attempts VALUES(?,?,1,'running')")
            .bind(next_attempt)
            .bind(next_run)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO agent_events VALUES(?,?,?,?, '2026-10-11')")
            .bind(next_attempt)
            .bind(next_run)
            .bind(session)
            .bind(envelope.to_string())
            .execute(&pool)
            .await
            .unwrap();
        let questions = pending(&pool, session).await.unwrap();
        assert_eq!(questions.len(), 1);
        assert_eq!(questions[0].agent_run_id, next_run);
    }

    #[tokio::test]
    async fn retries_only_answers_without_dispatch_evidence() {
        let pool = database().await;
        let session = Uuid::new_v4();
        for evidence in [
            "none",
            "pending",
            "delivering",
            "failed",
            "delivered",
            "run",
            "legacy_run",
            "receipt",
        ] {
            let request = Uuid::new_v4();
            sqlx::query("INSERT INTO agent_question_answers VALUES(?,?,?,?)")
                .bind(evidence)
                .bind(session)
                .bind(request)
                .bind(if evidence == "receipt" {
                    Some("{}")
                } else {
                    None
                })
                .execute(&pool)
                .await
                .unwrap();
            if matches!(evidence, "pending" | "delivering" | "failed" | "delivered") {
                sqlx::query(
                    "INSERT INTO agent_run_commands(command_id,delivery_status) VALUES(?,?)",
                )
                .bind(request)
                .bind(evidence)
                .execute(&pool)
                .await
                .unwrap();
            }
            if matches!(evidence, "run" | "legacy_run") {
                sqlx::query("INSERT INTO agent_runs(id,session_id,status,request_envelope,created_at) VALUES(?,?,'succeeded',?,'2026-10-10')")
                    .bind(Uuid::new_v4())
                    .bind(session)
                    .bind(
                        json!({"input":{"content": if evidence == "legacy_run" {
                            format!("Astra operation: {request}")
                        } else {
                            format!("LVK question answer: {request}")
                        }}})
                            .to_string(),
                    )
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            // Listing can offer a retry for an orphan reservation without
            // deleting it, even while its original sender is still running.
            assert_eq!(
                pending_delivery_status(&pool, session, request)
                    .await
                    .unwrap()
                    .is_some(),
                matches!(
                    evidence,
                    "pending" | "delivering" | "failed" | "delivered" | "run" | "legacy_run"
                ),
                "{evidence}",
            );
            // A different session cannot release this reservation.
            release_unstarted_answer(&pool, Uuid::new_v4(), evidence)
                .await
                .unwrap();
            let before: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM agent_question_answers WHERE question_id=?",
            )
            .bind(evidence)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(before, 1);
            release_unstarted_answer(&pool, session, evidence)
                .await
                .unwrap();
            let after: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM agent_question_answers WHERE question_id=?",
            )
            .bind(evidence)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(after, i64::from(evidence != "none"), "{evidence}");
        }
        reconcile_answers(&pool, session).await.unwrap();
        for evidence in [
            "pending",
            "delivering",
            "failed",
            "delivered",
            "run",
            "legacy_run",
        ] {
            let result: Option<String> =
                sqlx::query_scalar("SELECT result FROM agent_question_answers WHERE question_id=?")
                    .bind(evidence)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(
                result.is_some(),
                matches!(evidence, "delivered" | "run" | "legacy_run")
            );
        }
    }
}
