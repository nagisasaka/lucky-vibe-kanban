//! Read-only, deliberately lossy projection of the UI's canonical event store.
//! Never read native audit/live deltas or export tool payloads/provider extensions.
use anyhow::ensure;
use rmcp::model::{CallToolResult, JsonRpcResponse, JsonRpcVersion2_0, RequestId};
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
const RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const FRAGMENT_BYTES: usize = 2 * 1024 * 1024;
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
    /// Resume from next_cursor, even when has_more was false. Mutually exclusive with item_cursor.
    cursor: Option<Uuid>,
    /// Pass next_item_cursor unchanged without cursor. Join fragments by event_id and content_byte_offset.
    item_cursor: Option<ItemCursor>,
    /// Initial window only. Latest starts with the newest visible events. If latest returns no cursor, use beginning for the next read.
    #[serde(default)]
    start: Start,
    /// Maximum visible items (default 20). Pages normally fit a 128 KiB item budget.
    #[serde(default = "super::default_limit")]
    #[schemars(range(min = 1, max = 50))]
    limit: u32,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ItemCursor {
    event_id: Uuid,
    offset: usize,
    latest_tail: Option<Uuid>,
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
        "Read saved progress from a workspace agent Run, from the beginning or the latest events. Follow next_item_cursor first to reconstruct split text. Using next_cursor instead skips the remaining fragments and reads later events. Keep next_cursor at the end to read new events. After upgrade, older Claude Code cursors on a different event or a truncated body may replay commentary because a UUID records only the scan position. Use get_run for the final response.",
    )]
}

pub(super) async fn call(
    remote: &Remote,
    args: Value,
    request_id: &RequestId,
) -> anyhow::Result<Value> {
    let args: Args = arguments(args)?;

    ensure!(
        (1..=50).contains(&args.limit),
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Validation,
            "limit must be between 1 and 50"
        )
    );
    ensure!(
        args.cursor.is_none() || args.item_cursor.is_none(),
        invalid("cursor and item_cursor are mutually exclusive")
    );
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
        "visibility": "saved commentary and allowlisted metadata; filtered, not a complete transcript",
        "final_response_tool": "get_run"
    });
    let mut reader = EventReader {
        db: &mut transaction,
        run_id: args.agent_run_id,
        session_id: args.session_id,
        claude: provider == "claude_code",
        legacy_cursor: None,
    };
    let (page, first) = if let Some(cursor) = args.item_cursor {
        let page = reader.resume(&cursor).await?;
        (page, Some(cursor))
    } else {
        reader
            .page(args.cursor, args.start, args.limit as usize)
            .await?
    };
    transaction.commit().await?;
    let single = page.items.len() == 1;
    page.write(&mut response);
    if let Some(first) = first.as_ref().filter(|first| first.offset != 0) {
        return fragment(response, first.clone(), request_id);
    }
    if fits_response(&response, request_id)? {
        return Ok(response);
    }
    if let Some(first) = first.filter(|_| single) {
        return fragment(response, first, request_id);
    }
    Err(invalid("MCP response exceeds transport budget"))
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
    legacy_body: bool,
}

const EVENT_COLUMNS: &str = "event_id, run_attempt_id, run_attempt_number, sequence, created_at,
     CASE WHEN schema_version=1 AND payload_version=1 AND json_valid(event_envelope)
          THEN json_extract(event_envelope, '$.payload.type') END AS kind,
     CASE WHEN schema_version=1 AND payload_version=1
                    AND length(CAST(event_envelope AS BLOB))<=32768 AND json_valid(event_envelope)
          THEN coalesce(json_extract(event_envelope, '$.payload.type')='message'
               AND json_extract(event_envelope, '$.payload.data.message.role')='assistant'
               AND json_type(event_envelope, '$.payload.data.final_output')='false'
               AND json_type(event_envelope, '$.payload.data.message.content')='text'
               AND length(CAST(json_extract(event_envelope, '$.payload.data.message.content') AS BLOB))<=4096, 0)
          ELSE 0 END AS legacy_body";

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
    legacy_cursor: Option<Position>,
}

