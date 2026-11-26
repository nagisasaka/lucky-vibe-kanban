//! New canonical Run observations for a single local board.
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::get,
};
use deployment::Deployment;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::{DeploymentImpl, error::ApiError};

pub(super) fn router() -> Router<DeploymentImpl> {
    Router::new().route("/projects/{project_id}/run-observations", get(observations))
}

#[derive(Deserialize)]
struct QueryCursor {
    after: Option<i64>,
}

#[derive(Serialize)]
struct Observation {
    run_id: Uuid,
    attempt: u32,
    issue: String,
    session_number: i64,
    other_active_sessions: i64,
    provider: String,
    payload: Value,
}
#[derive(Serialize)]
struct Pending {
    run_id: Uuid,
    workspace_id: Uuid,
    // Answerable async attention only; keep the existing speech pending contract.
    needs_async_answer: bool,
    issue: String,
    reference: String,
}
#[derive(Serialize)]
struct Page {
    cursor: i64,
    events: Vec<Observation>,
    pending: Vec<Pending>,
    active: Vec<Uuid>,
}

async fn observations(
    State(d): State<DeploymentImpl>,
    Path(project): Path<Uuid>,
    Query(query): Query<QueryCursor>,
) -> Result<Json<Page>, ApiError> {
    Ok(Json(page(&d.db().pool, project, query.after).await?))
}

