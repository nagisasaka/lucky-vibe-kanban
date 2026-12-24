//! Public projection of saved canonical events shared by list and evidence reads.
use std::collections::{HashMap, HashSet};

use anyhow::ensure;
use executors::{
    executors::provider_adapter::safe_codex_error_code, runtime::AgentRuntimeErrorKind,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use uuid::Uuid;

use super::{
    Remote,
    read::{arguments, definition},
};

const PAGE_BYTES: usize = 128 * 1024;
// Even with JSON escaping and both MCP content copies, a single item fits the relay.
const MAX_COMMENTARY_BYTES: usize = 1024 * 1024;
const SCAN_BATCH: i64 = 128;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    project_id: Uuid,
    workspace_id: Uuid,
    session_id: Uuid,
    agent_run_id: Uuid,
    /// Optional assertion of the Workspace's linked Issue.
    issue_id: Option<Uuid>,
    /// Resume from next_cursor, even when has_more was false.
    cursor: Option<Uuid>,
    /// Initial window only. Latest starts with the newest visible events. If latest returns no cursor, use beginning for the next read.
    #[serde(default)]
    start: Start,
    /// Pages normally fit a 128 KiB item budget.
    /// Items per page (default 20, capped at 50).
    #[serde(default = "super::default_limit")]
    #[schemars(range(min = 1))]
    limit: u64,
}

#[derive(Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Start {
    #[default]
    Beginning,
    Latest,
}

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    vec![definition::<Args>(
        "list_run_events",
        "Read saved progress from a workspace agent Run, from the beginning or the latest events. Use next_cursor to read later events, including after reaching the end. Returns saved commentary, system notifications, safe diagnostics, child activity, tool inputs and results. Long evidence includes evidence_ref for get_run(section=evidence). Use get_run_result for the final response.",
    )]
}

pub(super) async fn call(remote: &Remote, args: Value) -> anyhow::Result<Value> {
    let args: Args = arguments(args)?;

    let limit = super::read::page_limit(args.limit, 50)?;
    // Join the Session as well as the Run: matching UUIDs supplied by callers
    // are not proof of ancestry. Scope, cursor and page share a read snapshot.
    // No current-run restriction: history is readable.
    let mut transaction = remote.pool.begin().await?;
    let sql = format!(
        "{} SELECT r.status,r.projection_status,r.provider_id,w.issue_id FROM agent_runs r JOIN sessions s ON s.id=r.session_id AND s.workspace_id=r.workspace_id JOIN visible w ON w.id=r.workspace_id WHERE r.id=?2 AND r.workspace_id=?3 AND r.session_id=?4 AND w.project_id IS ?5",
        super::read::VISIBLE_WORKSPACES
    );
    let owner_project = (!args.project_id.is_nil()).then_some(args.project_id);
    let run = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(remote.visible_projects())
        .bind(args.agent_run_id)
        .bind(args.workspace_id)
        .bind(args.session_id)
        .bind(owner_project)
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or_else(|| super::errors::rejection(utils::mcp_error::Category::NotFound))?;
    let issue: Option<Uuid> = run.try_get("issue_id")?;
    ensure!(
        args.issue_id.is_none() || args.issue_id == issue,
        super::errors::rejection(utils::mcp_error::Category::Permission)
    );
    let provider: String = run.try_get("provider_id")?;
    let mut response = json!({
        "provider": provider, "project_id": owner_project, "issue_id": issue,
        "workspace_id": args.workspace_id, "session_id": args.session_id, "run_id": args.agent_run_id,
        "status": run.try_get::<String, _>("status")?,
        "projection_status": run.try_get::<String, _>("projection_status")?,
        "observed_at": chrono::Utc::now(),
        "visibility": "saved public event data; excludes internal and unsaved events",
        "final_response_tool": "get_run_result"
    });
    let mut reader = EventReader {
        db: &mut transaction,
        run_id: args.agent_run_id,
        session_id: args.session_id,
        claude: provider == "claude_code",
        codex: provider == "codex",
        claude_attempt: None,
    };
    let page = reader.page(args.cursor, args.start, limit as usize).await?;
    transaction.commit().await?;
    page.write(&mut response);
    Ok(response)
}

fn invalid(message: &'static str) -> anyhow::Error {
    super::errors::rejection_with_message(utils::mcp_error::Category::Validation, message)
}

type Position = (i64, i64);

#[derive(sqlx::FromRow)]
struct EventRow {
    event_id: Uuid,
    run_attempt_id: Uuid,
    run_attempt_number: i64,
    sequence: i64,
    created_at: String,
    kind: Option<String>,
}

const EVENT_COLUMNS: &str = "event_id, run_attempt_id, run_attempt_number, sequence, created_at,
     CASE WHEN schema_version=1 AND payload_version=1 AND json_valid(event_envelope)
          THEN json_extract(event_envelope, '$.payload.type') END AS kind";

impl EventRow {
    fn position(&self) -> Position {
        (self.run_attempt_number, self.sequence)
    }

    fn item(&self, event: Value) -> Value {
        json!({
            "event_id": self.event_id, "run_attempt_id": self.run_attempt_id,
            "run_attempt_number": self.run_attempt_number, "sequence": self.sequence,
            "recorded_at": self.created_at, "event": event
        })
    }
}

struct EventReader<'a> {
    db: &'a mut SqliteConnection,
    run_id: Uuid,
    session_id: Uuid,
    claude: bool,
    codex: bool,
    claude_attempt: Option<ClaudeAttempt>,
}

struct ClaudeAttempt {
    id: Uuid,
    classified_messages: HashSet<String>,
    commentary: HashMap<Uuid, Uuid>,
}

#[derive(Default)]
struct ClaudeMessage {
    text: Option<Uuid>,
    // The first candidate freezes the preceding body, including its absence.
    candidate_text: Option<Option<Uuid>>,
    published: bool,
}

