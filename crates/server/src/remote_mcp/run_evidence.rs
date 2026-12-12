//! Read saved Run evidence through existing event and ExecutionProcess identities.
use std::{collections::HashMap, io::SeekFrom, path::Path};

use anyhow::ensure;
use chrono::{DateTime, Utc};
use db::models::execution_process::{
    ExecutionProcess, ExecutionProcessRunReason, ExecutionProcessStatus,
};
use executors::executors::provider_adapter::DirectProvider;
use futures_util::TryStreamExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use tokio::{
    fs::File,
    io::{AsyncBufReadExt, AsyncSeekExt, BufReader},
};
use utils::{execution_logs::process_log_file_path_in_root, log_msg::LogMsg, mcp_error::Category};
use uuid::Uuid;

use super::{Remote, errors, run_events};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LogCursor {
    /// Zero-based byte position at the start of a saved JSONL record (or the saved end).
    byte_offset: u64,
    /// Zero-based Unicode character position in the record's decoded text.
    char_offset: usize,
}

pub(super) struct EvidencePage<'a> {
    pub reference: Option<Uuid>,
    pub offset: u32,
    pub limit: u32,
    pub expected_revision: Option<&'a str>,
    pub cursor: Option<LogCursor>,
}

pub(super) async fn read(
    remote: &Remote,
    project: Option<Uuid>,
    workspace: Uuid,
    run: Uuid,
    page: EvidencePage<'_>,
) -> anyhow::Result<Value> {
    let missing = || errors::rejection(Category::NotFound);
    let id = page.reference.ok_or_else(|| {
        errors::rejection_with_message(Category::Validation, "evidence_ref is required")
    })?;
    let mut db = remote.pool.begin().await?;
    let (session, provider): (Uuid, String) = sqlx::query_as(
        "SELECT r.session_id,r.provider_id FROM agent_runs r
         JOIN sessions s ON s.id=r.session_id AND s.workspace_id=r.workspace_id
         WHERE r.id=? AND r.workspace_id=?",
    )
    .bind(run)
    .bind(workspace)
    .fetch_optional(&mut *db)
    .await?
    .ok_or_else(missing)?;
    let event = run_events::evidence(&mut db, run, session, &provider, id).await?;
    db.commit().await?;

    let process = ExecutionProcess::find_by_id(&remote.pool, id).await?;
    let process = match process {
        Some(process) if process.session_id == session => {
            let linked = match process.run_reason {
                ExecutionProcessRunReason::SetupScript => {
                    setup_id(&remote.pool, run).await? == Some(id)
                }
                ExecutionProcessRunReason::IntegrationValidation => {
                    auto_merge_id(&remote.pool, project, workspace, session, run, Some(id))
                        .await?
                        .is_some()
                }
                _ => false,
            };
            linked.then_some(process)
        }
        _ => None,
    };
    let mut response = match (event, process) {
        (Some(event), None) => event_page(event, &page)?,
        (None, Some(process)) => {
            ensure!(
                page.offset == 0 && page.expected_revision.is_none(),
                errors::rejection_with_message(
                    Category::Validation,
                    "ExecutionProcess pages use cursor instead of offset or expected_revision"
                )
            );
            let path =
                process_log_file_path_in_root(&utils::assets::asset_dir_path()?, session, id);
            let running = process.status == ExecutionProcessStatus::Running;
            let mut response =
                log_page(&path, page.cursor.unwrap_or_default(), page.limit, running).await?;
            response["source"] = json!("execution_process");
            response["output_format"] = json!("separate_streams");
            response["exit_code"] = json!(process.exit_code);
            response["status"] = json!(process.status);
            response
        }
        _ => return Err(missing()),
    };
    response["section"] = json!("evidence");
    response["evidence_ref"] = json!(id);
    response["run_id"] = json!(run);
    Ok(response)
}