impl EventReader<'_> {
    async fn event(&mut self, id: Uuid) -> anyhow::Result<EventRow> {
        let sql = format!(
            "SELECT {EVENT_COLUMNS} FROM agent_events WHERE event_id=? AND agent_run_id=? AND session_id=?"
        );
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .bind(self.run_id)
            .bind(self.session_id)
            .fetch_optional(&mut *self.db)
            .await?
            .ok_or_else(|| invalid("Stale or foreign event cursor; restart listing"))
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
        match row.kind.as_deref() {
            Some("message") if !self.claude => {}
            Some("provider_extension") if self.claude => {}
            Some(
                "lifecycle_changed" | "tool_call" | "agent_activity" | "goal_updated"
                | "goal_cleared",
            ) => {}
            _ => return Ok(None),
        }
        // Batches store only metadata so large envelopes are projected one at a time.
        let Some(envelope) = self.envelope(row.event_id).await? else {
            return Ok(None);
        };
        let payload = &envelope["payload"];
        if !self.claude {
            return Ok(project(payload));
        }
        match payload["type"].as_str() {
            Some("message") => Ok(None),
            Some("provider_extension") => self.claude_commentary(row, &payload["data"]).await,
            _ => Ok(project(payload)),
        }
    }

    async fn envelope(&mut self, event_id: Uuid) -> anyhow::Result<Option<Value>> {
        let envelope: String =
            sqlx::query_scalar("SELECT event_envelope FROM agent_events WHERE event_id=?")
                .bind(event_id)
                .fetch_one(&mut *self.db)
                .await?;
        Ok(serde_json::from_str(&envelope).ok())
    }

    async fn claude_commentary(
        &mut self,
        row: &EventRow,
        data: &Value,
    ) -> anyhow::Result<Option<Value>> {
        let metadata = &data["payload"];
        if data["provider_namespace"] != "claude_code"
            || data["provider_event"] != "agent_message_metadata"
            || !matches!(
                metadata["kind"].as_str(),
                Some("commentary" | "commentary_confirmed")
            )
        {
            return Ok(None);
        }
        let Some(message_id) = metadata["message_id"].as_str() else {
            return Ok(None);
        };
        // Only an earlier classification can rule out the current one as a duplicate.
        let markers: Vec<(Uuid, i64, String)> = sqlx::query_as(
            "SELECT event_id, sequence, json_extract(event_envelope, '$.payload.data.payload.kind')
             FROM agent_events
             WHERE run_attempt_id=? AND agent_run_id=? AND session_id=? AND sequence<=?
             AND schema_version=1 AND payload_version=1
             AND json_extract(event_envelope, '$.payload.type')='provider_extension'
             AND json_extract(event_envelope, '$.payload.data.payload.message_id')=?
             AND json_extract(event_envelope, '$.payload.data.provider_namespace')='claude_code'
             AND json_extract(event_envelope, '$.payload.data.provider_event')='agent_message_metadata'
             AND json_extract(event_envelope, '$.payload.data.payload.kind')
                IN ('commentary', 'commentary_candidate', 'commentary_confirmed')
             ORDER BY sequence"
        )
        .bind(row.run_attempt_id)
        .bind(self.run_id)
        .bind(self.session_id)
        .bind(row.sequence)
        .bind(message_id)
        .fetch_all(&mut *self.db)
        .await?;
        let mut candidate = None;
        for (id, sequence, kind) in markers {
            let before = match kind.as_str() {
                "commentary_candidate" => {
                    candidate.get_or_insert(sequence);
                    continue;
                }
                "commentary" => Some(sequence),
                "commentary_confirmed" => candidate,
                _ => None,
            };
            if let Some(before) = before {
                let content = self
                    .claude_text(row.run_attempt_id, before, message_id)
                    .await?;
                if let Some((source_sequence, content)) = content {
                    if id != row.event_id {
                        return Ok(None);
                    }
                    if self.legacy_cursor == Some((row.run_attempt_number, source_sequence)) {
                        self.legacy_cursor = None;
                        return Ok(None);
                    }
                    return Ok(Some(commentary(&content)));
                }
            }
        }
        Ok(None)
    }

    async fn claude_text(
        &mut self,
        attempt: Uuid,
        before: i64,
        message_id: &str,
    ) -> anyhow::Result<Option<(i64, String)>> {
        Ok(sqlx::query_as(
            "SELECT sequence, json_extract(event_envelope, '$.payload.data.message.content')
             FROM agent_events
             WHERE run_attempt_id=? AND agent_run_id=? AND session_id=? AND sequence<?
             AND schema_version=1 AND payload_version=1
             AND json_extract(event_envelope, '$.payload.type')='message'
             AND json_extract(event_envelope, '$.payload.data.message.message_id')=?
             AND json_extract(event_envelope, '$.payload.data.message.role')='assistant'
             AND json_type(event_envelope, '$.payload.data.final_output')='false'
             AND json_type(event_envelope, '$.payload.data.message.content')='text'
             ORDER BY sequence DESC LIMIT 1",
        )
        .bind(attempt)
        .bind(self.run_id)
        .bind(self.session_id)
        .bind(before)
        .bind(message_id)
        .fetch_optional(&mut *self.db)
        .await?)
    }

    async fn page(
        &mut self,
        cursor: Option<Uuid>,
        start: Start,
        limit: usize,
    ) -> anyhow::Result<(Page, Option<ItemCursor>)> {
        let latest = cursor.is_none() && matches!(start, Start::Latest);
        let position = match cursor {
            Some(id) => {
                let row = self.event(id).await?;
                if self.claude && row.legacy_body && self.envelope(id).await?.is_some() {
                    self.legacy_cursor = Some(row.position());
                }
                row.position()
            }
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
    ) -> anyhow::Result<(Page, Option<ItemCursor>)> {
        let mut page = Page {
            cursor,
            ..Page::default()
        };
        let mut first = None;
        let mut item_bytes = 0;
        'scan: loop {
            let rows = self.batch(position, latest).await?;
            if rows.is_empty() {
                break;
            }
            for row in rows {
                position = row.position();
                // A cursor issued here must be distinguishable from an old cursor
                // pointing to a fully delivered Claude body. A filtered suffix can
                // be read again on the next poll until it has a newer checkpoint.
                let checkpoint = !(self.claude && row.legacy_body);
                if latest && page.cursor.is_none() && checkpoint {
                    page.cursor = Some(row.event_id);
                }
                if let Some(payload) = self.project(&row).await? {
                    // Leave a lookahead item unconsumed, but advance over any
                    // intervening omitted rows when reading forwards.
                    if page.items.len() == limit {
                        page.has_more = !latest;
                        break 'scan;
                    }
                    let item = row.item(payload);
                    let size = json_size(&item)?;
                    if !page.items.is_empty() && item_bytes + size > PAGE_BYTES {
                        page.has_more = !latest;
                        break 'scan;
                    }
                    if first.is_none() {
                        first = Some(ItemCursor {
                            event_id: row.event_id,
                            offset: 0,
                            latest_tail: if latest { page.cursor } else { None },
                        });
                    }
                    item_bytes += size;
                    page.items.push(item);
                    page.scanned += 1;
                    if latest && (page.items.len() == limit || item_bytes >= PAGE_BYTES) {
                        break 'scan;
                    }
                } else {
                    page.omitted += 1;
                    page.scanned += 1;
                }
                if !latest && checkpoint {
                    page.cursor = Some(row.event_id);
                }
            }
        }
        if latest {
            page.items.reverse();
        }
        if page.items.is_empty() && self.legacy_cursor.is_some() {
            // An empty poll can preserve proof of the old delivery until its
            // matching classification arrives.
            page.cursor = cursor;
        }
        Ok((page, first))
    }

    async fn resume(&mut self, cursor: &ItemCursor) -> anyhow::Result<Page> {
        let row = self.event(cursor.event_id).await?;
        let item = self
            .project(&row)
            .await?
            .map(|data| row.item(data))
            .ok_or_else(|| invalid("Item cursor does not identify visible commentary"))?;
        let text = item["event"]["content"]
            .as_str()
            .ok_or_else(|| invalid("Item cursor does not identify visible commentary"))?;
        ensure!(
            cursor.offset > 0 && cursor.offset < text.len() && text.is_char_boundary(cursor.offset),
            invalid("Invalid item cursor offset")
        );

        let mut page = if let Some(tail) = cursor.latest_tail {
            ensure!(
                self.event(tail).await?.position() >= row.position(),
                invalid("Invalid item cursor")
            );
            Page {
                cursor: Some(tail),
                ..Page::default()
            }
        } else if text.len() - cursor.offset > FRAGMENT_BYTES {
            // This response cannot finish the item, so it needs no lookahead.
            Page::default()
        } else {
            self.scan(row.position(), Some(row.event_id), false, 0)
                .await?
                .0
        };
        page.scanned += 1;
        page.items.push(item);
        Ok(page)
    }
}