impl EventReader<'_> {
    async fn event(&mut self, id: Uuid) -> anyhow::Result<EventRow> {
        self.find_event(id)
            .await?
            .ok_or_else(|| invalid("Stale or foreign event cursor; restart listing"))
    }

    async fn find_event(&mut self, id: Uuid) -> anyhow::Result<Option<EventRow>> {
        let sql = format!(
            "SELECT {EVENT_COLUMNS} FROM agent_events WHERE event_id=? AND agent_run_id=? AND session_id=?"
        );
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .bind(self.run_id)
            .bind(self.session_id)
            .fetch_optional(&mut *self.db)
            .await
            .map_err(Into::into)
    }

    async fn batch(&mut self, position: Position, latest: bool) -> anyhow::Result<Vec<EventRow>> {
        let (comparison, direction) = if latest { ("<", "DESC") } else { (">", "ASC") };
        let sql = format!(
            "SELECT {EVENT_COLUMNS} FROM agent_events WHERE agent_run_id=? AND session_id=?
             AND (run_attempt_number, sequence) {comparison} (?, ?)
             ORDER BY run_attempt_number {direction}, sequence {direction} LIMIT ?"
        );
        Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(self.run_id)
            .bind(self.session_id)
            .bind(position.0)
            .bind(position.1)
            .bind(SCAN_BATCH)
            .fetch_all(&mut *self.db)
            .await?)
    }

    async fn project(&mut self, row: &EventRow) -> anyhow::Result<Option<Value>> {
        let body_id = match row.kind.as_deref() {
            Some("provider_extension") if self.claude => {
                let attempt = self.claude_attempt(row.run_attempt_id).await?;
                let Some(&body_id) = attempt.commentary.get(&row.event_id) else {
                    return Ok(None);
                };
                body_id
            }
            Some(
                "message"
                | "projection_degraded"
                | "error"
                | "lifecycle_changed"
                | "tool_call"
                | "agent_activity"
                | "goal_updated"
                | "goal_cleared",
            ) => row.event_id,
            _ => return Ok(None),
        };
        // Read body text by primary key only when projecting the event.
        let envelope: String =
            sqlx::query_scalar("SELECT event_envelope FROM agent_events WHERE event_id=?")
                .bind(body_id)
                .fetch_one(&mut *self.db)
                .await?;
        let Ok(envelope) = serde_json::from_str::<Value>(&envelope) else {
            return Ok(None);
        };
        let mut payload = envelope["payload"].clone();
        if self.claude
            && payload["data"]["message"]["role"] == "assistant"
            && row.kind.as_deref() == Some("message")
            && let Some(message_id) = payload["data"]["message"]["message_id"].as_str()
            && self
                .claude_attempt(row.run_attempt_id)
                .await?
                .classified_messages
                .contains(message_id)
        {
            return Ok(None);
        }
        if payload["type"] == "tool_call" {
            self.match_tool_start(row, &mut payload["data"]).await?;
        }
        let raw_codex_item = self.codex
            && (payload["data"]["tool_name"]
                .as_str()
                .is_some_and(|name| name.starts_with("Codex "))
                || (payload["data"]["activity"]["kind"] == "tool"
                    && payload["data"]["activity"]["content"]
                        .as_str()
                        .is_some_and(|text| text.starts_with("Codex "))));
        // The Codex adapter's unknown-item fallback stores the native item.
        // It does not share the visibility contract of normalized tool fields.
        if raw_codex_item {
            if payload["type"] == "tool_call" {
                payload["data"]["tool_name"] = json!("Tool");
                payload["data"]["arguments"] = Value::Null;
                payload["data"]["result"] = Value::Null;
            } else {
                payload["data"]["activity"]["content"] = Value::Null;
            }
        }
        let event = project(&payload).map(|mut event| {
            if raw_codex_item {
                event["content_withheld"] = json!(true);
                if event["type"] == "tool_call" {
                    event["result_status"] = json!("withheld");
                }
            }
            event
        });
        Ok(event)
    }

    async fn match_tool_start(&mut self, row: &EventRow, data: &mut Value) -> anyhow::Result<()> {
        if data["tool_name"] != "unknown_tool"
            && (!data["arguments"].is_null() || data["result"].is_null())
        {
            return Ok(());
        }
        let Some(id) = data["tool_call_id"].as_str() else {
            return Ok(());
        };
        let previous: Option<(Option<String>, Option<sqlx::types::Json<Value>>)> = sqlx::query_as(
            "SELECT json_extract(event_envelope,'$.payload.data.tool_name'),
                    event_envelope -> '$.payload.data.arguments'
             FROM agent_events WHERE run_attempt_id=? AND agent_run_id=? AND session_id=? AND sequence<?
               AND schema_version=1 AND payload_version=1
               AND json_extract(event_envelope,'$.payload.type')='tool_call'
               AND json_extract(event_envelope,'$.payload.data.tool_call_id')=?
               AND json_extract(event_envelope,'$.payload.data.tool_name')!='unknown_tool'
             ORDER BY CASE WHEN json_type(event_envelope,'$.payload.data.arguments') NOT IN ('null')
                           THEN 0 ELSE 1 END, sequence DESC LIMIT 1",
        )
        .bind(row.run_attempt_id).bind(self.run_id).bind(self.session_id).bind(row.sequence).bind(id)
        .fetch_optional(&mut *self.db).await?;
        if let Some((name, arguments)) = previous {
            if data["tool_name"] == "unknown_tool"
                && let Some(name) = name
            {
                data["tool_name"] = json!(name);
            }
            if data["arguments"].is_null()
                && let Some(arguments) = arguments
            {
                data["arguments"] = arguments.0;
            }
        }
        Ok(())
    }

    async fn claude_attempt(&mut self, id: Uuid) -> anyhow::Result<&ClaudeAttempt> {
        if self
            .claude_attempt
            .as_ref()
            .is_none_or(|attempt| attempt.id != id)
        {
            // Scan order is monotonic by attempt in both directions. Load only
            // IDs and marker kinds, once per visited attempt in this snapshot.
            let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
                "WITH markers AS MATERIALIZED (
                    SELECT event_id, sequence,
                           json_extract(event_envelope, '$.payload.data.payload.message_id') AS message_id,
                           json_extract(event_envelope, '$.payload.data.payload.kind') AS kind
                    FROM agent_events
                    WHERE run_attempt_id=?1 AND agent_run_id=?2 AND session_id=?3
                      AND schema_version=1 AND payload_version=1
                      AND json_extract(event_envelope, '$.payload.type')='provider_extension'
                      AND json_extract(event_envelope, '$.payload.data.provider_namespace')='claude_code'
                      AND json_extract(event_envelope, '$.payload.data.provider_event')='agent_message_metadata'
                      AND json_type(event_envelope, '$.payload.data.payload.message_id')='text'
                      AND json_extract(event_envelope, '$.payload.data.payload.kind')
                          IN ('commentary', 'commentary_candidate', 'commentary_confirmed')
                )
                SELECT event_id, message_id, kind FROM (
                    SELECT event_id, message_id, kind, sequence FROM markers
                    UNION ALL
                    SELECT event_id, json_extract(event_envelope, '$.payload.data.message.message_id'),
                           'message', sequence
                    FROM agent_events
                    WHERE run_attempt_id=?1 AND agent_run_id=?2 AND session_id=?3
                      AND schema_version=1 AND payload_version=1
                      AND json_extract(event_envelope, '$.payload.type')='message'
                      AND json_extract(event_envelope, '$.payload.data.message.message_id')
                          IN (SELECT message_id FROM markers)
                      AND json_extract(event_envelope, '$.payload.data.message.role')='assistant'
                      AND json_type(event_envelope, '$.payload.data.final_output')='false'
                      AND json_type(event_envelope, '$.payload.data.message.content')='text'
                ) ORDER BY sequence",
            )
            .bind(id)
            .bind(self.run_id)
            .bind(self.session_id)
            .fetch_all(&mut *self.db)
            .await?;
            let mut messages = HashMap::<_, ClaudeMessage>::new();
            let mut commentary = HashMap::new();
            for (event_id, message_id, kind) in rows {
                let message = messages.entry(message_id).or_default();
                let text = match kind.as_str() {
                    "message" => {
                        message.text = Some(event_id);
                        continue;
                    }
                    "commentary_candidate" => {
                        message.candidate_text.get_or_insert(message.text);
                        continue;
                    }
                    "commentary" => message.text,
                    "commentary_confirmed" => message.candidate_text.flatten(),
                    _ => None,
                };
                if let Some(text) = text.filter(|_| !message.published) {
                    commentary.insert(event_id, text);
                    message.published = true;
                }
            }
            self.claude_attempt = Some(ClaudeAttempt {
                id,
                classified_messages: messages.into_keys().collect(),
                commentary,
            });
        }
        Ok(self.claude_attempt.as_ref().unwrap())
    }

    async fn page(
        &mut self,
        cursor: Option<Uuid>,
        start: Start,
        limit: usize,
    ) -> anyhow::Result<Page> {
        let latest = cursor.is_none() && matches!(start, Start::Latest);
        let position = match cursor {
            Some(id) => self.event(id).await?.position(),
            None if latest => (i64::MAX, i64::MAX),
            None => (0, 0),
        };
        self.scan(position, cursor, latest, limit).await
    }

    async fn scan(
        &mut self,
        mut position: Position,
        cursor: Option<Uuid>,
        latest: bool,
        limit: usize,
    ) -> anyhow::Result<Page> {
        let mut page = Page {
            cursor,
            ..Page::default()
        };
        let mut item_bytes = 0;
        'scan: loop {
            let rows = self.batch(position, latest).await?;
            if rows.is_empty() {
                break;
            }
            for row in rows {
                position = row.position();
                if latest && page.cursor.is_none() {
                    page.cursor = Some(row.event_id);
                }
                if let Some(payload) = self.project(&row).await? {
                    // Leave a lookahead item unconsumed, but advance over any
                    // intervening omitted rows when reading forwards.
                    if page.items.len() == limit {
                        page.has_more = !latest;
                        break 'scan;
                    }
                    let mut item = row.item(payload);
                    if item["event"]["type"] == "commentary" {
                        if let Some(content) = item["event"]["content"].as_str()
                            && content.len() > MAX_COMMENTARY_BYTES
                        {
                            let end = content.floor_char_boundary(MAX_COMMENTARY_BYTES);
                            item["event"]["content_original_bytes"] = json!(content.len());
                            item["event"]["content"] =
                                json!(&item["event"]["content"].as_str().unwrap()[..end]);
                            item["event"]["content_truncated"] = json!(true);
                            item["event"]["evidence_ref"] = json!(row.event_id);
                        }
                    } else if json_size(&item)? > PAGE_BYTES {
                        preview(&mut item, row.event_id)?;
                    }
                    let size = json_size(&item)?;
                    if !page.items.is_empty() && item_bytes + size > PAGE_BYTES {
                        page.has_more = !latest;
                        break 'scan;
                    }
                    item_bytes += size;
                    page.items.push(item);
                    if latest && (page.items.len() == limit || item_bytes >= PAGE_BYTES) {
                        break 'scan;
                    }
                } else {
                    page.omitted += 1;
                }
                if !latest {
                    page.cursor = Some(row.event_id);
                }
            }
        }
        if latest {
            page.items.reverse();
        }
        Ok(page)
    }
}

#[derive(Default)]
struct Page {
    items: Vec<Value>,
    cursor: Option<Uuid>,
    has_more: bool,
    omitted: usize,
}

impl Page {
    fn write(self, response: &mut Value) {
        response["items"] = self.items.into();
        response["next_cursor"] = json!(self.cursor);
        response["has_more"] = self.has_more.into();
        response["omitted_count"] = self.omitted.into();
    }
}