fn event_page(mut item: Value, page: &EvidencePage<'_>) -> anyhow::Result<Value> {
    ensure!(
        page.cursor.is_none() && (page.offset == 0 || page.expected_revision.is_some()),
        errors::rejection_with_message(
            Category::Validation,
            "Event pages use offset and expected_revision"
        )
    );
    let event = item.as_object_mut().unwrap().remove("event").unwrap();
    let status = if event["type"].is_null() {
        event["content_status"].as_str().unwrap_or("withheld")
    } else if event["content_withheld"] == true {
        "withheld"
    } else if event["type"] == "tool_call" {
        event["result_status"].as_str().unwrap_or("not_recorded")
    } else if event["type"] == "error" {
        "available"
    } else if event["content"].as_str() == Some("") {
        "empty"
    } else if event["content"].is_null() {
        "not_recorded"
    } else {
        "available"
    };
    let output_format = event["output_format"].as_str().unwrap_or("as_saved");
    // Event rows are immutable. Include the public projection in the revision
    // because historical repair can add a previously missing matching start.
    let body = if event["type"].is_null() {
        String::new()
    } else {
        event.to_string()
    };
    let revision = format!("{}:{:x}", item["event_id"], Sha256::digest(body.as_bytes()));
    ensure!(
        page.expected_revision
            .is_none_or(|expected| expected == revision),
        errors::rejection_with_message(
            Category::Conflict,
            "Evidence changed; restart at offset zero"
        )
    );
    let total = body.chars().count();
    let offset = page.offset as usize;
    ensure!(offset <= total, errors::rejection(Category::Validation));
    let text: String = body
        .chars()
        .skip(offset)
        .take(page.limit as usize)
        .collect();
    let next = (offset + page.limit as usize).min(total);
    item["source"] = json!("event");
    item["output_format"] = json!(output_format);
    item["content_status"] = json!(status);
    item["original_output_complete"] = Value::Null;
    item["exit_code"] = event["exit_code"].clone();
    item["revision"] = json!(revision);
    item["content"] = json!(text);
    item["offset"] = json!(offset);
    item["total_characters"] = json!(total);
    item["has_more"] = json!(next < total);
    item["next_offset"] = json!((next < total).then_some(next));
    item["saved_eof"] = json!(next == total);
    Ok(item)
}

async fn log_page(
    path: &Path,
    mut cursor: LogCursor,
    limit: u32,
    running: bool,
) -> anyhow::Result<Value> {
    let mut result = json!({"items":[],"original_output_complete":null});
    let file = match File::open(path).await {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let status = if cursor.byte_offset != 0 || cursor.char_offset != 0 {
                "missing"
            } else if running {
                "pending"
            } else {
                "not_recorded"
            };
            result["content_status"] = json!(status);
            result["next_cursor"] = json!(cursor);
            return Ok(result);
        }
        Err(error) => return Err(error.into()),
    };
    let mut reader = BufReader::new(file);
    ensure!(
        cursor.byte_offset <= reader.get_ref().metadata().await?.len(),
        errors::rejection_with_message(
            Category::Conflict,
            "Saved log shortened; restart without cursor"
        )
    );
    reader.seek(SeekFrom::Start(cursor.byte_offset)).await?;
    let mut line = Vec::new();
    let mut remaining = limit as usize;
    let mut items = Vec::new();
    let mut gaps = 0;
    let mut pending_record = false;
    while remaining > 0 {
        line.clear();
        let bytes = reader.read_until(b'\n', &mut line).await?;
        if bytes == 0 || !line.ends_with(b"\n") {
            pending_record = bytes > 0;
            ensure!(
                cursor.char_offset == 0,
                errors::rejection_with_message(
                    Category::Conflict,
                    "Saved log shortened; restart without cursor"
                )
            );
            break;
        }
        let decoded = serde_json::from_slice::<LogMsg>(&line);
        let (stream, text) = match decoded {
            Ok(LogMsg::Stdout(text)) => ("stdout", text),
            Ok(LogMsg::Stderr(text)) => ("stderr", text),
            other => {
                ensure!(
                    cursor.char_offset == 0,
                    errors::rejection(Category::Conflict)
                );
                if other.is_err() {
                    gaps += 1;
                }
                cursor.byte_offset += bytes as u64;
                remaining -= 1;
                continue;
            }
        };
        let mut chars = text.chars();
        let total = chars.clone().count();
        ensure!(
            cursor.char_offset <= total,
            errors::rejection_with_message(
                Category::Conflict,
                "Saved log shortened; restart without cursor"
            )
        );
        let chunk: String = chars
            .by_ref()
            .skip(cursor.char_offset)
            .take(remaining)
            .collect();
        let consumed = chunk.chars().count();
        items.push(json!({"stream":stream,"content":chunk}));
        remaining -= consumed.max(1);
        if cursor.char_offset + consumed < total {
            cursor.char_offset += consumed;
        } else {
            cursor.byte_offset += bytes as u64;
            cursor.char_offset = 0;
        }
    }
    let saved_eof =
        pending_record || cursor.byte_offset >= reader.get_ref().metadata().await?.len();
    result["content_status"] = json!(if gaps > 0 || (pending_record && !running) {
        "missing"
    } else if !items.is_empty() {
        "available"
    } else if running && cursor.byte_offset == 0 {
        "pending"
    } else {
        "empty"
    });
    result["items"] = json!(items);
    result["missing_records"] = json!(gaps);
    result["pending_record"] = json!(pending_record);
    result["saved_eof"] = json!(saved_eof);
    result["has_more"] = json!(!saved_eof);
    result["next_cursor"] = json!(cursor);
    Ok(result)
}