async fn page(pool: &SqlitePool, project: Uuid, after: Option<i64>) -> Result<Page, ApiError> {
    let mut tx = pool.begin().await?;
    // Both the baseline and pending snapshot come from the same SQLite snapshot.
    let baseline: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(rowid), 0) FROM agent_events")
        .fetch_one(&mut *tx)
        .await?;
    let after = after.unwrap_or(baseline);
    let active: Vec<Uuid> = sqlx::query_scalar("SELECT r.id FROM agent_runs r JOIN local_workspace_links l ON l.workspace_id=r.workspace_id WHERE l.project_id=? AND r.status NOT IN ('succeeded','failed','cancelled','crashed','audit_failed')")
        .bind(project).fetch_all(&mut *tx).await?;
    let pending_rows: Vec<(i64, Uuid, String, String, Uuid, bool)> = sqlx::query_as(
        r#"SELECT e.rowid, e.agent_run_id, i.simple_id,
           COALESCE(json_extract(e.event_envelope,'$.payload.data.input_id'),json_extract(e.event_envelope,'$.payload.data.approval_id')), r.workspace_id, false
        FROM agent_events e JOIN agent_runs r ON r.id=e.agent_run_id
        JOIN agent_run_attempts a ON a.id=e.run_attempt_id
        JOIN local_workspace_links l ON l.workspace_id=r.workspace_id
        JOIN local_issues i ON i.id=l.issue_id AND i.project_id=l.project_id
        WHERE l.project_id=? AND r.status IN ('pending','starting','running','awaiting_input','awaiting_approval')
          AND a.status IN ('pending','starting','running','awaiting_input','awaiting_approval')
          AND NOT EXISTS(SELECT 1 FROM agent_run_attempts n WHERE n.agent_run_id=r.id AND n.attempt_number>a.attempt_number)
          AND json_extract(e.event_envelope,'$.payload.type') IN ('input_requested','approval_requested')
          AND NOT EXISTS(SELECT 1 FROM agent_events x WHERE x.agent_run_id=e.agent_run_id AND x.run_attempt_id=e.run_attempt_id AND x.sequence>e.sequence AND json_extract(x.event_envelope,'$.payload.type') IN ('input_resolved','approval_resolved') AND COALESCE(json_extract(x.event_envelope,'$.payload.data.input_id'),json_extract(x.event_envelope,'$.payload.data.approval_id'))=COALESCE(json_extract(e.event_envelope,'$.payload.data.input_id'),json_extract(e.event_envelope,'$.payload.data.approval_id')))
          AND NOT EXISTS(SELECT 1 FROM agent_run_commands c WHERE c.agent_run_id=e.agent_run_id AND json_extract(c.command_envelope,'$.command.type') IN ('submit_input','resolve_approval') AND (json_extract(c.command_envelope,'$.command.type')='resolve_approval' OR c.created_at>=e.created_at) AND COALESCE(json_extract(c.command_envelope,'$.command.data.input_id'),json_extract(c.command_envelope,'$.command.data.approval_id'))=COALESCE(json_extract(e.event_envelope,'$.payload.data.input_id'),json_extract(e.event_envelope,'$.payload.data.approval_id')))
        UNION ALL
        SELECT e.rowid, e.agent_run_id, i.simple_id, json_extract(e.event_envelope,'$.run_attempt_id') || ':' || json_extract(e.event_envelope,'$.payload.data.payload.message_id') || ':' || q.key, r.workspace_id,
        CASE WHEN q.type='object' THEN COALESCE(
          json_type(e.event_envelope,'$.payload.data.payload.questions')='array'
          AND json_extract(e.event_envelope,'$.payload.data.payload.schema_version')=1
          AND json_type(e.event_envelope,'$.payload.data.payload.message_id')='text'
          AND json_type(q.value,'$.title')='text' AND length(trim(json_extract(q.value,'$.title')))>0
          AND NOT EXISTS(SELECT 1 FROM agent_events legacy
            WHERE legacy.session_id=r.session_id AND legacy.created_at>=e.created_at
              AND json_extract(legacy.event_envelope,'$.payload.type')='message'
              AND json_extract(legacy.event_envelope,'$.payload.data.message.role')='user'
              AND substr(json_extract(legacy.event_envelope,'$.payload.data.message.content'),1,length('Question: ' || json_extract(q.value,'$.title') || char(10) || 'Answer: '))='Question: ' || json_extract(q.value,'$.title') || char(10) || 'Answer: ')
          AND NOT EXISTS(SELECT 1 FROM agent_runs legacy
            WHERE legacy.session_id=r.session_id AND legacy.created_at>=e.created_at
              AND substr(json_extract(legacy.request_envelope,'$.input.content'),1,length('Question: ' || json_extract(q.value,'$.title') || char(10) || 'Answer: '))='Question: ' || json_extract(q.value,'$.title') || char(10) || 'Answer: '), false) ELSE false END
        FROM agent_events e JOIN agent_runs r ON r.id=e.agent_run_id
        JOIN agent_run_attempts a ON a.id=e.run_attempt_id
        JOIN local_workspace_links l ON l.workspace_id=r.workspace_id
        JOIN local_issues i ON i.id=l.issue_id AND i.project_id=l.project_id
        JOIN json_each(e.event_envelope,'$.payload.data.payload.questions') q
        WHERE l.project_id=? AND r.status IN ('pending','starting','running','awaiting_input','awaiting_approval')
          AND a.status IN ('pending','starting','running','awaiting_input','awaiting_approval')
          AND NOT EXISTS(SELECT 1 FROM agent_run_attempts n WHERE n.agent_run_id=r.id AND n.attempt_number>a.attempt_number)
          AND json_extract(e.event_envelope,'$.payload.type')='provider_extension'
          AND json_extract(e.event_envelope,'$.payload.data.provider_event')='async_questions'
          AND json_extract(e.event_envelope,'$.payload.data.provider_namespace')='codex'
          AND NOT EXISTS(SELECT 1 FROM agent_question_answers ans WHERE ans.question_id=json_extract(e.event_envelope,'$.run_attempt_id') || ':' || json_extract(e.event_envelope,'$.payload.data.payload.message_id') || ':' || q.key)
        ORDER BY 1
        "#).bind(project).bind(project).fetch_all(&mut *tx).await?;
    let pending = pending_rows
        .into_iter()
        .map(
            |(_, run_id, issue, reference, workspace_id, needs_async_answer)| Pending {
                workspace_id,
                needs_async_answer,
                run_id,
                issue,
                reference,
            },
        )
        .collect();
    if after < 0 {
        return Err(ApiError::BadRequest("Invalid cursor".into()));
    }
    // The baseline, active and pending values share this read transaction.
    // A future cursor also drains to baseline (the recovery contract).
    if after >= baseline {
        tx.commit().await?;
        return Ok(Page {
            cursor: baseline,
            events: Vec::new(),
            pending,
            active,
        });
    }
    // Order by the first canonical start, not tab order or queued Run creation.
    // Keep finished Sessions in the ranking across retries and subsequent Runs.
    // A launch that fails before starting still gets a number at its terminal event.
    // Select at most 256 eligible rows by rowid first, then rank only their
    // Workspaces. Eligibility must precede LIMIT: unstarted Sessions never
    // consumed page slots in the original numbered_sessions inner join.
    // CROSS JOIN fixes the cursor seek as the outer loop; metadata lookups
    // still see the whole snapshot, including metadata beyond this page.
    // Pin eligibility to the existing Session index: choosing the Workspace
    // index repeats its entire Run history for every candidate. Active counts
    // are likewise shared by all rows from the same Workspace/Session pair.
    type ObservationRow = (i64, Uuid, String, String, bool, bool, String, i64, i64);
    let rows: Vec<ObservationRow> = sqlx::query_as(include_str!("board_run_observations.sql"))
        .bind(project)
        .bind(after)
        .bind(project)
        .fetch_all(&mut *tx)
        .await?;
    // Once this page has drained the project, skip unrelated rows in the
    // same snapshot. Keep the last row only when the page may be incomplete.
    let drained = rows.len() < 256;
    let mut cursor = after;
    let mut events = Vec::new();
    for (
        rowid,
        run_id,
        issue,
        envelope,
        commentary,
        candidate,
        provider,
        session_number,
        other_active_sessions,
    ) in rows
    {
        cursor = rowid;
        if let Ok(envelope) = serde_json::from_str::<Value>(&envelope)
            && let Some(attempt) = envelope
                .get("run_attempt_number")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0)
            && let Some(payload) = audible_payload(&envelope, commentary, candidate, &provider)
        {
            events.push(Observation {
                run_id,
                attempt,
                issue,
                session_number,
                other_active_sessions,
                provider,
                payload,
            });
        }
    }
    if drained {
        cursor = baseline;
    }
    tx.commit().await?;
    Ok(Page {
        cursor,
        events,
        pending,
        active,
    })
}