fn json_size(value: &impl Serialize) -> serde_json::Result<usize> {
    #[derive(Default)]
    struct CountBytes(usize);
    impl std::io::Write for CountBytes {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = CountBytes::default();
    serde_json::to_writer(&mut count, value)?;
    Ok(count.0)
}

/// Keep short entries structured. For an oversized entry, fit its display body
/// into the existing serialized page budget and keep the original event reference.
fn preview(item: &mut Value, id: Uuid) -> anyhow::Result<()> {
    let event = &mut item["event"];
    let body = event.to_string();
    for field in ["arguments", "result", "content"] {
        event.as_object_mut().unwrap().remove(field);
    }
    event["content_truncated"] = json!(true);
    event["evidence_ref"] = json!(id);
    event["content_preview"] = json!("");
    let mut size = json_size(item)?;
    // Display identifiers can themselves be long. Their full values are
    // available through the same evidence reference.
    if size > PAGE_BYTES {
        for field in ["tool_name", "agent_path", "thread_id", "parent_thread_id"] {
            item["event"].as_object_mut().unwrap().remove(field);
        }
        size = json_size(item)?;
    }
    let mut remaining = PAGE_BYTES.saturating_sub(size);
    let mut end = 0;
    for ch in body.chars() {
        let encoded = match ch {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
            ch if ch < ' ' => 6,
            ch => ch.len_utf8(),
        };
        if encoded > remaining {
            break;
        }
        remaining -= encoded;
        end += ch.len_utf8();
    }
    item["event"]["content_preview"] = json!(&body[..end]);
    Ok(())
}

fn public_message(kind: &str, content: &str) -> Value {
    let safe = safe_commentary(content);
    json!({"type":kind,"content":safe,"content_withheld":safe.is_none(),"content_truncated":false})
}

pub(super) async fn evidence(
    db: &mut SqliteConnection,
    run: Uuid,
    session: Uuid,
    provider: &str,
    id: Uuid,
) -> anyhow::Result<Option<Value>> {
    let mut reader = EventReader {
        db,
        run_id: run,
        session_id: session,
        claude: provider == "claude_code",
        codex: provider == "codex",
        claude_attempt: None,
    };
    let Some(row) = reader.find_event(id).await? else {
        return Ok(None);
    };
    let event = reader.project(&row).await?;
    Ok(Some(row.item(
        event.unwrap_or_else(|| json!({"content_withheld":true})),
    )))
}

fn project(payload: &Value) -> Option<Value> {
    let data = &payload["data"];
    match payload["type"].as_str()? {
        "message" if data["message"]["role"] == "assistant" && data["final_output"] == false => {
            Some(public_message(
                "commentary",
                data["message"]["content"].as_str()?,
            ))
        }
        "message" if data["message"]["role"] == "system" => Some(public_message(
            "system_message",
            data["message"]["content"].as_str()?,
        )),
        "projection_degraded" => {
            let (reason_code, content) = match data["reason"].as_str()? {
                "Legacy terminal projection has no verified Host terminal/Audit completion proof" => {
                    (
                        "legacy_terminal_unverified",
                        "Legacy terminal projection lacks verified Host terminal or Audit completion evidence.",
                    )
                }
                _ => ("projection_degraded", "Run projection degraded."),
            };
            Some(json!({"type":"projection_degraded","reason_code":reason_code,"content":content}))
        }
        "error" => {
            let error = data["error"].as_object()?;
            let kind = error.get("kind").and_then(|kind| {
                serde_json::from_value::<AgentRuntimeErrorKind>(kind.clone()).ok()
            });
            let provider_code = error
                .get("provider_code")
                .and_then(Value::as_str)
                .and_then(safe_codex_error_code);
            let will_retry = error.get("will_retry").and_then(Value::as_bool);
            Some(json!({
                "type":"error", "error_kind":kind, "error_provider_code":provider_code,
                "error_will_retry":will_retry
            }))
        }
        "lifecycle_changed" => {
            let status: executors::runtime::AgentRunStatus =
                serde_json::from_value(data["status"].clone()).ok()?;
            Some(json!({"type":"lifecycle_changed","status":status}))
        }
        "tool_call" => {
            let status: executors::runtime::AgentRuntimeToolStatus =
                serde_json::from_value(data["status"].clone()).ok()?;
            let name = data["tool_name"]
                .as_str()
                .filter(|name| *name != "unknown_tool")
                .unwrap_or("Tool");
            let result = &data["result"];
            let shell =
                matches!(name, "Shell" | "Bash") && data["arguments"]["command"].is_string();
            let result_status = if result.is_null() {
                match data["status"].as_str() {
                    Some("created" | "running" | "waiting_approval" | "approved") => "pending",
                    _ => "not_recorded",
                }
            } else if result.as_str() == Some("")
                || result.as_array().is_some_and(Vec::is_empty)
                || result.as_object().is_some_and(serde_json::Map::is_empty)
                || (shell && result["aggregatedOutput"].as_str() == Some(""))
            {
                "empty"
            } else {
                "available"
            };
            Some(json!({
                "type":"tool_call", "tool_name":name, "status":status,
                "arguments":data["arguments"], "result":result, "result_status":result_status,
                "output_format":if shell { "combined" } else { "as_saved" },
                "exit_code":if shell { result["exitCode"].as_i64() } else { None }
            }))
        }
        "agent_activity" => {
            let activity = &data["activity"];
            let kind = activity["kind"]
                .as_str()
                .filter(|kind| {
                    matches!(
                        *kind,
                        "started"
                            | "running"
                            | "completed"
                            | "failed"
                            | "interrupted"
                            | "answer"
                            | "commentary"
                            | "tool"
                            | "pendingInit"
                            | "shutdown"
                            | "observed"
                            | "interrupt_requested"
                    )
                })
                .unwrap_or("unknown");
            let content = activity["content"].as_str();
            let public = if kind == "commentary" {
                content.and_then(safe_commentary)
            } else {
                content
            };
            Some(json!({
                "type":"agent_activity","kind":kind,
                "agent_path":activity["agent_path"].as_str().or_else(|| activity["thread_id"].as_str()),
                "thread_id":activity["thread_id"].as_str(),"parent_thread_id":activity["parent_thread_id"].as_str(),
                "content":public,"content_withheld":content.is_some() && public.is_none()
            }))
        }
        "goal_updated" => {
            let status: executors::runtime::AgentGoalStatus =
                serde_json::from_value(data["goal"]["status"].clone()).ok()?;
            Some(json!({"type":"goal_updated","status":status}))
        }
        "goal_cleared" => Some(json!({"type":"goal_cleared"})),
        // In particular, Thinking combines plan text and reasoning summaries;
        // these cannot safely be distinguished in historical canonical records.
        _ => None,
    }
}

/// Defence in depth for already user-visible prose, not a general secret
/// classifier. Scan the full message before truncating. Only ASCII shapes are
/// recognised; ordinary paths, quotes, assignments and prose remain readable.
pub(super) fn safe_commentary(text: &str) -> Option<&str> {
    if text
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return None;
    }
    // Key bodies use ASCII alphanumerics, '_' and '-'. Prefixes are case
    // sensitive. Require a token boundary to avoid matching "task-<long ID>";
    // punctuation such as an assignment or quote can precede a credential.
    for (prefix, minimum) in [("sk-", 20), ("ghp_", 36), ("github_pat_", 50)] {
        if text.match_indices(prefix).any(|(offset, _)| {
            (offset == 0
                || !text.as_bytes()[offset - 1].is_ascii_alphanumeric()
                    && !matches!(text.as_bytes()[offset - 1], b'_' | b'-'))
                && text[offset + prefix.len()..]
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                    .count()
                    >= minimum
        }) {
            return None;
        }
    }
    // PEM private-key labels, including RSA/EC/OPENSSH/ENCRYPTED variants.
    // Certificates and public keys are intentionally not credentials here.
    if text.match_indices("-----BEGIN ").any(|(offset, _)| {
        text[offset + "-----BEGIN ".len()..]
            .split_once("-----")
            .is_some_and(|(label, _)| {
                (label == "PRIVATE KEY" || label.ends_with(" PRIVATE KEY"))
                    && label.bytes().all(|b| b.is_ascii_uppercase() || b == b' ')
            })
    }) {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    if lower.match_indices("bearer ").any(|(offset, _)| {
        // Require an authentication-scheme boundary and >=20 token characters.
        (offset == 0 || !text.as_bytes()[offset - 1].is_ascii_alphanumeric())
            && text[offset + 7..]
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || b"-._~+/=".contains(b))
                .count()
                >= 20
    }) {
        return None;
    }
    // JWT-like base64url header.payload.signature, with a JSON-header prefix.
    // Exactly three segments; unsigned/short fragments are not classified.
    if text
        .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '.'))
        .any(|word| {
            let mut parts = word.trim_matches('.').split('.');
            let (Some(header), Some(payload), Some(signature)) =
                (parts.next(), parts.next(), parts.next())
            else {
                return false;
            };
            header.starts_with("eyJ")
                && header.len() >= 12
                && payload.len() >= 8
                && signature.len() >= 16
                && parts.next().is_none()
        })
    {
        return None;
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_mcp::{
        runtime_write::Target,
        runtime_write_tests::{emit_questions, fixture, insert_run},
    };

    fn input(t: &Target) -> Value {
        json!({"project_id":t.project_id,"workspace_id":t.workspace_id,"session_id":t.session_id,"agent_run_id":t.agent_run_id,"limit":2})
    }
    fn message(text: &str) -> Value {
        json!({"type":"message","data":{"message":{"role":"assistant","content":text},"final_output":false}})
    }
    async fn append(remote: &Remote, target: &Target, sequence: i64, payload: Value) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_events(event_id,session_id,agent_run_id,turn_id,run_attempt_id,run_attempt_number,sequence,correlation_id,schema_version,payload_version,event_envelope) SELECT ?,session_id,agent_run_id,turn_id,run_attempt_id,run_attempt_number,?,correlation_id,1,1,? FROM agent_events WHERE agent_run_id=? LIMIT 1")
            .bind(id).bind(sequence).bind(json!({"payload":payload}).to_string()).bind(target.agent_run_id).execute(&remote.pool).await.unwrap();
        id
    }

    #[test]
    fn fail_closed_projection_and_commentary() {
        assert_eq!(
            project(&message("認可境界のテストを追加しています。")).unwrap()["content"],
            "認可境界のテストを追加しています。"
        );
        for text in [
            "TOKEN=hidden",
            "secret\nhidden",
            "Reading /home/private/file",
            "Read .env .git .config",
            "C:\\private\\file",
            "`file contents`",
            "API_KEY hidden",
            "環境変数の値は hidden",
            "eyJhbGciOiJIUzI1NiJ9",
            "crates/server/src/... の `token` を確認: x=\"引用\" 'test' $X <ok>",
            "sk- ghp_ github_pat_ Bearer認証を使う Bearer authentication",
            "-----BEGIN CERTIFICATE-----",
            "-----BEGIN PUBLIC KEY-----",
            "-----BEGIN RSA PUBLIC KEY-----",
            "LONG_ASCII_IDENTIFIER_WITH_UNDERSCORES_IS_ALLOWED",
        ] {
            let output = project(&message(text)).unwrap();
            assert_eq!(output["content"], text);
            assert_eq!(output["content_withheld"], false);
            assert_eq!(output["content_truncated"], false);
        }
        for text in [
            "-----BEGIN PRIVATE KEY-----",
            "-----BEGIN RSA PRIVATE KEY-----",
            "-----BEGIN EC PRIVATE KEY-----",
            "-----BEGIN OPENSSH PRIVATE KEY-----",
            "-----BEGIN ENCRYPTED PRIVATE KEY-----",
            "bad\u{0}text",
            "bad\rtext",
            "bad\u{1b}text",
        ] {
            let output = project(&message(text)).unwrap();
            assert_eq!(output["content"], Value::Null);
            assert_eq!(output["content_withheld"], true);
            assert_eq!(output["content_truncated"], false);
        }
        for kind in [
            "thinking",
            "approval_requested",
            "approval_resolved",
            "input_requested",
            "input_resolved",
            "provider_extension",
            "session_observed",
            "unknown",
        ] {
            assert!(project(&json!({"type":kind,"data":{"content":"never-export"}})).is_none());
        }
        for (kind, expected) in [("started", "started"), ("secret-value", "unknown")] {
            let activity = project(&json!({"type":"agent_activity","data":{"activity":{
                "kind":kind,"content":"Observed child","thread_id":"child","agent_path":"/root/child",
                "provider_payload":"never-export"
            }}})).unwrap();
            assert_eq!(activity["kind"], expected);
            assert_eq!(activity["agent_path"], "/root/child");
            assert_eq!(activity["content"], "Observed child");
            assert!(!activity.to_string().contains("never-export"));
        }
        let mut user = message("never-export");
        user["data"]["message"]["role"] = json!("user");
        assert!(project(&user).is_none());
        let mut final_message = message("final-only");
        final_message["data"]["final_output"] = json!(true);
        assert!(project(&final_message).is_none());
        let p = project(&json!({"type":"tool_call","data":{"tool_name":"sample/read","status":"failed",
            "arguments":{"path":"test.txt"},"result":"Permission denied","tool_call_id":"never-export",
            "raw_provider_payload":"never-export"}})).unwrap();
        assert_eq!(p["tool_name"], "sample/read");
        assert_eq!(p["arguments"]["path"], "test.txt");
        assert_eq!(p["result"], "Permission denied");
        assert_eq!(p["status"], "failed");
        assert!(!p.to_string().contains("never-export"));
        assert!(project(&json!({"type":"lifecycle_changed","data":{"status":"secret"}})).is_none());
    }

    #[tokio::test]
    async fn auto_commit_warning_is_attempt_scoped_and_read_from_the_saved_system_event()
    -> anyhow::Result<()> {
        let (remote, _, _, target, _) = fixture().await;
        emit_questions(&remote.pool, &target).await;
        let args = json!({"project_id":target.project_id,"workspace_id":target.workspace_id,"agent_run_id":target.agent_run_id});
        let read = || super::super::runtime_read::call(&remote, "get_run", args.clone());
        let attempt: Uuid =
            sqlx::query_scalar("SELECT run_attempt_id FROM agent_events WHERE agent_run_id=?")
                .bind(target.agent_run_id)
                .fetch_one(&remote.pool)
                .await?;
        sqlx::query("UPDATE agent_run_state SET last_run_attempt_id=? WHERE agent_run_id=?")
            .bind(attempt)
            .bind(target.agent_run_id)
            .execute(&remote.pool)
            .await?;
        let system = |text| json!({"type":"message","data":{"message":{"role":"system","content":text},"final_output":false}});
        append(
            &remote,
            &target,
            75,
            system("Change Manifest が作成できませんでした"),
        )
        .await;
        assert!(read().await?.get("auto_commit_warning").is_none());
        let text = "自動コミットの結果を確認できませんでした";
        let old = append(&remote, &target, 76, system(text)).await;
        assert!(read().await?.get("auto_commit_warning").is_none());
        let id = utils::repository_memory::auto_commit_warning_id(attempt);
        sqlx::query("UPDATE agent_events SET event_id=? WHERE event_id=?")
            .bind(id)
            .bind(old)
            .execute(&remote.pool)
            .await?;
        let run = read().await?;
        assert_eq!(run["auto_commit_warning"]["content"], text);
        assert_eq!(run["auto_commit_warning"]["event_id"], json!(id));
        let retry = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,
            attempt_number,mode,transport,schema_version,payload_version,capability_snapshot,request_envelope)
            SELECT ?,agent_run_id,turn_id,?,?,2,mode,transport,1,1,capability_snapshot,request_envelope
            FROM agent_run_attempts WHERE id=?")
            .bind(retry).bind(retry).bind(retry.to_string()).bind(attempt)
            .execute(&remote.pool).await?;
        sqlx::query("UPDATE agent_run_state SET last_run_attempt_id=?,last_run_attempt_number=2 WHERE agent_run_id=?")
            .bind(retry)
            .bind(target.agent_run_id)
            .execute(&remote.pool)
            .await?;
        assert!(read().await?.get("auto_commit_warning").is_none());
        Ok(())
    }

    #[tokio::test]
    async fn saved_system_notifications_and_diagnostics_share_list_and_evidence_projection() {
        let (remote, _, _, target, _) = fixture().await;
        emit_questions(&remote.pool, &target).await;
        let list_args = input(&target);
        let detail_args = json!({
            "project_id":target.project_id, "workspace_id":target.workspace_id,
            "agent_run_id":target.agent_run_id
        });
        let system = |text| {
            json!({"type":"message","data":{
                "message":{"role":"system","message_id":"same-message-id","content":text},"final_output":false
            }})
        };
        for (provider, text) in [
            ("codex", "Codex responseStreamDisconnected; retrying"),
            (
                "claude_code",
                "Claude Code is retrying a temporary API failure: server_error (attempt 3/10, next in 4s)",
            ),
        ] {
            sqlx::query("UPDATE agent_runs SET provider_id=? WHERE id=?")
                .bind(provider)
                .bind(target.agent_run_id)
                .execute(&remote.pool)
                .await
                .unwrap();
            let sequence = if provider == "codex" { 75 } else { 86 };
            let id = append(&remote, &target, sequence, system(text)).await;
            let mut args = list_args.clone();
            args["start"] = json!("latest");
            let page = call(&remote, args).await.unwrap();
            assert_eq!(
                page["items"].as_array().unwrap().last().unwrap()["event_id"],
                json!(id)
            );
            assert_eq!(
                page["items"].as_array().unwrap().last().unwrap()["event"]["content"],
                text
            );
            let run = super::super::runtime_read::call(&remote, "get_run", detail_args.clone())
                .await
                .unwrap();
            assert_eq!(run["status"], "running");
            assert!(
                run["error_code"].is_null()
                    && run["error_kind"].is_null()
                    && run["error_provider_code"].is_null()
                    && run["error_will_retry"].is_null()
            );
        }
        append(&remote, &target, 87, json!({"type":"provider_extension","data":{
            "provider_namespace":"lvk","provider_event":"instruction_delivery","payload":{"content":"never-export"}
        }})).await;
        let mut latest = list_args.clone();
        latest["start"] = json!("latest");
        let page = call(&remote, latest).await.unwrap();
        let mut args = list_args;
        args["limit"] = json!(6);
        args["cursor"] = page["next_cursor"].clone();
        let cases = [
            (
                system("Provider ready"),
                json!({"type":"system_message","content":"Provider ready","content_withheld":false,"content_truncated":false}),
            ),
            (
                system("sk-012345678901234567890123"),
                json!({"type":"system_message","content":null,"content_withheld":true,"content_truncated":false}),
            ),
            (
                json!({"type":"projection_degraded","data":{"reason":"Legacy terminal projection has no verified Host terminal/Audit completion proof"}}),
                json!({"type":"projection_degraded","reason_code":"legacy_terminal_unverified","content":"Legacy terminal projection lacks verified Host terminal or Audit completion evidence."}),
            ),
            (
                json!({"type":"projection_degraded","data":{"reason":"never-export"}}),
                json!({"type":"projection_degraded","reason_code":"projection_degraded","content":"Run projection degraded."}),
            ),
            (
                json!({"type":"error","data":{"error":{"kind":"protocol_failed","provider_code":"responseStreamDisconnected","will_retry":false,"message":"never-export"}}}),
                json!({"type":"error","error_kind":"protocol_failed","error_provider_code":"responseStreamDisconnected","error_will_retry":false}),
            ),
            (
                json!({"type":"error","data":{"error":{"kind":"never-export","provider_code":"never-export","will_retry":"never-export","message":"never-export"}}}),
                json!({"type":"error","error_kind":null,"error_provider_code":null,"error_will_retry":null}),
            ),
        ];
        let mut expected = Vec::new();
        for (index, (payload, projected)) in cases.into_iter().enumerate() {
            let id = append(&remote, &target, 88 + index as i64, payload).await;
            expected.push((id, projected));
        }
        let page = call(&remote, args).await.unwrap();
        let items = page["items"].as_array().unwrap();
        assert_eq!(items.len(), expected.len());
        for (item, (id, projected)) in items.iter().zip(expected) {
            assert_eq!(item["event_id"], json!(id));
            assert_eq!(item["event"], projected);
            let mut detail = detail_args.clone();
            detail["section"] = json!("evidence");
            detail["evidence_ref"] = json!(id);
            let response = super::super::runtime_read::call(&remote, "get_run", detail.clone())
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(response["content"].as_str().unwrap()).unwrap(),
                projected
            );
            assert_eq!(
                response["content_status"],
                if projected["content_withheld"] == true {
                    "withheld"
                } else {
                    "available"
                }
            );
            let other_run = Uuid::new_v4();
            insert_run(
                &remote.pool,
                target.session_id,
                target.workspace_id,
                other_run,
            )
            .await;
            detail["agent_run_id"] = json!(other_run);
            assert!(
                super::super::runtime_read::call(&remote, "get_run", detail)
                    .await
                    .is_err()
            );
        }
    }

    #[test]
    fn synthetic_credentials_have_explicit_length_and_shape_boundaries() {
        for (prefix, minimum) in [
            ("sk-", 20),
            ("ghp_", 36),
            ("github_pat_", 50),
            ("Bearer ", 20),
            ("bEaReR ", 20),
        ] {
            for length in [minimum - 1, minimum, minimum + 1] {
                let text = format!("value=\"{prefix}{}\"", "a".repeat(length));
                let output = project(&message(&text)).unwrap();
                assert_eq!(
                    output["content_withheld"],
                    length >= minimum,
                    "{prefix} {length}"
                );
            }
        }
        for (header, payload, signature, withheld) in [
            (12, 8, 16, true),
            (11, 8, 16, false),
            (12, 7, 16, false),
            (12, 8, 15, false),
        ] {
            let text = format!(
                "eyJ{}.{}.{}",
                "a".repeat(header - 3),
                "b".repeat(payload),
                "c".repeat(signature)
            );
            assert_eq!(
                project(&message(&text)).unwrap()["content_withheld"],
                withheld
            );
        }
        for text in [
            "task-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "prefixghp_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "eyJaaaaaaaaa.bbbbbbbb",
            "eyJaaaaaaaaa.bbbbbbbb.cccccccccccccccc.extra",
            "eyJaaaaaaaaa.bbbbbbb!.cccccccccccccccc",
            "Bearer short",
            "Bearer 認証を使う",
            "sk-短い値",
            "-----BEGIN NOT A KEY-----",
        ] {
            assert_eq!(safe_commentary(text), Some(text));
        }
    }

    #[test]
    fn commentary_preserves_utf8_and_checks_credentials_beyond_the_prefix() {
        for text in [
            "a".repeat(4095),
            "a".repeat(4096),
            "a".repeat(4097),
            "あ".repeat(1400),
            format!("{}あ", "a".repeat(4095)),
            format!("{}é", "a".repeat(4095)),
            format!("{}😀", "a".repeat(4093)),
        ] {
            let output = project(&message(&text)).unwrap();
            assert_eq!(output["content"], text);
            assert_eq!(output["content_truncated"], false);
            assert_eq!(output["content_withheld"], false);
        }
        let text = format!("{} sk-{}", "あ".repeat(1400), "a".repeat(20));
        let output = project(&message(&text)).unwrap();
        assert_eq!(output["content"], Value::Null);
        assert_eq!(output["content_withheld"], true);
        assert_eq!(output["content_truncated"], false);
        assert_eq!(safe_commentary("line\n\ttab"), Some("line\n\ttab"));
    }

    #[tokio::test]
    async fn latest_empty_filtered_tail_cursor_precedence_and_arrivals() {
        let (remote, _, _, target, _) = fixture().await;
        let mut args = input(&target);
        args["start"] = json!("latest");
        let empty = call(&remote, args.clone()).await.unwrap();
        assert_eq!(empty["next_cursor"], Value::Null);
        assert_eq!(empty["has_more"], false);
        emit_questions(&remote.pool, &target).await;
        let filtered = call(&remote, args.clone()).await.unwrap();
        assert_eq!(filtered["items"], json!([]));
        assert_eq!(filtered["omitted_count"], 3);
        assert_eq!(filtered["has_more"], false);
        assert_ne!(filtered["next_cursor"], Value::Null);
        // Keeping latest must not jump over intervening arrivals once anchored.
        args["cursor"] = filtered["next_cursor"].clone();
        let mut expected = Vec::new();
        for sequence in 4..=8 {
            expected.push(append(&remote, &target, sequence, message("New progress.")).await);
        }
        let mut actual = Vec::new();
        loop {
            let page = call(&remote, args.clone()).await.unwrap();
            for item in page["items"].as_array().unwrap() {
                actual.push(serde_json::from_value::<Uuid>(item["event_id"].clone()).unwrap());
            }
            args["cursor"] = page["next_cursor"].clone();
            if page["has_more"] == false {
                break;
            }
        }
        assert_eq!(actual, expected);
        let tail = call(&remote, args.clone()).await.unwrap();
        assert_eq!(tail["next_cursor"], args["cursor"]);
        assert_eq!(tail["items"], json!([]));
        // A null cursor uses the initial window; beginning recovers all arrivals.
        args["cursor"] = Value::Null;
        args["start"] = json!("beginning");
        let mut recovered = Vec::new();
        loop {
            let page = call(&remote, args.clone()).await.unwrap();
            for item in page["items"].as_array().unwrap() {
                recovered.push(serde_json::from_value::<Uuid>(item["event_id"].clone()).unwrap());
            }
            args["cursor"] = page["next_cursor"].clone();
            if page["has_more"] == false {
                break;
            }
        }
        assert_eq!(recovered, expected);
        args["start"] = json!("invalid");
        assert!(call(&remote, args).await.is_err());
    }

    #[tokio::test]
    async fn latest_orders_visible_records_across_attempts() {
        let (remote, _, _, target, _) = fixture().await;
        emit_questions(&remote.pool, &target).await;
        append(&remote, &target, 4, message("Old progress.")).await;
        let penultimate = append(&remote, &target, 5, message("First attempt tail.")).await;
        let last = append(&remote, &target, 6, message("Retry progress.")).await;
        let turn: Uuid =
            sqlx::query_scalar("SELECT turn_id FROM agent_events WHERE agent_run_id=? LIMIT 1")
                .bind(target.agent_run_id)
                .fetch_one(&remote.pool)
                .await
                .unwrap();
        let attempt = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,attempt_number,mode,transport,schema_version,payload_version,capability_snapshot,request_envelope,status) VALUES(?,?,?,?,?,2,'launch','stdio_rpc',1,1,'{}','{}','running')")
            .bind(attempt).bind(target.agent_run_id).bind(turn).bind(Uuid::new_v4())
            .bind(attempt.to_string()).execute(&remote.pool).await.unwrap();
        sqlx::query("UPDATE agent_events SET run_attempt_id=?,run_attempt_number=2,sequence=1 WHERE event_id=?")
            .bind(attempt).bind(last).execute(&remote.pool).await.unwrap();
        let mut args = input(&target);
        args["start"] = json!("latest");
        let page = call(&remote, args.clone()).await.unwrap();
        assert_eq!(page["items"][0]["event_id"], json!(penultimate));
        assert_eq!(page["items"][1]["event_id"], json!(last));
        assert_eq!(page["items"][0]["run_attempt_number"], 1);
        assert_eq!(page["items"][1]["run_attempt_number"], 2);
        assert_eq!(page["items"][1]["sequence"], 1);
        assert_eq!(page["next_cursor"], json!(last));
        assert_eq!(page["has_more"], false);
        // Explicit beginning and the old default select identical records/cursors.
        args.as_object_mut().unwrap().remove("start");
        let default = call(&remote, args.clone()).await.unwrap();
        args["start"] = json!("beginning");
        let beginning = call(&remote, args).await.unwrap();
        for field in ["items", "omitted_count", "has_more", "next_cursor"] {
            assert_eq!(default[field], beginning[field], "{field}");
        }
    }

    #[tokio::test]
    async fn envelope_byte_boundary_and_full_commentary_projection() {
        let (remote, _, _, target, _) = fixture().await;
        emit_questions(&remote.pool, &target).await;
        let long = "a".repeat(32768);
        let accepted = append(&remote, &target, 4, message(&long)).await;
        let mut padded = message("Short progress in a large envelope");
        padded["unused"] = json!("x".repeat(32768));
        let short = append(&remote, &target, 5, padded).await;
        let hidden = append(
            &remote,
            &target,
            6,
            message(&format!("{} ghp_{}", "a".repeat(4097), "b".repeat(36))),
        )
        .await;
        let unicode = append(&remote, &target, 7, message(&"あ".repeat(1400))).await;
        let mut args = input(&target);
        args["start"] = json!("latest");
        args["limit"] = json!(4);
        let page = call(&remote, args).await.unwrap();
        assert_eq!(page["omitted_count"], 0);
        let items = page["items"].as_array().unwrap();
        assert_eq!(items.len(), 4);
        assert_eq!(items[0]["event_id"], json!(accepted));
        assert_eq!(items[0]["event"]["content"], long);
        assert_eq!(items[1]["event_id"], json!(short));
        assert_eq!(
            items[1]["event"]["content"],
            "Short progress in a large envelope"
        );
        assert_eq!(items[2]["event_id"], json!(hidden));
        assert_eq!(items[2]["event"]["content"], Value::Null);
        assert_eq!(items[2]["event"]["content_withheld"], true);
        assert_eq!(items[3]["event"]["content"], "あ".repeat(1400));
        assert_eq!(items[3]["event"]["content_truncated"], false);
        assert_eq!(page["next_cursor"], json!(unicode));
        assert_eq!(page["has_more"], false);
    }

    #[tokio::test]
    async fn filtered_tail_incremental_reads_and_foreign_cursors() {
        let (remote, _, _, target, issue) = fixture().await;
        let mut args = input(&target);
        args["issue_id"] = json!(issue);
        let empty = call(&remote, args.clone()).await.unwrap();
        assert_eq!(empty["items"], json!([]));
        assert_eq!(empty["next_cursor"], Value::Null);
        assert_eq!(empty["status"], "running");
        emit_questions(&remote.pool, &target).await;
        let first = call(&remote, args.clone()).await.unwrap();
        assert_eq!(first["items"], json!([]));
        assert_eq!(first["has_more"], false);
        args["cursor"] = first["next_cursor"].clone();
        let commentary = append(
            &remote,
            &target,
            4,
            message("Investigating the event reader."),
        )
        .await;
        let second = call(&remote, args.clone()).await.unwrap();
        assert_eq!(
            second["items"][0]["event"]["content"],
            "Investigating the event reader."
        );
        assert_eq!(second["next_cursor"], json!(commentary));
        assert_eq!(second["has_more"], false);
        args["cursor"] = second["next_cursor"].clone();
        let tail = call(&remote, args.clone()).await.unwrap();
        assert_eq!(tail["next_cursor"], args["cursor"]);
        assert_eq!(tail["items"], json!([]));
        // A new Remote instance has no in-memory cursor/subscription state.
        let restored = Remote {
            hosts: None,
            environment: None,
            pool: remote.pool.clone(),
            config: remote.config.clone(),
            runtime: None,
            launch: None,
            process_instance: Uuid::new_v4(),
        };
        append(
            &remote,
            &target,
            5,
            json!({"type":"lifecycle_changed","data":{"status":"succeeded"}}),
        )
        .await;
        sqlx::query("UPDATE agent_runs SET status='succeeded' WHERE id=?")
            .bind(target.agent_run_id)
            .execute(&remote.pool)
            .await
            .unwrap();
        let completed = call(&restored, args.clone()).await.unwrap();
        assert_eq!(completed["status"], "succeeded");
        assert_eq!(completed["items"][0]["sequence"], 5);
        assert_eq!(completed["items"].as_array().unwrap().len(), 1);
        for key in [
            "project_id",
            "workspace_id",
            "session_id",
            "agent_run_id",
            "issue_id",
            "cursor",
        ] {
            let mut bad = args.clone();
            bad[key] = json!(Uuid::new_v4());
            assert!(call(&remote, bad).await.is_err(), "{key}");
        }
        let other_run = Uuid::new_v4();
        insert_run(
            &remote.pool,
            target.session_id,
            target.workspace_id,
            other_run,
        )
        .await;
        let mut foreign = args.clone();
        foreign["agent_run_id"] = json!(other_run);
        assert!(call(&remote, foreign).await.is_err());
        for limit in [json!(0), json!(-1), json!(1.5)] {
            let mut bad = args.clone();
            bad["limit"] = json!(limit);
            assert!(call(&remote, bad).await.is_err());
        }
        let mut bad = args.clone();
        bad["include_raw"] = json!(true);
        assert!(call(&remote, bad).await.is_err());
        sqlx::query("DELETE FROM agent_events WHERE event_id=?")
            .bind(commentary)
            .execute(&remote.pool)
            .await
            .unwrap();
        assert!(call(&remote, args).await.is_err());
    }

    #[tokio::test]
    async fn attempt_order_payload_limits_versions_and_no_mutations() {
        let (remote, _, _, target, _) = fixture().await;
        emit_questions(&remote.pool, &target).await;
        append(&remote, &target, 4, message(&"x".repeat(40000))).await;
        let future = append(&remote, &target, 5, message("future content")).await;
        sqlx::query("UPDATE agent_events SET payload_version=2 WHERE event_id=?")
            .bind(future)
            .execute(&remote.pool)
            .await
            .unwrap();
        let turn: Uuid =
            sqlx::query_scalar("SELECT turn_id FROM agent_events WHERE agent_run_id=? LIMIT 1")
                .bind(target.agent_run_id)
                .fetch_one(&remote.pool)
                .await
                .unwrap();
        let attempt = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,attempt_number,mode,transport,schema_version,payload_version,capability_snapshot,request_envelope,status) VALUES(?,?,?,?,?,2,'launch','stdio_rpc',1,1,'{}','{}','running')").bind(attempt).bind(target.agent_run_id).bind(turn).bind(Uuid::new_v4()).bind(attempt.to_string()).execute(&remote.pool).await.unwrap();
        let last = append(&remote, &target, 6, message("Working on the retry.")).await;
        sqlx::query("UPDATE agent_events SET run_attempt_id=?,run_attempt_number=2,sequence=1 WHERE event_id=?").bind(attempt).bind(last).execute(&remote.pool).await.unwrap();
        let before: Vec<String> =
            sqlx::query_scalar("SELECT event_envelope FROM agent_events ORDER BY rowid")
                .fetch_all(&remote.pool)
                .await
                .unwrap();
        let mut args = input(&target);
        args["limit"] = json!(50);
        let page = call(&remote, args.clone()).await.unwrap();
        args["start"] = json!("latest");
        args["limit"] = json!(2);
        let latest = call(&remote, args).await.unwrap();
        assert_eq!(latest["omitted_count"], 1);
        assert_eq!(latest["next_cursor"], json!(last));
        assert_eq!(latest["has_more"], false);
        assert_eq!(latest["items"][1]["run_attempt_number"], 2);
        assert_eq!(page["omitted_count"], 4);
        assert_eq!(page["next_cursor"], json!(last));
        assert_eq!(page["items"][1]["sequence"], 1);
        assert_eq!(page["items"][1]["run_attempt_number"], 2);
        let after: Vec<String> =
            sqlx::query_scalar("SELECT event_envelope FROM agent_events ORDER BY rowid")
                .fetch_all(&remote.pool)
                .await
                .unwrap();
        assert_eq!(before, after);
    }

    #[tokio::test]
    async fn many_pages_have_no_gaps_duplicates_or_cross_project_reads() {
        let (mut remote, _, _, target, _) = fixture().await;
        emit_questions(&remote.pool, &target).await;
        let mut expected = Vec::new();
        for sequence in 4..=108 {
            expected
                .push(append(&remote, &target, sequence, message("Checking pagination.")).await);
        }
        let mut args = input(&target);
        args["limit"] = json!(50);
        let mut actual = Vec::new();
        loop {
            let page = call(&remote, args.clone()).await.unwrap();
            assert!(page["items"].as_array().unwrap().len() <= 50);
            assert!(serde_json::to_vec(&page).unwrap().len() < 256 * 1024);
            for item in page["items"].as_array().unwrap() {
                actual.push(serde_json::from_value::<Uuid>(item["event_id"].clone()).unwrap());
            }
            args["cursor"] = page["next_cursor"].clone();
            if page["has_more"] == false {
                break;
            }
        }
        assert_eq!(actual, expected);
        let other_project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'other','FOREIGN')")
            .bind(other_project)
            .execute(&remote.pool)
            .await
            .unwrap();
        std::sync::Arc::make_mut(&mut remote.config)
            .project_ids
            .insert(other_project);
        args["project_id"] = json!(other_project);
        assert!(call(&remote, args).await.is_err());
    }

    #[tokio::test]
    async fn byte_budget_stops_before_unread_record() {
        let (remote, _, _, target, _) = fixture().await;
        emit_questions(&remote.pool, &target).await;
        let content = "作".repeat(22_000);
        let first_id = append(&remote, &target, 4, message(&content)).await;
        let second_id = append(&remote, &target, 5, message(&content)).await;
        let hidden_tail = append(&remote, &target, 6, json!({"type":"thinking"})).await;
        let mut args = input(&target);
        let first = call(&remote, args.clone()).await.unwrap();
        assert_eq!(first["items"].as_array().unwrap().len(), 1);
        assert_eq!(first["next_cursor"], json!(first_id));
        assert_eq!(first["omitted_count"], 3);
        assert_eq!(first["has_more"], true);
        args["cursor"] = first["next_cursor"].clone();
        let second = call(&remote, args.clone()).await.unwrap();
        assert_eq!(second["items"][0]["event_id"], json!(second_id));
        assert_eq!(second["next_cursor"], json!(hidden_tail));
        assert_eq!(second["omitted_count"], 1);
        assert_eq!(second["has_more"], false);

        args["cursor"] = Value::Null;
        args["start"] = json!("latest");
        let latest = call(&remote, args).await.unwrap();
        assert_eq!(latest["items"].as_array().unwrap().len(), 1);
        assert_eq!(latest["items"][0]["event_id"], json!(second_id));
        assert_eq!(latest["next_cursor"], json!(hidden_tail));
        assert_eq!(latest["omitted_count"], 1);
        assert_eq!(latest["has_more"], false);
    }

    #[tokio::test]
    async fn scans_multiple_batches_to_find_visible_items_in_either_direction() {
        let (remote, _, _, target, _) = fixture().await;
        emit_questions(&remote.pool, &target).await;
        let visible = append(&remote, &target, 300, message("Progress")).await;
        for sequence in (4..300).chain(301..600) {
            append(&remote, &target, sequence, json!({"type":"thinking"})).await;
        }
        let tail = append(&remote, &target, 600, json!({"type":"thinking"})).await;
        for start in ["beginning", "latest"] {
            let mut args = input(&target);
            args["start"] = json!(start);
            args["limit"] = json!(1);
            let page = call(&remote, args).await.unwrap();
            assert_eq!(page["items"].as_array().unwrap().len(), 1);
            assert_eq!(page["items"][0]["event_id"], json!(visible));
            assert_eq!(page["next_cursor"], json!(tail));
            assert_eq!(page["has_more"], false);
        }
    }

    #[tokio::test]
    async fn saved_claude_tool_result_uses_start_and_pages_large_unicode_evidence() {
        let (remote, _, _, target, _) = fixture().await;
        emit_questions(&remote.pool, &target).await;
        sqlx::query("UPDATE agent_runs SET provider_id='claude_code' WHERE id=?")
            .bind(target.agent_run_id)
            .execute(&remote.pool)
            .await
            .unwrap();
        let start = append(&remote, &target, 4, json!({"type":"tool_call","data":{
            "tool_name":"Bash","tool_call_id":"bash","status":"running","arguments":{"command":"printf test"}
        }})).await;
        let mut input = input(&target);
        let first = call(&remote, input.clone()).await.unwrap();
        assert_eq!(first["items"][0]["event"]["result_status"], "pending");
        assert_eq!(first["next_cursor"], json!(start));
        let output = "日本語😀".repeat(12000);
        let evidence_id = append(
            &remote,
            &target,
            5,
            json!({"type":"tool_call","data":{
                "tool_name":"unknown_tool","tool_call_id":"bash","status":"failed","result":output
            }}),
        )
        .await;
        input["cursor"] = first["next_cursor"].clone();
        let page = call(&remote, input.clone()).await.unwrap();
        let item = &page["items"][0];
        assert!(json_size(item).unwrap() <= PAGE_BYTES);
        assert_eq!(item["event"]["tool_name"], "Bash");
        assert_eq!(item["event"]["status"], "failed");
        assert_eq!(item["event"]["content_truncated"], true);
        assert_eq!(item["event"]["evidence_ref"], json!(evidence_id));

        let mut request = json!({"project_id":target.project_id,"workspace_id":target.workspace_id,
            "agent_run_id":target.agent_run_id,"section":"evidence","evidence_ref":evidence_id,"limit":1500});
        let mut text = String::new();
        loop {
            let response = super::super::runtime_read::call(&remote, "get_run", request.clone())
                .await
                .unwrap();
            assert_eq!(response["output_format"], "combined");
            text.push_str(response["content"].as_str().unwrap());
            if response["has_more"] == false {
                break;
            }
            if request["offset"].is_null() {
                append(&remote, &target, 6, message("unrelated arrival")).await;
            }
            request["offset"] = response["next_offset"].clone();
            request["expected_revision"] = response["revision"].clone();
        }
        let event: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(event["arguments"]["command"], "printf test");
        assert_eq!(event["result"], output);
        let (_, _, _, other, _) = fixture().await;
        let foreign = json!({"project_id":other.project_id,"workspace_id":other.workspace_id,
            "agent_run_id":other.agent_run_id,"section":"evidence","evidence_ref":evidence_id});
        assert!(
            super::super::runtime_read::call(&remote, "get_run", foreign)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn saved_codex_evidence_preserves_short_results_and_filters_native_fallbacks() {
        let (remote, _, _, target, _) = fixture().await;
        emit_questions(&remote.pool, &target).await;
        sqlx::query("UPDATE agent_runs SET provider_id='codex' WHERE id=?")
            .bind(target.agent_run_id)
            .execute(&remote.pool)
            .await
            .unwrap();
        let cases = [
            json!({"tool_name":"Shell","status":"succeeded","arguments":{"command":"echo demo"},"result":{"aggregatedOutput":"demo","exitCode":0}}),
            json!({"tool_name":"File changes","status":"succeeded","arguments":{"changes":[{"path":"demo.txt"}]},"result":{"status":"completed"}}),
            json!({"tool_name":"sample/read","status":"failed","arguments":{"arguments":{"path":"demo.txt"}},"result":{"error":"File missing"}}),
            json!({"tool_name":"Codex futureItem","status":"failed","result":{"provider_payload":"never-export"}}),
        ];
        for (index, data) in cases.into_iter().enumerate() {
            append(
                &remote,
                &target,
                4 + index as i64,
                json!({"type":"tool_call","data":data}),
            )
            .await;
        }
        append(
            &remote,
            &target,
            8,
            json!({"type":"agent_activity","data":{"activity":{
                "thread_id":"child","parent_thread_id":"parent","agent_path":"/root/read",
                "kind":"answer","content":"Child answer"
            }}}),
        )
        .await;
        let hidden = append(
            &remote,
            &target,
            9,
            json!({"type":"thinking","data":{"content":"never-export"}}),
        )
        .await;
        let mut args = input(&target);
        args["limit"] = json!(10);
        let reply = call(&remote, args).await.unwrap();
        let items = reply["items"].as_array().unwrap();
        assert_eq!(items[0]["event"]["arguments"]["command"], "echo demo");
        assert_eq!(items[0]["event"]["result"]["aggregatedOutput"], "demo");
        assert_eq!(items[0]["event"]["exit_code"], 0);
        assert_eq!(
            items[1]["event"]["arguments"]["changes"][0]["path"],
            "demo.txt"
        );
        assert_eq!(items[2]["event"]["result"]["error"], "File missing");
        assert_eq!(items[3]["event"]["result_status"], "withheld");
        assert_eq!(items[4]["event"]["agent_path"], "/root/read");
        assert_eq!(items[4]["event"]["content"], "Child answer");
        assert!(!reply.to_string().contains("never-export"));
        let request = json!({"project_id":target.project_id,"workspace_id":target.workspace_id,
            "agent_run_id":target.agent_run_id,"section":"evidence","evidence_ref":hidden});
        let detail = super::super::runtime_read::call(&remote, "get_run", request)
            .await
            .unwrap();
        assert_eq!(detail["content_status"], "withheld");
        assert_eq!(detail["content"], "");
    }

    #[tokio::test]
    async fn unmarked_claude_text_uses_the_ordinary_commentary_projection() {
        let (remote, _, _, target, _) = fixture().await;
        emit_questions(&remote.pool, &target).await;
        sqlx::query("UPDATE agent_runs SET provider_id='claude_code' WHERE id=?")
            .bind(target.agent_run_id)
            .execute(&remote.pool)
            .await
            .unwrap();

        let mut legacy = message("Before the tool");
        legacy["data"]["message"]["message_id"] = json!(Uuid::new_v4());
        let progress = append(&remote, &target, 4, legacy).await;
        let tool = append(
            &remote,
            &target,
            5,
            json!({
                "type": "tool_call", "data": {"tool_name": "Shell", "status": "running"}
            }),
        )
        .await;
        let mut final_message = message("Final output");
        final_message["data"]["final_output"] = json!(true);
        append(&remote, &target, 6, final_message).await;

        let page = call(&remote, input(&target)).await.unwrap();
        let items = page["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["event_id"], json!(progress));
        assert_eq!(items[0]["event"]["content"], "Before the tool");
        assert_eq!(items[1]["event_id"], json!(tool));
        assert_eq!(page["has_more"], false);
    }

    #[tokio::test]
    async fn claude_commentary_appears_once_at_its_classification_position() {
        let (remote, _, _, target, _) = fixture().await;
        emit_questions(&remote.pool, &target).await;
        sqlx::query("UPDATE agent_runs SET provider_id='claude_code' WHERE id=?")
            .bind(target.agent_run_id)
            .execute(&remote.pool)
            .await
            .unwrap();

        fn text(id: Uuid, content: &str, final_output: bool) -> Value {
            json!({"type":"message","data":{"message":{"role":"assistant","message_id":id,"content":content},"final_output":final_output}})
        }
        fn marker(id: Uuid, kind: &str) -> Value {
            json!({"type":"provider_extension","data":{"provider_namespace":"claude_code","provider_event":"agent_message_metadata","payload":{"message_id":id,"kind":kind}}})
        }

        let explicit = Uuid::new_v4();
        let delayed = Uuid::new_v4();
        let final_id = Uuid::new_v4();
        append(
            &remote,
            &target,
            4,
            text(explicit, "Explicit progress", false),
        )
        .await;
        let first = append(&remote, &target, 5, marker(explicit, "commentary")).await;
        append(&remote, &target, 6, text(delayed, "Confirmed later", false)).await;
        let candidate = append(&remote, &target, 7, marker(delayed, "commentary_candidate")).await;
        let mut args = input(&target);
        args["start"] = json!("latest");
        let initial = call(&remote, args.clone()).await.unwrap();
        assert_eq!(initial["items"].as_array().unwrap().len(), 1);
        assert_eq!(initial["items"][0]["event_id"], json!(first));
        assert_eq!(initial["next_cursor"], json!(candidate));
        assert_eq!(initial["has_more"], false);
        append(&remote, &target, 8, text(delayed, "Newer body", false)).await;
        let confirmed = append(&remote, &target, 9, marker(delayed, "commentary_confirmed")).await;
        append(
            &remote,
            &target,
            10,
            marker(delayed, "commentary_confirmed"),
        )
        .await;
        append(&remote, &target, 11, marker(explicit, "commentary")).await;
        append(&remote, &target, 12, text(final_id, "Final output", true)).await;
        append(&remote, &target, 13, marker(final_id, "commentary")).await;
        args["cursor"] = initial["next_cursor"].clone();
        let incremental = call(&remote, args.clone()).await.unwrap();
        assert_eq!(incremental["items"].as_array().unwrap().len(), 1);
        assert_eq!(incremental["items"][0]["event_id"], json!(confirmed));
        assert_eq!(
            incremental["items"][0]["event"]["content"],
            "Confirmed later"
        );
        assert_eq!(incremental["has_more"], false);

        args["cursor"] = Value::Null;
        args["start"] = json!("latest");
        let latest = call(&remote, args).await.unwrap();
        assert_eq!(latest["items"].as_array().unwrap().len(), 2);
        assert_eq!(latest["items"][0]["event_id"], json!(first));
        assert_eq!(latest["items"][1]["event_id"], json!(confirmed));
    }

    #[tokio::test]
    async fn single_items_over_page_budget_return_in_full() {
        let (remote, _, _, target, _) = fixture().await;
        emit_questions(&remote.pool, &target).await;
        let content = "作".repeat(PAGE_BYTES / 2);
        let oversized = append(&remote, &target, 4, message(&content)).await;
        let following = append(&remote, &target, 5, message("Next")).await;
        let mut args = input(&target);
        let page = call(&remote, args.clone()).await.unwrap();
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        assert_eq!(page["items"][0]["event"]["content"], content);
        assert_eq!(page["next_cursor"], json!(oversized));
        assert_eq!(page["has_more"], true);
        args["cursor"] = page["next_cursor"].clone();
        let next = call(&remote, args).await.unwrap();
        assert_eq!(next["items"][0]["event_id"], json!(following));
        assert_eq!(next["has_more"], false);
    }

    #[tokio::test]
    async fn oversized_commentary_is_truncated_at_utf8_boundary_and_cursor_advances() {
        let (remote, _, _, target, _) = fixture().await;
        emit_questions(&remote.pool, &target).await;
        let prefix = "あ".repeat(MAX_COMMENTARY_BYTES / 3);
        let content = format!("{prefix}あ{}", "\\".repeat(3 * 1024 * 1024));
        let oversized = append(&remote, &target, 4, message(&content)).await;
        let snapshot_tail = append(&remote, &target, 5, json!({"type":"thinking"})).await;

        let mut args = input(&target);
        args["start"] = json!("latest");
        args["limit"] = json!(1);
        let latest = call(&remote, args.clone()).await.unwrap();
        assert_eq!(latest["next_cursor"], json!(snapshot_tail));
        assert_eq!(latest["has_more"], false);
        let event = &latest["items"][0]["event"];
        assert_eq!(event["content"], prefix);
        assert_eq!(event["content_original_bytes"], content.len());
        assert_eq!(event["content_truncated"], true);
        assert_eq!(event["content_withheld"], false);

        let later = append(&remote, &target, 6, message("After the snapshot")).await;
        args["cursor"] = latest["next_cursor"].clone();
        let next = call(&remote, args.clone()).await.unwrap();
        assert_eq!(next["items"][0]["event_id"], json!(later));

        args["cursor"] = Value::Null;
        args["start"] = json!("beginning");
        let beginning = call(&remote, args.clone()).await.unwrap();
        assert_eq!(beginning["items"], latest["items"]);
        assert_eq!(beginning["next_cursor"], json!(snapshot_tail));
        assert_eq!(beginning["items"][0]["event_id"], json!(oversized));
        assert_eq!(beginning["has_more"], true);
        args["cursor"] = beginning["next_cursor"].clone();
        let next = call(&remote, args).await.unwrap();
        assert_eq!(next["items"][0]["event_id"], json!(later));
        assert_eq!(next["has_more"], false);
    }

    #[tokio::test]
    async fn cursor_survives_database_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(directory.path().join("events.sqlite"))
            .create_if_missing(true);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await
            .unwrap();
        let (remote, _, _, target, _) =
            crate::remote_mcp::runtime_write_tests::fixture_with_pool(pool).await;
        emit_questions(&remote.pool, &target).await;
        let mut args = input(&target);
        let first = call(&remote, args.clone()).await.unwrap();
        args["cursor"] = first["next_cursor"].clone();
        remote.pool.close().await;
        let reopened = Remote {
            hosts: None,
            environment: None,
            pool: sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(options)
                .await
                .unwrap(),
            config: remote.config.clone(),
            runtime: None,
            launch: None,
            process_instance: Uuid::new_v4(),
        };
        let tail = call(&reopened, args).await.unwrap();
        assert_eq!(tail["has_more"], false);
        assert_eq!(tail["next_cursor"], first["next_cursor"]);
        reopened.pool.close().await;
    }

    #[test]
    fn catalogue_schema_requires_explicit_target_and_read_scope() {
        let catalog = &super::super::CATALOG;
        let tool = catalog
            .iter()
            .find(|tool| tool.name == "list_run_events")
            .unwrap();
        let value = serde_json::to_value(tool).unwrap();
        assert_eq!(value["annotations"]["readOnlyHint"], true);
        assert_eq!(
            value["_meta"]["securitySchemes"][0]["scopes"],
            json!(["lvk:read"])
        );
        assert_eq!(value["inputSchema"]["additionalProperties"], false);
        assert_eq!(value["inputSchema"]["required"], json!(["run_id"]));
        for field in ["project_id", "workspace_id", "session_id", "agent_run_id"] {
            assert!(value["inputSchema"]["properties"].get(field).is_none());
        }
        assert!(
            value["inputSchema"]["properties"]["limit"]
                .get("maximum")
                .is_none()
        );
        assert_eq!(value["inputSchema"]["properties"]["limit"]["minimum"], 1);
        assert_eq!(
            value["inputSchema"]["properties"]["start"]["default"],
            "beginning"
        );

        let examples: Vec<Value> = serde_json::from_str(include_str!(
            "../../../../scripts/chatgpt-mcp/examples.json"
        ))
        .unwrap();
        let example = examples
            .iter()
            .find(|case| case["tool"] == "list_run_events")
            .unwrap();
        let args = &example["arguments"];
        assert!(
            args["run_id"]
                .as_str()
                .unwrap()
                .parse::<uuid::Uuid>()
                .is_ok()
        );
        assert_eq!(args["limit"], 20);
        assert!(
            args.get("start").is_none(),
            "example uses the advertised beginning default"
        );
    }
}
