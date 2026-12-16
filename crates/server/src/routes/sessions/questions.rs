//! Durable answers to Codex's nonblocking questions. Both the Workspace UI and
//! external MCP use this client of the existing steering path.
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
    pub retry_of: Option<Uuid>,
}

#[derive(Debug, Deserialize, TS)]
pub struct AnswerAgentQuestion {
    pub request_id: Uuid,
    pub question_id: String,
    pub answer: String,
    #[serde(default)]
    pub retry_of: Option<Uuid>,
}

#[derive(sqlx::FromRow)]
struct AsyncQuestionRow {
    id: String,
    agent_run_id: Uuid,
    workspace_id: Uuid,
    title: String,
    options: String,
    delivery_status: Option<String>,
    retry_of: Option<Uuid>,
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
    Ok(sqlx::query_as(concat!(
        include_str!("../../../../db/src/models/question_commands.sql"),
        ", question_runs AS (SELECT id,status FROM agent_runs WHERE session_id=?) ",
        include_str!("active_question_attempts.sql"),
        include_str!("../../../../db/src/models/pending_async_questions.sql"),
        ", history AS (
            SELECT q.id AS question, max(c.command_row) AS latest,
                   max(c.delivery_status!='failed') AS busy,
                   max(coalesce(a.failure_kind='unconfirmed',a.delivery_attempts>0)) AS uncertain
            FROM pending_async_questions q JOIN question_commands c
              ON c.question_id=q.id AND c.run_attempt_id=q.run_attempt_id
            JOIN agent_run_commands a ON a.rowid=c.command_row GROUP BY q.id
         )
         SELECT q.id,q.agent_run_id,q.workspace_id,title,options,
                CASE WHEN h.busy THEN 'in_progress' WHEN h.uncertain THEN 'unconfirmed'
                     WHEN has_command THEN 'undelivered' END AS delivery_status,
                (SELECT command_id FROM agent_run_commands WHERE rowid=h.latest) AS retry_of
         FROM pending_async_questions q LEFT JOIN history h ON h.question=q.id
         WHERE title IS NOT NULL
           AND (? IS NULL OR (agent_run_id=? AND run_attempt_id=? AND message_id=?))
         ORDER BY created_at,ordinal",
    ))
    .bind(session)
    .bind(run)
    .bind(run)
    .bind(attempt)
    .bind(message)
    .fetch_all(pool)
    .await?)
}

/// A terminal Run is no longer answerable in the UI. Publication still needs
/// the delivery evidence for questions asked just before the worker exited.
pub(crate) async fn unanswered_at_exit(pool: &SqlitePool, run: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(concat!(
        include_str!("../../../../db/src/models/question_commands.sql"),
        ", question_attempts AS (SELECT * FROM agent_run_attempts WHERE agent_run_id=? ORDER BY attempt_number DESC LIMIT 1) ",
        include_str!("../../../../db/src/models/pending_async_questions.sql"),
        "SELECT EXISTS(SELECT 1 FROM pending_async_questions WHERE title IS NOT NULL)"
    ))
    .bind(run)
    .fetch_one(pool)
    .await
}