// Never expose tool calls, reasoning or user text. A Claude candidate may
// later prove final, so the browser must not speak it without confirmation.
fn audible_payload(
    envelope: &Value,
    commentary: bool,
    candidate: bool,
    provider: &str,
) -> Option<Value> {
    let payload = envelope.get("payload")?;
    let data = payload.get("data")?;
    match payload.get("type")?.as_str()? {
        "lifecycle_changed" | "input_requested" | "input_resolved" | "approval_requested"
        | "approval_resolved" => Some(payload.clone()),
        "provider_extension"
            if data.get("provider_namespace")?.as_str() == Some("codex")
                && data.get("provider_event")?.as_str() == Some("async_questions") =>
        {
            let attempt = envelope.get("run_attempt_id")?.as_str()?;
            let message = data.pointer("/payload/message_id")?.as_str()?;
            let references: Vec<String> = data
                .pointer("/payload/questions")?
                .as_array()?
                .iter()
                .enumerate()
                .map(|(index, _)| format!("{attempt}:{message}:{index}"))
                .collect();
            Some(serde_json::json!({"type":"async_questions","data":{"references":references}}))
        }
        "provider_extension"
            if data.get("provider_namespace")?.as_str() == Some("claude_code")
                && data.get("provider_event")?.as_str() == Some("agent_message_metadata")
                && data.pointer("/payload/kind")?.as_str() == Some("commentary_confirmed") =>
        {
            Some(
                serde_json::json!({"type":"commentary_confirmed", "data":{"message_id":data.pointer("/payload/message_id")?}}),
            )
        }
        "message"
            if provider == "claude_code"
                && candidate
                && !commentary
                && data.get("final_output")?.as_bool() == Some(false)
                && data.pointer("/message/role")?.as_str() == Some("assistant") =>
        {
            Some(
                serde_json::json!({"type":"commentary_candidate", "data":{"message":data.get("message")?}}),
            )
        }
        "message"
            if commentary
                && data.get("final_output")?.as_bool() == Some(false)
                && data.pointer("/message/role")?.as_str() == Some("assistant") =>
        {
            Some(payload.clone())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::audible_payload;
    #[test]
    fn feed_excludes_non_commentary() {
        for payload in [
            json!({"type":"thinking","data":{"content":"secret"}}),
            json!({"type":"tool_call","data":{}}),
            json!({"type":"message","data":{"final_output":true,"message":{"role":"assistant","content":"final"}}}),
            json!({"type":"message","data":{"final_output":false,"message":{"role":"user","content":"input"}}}),
        ] {
            assert!(audible_payload(&json!({"payload":payload}), true, false, "codex").is_none());
        }
        assert!(audible_payload(&json!({"payload":{"type":"message","data":{"final_output":false,"message":{"role":"assistant","content":"working"}}}}), true, false, "codex").is_some());
        let unmarked = json!({"payload":{"type":"message","data":{"final_output":false,"message":{"role":"assistant","content":"child or old text"}}}});
        assert!(audible_payload(&unmarked, false, false, "claude_code").is_none());
    }
    #[tokio::test]
    async fn empty_poll_skips_observation_sql_but_refreshes_state() {
        use uuid::Uuid;
        let pool = test_pool().await;
        let project = Uuid::new_v4();
        let run = Uuid::new_v4();
        let attempt = Uuid::new_v4();
        let workspace = Uuid::new_v4();
        let issue = Uuid::new_v4();
        sqlx::query("INSERT INTO local_workspace_links VALUES(?,?,?)")
            .bind(workspace)
            .bind(project)
            .bind(issue)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO local_issues VALUES(?,?,'LOCAL-1')")
            .bind(issue)
            .bind(project)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO agent_runs(id,workspace_id,session_id,status) VALUES(?,?,?,'running')",
        )
        .bind(run)
        .bind(workspace)
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO agent_run_attempts VALUES(?,?,1,'running')")
            .bind(attempt)
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        // Only the observation SQL uses this column. Removing it makes any
        // accidental preparation/execution of that SQL fail, even for zero rows.
        sqlx::query("ALTER TABLE agent_events DROP COLUMN run_attempt_number")
            .execute(&pool)
            .await
            .unwrap();
        for after in [None, Some(0), Some(100)] {
            let page = super::page(&pool, project, after).await.unwrap();
            assert_eq!(page.cursor, 0);
            assert!(page.events.is_empty());
            assert_eq!(page.active, vec![run]);
        }
        sqlx::query("INSERT INTO agent_events(agent_run_id,run_attempt_id,sequence,event_envelope) VALUES(?,?,1,?)")
            .bind(run).bind(attempt)
            .bind(json!({"run_attempt_number":1,"payload":{"type":"input_requested","data":{"input_id":"q"}}}).to_string())
            .execute(&pool).await.unwrap();
        for after in [None, Some(1), Some(100)] {
            let page = super::page(&pool, project, after).await.unwrap();
            assert_eq!(page.cursor, 1); // Includes after > baseline recovery.
            assert_eq!(page.pending.len(), 1);
            assert_eq!(page.pending[0].reference, "q");
        }
        sqlx::query("INSERT INTO agent_run_commands(agent_run_id,command_envelope) VALUES(?,?)")
            .bind(run)
            .bind(json!({"command":{"type":"submit_input","data":{"input_id":"q"}}}).to_string())
            .execute(&pool)
            .await
            .unwrap();
        let answered = super::page(&pool, project, Some(1)).await.unwrap();
        assert!(answered.pending.is_empty());
        sqlx::query("UPDATE agent_runs SET status='succeeded'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            super::page(&pool, project, Some(1))
                .await
                .unwrap()
                .active
                .is_empty()
        );
        assert!(matches!(
            super::page(&pool, project, Some(-1)).await,
            Err(crate::error::ApiError::BadRequest(_))
        ));
        assert!(
            super::page(&pool, project, Some(0)).await.is_err(),
            "nonempty polls must execute the observation SQL"
        );
    }

    #[tokio::test]
    async fn pages_preserve_eligibility_retry_order_and_late_metadata() {
        use uuid::Uuid;
        let pool = test_pool().await;
        let project = Uuid::new_v4();
        let workspace = Uuid::new_v4();
        let issue = Uuid::new_v4();
        let run = Uuid::new_v4();
        let queued = Uuid::new_v4();
        let attempt = Uuid::new_v4();
        sqlx::query("INSERT INTO local_workspace_links VALUES(?,?,?)")
            .bind(workspace)
            .bind(project)
            .bind(issue)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO local_issues VALUES(?,?,'LOCAL-1')")
            .bind(issue)
            .bind(project)
            .execute(&pool)
            .await
            .unwrap();
        for id in [run, queued] {
            sqlx::query(
                "INSERT INTO agent_runs(id,workspace_id,session_id,status) VALUES(?,?,?,'running')",
            )
            .bind(id)
            .bind(workspace)
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        }
        let insert = |id, number, seq, payload: serde_json::Value| {
            let pool = pool.clone();
            async move {
                sqlx::query("INSERT INTO agent_events(agent_run_id,run_attempt_id,run_attempt_number,sequence,event_envelope) VALUES(?,?,?,?,?)")
                    .bind(id).bind(attempt).bind(number).bind(seq)
                    .bind(json!({"run_attempt_number":number,"payload":payload}).to_string())
                    .execute(&pool).await.unwrap().last_insert_rowid()
            }
        };
        // Unnumbered sessions must not consume the 256-row page or cause an
        // early drained result. A pre-start terminal is a valid first event.
        for n in 0..260 {
            insert(queued, 1, n, json!({"type":"thinking","data":{}})).await;
        }
        insert(
            run,
            1,
            1,
            json!({"type":"lifecycle_changed","data":{"status":"failed"}}),
        )
        .await;
        for n in 2..256 {
            insert(
                run,
                2,
                n,
                json!({"type":"lifecycle_changed","data":{"status":"running"}}),
            )
            .await;
        }
        let message = Uuid::new_v4();
        let edge = insert(run, 2, 256, json!({"type":"message","data":{"final_output":false,"message":{"role":"assistant","message_id":message,"content":"progress"}}})).await;
        // Metadata lies beyond the first page but remains visible to it.
        let end = insert(run, 2, 257, json!({"type":"provider_extension","data":{"provider_namespace":"codex","provider_event":"agent_message_metadata","payload":{"message_id":message,"native":{"item":{"phase":"commentary"}}}}})).await;
        let first = super::page(&pool, project, Some(0)).await.unwrap();
        assert_eq!(first.events.len(), 256);
        assert_eq!(first.cursor, edge);
        assert!(first.events.iter().all(|e| e.session_number == 1));
        assert_eq!(first.events[255].attempt, 2);
        assert_eq!(
            first.events[255].payload["data"]["message"]["content"],
            "progress"
        );
        let second = super::page(&pool, project, Some(first.cursor))
            .await
            .unwrap();
        assert!(second.events.is_empty());
        assert_eq!(second.cursor, end);
        // Now starting the queued session gives it ordinal 2, after the
        // completed pre-start launch, regardless of earlier unnumbered rows.
        insert(
            queued,
            1,
            261,
            json!({"type":"lifecycle_changed","data":{"status":"starting"}}),
        )
        .await;
        let third = super::page(&pool, project, Some(second.cursor))
            .await
            .unwrap();
        assert_eq!(third.events.len(), 1);
        assert_eq!(third.events[0].session_number, 2);
        let late = Uuid::new_v4();
        insert(run, 2, 258, json!({"type":"message","data":{"final_output":false,"message":{"role":"assistant","message_id":late,"content":"late"}}})).await;
        let before_metadata = super::page(&pool, project, Some(third.cursor))
            .await
            .unwrap();
        assert!(before_metadata.events.is_empty());
        insert(run, 2, 259, json!({"type":"provider_extension","data":{"provider_namespace":"codex","provider_event":"agent_message_metadata","payload":{"message_id":late,"native":{"item":{"phase":"commentary"}}}}})).await;
        let after_metadata = super::page(&pool, project, Some(before_metadata.cursor))
            .await
            .unwrap();
        // Preserve the existing no-retroactive-replay contract for Codex.
        assert!(after_metadata.events.is_empty());
        assert!(after_metadata.cursor > before_metadata.cursor);
        sqlx::query("UPDATE agent_runs SET provider_id='claude_code' WHERE id=?")
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        let candidate = Uuid::new_v4();
        insert(run, 2, 260, json!({"type":"message","data":{"final_output":false,"message":{"role":"assistant","message_id":candidate,"content":"candidate"}}})).await;
        insert(run, 2, 261, json!({"type":"provider_extension","data":{"provider_namespace":"claude_code","provider_event":"agent_message_metadata","payload":{"message_id":candidate,"kind":"commentary_candidate"}}})).await;
        let before_confirmation = super::page(&pool, project, Some(after_metadata.cursor))
            .await
            .unwrap();
        assert_eq!(before_confirmation.events.len(), 1);
        assert_eq!(
            before_confirmation.events[0].payload["type"],
            "commentary_candidate"
        );
        insert(run, 2, 262, json!({"type":"provider_extension","data":{"provider_namespace":"claude_code","provider_event":"agent_message_metadata","payload":{"message_id":candidate,"kind":"commentary_confirmed"}}})).await;
        let confirmed = super::page(&pool, project, Some(before_confirmation.cursor))
            .await
            .unwrap();
        assert_eq!(confirmed.events.len(), 1);
        assert_eq!(confirmed.events[0].payload["type"], "commentary_confirmed");
    }

    #[tokio::test]
    async fn empty_poll_keeps_baseline_active_and_pending_in_one_snapshot() {
        use uuid::Uuid;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("observations.sqlite");
        let pool = test_pool_at(&format!("sqlite:{}?mode=rwc", path.display()), 2).await;
        sqlx::query("PRAGMA journal_mode=WAL")
            .execute(&pool)
            .await
            .unwrap();
        let project = Uuid::new_v4();
        let run = Uuid::new_v4();
        let attempt = Uuid::new_v4();
        let workspace = Uuid::new_v4();
        let issue = Uuid::new_v4();
        sqlx::query("INSERT INTO local_workspace_links VALUES(?,?,?)")
            .bind(workspace)
            .bind(project)
            .bind(issue)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO local_issues VALUES(?,?,'LOCAL-1')")
            .bind(issue)
            .bind(project)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO agent_runs(id,workspace_id,session_id,status) VALUES(?,?,?,'succeeded')",
        )
        .bind(run)
        .bind(workspace)
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO agent_run_attempts VALUES(?,?,1,'succeeded')")
            .bind(attempt)
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        let writer_pool = pool.clone();
        let writer = tokio::spawn(async move {
            for sequence in 1..=40 {
                let waiting = sequence % 2 == 1;
                let status = if waiting {
                    "awaiting_input"
                } else {
                    "succeeded"
                };
                let mut tx = writer_pool.begin().await.unwrap();
                sqlx::query("UPDATE agent_runs SET status=?")
                    .bind(status)
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                sqlx::query("UPDATE agent_run_attempts SET status=?")
                    .bind(status)
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                sqlx::query("INSERT INTO agent_events(agent_run_id,run_attempt_id,sequence,event_envelope) VALUES(?,?,?,?)")
                    .bind(run).bind(attempt).bind(sequence)
                    .bind(json!({"run_attempt_number":1,"payload":{"type":if waiting { "input_requested" } else { "input_resolved" },"data":{"input_id":"q"}}}).to_string())
                    .execute(&mut *tx).await.unwrap();
                tx.commit().await.unwrap();
                tokio::task::yield_now().await;
            }
        });
        for _ in 0..60 {
            let page = super::page(&pool, project, None).await.unwrap();
            let waiting = page.cursor % 2 == 1;
            assert_eq!(!page.active.is_empty(), waiting);
            assert_eq!(!page.pending.is_empty(), waiting);
            assert!(page.events.is_empty());
        }
        writer.await.unwrap();
        assert_eq!(super::page(&pool, project, None).await.unwrap().cursor, 40);
        pool.close().await;
    }

    async fn test_pool() -> sqlx::SqlitePool {
        test_pool_at("sqlite::memory:", 1).await
    }

    async fn test_pool_at(url: &str, connections: u32) -> sqlx::SqlitePool {
        use sqlx::sqlite::SqlitePoolOptions;
        let pool = SqlitePoolOptions::new()
            .max_connections(connections)
            .connect(url)
            .await
            .unwrap();
        sqlx::raw_sql(r#"
            CREATE TABLE agent_runs(id BLOB PRIMARY KEY, workspace_id BLOB, session_id BLOB, status TEXT, provider_id TEXT DEFAULT 'codex', request_envelope TEXT, created_at TEXT DEFAULT (datetime('now')));
            CREATE INDEX idx_agent_runs_session_id ON agent_runs(session_id);
            CREATE TABLE agent_run_attempts(id BLOB PRIMARY KEY, agent_run_id BLOB, attempt_number INTEGER, status TEXT);
            CREATE TABLE local_workspace_links(workspace_id BLOB, project_id BLOB, issue_id BLOB);
            CREATE TABLE local_issues(id BLOB, project_id BLOB, simple_id TEXT);
            CREATE TABLE agent_events(session_id BLOB, agent_run_id BLOB, run_attempt_id BLOB, sequence INTEGER, run_attempt_number INTEGER DEFAULT 1, event_envelope TEXT, created_at TEXT DEFAULT (datetime('now','subsec')));
            CREATE TABLE agent_run_commands(agent_run_id BLOB, command_envelope TEXT, created_at TEXT DEFAULT (datetime('now','subsec')));
            CREATE TABLE agent_question_answers(question_id TEXT);
        "#).execute(&pool).await.unwrap();
        sqlx::raw_sql(include_str!(
            "../../../db/migrations/20261126030000_board_run_observation_indexes.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    #[tokio::test]
    async fn async_pending_preserves_legacy_answer_scope_and_privacy() {
        use uuid::Uuid;
        let pool = test_pool().await;
        let project = Uuid::new_v4();
        let run = Uuid::new_v4();
        let attempt = Uuid::new_v4();
        let session = Uuid::new_v4();
        let workspace = Uuid::new_v4();
        let issue = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO agent_runs(id,workspace_id,session_id,status) VALUES(?,?,?,'running')",
        )
        .bind(run)
        .bind(workspace)
        .bind(session)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO agent_run_attempts VALUES(?,?,1,'running')")
            .bind(attempt)
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO local_workspace_links VALUES(?,?,?)")
            .bind(workspace)
            .bind(project)
            .bind(issue)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO local_issues VALUES(?,?,'LOCAL-1')")
            .bind(issue)
            .bind(project)
            .execute(&pool)
            .await
            .unwrap();
        let question = json!({"run_attempt_id":attempt,"run_attempt_number":1,"payload":{
            "type":"provider_extension","data":{"provider_namespace":"codex","provider_event":"async_questions",
            "payload":{"schema_version":1,"message_id":"question","questions":[{"title":"Choose"}]}}}});
        sqlx::query("INSERT INTO agent_events(session_id,agent_run_id,run_attempt_id,sequence,event_envelope,created_at) VALUES(?,?,?,1,?,'2026-01-02')")
            .bind(session).bind(run).bind(attempt).bind(question.to_string()).execute(&pool).await.unwrap();
        let insert_answer = |answer_session, role: &str, title: &str, created: &str| {
            let pool = pool.clone();
            let role = role.to_owned();
            let title = title.to_owned();
            let created = created.to_owned();
            async move {
                let answer_run = Uuid::new_v4();
                let answer_attempt = Uuid::new_v4();
                sqlx::query("INSERT INTO agent_runs(id,workspace_id,session_id,status) VALUES(?,?,?,'succeeded')")
                    .bind(answer_run).bind(workspace).bind(answer_session).execute(&pool).await.unwrap();
                sqlx::query("INSERT INTO agent_run_attempts VALUES(?,?,1,'succeeded')")
                    .bind(answer_attempt)
                    .bind(answer_run)
                    .execute(&pool)
                    .await
                    .unwrap();
                let answer = json!({"run_attempt_id":answer_attempt,"run_attempt_number":1,
                    "payload":{"type":"message","data":{"message":{
                    "role":role,"content":format!("Question: {title}\nAnswer: private")}}}});
                sqlx::query("INSERT INTO agent_events(session_id,agent_run_id,run_attempt_id,sequence,event_envelope,created_at) VALUES(?,?,?,1,?,?)")
                    .bind(answer_session).bind(answer_run).bind(answer_attempt)
                    .bind(answer.to_string()).bind(created).execute(&pool).await.unwrap();
            }
        };
        // Old answers, another Session, assistant text and a different title
        // must not disable the currently answerable question.
        for (answer_session, role, title, created) in [
            (session, "user", "Choose", "2026-01-01"),
            (Uuid::new_v4(), "user", "Choose", "2026-01-03"),
            (session, "assistant", "Choose", "2026-01-03"),
            (session, "user", "Different", "2026-01-03"),
        ] {
            insert_answer(answer_session, role, title, created).await;
        }
        let page = super::page(&pool, project, None).await.unwrap();
        assert!(page.events.is_empty());
        assert_eq!(page.pending.len(), 1);
        assert!(page.pending[0].needs_async_answer);
        // The timestamp boundary is inclusive. The old pending reference
        // remains, but its async answer affordance is disabled.
        insert_answer(session, "user", "Choose", "2026-01-02").await;
        let page = super::page(&pool, project, None).await.unwrap();
        assert_eq!(page.pending.len(), 1);
        assert!(!page.pending[0].needs_async_answer);
        assert!(page.events.is_empty());
        assert!(!serde_json::to_string(&page).unwrap().contains("private"));
    }

    #[tokio::test]
    async fn project_feed_baselines_and_tracks_questions_without_cross_project_leaks() {
        use uuid::Uuid;
        let pool = test_pool().await;
        let project = Uuid::new_v4();
        let other = Uuid::new_v4();
        let run = Uuid::new_v4();
        let run2 = Uuid::new_v4();
        let run3 = Uuid::new_v4();
        let attempt3 = Uuid::new_v4();
        let workspace3 = Uuid::new_v4();
        let issue3 = Uuid::new_v4();
        let attempt = Uuid::new_v4();
        let attempt2 = Uuid::new_v4();
        let workspace = Uuid::new_v4();
        let workspace2 = Uuid::new_v4();
        let issue = Uuid::new_v4();
        let issue2 = Uuid::new_v4();
        for (p, r, a, w, i, name) in [
            (project, run, attempt, workspace, issue, "LOCAL-1"),
            (project, run3, attempt3, workspace3, issue3, "LOCAL-2"),
            (other, run2, attempt2, workspace2, issue2, "OTHER-1"),
        ] {
            sqlx::query("INSERT INTO agent_runs(id, workspace_id, session_id, status) VALUES(?,?,?,'running')")
                .bind(r)
                .bind(w)
                .bind(r)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("INSERT INTO agent_run_attempts VALUES(?,?,1,'running')")
                .bind(a)
                .bind(r)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("INSERT INTO local_workspace_links VALUES(?,?,?)")
                .bind(w)
                .bind(p)
                .bind(i)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("INSERT INTO local_issues VALUES(?,?,?)")
                .bind(i)
                .bind(p)
                .bind(name)
                .execute(&pool)
                .await
                .unwrap();
        }
        let insert = |r, a, seq, payload: serde_json::Value| {
            let pool = pool.clone();
            async move {
                let envelope = json!({"run_attempt_id":a,"run_attempt_number":1,"payload":payload})
                    .to_string();
                sqlx::query("INSERT INTO agent_events(agent_run_id,run_attempt_id,sequence,event_envelope) VALUES(?,?,?,?)")
                    .bind(r)
                    .bind(a)
                    .bind(seq)
                    .bind(envelope)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
        };
        insert(
            run,
            attempt,
            1,
            json!({"type":"lifecycle_changed","data":{"status":"starting"}}),
        )
        .await;
        let baseline = super::page(&pool, project, None).await.unwrap();
        assert!(baseline.events.is_empty());
        insert(
            run2,
            attempt2,
            1,
            json!({"type":"lifecycle_changed","data":{"status":"starting"}}),
        )
        .await;
        insert(
            run,
            attempt,
            2,
            json!({"type":"input_requested","data":{"input_id":"q","prompt":"question"}}),
        )
        .await;
        insert(
            run3,
            attempt3,
            1,
            json!({"type":"lifecycle_changed","data":{"status":"starting"}}),
        )
        .await;
        let page = super::page(&pool, project, Some(baseline.cursor))
            .await
            .unwrap();
        assert_eq!(page.events.len(), 2);
        assert_eq!(page.events[0].issue, "LOCAL-1");
        assert_eq!(page.events[1].issue, "LOCAL-2");
        insert(
            run2,
            attempt2,
            2,
            json!({"type":"lifecycle_changed","data":{"status":"running"}}),
        )
        .await;
        let unrelated = super::page(&pool, project, Some(page.cursor))
            .await
            .unwrap();
        assert!(unrelated.events.is_empty());
        assert!(unrelated.cursor > page.cursor);
        assert_eq!(page.pending.len(), 1);
        assert_eq!(page.pending[0].reference, "q");
        assert_eq!(page.pending[0].workspace_id, workspace);
        assert!(!page.pending[0].needs_async_answer);
        sqlx::query("INSERT INTO agent_run_commands(agent_run_id,command_envelope) VALUES(?,?)")
            .bind(run)
            .bind(json!({"command":{"type":"submit_input","data":{"input_id":"q"}}}).to_string())
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            super::page(&pool, project, Some(page.cursor))
                .await
                .unwrap()
                .pending
                .is_empty()
        );
        let message = Uuid::new_v4();
        insert(
            run,
            attempt,
            3,
            json!({"type":"provider_extension","data":{
                "provider_namespace":"codex","provider_event":"async_questions",
                "payload":{"schema_version":1,"message_id":message,"questions":[{"title":"Choose"},{"title":"Another"}]}
            }}),
        )
        .await;
        let pending = super::page(&pool, project, Some(page.cursor))
            .await
            .unwrap();
        let question_id = format!("{attempt}:{message}:0");
        assert_eq!(pending.pending.len(), 2);
        assert!(
            pending
                .pending
                .iter()
                .all(|q| q.needs_async_answer && q.workspace_id == workspace)
        );
        let restored = super::page(&pool, project, None).await.unwrap();
        assert_eq!(restored.pending.len(), 2);
        assert_eq!(pending.pending[0].reference, question_id);
        sqlx::query("INSERT INTO agent_question_answers VALUES(?)")
            .bind(&question_id)
            .execute(&pool)
            .await
            .unwrap();
        let partial = super::page(&pool, project, None).await.unwrap();
        assert_eq!(partial.pending.len(), 1);
        assert_eq!(
            partial.pending[0].reference,
            format!("{attempt}:{message}:1")
        );
        sqlx::query("INSERT INTO agent_question_answers VALUES(?)")
            .bind(format!("{attempt}:{message}:1"))
            .execute(&pool)
            .await
            .unwrap();
        let reconnect = super::page(&pool, project, None).await.unwrap();
        assert!(reconnect.events.is_empty());
        assert!(reconnect.pending.is_empty());
        let commentary_id = Uuid::new_v4();
        insert(run, attempt, 4, json!({"type":"message","data":{"final_output":false,"message":{"message_id":commentary_id,"role":"assistant","content":"Checking"}}})).await;
        insert(run, attempt, 5, json!({"type":"provider_extension","data":{"provider_namespace":"codex","provider_event":"agent_message_metadata","payload":{"message_id":commentary_id,"native":{"item":{"phase":"commentary"}}}}})).await;
        insert(run, attempt, 6, json!({"type":"message","data":{"final_output":true,"message":{"message_id":Uuid::new_v4(),"role":"assistant","content":"Final"}}})).await;
        let messages = super::page(&pool, project, Some(reconnect.cursor))
            .await
            .unwrap();
        assert_eq!(messages.events.len(), 1);
        assert_eq!(
            messages.events[0].payload["data"]["message"]["content"],
            "Checking"
        );
        let claude_id = Uuid::new_v4();
        insert(run3, attempt3, 2, json!({"type":"message","data":{"final_output":false,"message":{"message_id":claude_id,"role":"assistant","content":"Reading"}}})).await;
        insert(run3, attempt3, 3, json!({"type":"provider_extension","data":{"provider_namespace":"claude_code","provider_event":"agent_message_metadata","payload":{"message_id":claude_id,"kind":"commentary"}}})).await;
        let claude = super::page(&pool, project, Some(messages.cursor))
            .await
            .unwrap();
        assert_eq!(claude.events.len(), 1);
        assert_eq!(
            claude.events[0].payload["data"]["message"]["content"],
            "Reading"
        );
        sqlx::query("UPDATE agent_runs SET provider_id='claude_code' WHERE id=?")
            .bind(run3)
            .execute(&pool)
            .await
            .unwrap();
        let delayed_id = Uuid::new_v4();
        insert(run3, attempt3, 4, json!({"type":"message","data":{"final_output":false,"message":{"message_id":delayed_id,"role":"assistant","content":"Checking later"}}})).await;
        insert(run3, attempt3, 5, json!({"type":"provider_extension","data":{"provider_namespace":"claude_code","provider_event":"agent_message_metadata","payload":{"message_id":delayed_id,"kind":"commentary_candidate"}}})).await;
        insert(run3, attempt3, 6, json!({"type":"provider_extension","data":{"provider_namespace":"claude_code","provider_event":"agent_message_metadata","payload":{"message_id":delayed_id,"kind":"commentary_confirmed"}}})).await;
        let delayed = super::page(&pool, project, Some(claude.cursor))
            .await
            .unwrap();
        assert_eq!(delayed.events.len(), 2);
        assert_eq!(delayed.events[0].payload["type"], "commentary_candidate");
        assert_eq!(delayed.events[1].payload["type"], "commentary_confirmed");
        assert_eq!(
            delayed.events[1].payload["data"]["message_id"],
            json!(delayed_id)
        );
        sqlx::query("INSERT INTO agent_run_commands(agent_run_id,command_envelope,created_at) VALUES(?,?,'2000-01-01 00:00:00')")
            .bind(run3).bind(json!({"command":{"type":"submit_input","data":{"input_id":"reused"}}}).to_string()).execute(&pool).await.unwrap();
        insert(
            run3,
            attempt3,
            7,
            json!({"type":"input_requested","data":{"input_id":"reused","prompt":"New question"}}),
        )
        .await;
        let reused = super::page(&pool, project, Some(delayed.cursor))
            .await
            .unwrap();
        assert!(
            reused
                .pending
                .iter()
                .any(|question| question.reference == "reused")
        );

        // A finished Session retains its ordinal, even when another Session
        // starts or the original Session gets another Run.
        assert_eq!(messages.events[0].session_number, 1);
        assert_eq!(messages.events[0].other_active_sessions, 0);
        sqlx::query("UPDATE agent_runs SET workspace_id=? WHERE id=?")
            .bind(workspace)
            .bind(run3)
            .execute(&pool)
            .await
            .unwrap();
        let concurrent = super::page(&pool, project, Some(0)).await.unwrap();
        let second = concurrent.events.iter().find(|e| e.run_id == run3).unwrap();
        assert_eq!(second.session_number, 2);
        assert_eq!(second.other_active_sessions, 1);
        assert_eq!(second.provider, "claude_code");
        sqlx::query("UPDATE agent_runs SET status='succeeded' WHERE id=?")
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        // The ending run itself is already terminal in this snapshot.
        insert(
            run,
            attempt,
            8,
            json!({"type":"lifecycle_changed","data":{"status":"succeeded"}}),
        )
        .await;
        let ended = super::page(&pool, project, Some(reused.cursor))
            .await
            .unwrap();
        assert_eq!(ended.events[0].session_number, 1);
        assert_eq!(ended.events[0].other_active_sessions, 1);
        let queued = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO agent_runs(id,workspace_id,session_id,status) VALUES(?,?,?,'pending')",
        )
        .bind(queued)
        .bind(workspace)
        .bind(queued)
        .execute(&pool)
        .await
        .unwrap();
        let third = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO agent_runs(id,workspace_id,session_id,status) VALUES(?,?,?,'running')",
        )
        .bind(third)
        .bind(workspace)
        .bind(third)
        .execute(&pool)
        .await
        .unwrap();
        insert(
            third,
            Uuid::new_v4(),
            1,
            json!({"type":"lifecycle_changed","data":{"status":"starting"}}),
        )
        .await;
        let next = super::page(&pool, project, Some(ended.cursor))
            .await
            .unwrap();
        assert_eq!(next.events[0].session_number, 3);
        assert_eq!(next.events[0].other_active_sessions, 2);
        let resumed = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO agent_runs(id,workspace_id,session_id,status) VALUES(?,?,?,'running')",
        )
        .bind(resumed)
        .bind(workspace)
        .bind(run3)
        .execute(&pool)
        .await
        .unwrap();
        insert(
            resumed,
            Uuid::new_v4(),
            1,
            json!({"type":"lifecycle_changed","data":{"status":"starting"}}),
        )
        .await;
        let resume = super::page(&pool, project, Some(next.cursor))
            .await
            .unwrap();
        assert_eq!(resume.events[0].session_number, 2);
        assert_eq!(resume.events[0].other_active_sessions, 2);
        insert(
            third,
            Uuid::new_v4(),
            2,
            json!({"type":"lifecycle_changed","data":{"status":"running"}}),
        )
        .await;
        let distinct = super::page(&pool, project, Some(resume.cursor))
            .await
            .unwrap();
        assert_eq!(distinct.events[0].other_active_sessions, 2); // two Runs in Session 2, plus queued
        sqlx::query("UPDATE agent_runs SET status='failed' WHERE workspace_id=?")
            .bind(workspace)
            .execute(&pool)
            .await
            .unwrap();
        insert(
            third,
            Uuid::new_v4(),
            3,
            json!({"type":"lifecycle_changed","data":{"status":"failed"}}),
        )
        .await;
        let last = super::page(&pool, project, Some(distinct.cursor))
            .await
            .unwrap();
        assert_eq!(last.events[0].session_number, 3);
        assert_eq!(last.events[0].other_active_sessions, 0);
        insert(
            queued,
            Uuid::new_v4(),
            1,
            json!({"type":"lifecycle_changed","data":{"status":"starting"}}),
        )
        .await;
        let delayed_start = super::page(&pool, project, Some(last.cursor))
            .await
            .unwrap();
        assert_eq!(delayed_start.events[0].session_number, 4);
        assert!(
            super::page(&pool, project, None)
                .await
                .unwrap()
                .events
                .is_empty()
        );
    }
}