async fn setup_id(pool: &SqlitePool, run: Uuid) -> anyhow::Result<Option<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT setup_execution_process_id FROM agent_run_launch_gates WHERE agent_run_id=?",
    )
    .bind(run)
    .fetch_optional(pool)
    .await?
    .flatten())
}

pub(super) async fn links(
    pool: &SqlitePool,
    project: Option<Uuid>,
    workspace: Uuid,
    session: Uuid,
    run: Uuid,
) -> anyhow::Result<(Option<Uuid>, Option<Uuid>)> {
    Ok((
        auto_merge_id(pool, project, workspace, session, run, None).await?,
        setup_id(pool, run).await?,
    ))
}

// A historical Run may still own evidence after a different Run takes over
// the Auto-merge. Match the individual receipt or evidence in that case.
async fn auto_merge_id(
    pool: &SqlitePool,
    project: Option<Uuid>,
    workspace: Uuid,
    session: Uuid,
    run: Uuid,
    process: Option<Uuid>,
) -> anyhow::Result<Option<Uuid>> {
    let Some(project) = project else {
        return Ok(None);
    };
    Ok(sqlx::query_scalar(
        "SELECT id FROM integration_runs i
         WHERE i.project_id=?1 AND i.workspace_id=?2 AND i.session_id=?3
           AND ((?5 IS NULL AND i.agent_run_id=?4)
             OR EXISTS (SELECT 1 FROM json_each(i.payload,'$.evidence') e
                  WHERE e.value ->> 'agent_run_id'=?6
                    AND (?5 IS NULL OR e.value ->> 'process_id'=?5))
             OR EXISTS (SELECT 1 FROM json_each(i.payload,'$.history') h
                  WHERE h.value ->> '$.input.action'='verify'
                    AND h.value ->> '$.input.workspace_id'=?7
                    AND h.value ->> '$.input.agent_run_id'=?6
                    AND h.value ->> 'process_id' IS NOT NULL
                    AND (?5 IS NULL OR h.value ->> 'process_id'=?5)))
         ORDER BY i.updated_at DESC,i.id LIMIT 1",
    )
    .bind(project)
    .bind(workspace)
    .bind(session)
    .bind(run)
    .bind(process.map(|id| id.to_string()))
    .bind(run.to_string())
    .bind(workspace.to_string())
    .fetch_optional(pool)
    .await?)
}