#[derive(Default)]
struct Page {
    items: Vec<Value>,
    cursor: Option<Uuid>,
    has_more: bool,
    scanned: usize,
    omitted: usize,
}

impl Page {
    fn write(self, response: &mut Value) {
        response["items"] = self.items.into();
        response["next_cursor"] = json!(self.cursor);
        response["next_item_cursor"] = Value::Null;
        response["has_more"] = self.has_more.into();
        response["scanned_count"] = self.scanned.into();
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

fn fits_response(response: &Value, request_id: &RequestId) -> serde_json::Result<bool> {
    // Measure both MCP content copies and the JSON-RPC wrapper received by the relay.
    Ok(json_size(&JsonRpcResponse {
        jsonrpc: JsonRpcVersion2_0,
        id: request_id.clone(),
        result: CallToolResult::structured(response.clone()),
    })? <= RESPONSE_BYTES)
}

fn fragment(
    mut response: Value,
    mut cursor: ItemCursor,
    request_id: &RequestId,
) -> anyhow::Result<Value> {
    let Value::String(text) = response["items"][0]["event"]["content"].take() else {
        return Err(invalid("MCP response exceeds transport budget"));
    };
    let start = cursor.offset;
    let mut end = text.len().min(start + FRAGMENT_BYTES);
    let next_cursor = response["next_cursor"].clone();
    let has_more = response["has_more"].clone();
    response["items"][0]["event"]["content_byte_offset"] = start.into();
    response["items"][0]["event"]["content_truncated"] = true.into();
    loop {
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        ensure!(
            end > start,
            invalid("MCP response exceeds transport budget")
        );
        response["items"][0]["event"]["content"] = text[start..end].into();
        let partial = end < text.len();
        cursor.offset = end;
        response["next_item_cursor"] = if partial { json!(cursor) } else { Value::Null };
        response["next_cursor"] = if partial {
            json!(cursor.latest_tail.unwrap_or(cursor.event_id))
        } else {
            next_cursor.clone()
        };
        response["has_more"] = if partial {
            true.into()
        } else {
            has_more.clone()
        };
        if fits_response(&response, request_id)? {
            return Ok(response);
        }
        end = start + (end - start) / 2;
    }
}

fn commentary(content: &str) -> Value {
    let safe = safe_commentary(content);
    json!({
        "type": "commentary", "content": safe,
        "content_withheld": safe.is_none(), "content_truncated": false
    })
}

fn project(payload: &Value) -> Option<Value> {
    let data = &payload["data"];
    match payload["type"].as_str()? {
        "message" if data["message"]["role"] == "assistant" && data["final_output"] == false => {
            Some(commentary(data["message"]["content"].as_str()?))
        }
        "lifecycle_changed" => {
            let status: executors::runtime::AgentRunStatus =
                serde_json::from_value(data["status"].clone()).ok()?;
            Some(json!({"type":"lifecycle_changed","status":status}))
        }
        "tool_call" => {
            let status: executors::runtime::AgentRuntimeToolStatus =
                serde_json::from_value(data["status"].clone()).ok()?;
            // Provider/tool names are arbitrary text too; only known UI labels
            // leave the server. Arguments, results and call IDs never do.
            let name = match data["tool_name"].as_str()? {
                name @ ("Shell" | "File changes" | "MCP tool" | "Dynamic tool"
                | "Collaboration" | "Sub-agent activity" | "Web search" | "View image"
                | "Wait" | "Generate image" | "Enter review mode" | "Exit review mode"
                | "Context compaction") => name,
                _ => "Tool",
            };
            Some(json!({"type":"tool_call","tool_name":name,"status":status}))
        }
        "agent_activity" => {
            let kind = data["activity"]["kind"]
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
                    )
                })
                .unwrap_or("unknown");
            Some(json!({"type":"agent_activity","kind":kind,"detail_withheld":true}))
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
/// classifier. Scan the full message before splitting. Only ASCII shapes are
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

    async fn call(remote: &Remote, args: Value) -> anyhow::Result<Value> {
        super::call(remote, args, &RequestId::Number(1)).await
    }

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
            "error",
            "projection_degraded",
        ] {
            assert!(project(&json!({"type":kind,"data":{"content":"never-export"}})).is_none());
        }
        for (kind, expected) in [("started", "started"), ("secret-value", "unknown")] {
            let activity = project(&json!({"type":"agent_activity","data":{"activity":{
                "kind":kind,"content":"never-export","thread_id":"never-export","agent_path":"/private"
            }}})).unwrap();
            assert_eq!(
                activity,
                json!({"type":"agent_activity","kind":expected,"detail_withheld":true})
            );
        }
        for role in ["user", "system"] {
            let mut p = message("never-export");
            p["data"]["message"]["role"] = json!(role);
            assert!(project(&p).is_none());
        }
        let mut final_message = message("final-only");
        final_message["data"]["final_output"] = json!(true);
        assert!(project(&final_message).is_none());
        let p = project(&json!({"type":"tool_call","data":{"tool_name":"secret/path","status":"running","arguments":{"password":"never-export"},"result":"never-export","tool_call_id":"never-export"}})).unwrap();
        assert_eq!(
            p,
            json!({"type":"tool_call","tool_name":"Tool","status":"running"})
        );
        assert!(project(&json!({"type":"lifecycle_changed","data":{"status":"secret"}})).is_none());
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
        assert_eq!(empty["scanned_count"], 0);
        assert_eq!(empty["has_more"], false);
        emit_questions(&remote.pool, &target).await;
        let filtered = call(&remote, args.clone()).await.unwrap();
        assert_eq!(filtered["items"], json!([]));
        assert_eq!(filtered["scanned_count"], 3);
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
        for field in [
            "items",
            "scanned_count",
            "omitted_count",
            "has_more",
            "next_cursor",
        ] {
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
        assert_eq!(first["scanned_count"], 3);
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
        for limit in [0, 51, u32::MAX] {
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
        assert_eq!(latest["scanned_count"], 3);
        assert_eq!(latest["omitted_count"], 1);
        assert_eq!(latest["next_cursor"], json!(last));
        assert_eq!(latest["has_more"], false);
        assert_eq!(latest["items"][1]["run_attempt_number"], 2);
        assert_eq!(page["scanned_count"], 6);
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
        assert_eq!(first["scanned_count"], 4);
        assert_eq!(first["has_more"], true);
        args["cursor"] = first["next_cursor"].clone();
        let second = call(&remote, args.clone()).await.unwrap();
        assert_eq!(second["items"][0]["event_id"], json!(second_id));
        assert_eq!(second["next_cursor"], json!(hidden_tail));
        assert_eq!(second["scanned_count"], 2);
        assert_eq!(second["has_more"], false);

        args["cursor"] = Value::Null;
        args["start"] = json!("latest");
        let latest = call(&remote, args).await.unwrap();
        assert_eq!(latest["items"].as_array().unwrap().len(), 1);
        assert_eq!(latest["items"][0]["event_id"], json!(second_id));
        assert_eq!(latest["next_cursor"], json!(hidden_tail));
        assert_eq!(latest["scanned_count"], 2);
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
        let old_cursor = append(&remote, &target, 6, text(delayed, "Confirmed later", false)).await;
        let mut args = input(&target);
        args["start"] = json!("latest");
        let unconfirmed = call(&remote, args.clone()).await.unwrap();
        assert_eq!(unconfirmed["next_cursor"], json!(first));
        args["start"] = json!("beginning");
        let candidate = append(&remote, &target, 7, marker(delayed, "commentary_candidate")).await;
        let initial = call(&remote, args.clone()).await.unwrap();
        assert_eq!(initial["items"].as_array().unwrap().len(), 1);
        assert_eq!(initial["items"][0]["event_id"], json!(first));
        assert_eq!(initial["next_cursor"], json!(candidate));
        let mut old_poll = args.clone();
        old_poll["cursor"] = json!(old_cursor);
        let still_pending = call(&remote, old_poll).await.unwrap();
        assert_eq!(still_pending["items"], json!([]));
        assert_eq!(still_pending["next_cursor"], json!(old_cursor));
        assert_eq!(still_pending["has_more"], false);

        let confirmed = append(&remote, &target, 8, marker(delayed, "commentary_confirmed")).await;
        append(&remote, &target, 9, marker(delayed, "commentary_confirmed")).await;
        append(&remote, &target, 10, marker(explicit, "commentary")).await;
        append(&remote, &target, 11, text(final_id, "Final output", true)).await;
        append(&remote, &target, 12, marker(final_id, "commentary")).await;
        append(
            &remote,
            &target,
            13,
            text(Uuid::new_v4(), "Unclassified text", false),
        )
        .await;
        // A checkpoint on the candidate marker cannot distinguish an older
        // client from a new client that has yet to see the commentary.
        args["cursor"] = initial["next_cursor"].clone();
        let incremental = call(&remote, args.clone()).await.unwrap();
        assert_eq!(incremental["items"].as_array().unwrap().len(), 1);
        assert_eq!(incremental["items"][0]["event_id"], json!(confirmed));
        assert_eq!(
            incremental["items"][0]["event"]["content"],
            "Confirmed later"
        );
        assert_eq!(incremental["has_more"], false);

        // The old implementation exposed this body and used its UUID as cursor.
        args["cursor"] = json!(old_cursor);
        let upgraded = call(&remote, args.clone()).await.unwrap();
        assert_eq!(upgraded["items"], json!([]));
        assert_eq!(upgraded["has_more"], false);

        // A new cursor on the prior classification must still see confirmations.
        args["cursor"] = unconfirmed["next_cursor"].clone();
        let from_filtered_tail = call(&remote, args.clone()).await.unwrap();
        assert_eq!(from_filtered_tail["items"][0]["event_id"], json!(confirmed));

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
        assert_eq!(page["next_item_cursor"], Value::Null);
        assert_eq!(page["has_more"], true);
        args["cursor"] = page["next_cursor"].clone();
        let next = call(&remote, args).await.unwrap();
        assert_eq!(next["items"][0]["event_id"], json!(following));
        assert_eq!(next["has_more"], false);
    }

    #[tokio::test]
    async fn fragments_restore_utf8_and_keep_latest_snapshot_tail() {
        let (remote, _, _, target, _) = fixture().await;
        emit_questions(&remote.pool, &target).await;
        // Escaping both content copies makes this response exceed 16 MiB.
        let content = format!("{}{}", "あ", "\\".repeat(3 * 1024 * 1024));
        let event = append(&remote, &target, 4, message(&content)).await;
        let snapshot_tail = append(&remote, &target, 5, json!({"type":"thinking"})).await;
        let mut args = input(&target);
        args["start"] = json!("latest");
        let first = call(&remote, args.clone()).await.unwrap();
        assert_eq!(first["next_cursor"], json!(snapshot_tail));
        assert_eq!(first["has_more"], true);
        assert!(first["next_item_cursor"].is_object());
        let later = append(&remote, &target, 6, message("After the snapshot")).await;
        let mut uuid_only = args.clone();
        uuid_only["cursor"] = first["next_cursor"].clone();
        let next = call(&remote, uuid_only).await.unwrap();
        assert_eq!(next["items"].as_array().unwrap().len(), 1);
        assert_eq!(next["items"][0]["event_id"], json!(later));
        assert_eq!(next["next_item_cursor"], Value::Null);

        args["start"] = json!("beginning");
        args["limit"] = json!(1);
        let forward_fragment = call(&remote, args.clone()).await.unwrap();
        assert_eq!(forward_fragment["next_cursor"], json!(event));
        assert!(forward_fragment["next_item_cursor"].is_object());
        assert_eq!(forward_fragment["scanned_count"], 5);
        let mut uuid_only = args.clone();
        uuid_only["cursor"] = forward_fragment["next_cursor"].clone();
        let next = call(&remote, uuid_only).await.unwrap();
        assert_eq!(next["items"][0]["event_id"], json!(later));
        assert_eq!(next["scanned_count"], 2);

        let mut bad = args.clone();
        bad["item_cursor"] = first["next_item_cursor"].clone();
        bad["item_cursor"]["offset"] = json!(1);
        assert!(call(&remote, bad.clone()).await.is_err());
        bad["item_cursor"]["offset"] = json!(3);
        bad["item_cursor"]["event_id"] = json!(Uuid::new_v4());
        assert!(call(&remote, bad).await.is_err());
        let mut conflicting = args.clone();
        conflicting["item_cursor"] = first["next_item_cursor"].clone();
        conflicting["cursor"] = json!(snapshot_tail);
        assert!(call(&remote, conflicting).await.is_err());

        let mut full = String::new();
        let mut page = first;
        loop {
            assert!(fits_response(&page, &RequestId::Number(1)).unwrap());
            let item = &page["items"][0];
            assert_eq!(item["event_id"], json!(event));
            assert_eq!(item["event"]["content_byte_offset"], full.len());
            full.push_str(item["event"]["content"].as_str().unwrap());
            if page["next_item_cursor"].is_null() {
                break;
            }
            args["item_cursor"] = page["next_item_cursor"].clone();
            page = call(&remote, args.clone()).await.unwrap();
        }
        assert_eq!(full, content);
        assert_eq!(page["next_cursor"], json!(snapshot_tail));
        assert_eq!(page["has_more"], false);
        args["item_cursor"] = Value::Null;
        args["cursor"] = page["next_cursor"].clone();
        let incremental = call(&remote, args).await.unwrap();
        assert_eq!(incremental["items"][0]["event_id"], json!(later));
        assert_eq!(incremental["has_more"], false);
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
        assert_eq!(tail["scanned_count"], 0);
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
        assert_eq!(value["inputSchema"]["properties"]["limit"]["maximum"], 50);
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