pub(crate) async fn pending_batch(
    pool: &SqlitePool,
    session: Uuid,
    run: Uuid,
    attempt: Uuid,
    message: &str,
) -> Result<bool, ApiError> {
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
    let mut result = Vec::new();
    for question in pending_snapshot(pool, session, None).await? {
        if question.title.trim().is_empty() {
            continue;
        }
        let options: Vec<Value> = serde_json::from_str(&question.options)
            .map_err(|_| ApiError::BadRequest("Invalid question options".into()))?;
        result.push(PendingAgentQuestion {
            id: question.id,
            session_id: session,
            agent_run_id: question.agent_run_id,
            workspace_id: question.workspace_id,
            title: question.title,
            delivery_status: question.delivery_status,
            retry_of: question.retry_of,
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
    let owner = deployment.clone();
    let target = db::models::agent_runtime::CommandTarget {
        attempt: request
            .question_id
            .split(':')
            .next()
            .and_then(|v| v.parse().ok()),
        retry_of: request.retry_of,
        ..Default::default()
    };
    answer_with_dispatch(
        &deployment.db().pool,
        deployment.queued_message_service(),
        session,
        request,
        actor,
        |run, identity, command| async move {
            let response =
                agent_runs::dispatch_control_for_input(&owner, run, identity, command, target)
                    .await?;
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
    Fut: std::future::Future<Output = Result<Value, ApiError>> + Send + 'static,
{
    if request.answer.trim().is_empty() || request.answer.len() > 32_000 {
        return Err(ApiError::BadRequest(
            "Answer must contain 1–32000 bytes".into(),
        ));
    }
    let session_id = session.id;
    let lock = queue.lock_session(session_id).await;
    // Reconcile under the same lock as delivery. GET/list must never release a
    // reservation while its sender is still between reservation and dispatch.
    reconcile_answers(pool, session_id).await?;
    release_unstarted_answer(pool, session_id, &request.question_id).await?;
    let existing: Option<(Uuid, String, Option<String>)> = sqlx::query_as(
        "SELECT session_id,answer,result FROM agent_question_answers WHERE question_id=?",
    )
    .bind(&request.question_id)
    .fetch_optional(pool)
    .await?;
    // A later retry may have filled the shared answer receipt. A replay of
    // an earlier failed command must still report that command's own outcome.
    let prior: Option<(String, Option<String>, Option<Uuid>, Option<Uuid>)> =
        sqlx::query_as(concat!(
        include_str!("../../../../db/src/models/question_commands.sql"),
        "SELECT c.delivery_status,c.failure_kind,q.session_id,c.retry_of FROM agent_run_commands c
         LEFT JOIN question_commands q ON q.command_id=c.command_id AND q.question_id=?
         WHERE c.command_id=?"
    ))
        .bind(&request.question_id)
        .bind(request.request_id)
        .fetch_optional(pool)
        .await?;
    if let Some((status, failure, owner, retry_of)) = &prior {
        if *owner != Some(session_id)
            || request.retry_of != *retry_of
            || !existing
                .as_ref()
                .is_some_and(|(_, answer, _)| answer.trim() == request.answer.trim())
        {
            return Err(ApiError::Conflict(
                "Request ID already used for a different target or answer".into(),
            ));
        }
        if status != "delivered" {
            return Err(ApiError::Conflict(format!(
                "Answer command {status}. {}",
                match failure.as_deref() {
                    Some("undelivered") => "Interrupted before delivery.",
                    _ => "Delivery unconfirmed. Repeating may duplicate delivery.",
                }
            )));
        }
    }
    if let Some((answer_session_id, answer, result)) = &existing {
        if *answer_session_id != session_id || answer.trim() != request.answer.trim() {
            return Err(ApiError::Conflict("Question already has an answer".into()));
        }
        if let Some(result) = result {
            if prior.is_none() {
                return Err(ApiError::Conflict("Question already answered".into()));
            }
            return serde_json::from_str(result)
                .map_err(|_| ApiError::Conflict("Unreadable answer receipt".into()));
        }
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
    if question.delivery_status.as_deref() == Some("in_progress")
        || question.retry_of != request.retry_of
    {
        return Err(ApiError::Conflict(match question.delivery_status.as_deref(){
            Some("unconfirmed")=>"Delivery unconfirmed. Repeating may duplicate delivery. Refresh before explicitly retrying.",
            Some("undelivered")=>"Interrupted before delivery. Refresh before retrying.",
            _=>"Answer already in progress or previous command changed. Refresh the Session.",
        }.into()));
    }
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
    let delivery = dispatch(
        run_id,
        agent_runs::AgentRunControlIdentity {
            command_id: request.request_id,
            idempotency_key: format!("question:{}:{}", request.question_id, request.request_id),
            correlation_id: request.request_id,
            created_at: chrono::Utc::now(),
        },
        AgentRunPortCommand::Steer { content },
    );
    // After admission, retain the Session lock through both command and
    // receipt persistence even if the HTTP/MCP caller disconnects. At most
    // one sender can run per Session. Startup reconciles process loss.
    let pool = pool.clone();
    let principal = server_access::ACTOR.try_with(Clone::clone).ok();
    tokio::spawn(async move {
        let _lock = lock;
        let outcome = match principal {
            Some(actor) => server_access::ACTOR.scope(actor, delivery).await,
            None => delivery.await,
        };
        let result = match outcome {
            Ok(result) => result,
            Err(error) => {
                // A validation/database failure before dispatch is safe to retry.
                // Once a matching command exists, preserve the receipt: an error may
                // have happened after delivery. Only an explicit retry may duplicate it.
                if existing.is_none() {
                    release_unstarted_answer(&pool, session_id, &request.question_id).await?;
                }
                return Err(error);
            }
        };
        sqlx::query("UPDATE agent_question_answers SET result=? WHERE question_id=?")
            .bind(result.to_string())
            .bind(&request.question_id)
            .execute(&pool)
            .await?;
        Ok(result)
    })
    .await
    .map_err(|_| ApiError::BadGateway("Question dispatch interrupted".into()))?
}

/// Caller must hold the session queue lock across this check and dispatch.
async fn release_unstarted_answer(
    pool: &SqlitePool,
    session: Uuid,
    question: &str,
) -> Result<(), ApiError> {
    sqlx::query(concat!(
        include_str!("../../../../db/src/models/question_commands.sql"),
        "DELETE FROM agent_question_answers WHERE session_id=? AND question_id=? AND result IS NULL
         AND NOT EXISTS(SELECT 1 FROM question_commands c
                        WHERE c.question_id=agent_question_answers.question_id
                          AND c.session_id=agent_question_answers.session_id)",
    ))
    .bind(session)
    .bind(question)
    .execute(pool)
    .await?;
    Ok(())
}

async fn reconcile_answers(pool: &SqlitePool, session: Uuid) -> Result<(), ApiError> {
    let result = json!({"accepted":true,"reconciled":true,"agent_run_id":null,
        "command_delivery":"delivered","completion_unverified":true});
    sqlx::query(concat!(
        include_str!("../../../../db/src/models/question_commands.sql"),
        "UPDATE agent_question_answers SET result=? WHERE session_id=? AND result IS NULL
         AND EXISTS(SELECT 1 FROM question_commands c
                    WHERE c.question_id=agent_question_answers.question_id
                      AND c.session_id=agent_question_answers.session_id
                      AND c.delivery_status='delivered')",
    ))
    .bind(result.to_string())
    .bind(session)
    .execute(pool)
    .await?;
    Ok(())
}

/// Shared projection of unresolved canonical questions and approvals. No inference.
pub(crate) async fn pending_blocking<'e>(
    pool: impl sqlx::Executor<'e, Database = sqlx::Sqlite>,
    workspace_id: Uuid,
) -> anyhow::Result<Vec<Value>> {
    let rows =
        sqlx::query_as::<_, (sqlx::types::Json<Value>, Option<Uuid>, Option<String>)>(concat!(
            "SELECT event_envelope,retry_of,delivery_status FROM (",
            include_str!("../../../../db/src/models/pending_controls.sql"),
            ") ORDER BY created_at"
        ))
        .bind(workspace_id)
        .bind(None::<Uuid>)
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|(event, retry, status)| {
            let mut event = event.0;
            event["retry_of"] = json!(retry);
            event["delivery_status"] = json!(status);
            event
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn database() -> SqlitePool {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_runs (id BLOB, session_id BLOB, status TEXT, request_envelope TEXT, created_at TEXT, workspace_id BLOB);
             CREATE TABLE agent_run_attempts (id BLOB, agent_run_id BLOB, attempt_number INTEGER, status TEXT);
             CREATE TABLE agent_events (run_attempt_id BLOB, agent_run_id BLOB, session_id BLOB, event_envelope TEXT, created_at TEXT, sequence INTEGER);
             CREATE TABLE agent_run_commands (command_id BLOB, delivery_status TEXT, idempotency_key TEXT,
                agent_run_id BLOB, command_envelope TEXT, created_at TEXT, failure_kind TEXT, delivery_attempts INTEGER DEFAULT 0);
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
        let (run, attempt) = add_run(&pool, session).await;
        let question = format!("{attempt}:message:0");
        sqlx::query("INSERT INTO agent_question_answers VALUES(?,?,?,NULL)")
            .bind(&question)
            .bind(session)
            .bind(original)
            .execute(&pool)
            .await
            .unwrap();
        for (id, status) in [(original, "failed"), (retry, "delivered")] {
            sqlx::query("INSERT INTO agent_run_commands VALUES(?,?,?,?,?,NULL,NULL,0)")
                .bind(id)
                .bind(status)
                .bind(format!("question:{question}:{id}"))
                .bind(run)
                .bind(json!({"command_id":id,"command":{"type":"steer","data":{"content":format!("Answer\nLVK question: {question}\nLVK question answer: {id}")}}}).to_string())
                .execute(&pool)
                .await
                .unwrap();
        }
        reconcile_answers(&pool, session).await.unwrap();
        let (stored, result): (Uuid, Option<String>) = sqlx::query_as(
            "SELECT request_id,result FROM agent_question_answers WHERE question_id=?",
        )
        .bind(&question)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stored, original);
        assert!(result.unwrap().contains("reconciled"));
    }

    async fn add_run(pool: &SqlitePool, session: Uuid) -> (Uuid, Uuid) {
        let run = Uuid::new_v4();
        let attempt = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_runs VALUES(?,?,'running','{}','2026-10-10',?)")
            .bind(run)
            .bind(session)
            .bind(Uuid::new_v4())
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO agent_run_attempts VALUES(?,?,1,'running')")
            .bind(attempt)
            .bind(run)
            .execute(pool)
            .await
            .unwrap();
        (run, attempt)
    }

    #[tokio::test]
    async fn publication_checks_each_terminal_question_and_its_delivery() {
        let pool = database().await;
        let session = Uuid::new_v4();
        let (run, attempt) = add_run(&pool, session).await;
        let envelope = json!({"payload":{"type":"provider_extension","data":{
            "provider_namespace":"codex","provider_event":"async_questions",
            "payload":{"schema_version":1,"message_id":"later","questions":[{"title":"同じ質問"},{"title":"同じ質問"}]}
        }}});
        sqlx::query("INSERT INTO agent_events VALUES(?,?,?,?,'now',1)")
            .bind(attempt)
            .bind(run)
            .bind(session)
            .bind(envelope.to_string())
            .execute(&pool)
            .await
            .unwrap();
        sqlx::raw_sql("UPDATE agent_runs SET status='succeeded'; UPDATE agent_run_attempts SET status='succeeded'").execute(&pool).await.unwrap();
        assert!(pending(&pool, session).await.unwrap().is_empty());
        for ordinal in 0..2 {
            let question = format!("{attempt}:later:{ordinal}");
            let id = Uuid::new_v4();
            sqlx::query("INSERT INTO agent_question_answers VALUES(?,?,?,NULL)")
                .bind(&question)
                .bind(session)
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
            let command = json!({"command_id":id,"command":{"type":"steer","data":{"content":format!("Answer\nLVK question: {question}\nLVK question answer: {id}")}}});
            sqlx::query("INSERT INTO agent_run_commands VALUES(?,'pending',?,?,?,'now',NULL,0)")
                .bind(id)
                .bind(format!("question:{question}"))
                .bind(run)
                .bind(command.to_string())
                .execute(&pool)
                .await
                .unwrap();
            assert!(unanswered_at_exit(&pool, run).await.unwrap());
            sqlx::query(
                "UPDATE agent_run_commands SET delivery_status='delivered' WHERE command_id=?",
            )
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        }
        assert!(!unanswered_at_exit(&pool, run).await.unwrap());
    }

    #[tokio::test]
    async fn questions_expire_with_their_originating_attempt_without_erasing_history() {
        let pool = database().await;
        let session = Uuid::new_v4();
        let (run, attempt) = add_run(&pool, session).await;
        let envelope = json!({"payload":{"type":"provider_extension","data":{
            "provider_namespace":"codex","provider_event":"async_questions",
            "payload":{"schema_version":1,"message_id":"question-message",
                "questions":[{"title":"Which color?","options":["Blue"]}]}
        }}});
        sqlx::query("INSERT INTO agent_events VALUES(?,?,?,?, '2026-10-10',1)")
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
        sqlx::query("INSERT INTO agent_events VALUES(?,?,?,?, '2026-10-11',1)")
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
        let (run, attempt) = add_run(&pool, session).await;
        for evidence in [
            "none",
            "pending",
            "delivering",
            "failed",
            "delivered",
            "receipt",
        ] {
            let request = Uuid::new_v4();
            let question = format!("{attempt}:質問📩-{evidence}:0");
            sqlx::query("INSERT INTO agent_question_answers VALUES(?,?,?,?)")
                .bind(&question)
                .bind(session)
                .bind(request)
                .bind((evidence == "receipt").then_some("{}"))
                .execute(&pool)
                .await
                .unwrap();
            let started = !matches!(evidence, "none" | "receipt");
            if started {
                // The original UUID remains authoritative even with historical keys.
                sqlx::query("INSERT INTO agent_run_commands(command_id,delivery_status,agent_run_id,idempotency_key,command_envelope) VALUES(?,?,?,?,?)")
                    .bind(request)
                    .bind(evidence)
                    .bind(run)
                    .bind(format!("question:{question}"))
                    .bind(json!({"command_id":request,"command":{"type":"steer","data":{"content":format!("Answer: 青\0色🔵\n\nLVK question: {question}\nLVK question answer: {request}")}}}).to_string())
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            // Neither a foreign Session nor listing can release a reservation.
            release_unstarted_answer(&pool, Uuid::new_v4(), &question)
                .await
                .unwrap();
            let exists = || {
                sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM agent_question_answers WHERE question_id=?)",
                )
                .bind(&question)
                .fetch_one(&pool)
            };
            assert!(exists().await.unwrap());
            release_unstarted_answer(&pool, session, &question)
                .await
                .unwrap();
            assert_eq!(exists().await.unwrap(), evidence != "none", "{evidence}");
            if started {
                reconcile_answers(&pool, session).await.unwrap();
                let result: Option<String> = sqlx::query_scalar(
                    "SELECT result FROM agent_question_answers WHERE question_id=?",
                )
                .bind(&question)
                .fetch_one(&pool)
                .await
                .unwrap();
                assert_eq!(result.is_some(), evidence == "delivered");
            }
        }
    }
}