/// Only metadata leaves SQLite, even for large canonical activity bodies.
pub(super) async fn subagents(
    pool: &SqlitePool,
    run: Uuid,
    session: Uuid,
    provider: &str,
) -> anyhow::Result<Value> {
    type Attempt = (Uuid, i64, String, Option<String>, Option<String>);
    let attempt: Option<Attempt> = sqlx::query_as(
        "SELECT a.id,a.attempt_number,a.projection_status,n.mapper_version,n.integrity_status
         FROM agent_run_attempts a LEFT JOIN native_audit_streams n ON n.run_attempt_id=a.id
         WHERE a.agent_run_id=? ORDER BY a.attempt_number DESC LIMIT 1",
    )
    .bind(run)
    .fetch_optional(pool)
    .await?;
    let Some((attempt, number, projection, mapper, integrity)) = attempt else {
        return Ok(json!({"availability":"no_attempt","observed_children":0}));
    };
    let supported = provider == DirectProvider::Codex.id();
    // Earlier mappers could label an interrupt request as interrupted.
    let current_mapper = mapper.as_deref() == Some(DirectProvider::Codex.versions().mapper);
    let mut partial = projection != "current"
        || !current_mapper
        || matches!(
            integrity.as_deref(),
            Some("partial" | "corrupt" | "audit_failed" | "recovered")
        );
    let mut first = None;
    let mut first_start = None;
    let mut last = None;
    let mut children = HashMap::new();
    if supported {
        type Activity = (
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let mut rows = sqlx::query_as::<_, Activity>(
            "SELECT CASE WHEN schema_version=1 AND payload_version=1 AND json_valid(event_envelope)
                    THEN CASE WHEN json_type(event_envelope,'$.payload.data.activity.thread_id')='text'
                              THEN json_extract(event_envelope,'$.payload.data.activity.thread_id') END END,
                    CASE WHEN schema_version=1 AND payload_version=1 AND json_valid(event_envelope)
                    THEN CAST(json_extract(event_envelope,'$.payload.data.activity.parent_thread_id') AS TEXT) END,
                    CASE WHEN schema_version=1 AND payload_version=1 AND json_valid(event_envelope)
                    THEN CAST(json_extract(event_envelope,'$.payload.data.activity.kind') AS TEXT) END,
                    CASE WHEN json_valid(event_envelope) THEN CAST(json_extract(event_envelope,'$.timestamp') AS TEXT) END
             FROM agent_events WHERE run_attempt_id=? AND agent_run_id=? AND session_id=?
               AND CASE WHEN schema_version!=1 OR payload_version!=1 OR NOT json_valid(event_envelope)
                        THEN 1 ELSE json_extract(event_envelope,'$.payload.type')='agent_activity' END
             ORDER BY sequence",
        )
        .bind(attempt).bind(run).bind(session).fetch(pool);
        while let Some((thread, parent, kind, timestamp)) = rows.try_next().await? {
            let Some(thread) = thread.filter(|id| !id.is_empty() && Some(id) != parent.as_ref())
            else {
                partial = true;
                continue;
            };
            let timestamp = timestamp
                .as_deref()
                .and_then(|value| value.parse::<DateTime<Utc>>().ok());
            partial |= timestamp.is_none();
            if let Some(time) = timestamp {
                first = Some(first.map_or(time, |previous: DateTime<Utc>| previous.min(time)));
                last = Some(last.map_or(time, |previous: DateTime<Utc>| previous.max(time)));
                if kind.as_deref() == Some("started") {
                    first_start = Some(
                        first_start.map_or(time, |previous: DateTime<Utc>| previous.min(time)),
                    );
                }
            }
            let state = children.entry(thread).or_insert((None, None));
            match kind.as_deref() {
                Some("started" | "running" | "pendingInit") => *state = (Some(false), timestamp),
                Some("completed" | "failed") => *state = (Some(true), timestamp),
                Some("interrupted") if current_mapper => *state = (Some(true), timestamp),
                Some("answer" | "commentary" | "tool" | "observed" | "interrupt_requested") => {}
                _ => *state = (None, None),
            }
        }
    }
    let all_ended =
        !children.is_empty() && children.values().all(|(ended, _)| *ended == Some(true));
    let all_ended_at = if all_ended {
        children
            .values()
            .map(|(_, at)| *at)
            .collect::<Option<Vec<_>>>()
            .and_then(|times| times.into_iter().max())
    } else {
        None
    };
    Ok(json!({
        "attempt_id":attempt,"attempt_number":number,
        "availability": if !supported { "unsupported" } else if partial { "partial" }
            else if children.is_empty() { "not_observed" } else { "observed" },
        "observed_children":children.len(),
        "scope":"observed children and descendants in this attempt",
        "first_observed_at":first,"first_started_at":first_start,"last_observed_at":last,
        "observed_state": if all_ended { "all_observed_ended" }
            else if children.values().any(|(ended, _)| *ended == Some(false)) { "nonterminal_observed" }
            else { "unknown" },
        "observed_all_ended_at":all_ended_at,
        "currently_running":null
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_mcp::{
        integration_read, runtime_read,
        runtime_write_tests::{emit_questions, fixture, insert_run},
    };

    #[tokio::test]
    async fn log_pages_resume_partial_records_and_appended_output() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logs.jsonl");
        let pending = log_page(&path, LogCursor::default(), 2, true)
            .await
            .unwrap();
        assert_eq!(pending["content_status"], "pending");
        let missing = log_page(&path, LogCursor::default(), 2, false)
            .await
            .unwrap();
        assert_eq!(missing["content_status"], "not_recorded");

        let first_log = "{\"Stdout\":\"最初😀\"}\n";
        let next_log = "{\"Stderr\":\"エラー\"}\n";
        tokio::fs::write(&path, format!("{first_log}{}", &next_log[..10]))
            .await
            .unwrap();
        let first = log_page(&path, LogCursor::default(), 2, true)
            .await
            .unwrap();
        assert_eq!(
            first["items"],
            json!([{"stream":"stdout","content":"最初"}])
        );
        assert_eq!(
            first["next_cursor"],
            json!({"byte_offset":0,"char_offset":2})
        );
        let cursor = serde_json::from_value(first["next_cursor"].clone()).unwrap();
        let partial = log_page(&path, cursor, 4, true).await.unwrap();
        assert_eq!(partial["items"][0]["content"], "😀");
        assert_eq!(partial["pending_record"], true);
        assert_eq!(partial["saved_eof"], true);
        let cursor = serde_json::from_value(partial["next_cursor"].clone()).unwrap();

        use tokio::io::AsyncWriteExt;
        let mut writer = tokio::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .await
            .unwrap();
        writer.write_all(next_log[10..].as_bytes()).await.unwrap();
        writer
            .write_all(b"broken record\n{\"Stdout\":\"\"}\n")
            .await
            .unwrap();
        writer.flush().await.unwrap();
        let next = log_page(&path, cursor, 10, false).await.unwrap();
        assert_eq!(
            next["items"],
            json!([
                {"stream":"stderr","content":"エラー"},{"stream":"stdout","content":""}
            ])
        );
        assert_eq!(next["missing_records"], 1);
        assert_eq!(next["content_status"], "missing");
        assert_eq!(next["saved_eof"], true);
        assert!(next["original_output_complete"].is_null());

        let cursor = serde_json::from_value(next["next_cursor"].clone()).unwrap();
        tokio::fs::write(&path, b"").await.unwrap();
        assert!(
            log_page(&path, cursor, 2, false)
                .await
                .unwrap_err()
                .to_string()
                .contains("shortened")
        );
    }

    #[tokio::test]
    async fn host_references_follow_setup_gate_and_individual_validation_receipt() {
        let (remote, _, _, target, _) = fixture().await;
        let pool = &remote.pool;
        let other_run = Uuid::new_v4();
        insert_run(pool, target.session_id, target.workspace_id, other_run).await;
        let setup = Uuid::new_v4();
        let validation = Uuid::new_v4();
        let unrelated = Uuid::new_v4();
        for (id, reason) in [
            (setup, "setupscript"),
            (validation, "integrationvalidation"),
            (unrelated, "setupscript"),
        ] {
            sqlx::query("INSERT INTO execution_processes(id,session_id,run_reason,status,exit_code) VALUES(?,?,?,'failed',101)")
                .bind(id).bind(target.session_id).bind(reason).execute(pool).await.unwrap();
        }
        sqlx::query("INSERT INTO agent_run_launch_gates (agent_run_id,setup_action,setup_execution_process_id,gate_status) VALUES(?,'{}',?,'waiting_setup')")
            .bind(target.agent_run_id).bind(setup).execute(pool).await.unwrap();

        let repo = Uuid::new_v4();
        sqlx::query("INSERT INTO repos(id,path,name,display_name) VALUES(?,'/fixture/host-proof','host-proof','Test')")
            .bind(repo).execute(pool).await.unwrap();
        let integration = Uuid::new_v4();
        let request = Uuid::new_v4();
        let mut payload = db::models::integration::IntegrationPayload::default();
        payload.history.push(json!({
            "request_id":request,"process_id":validation,"candidate_commit":"fixed",
            "input":{"action":"verify","workspace_id":target.workspace_id,"agent_run_id":target.agent_run_id,"command":"do not publish the receipt body"}
        }));
        sqlx::query("INSERT INTO integration_runs(id,request_key,project_id,repository_id,storage_identity,target_ref,status,workspace_id,session_id,agent_run_id,payload)
                    VALUES(?,?,?,?,'storage','refs/heads/main','validating',?,?,?,?)")
            .bind(integration).bind(integration.to_string()).bind(target.project_id).bind(repo)
            .bind(target.workspace_id).bind(target.session_id).bind(other_run)
            .bind(serde_json::to_string(&payload).unwrap()).execute(pool).await.unwrap();
        sqlx::query("UPDATE execution_processes SET status='running',exit_code=NULL WHERE id=?")
            .bind(validation)
            .execute(pool)
            .await
            .unwrap();
        let validation_page = integration_read::call(
            &remote,
            "get_auto_merge",
            json!({"auto_merge_id":integration,"section":"validation"}),
        )
        .await
        .unwrap();
        assert_eq!(
            validation_page["pending_validation"][0]["process_id"],
            json!(validation)
        );
        assert_eq!(
            validation_page["pending_validation"][0]["agent_run_id"],
            json!(target.agent_run_id)
        );
        assert!(!validation_page.to_string().contains("do not publish"));
        // Cancellation is recorded before the process has stopped.
        for (status, cancelled) in [("validating", true), ("cancelled", true), ("failed", false)] {
            sqlx::query("UPDATE integration_runs SET status=?,cancel_requested=? WHERE id=?")
                .bind(status)
                .bind(cancelled)
                .bind(integration)
                .execute(pool)
                .await
                .unwrap();
            let page = integration_read::call(
                &remote,
                "get_auto_merge",
                json!({"auto_merge_id":integration,"section":"validation"}),
            )
            .await
            .unwrap();
            assert_eq!(page["pending_validation"], json!([]), "{status}");
        }
        sqlx::query(
            "UPDATE integration_runs SET status='integrating',cancel_requested=0 WHERE id=?",
        )
        .bind(integration)
        .execute(pool)
        .await
        .unwrap();
        for status in ["completed", "killed", "failed"] {
            sqlx::query("UPDATE execution_processes SET status=?,exit_code=101 WHERE id=?")
                .bind(status)
                .bind(validation)
                .execute(pool)
                .await
                .unwrap();
            let page = integration_read::call(
                &remote,
                "get_auto_merge",
                json!({"auto_merge_id":integration,"section":"validation"}),
            )
            .await
            .unwrap();
            assert_eq!(page["pending_validation"], json!([]), "{status}");
        }

        for (run, id, allowed) in [
            (target.agent_run_id, setup, true),
            (target.agent_run_id, validation, true),
            (target.agent_run_id, unrelated, false),
            (other_run, validation, false),
            (other_run, setup, false),
        ] {
            let result = runtime_read::call(&remote,"get_run",json!({
                "project_id":target.project_id,"workspace_id":target.workspace_id,"agent_run_id":run,
                "section":"evidence","evidence_ref":id
            })).await;
            assert_eq!(result.is_ok(), allowed, "{result:?}");
            if let Ok(result) = result {
                assert_eq!(result["exit_code"], 101);
                assert_eq!(result["source"], "execution_process");
            }
        }
        let detail = runtime_read::call(&remote,"get_run",json!({
            "project_id":target.project_id,"workspace_id":target.workspace_id,"agent_run_id":target.agent_run_id
        })).await.unwrap();
        assert_eq!(detail["setup_process_id"], json!(setup));
        assert_eq!(detail["auto_merge_id"], json!(integration));

        // The recorded evidence remains discoverable if the running receipt is absent.
        payload.history.clear();
        payload
            .evidence
            .push(db::models::integration::IntegrationEvidence {
                request_id: request,
                agent_run_id: target.agent_run_id,
                process_id: Some(validation),
                code_commit: "fixed".into(),
                command: None,
                result: "failed".into(),
                actor: "host_execution".into(),
                reason: String::new(),
                remaining_risk: String::new(),
            });
        sqlx::query("UPDATE integration_runs SET payload=? WHERE id=?")
            .bind(serde_json::to_string(&payload).unwrap())
            .bind(integration)
            .execute(pool)
            .await
            .unwrap();
        let stored = integration_read::call(
            &remote,
            "get_auto_merge",
            json!({"auto_merge_id":integration,"section":"validation"}),
        )
        .await
        .unwrap();
        assert_eq!(stored["items"][0]["process_id"], json!(validation));
        assert_eq!(stored["pending_validation"], json!([]));
        assert_eq!(
            auto_merge_id(
                pool,
                Some(target.project_id),
                target.workspace_id,
                target.session_id,
                target.agent_run_id,
                Some(validation)
            )
            .await
            .unwrap(),
            Some(integration)
        );
    }

    #[tokio::test]
    async fn subagent_latest_explicit_state_survives_late_output_and_observes_resume() {
        let (remote, _, _, target, _) = fixture().await;
        let pool = &remote.pool;
        emit_questions(pool, &target).await;
        let (turn, attempt): (Uuid, Uuid) =
            sqlx::query_as("SELECT turn_id,id FROM agent_run_attempts WHERE agent_run_id=?")
                .bind(target.agent_run_id)
                .fetch_one(pool)
                .await
                .unwrap();
        sqlx::query("INSERT INTO native_audit_streams(id,session_id,agent_run_id,run_attempt_id,audit_schema_version,adapter_version,mapper_version,manifest_relative_path,frames_relative_path)
            VALUES(?,?,?,?,1,'current',?,'fixture-manifest','fixture-frames')")
            .bind(Uuid::new_v4()).bind(target.session_id).bind(target.agent_run_id).bind(attempt).bind(DirectProvider::Codex.versions().mapper).execute(pool).await.unwrap();
        let args = json!({"project_id":target.project_id,"workspace_id":target.workspace_id,"agent_run_id":target.agent_run_id});
        let empty = runtime_read::call(&remote, "get_run", args.clone())
            .await
            .unwrap();
        assert_eq!(empty["subagents"]["availability"], "not_observed");
        for (seq, child, kind, version) in [
            (4, "a", "started", 1),
            (5, "b", "completed", 1),
            (6, "a", "completed", 1),
            (7, "a", "answer", 1),
            (8, "a", "running", 1),
            (9, "a", "interrupted", 1),
            (10, "c", "started", 2),
        ] {
            let event = json!({"timestamp":format!("2026-12-01T01:02:{seq:02}Z"),
            "payload":{"type":"agent_activity","data":{"activity":{
                "thread_id":child,"parent_thread_id":"root","kind":kind,
                "content":if seq==7 { "あ".repeat(20000) } else { String::new() }
            }}}});
            sqlx::query("INSERT INTO agent_events(event_id,session_id,agent_run_id,turn_id,run_attempt_id,run_attempt_number,sequence,correlation_id,schema_version,payload_version,event_envelope)
                VALUES(?,?,?,?,?,1,?,?,?,1,?)")
                .bind(Uuid::new_v4()).bind(target.session_id).bind(target.agent_run_id).bind(turn)
                .bind(attempt).bind(seq).bind(Uuid::new_v4()).bind(version).bind(event.to_string()).execute(pool).await.unwrap();
            if seq == 8 {
                sqlx::query("UPDATE agent_runs SET status='succeeded' WHERE id=?")
                    .bind(target.agent_run_id)
                    .execute(pool)
                    .await
                    .unwrap();
            }
            if [7, 8, 10].contains(&seq) {
                let summary = runtime_read::call(&remote, "get_run", args.clone())
                    .await
                    .unwrap()["subagents"]
                    .clone();
                assert_eq!(summary["observed_children"], 2);
                assert_eq!(summary["attempt_id"], json!(attempt));
                assert_eq!(summary["first_started_at"], "2026-12-01T01:02:04Z");
                assert!(summary["currently_running"].is_null());
                match seq {
                    7 => {
                        assert_eq!(summary["availability"], "observed");
                        assert_eq!(summary["observed_all_ended_at"], "2026-12-01T01:02:06Z");
                        assert_eq!(summary["last_observed_at"], "2026-12-01T01:02:07Z");
                    }
                    8 => {
                        assert_eq!(summary["observed_state"], "nonterminal_observed");
                        assert!(summary["observed_all_ended_at"].is_null());
                    }
                    _ => {
                        assert_eq!(summary["availability"], "partial");
                        assert_eq!(summary["observed_all_ended_at"], "2026-12-01T01:02:09Z");
                    }
                }
            }
        }
        // v9 could emit interrupted when an interrupt was only requested.
        sqlx::query("UPDATE native_audit_streams SET mapper_version='codex-mapper-v9' WHERE run_attempt_id=?")
            .bind(attempt).execute(pool).await.unwrap();
        let legacy = subagents(pool, target.agent_run_id, target.session_id, "codex")
            .await
            .unwrap();
        assert_eq!(legacy["availability"], "partial");
        assert_eq!(legacy["observed_children"], 2);
        assert_eq!(legacy["observed_state"], "unknown");
        assert!(legacy["observed_all_ended_at"].is_null());

        let unsupported = subagents(pool, target.agent_run_id, target.session_id, "claude_code")
            .await
            .unwrap();
        assert_eq!(unsupported["availability"], "unsupported");
        let next_attempt = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,attempt_number,mode,transport,schema_version,payload_version,capability_snapshot,request_envelope,status)
            VALUES(?,?,?,?,?,2,'launch','stdio_rpc',1,1,'{}','{}','running')")
            .bind(next_attempt).bind(target.agent_run_id).bind(turn).bind(Uuid::new_v4()).bind(next_attempt.to_string()).execute(pool).await.unwrap();
        let summary = subagents(pool, target.agent_run_id, target.session_id, "codex")
            .await
            .unwrap();
        assert_eq!(summary["attempt_id"], json!(next_attempt));
        assert_eq!(summary["observed_children"], 0);
        assert_eq!(summary["availability"], "partial");
    }

    // Run explicitly with LOCAL_728_LOG_FIXTURE set to the saved LOCAL-722 JSONL.
    #[tokio::test]
    #[ignore = "requires a path to the retained LOCAL-722 log"]
    async fn retained_local_722_log_matches_saved_stream_order_and_content() {
        let path = std::env::var_os("LOCAL_728_LOG_FIXTURE").unwrap();
        let path = Path::new(&path);
        let original = tokio::fs::read_to_string(path).await.unwrap();
        let expected = utils::execution_logs::parse_log_jsonl_lossy(Uuid::nil(), &original);
        let instance = utils::instance::explicit_instance_dir_read_only()
            .unwrap()
            .expect("set a dedicated LVK_INSTANCE_DIR");
        let data = instance.join("data");
        assert!(
            !data.exists() || data.read_dir().unwrap().next().is_none(),
            "use an empty LVK_INSTANCE_DIR for replay"
        );
        let (remote, _, _, target, _) = fixture().await;
        let process = Uuid::parse_str("b627c7d6-92b7-45b8-ace5-35d8ec472cbf").unwrap();
        let saved_path = process_log_file_path_in_root(&data, target.session_id, process);
        tokio::fs::create_dir_all(saved_path.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::copy(path, saved_path).await.unwrap();
        sqlx::query("INSERT INTO execution_processes(id,session_id,run_reason,status,exit_code) VALUES(?,?,'integrationvalidation','failed',101)")
            .bind(process).bind(target.session_id).execute(&remote.pool).await.unwrap();
        let repository = Uuid::new_v4();
        sqlx::query("INSERT INTO repos(id,path,name,display_name) VALUES(?,'/fixture/local-722','local-722','Test')")
            .bind(repository).execute(&remote.pool).await.unwrap();
        let integration = Uuid::new_v4();
        let payload = db::models::integration::IntegrationPayload {
            evidence: vec![db::models::integration::IntegrationEvidence {
                request_id: Uuid::new_v4(),
                agent_run_id: target.agent_run_id,
                process_id: Some(process),
                code_commit: "fixture".into(),
                command: Some("backend:test".into()),
                result: "failed".into(),
                actor: "host_execution".into(),
                reason: String::new(),
                remaining_risk: String::new(),
            }],
            ..Default::default()
        };
        sqlx::query("INSERT INTO integration_runs(id,request_key,project_id,repository_id,storage_identity,target_ref,status,workspace_id,session_id,agent_run_id,payload)
                    VALUES(?,?,?,?,'fixture','refs/heads/main','failed',?,?,?,?)")
            .bind(integration).bind(integration.to_string()).bind(target.project_id).bind(repository)
            .bind(target.workspace_id).bind(target.session_id).bind(target.agent_run_id)
            .bind(serde_json::to_string(&payload).unwrap()).execute(&remote.pool).await.unwrap();
        let mut cursor = LogCursor::default();
        let mut actual: Vec<(String, String)> = Vec::new();
        loop {
            let response = runtime_read::call(&remote,"get_run",json!({
                "project_id":target.project_id,"workspace_id":target.workspace_id,"agent_run_id":target.agent_run_id,
                "section":"evidence","evidence_ref":process,"cursor":cursor,"limit":4096
            })).await.unwrap();
            assert_eq!(response["exit_code"], 101);
            assert_eq!(response["output_format"], "separate_streams");
            assert_eq!(response["missing_records"], 0);
            for (index, item) in response["items"].as_array().unwrap().iter().enumerate() {
                let stream = item["stream"].as_str().unwrap();
                let text = item["content"].as_str().unwrap();
                if index == 0 && cursor.char_offset > 0 {
                    let (previous_stream, previous_text) = actual.last_mut().unwrap();
                    assert_eq!(previous_stream, stream);
                    previous_text.push_str(text);
                } else {
                    actual.push((stream.into(), text.into()));
                }
            }
            cursor = serde_json::from_value(response["next_cursor"].clone()).unwrap();
            if response["saved_eof"] == true {
                break;
            }
        }
        assert_eq!(actual.len(), 1584);
        assert_eq!(actual.len(), expected.len());
        let (mut stdout, mut stderr) = (0, 0);
        for ((stream, text), original) in actual.into_iter().zip(expected) {
            match original {
                LogMsg::Stdout(expected) => {
                    assert_eq!(stream, "stdout");
                    assert_eq!(text, expected);
                    stdout += text.len()
                }
                LogMsg::Stderr(expected) => {
                    assert_eq!(stream, "stderr");
                    assert_eq!(text, expected);
                    stderr += text.len()
                }
                _ => panic!("unexpected saved log record"),
            }
        }
        assert_eq!((stdout, stderr), (155185, 8816));
    }
}
