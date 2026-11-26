//! Bounded, read-only accounting from explicitly selected Native Audit streams.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, ensure};
use executors::runtime::{NativeAuditChannel, NativeAuditReader};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use super::{
    Remote,
    read::{arguments, definition},
};

pub(crate) mod workspace;

const MAX_STREAM_BYTES: u64 = 32 * 1024 * 1024;
const MAX_RUNS: usize = 10;
const MAX_STREAMS: usize = 20;
const MAX_THREADS_PER_STREAM: usize = 256;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    project_id: Uuid,
    workspace_id: Uuid,
    agent_run_ids: Vec<Uuid>,
}

pub(super) fn tool() -> rmcp::model::Tool {
    definition::<Args>(
        "get_codex_usage",
        "Read partial Codex token accounting for up to 10 runs in one Workspace, including bounded prior audit evidence. Never returns audit frame contents.",
    )
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize)]
struct Tokens {
    input: u64,
    cached: u64,
    output: u64,
}
impl Tokens {
    fn parse(v: &Value) -> Option<Self> {
        let t = Self {
            input: v.get("inputTokens")?.as_u64()?,
            cached: v.get("cachedInputTokens")?.as_u64()?,
            output: v.get("outputTokens")?.as_u64()?,
        };
        (t.cached <= t.input && t.input.checked_add(t.output)? == v.get("totalTokens")?.as_u64()?)
            .then_some(t)
    }
    fn delta(self, previous: Self) -> Option<Self> {
        let d = Self {
            input: self.input.checked_sub(previous.input)?,
            cached: self.cached.checked_sub(previous.cached)?,
            output: self.output.checked_sub(previous.output)?,
        };
        (d.cached <= d.input).then_some(d)
    }
    fn add(&mut self, x: Self) -> Option<()> {
        self.input = self.input.checked_add(x.input)?;
        self.cached = self.cached.checked_add(x.cached)?;
        self.output = self.output.checked_add(x.output)?;
        Some(())
    }
}

#[derive(Clone, Default)]
struct Thread {
    previous: Option<Tokens>,
    first: Option<Tokens>,
    first_last: Option<Tokens>,
    fresh: bool,
    known: Tokens,
    observations: usize,
    baseline_model_observed: bool,
    invalid: bool,
    models: BTreeSet<String>,
    role: Option<&'static str>,
    first_reasoning: Option<u64>,
    first_last_reasoning: Option<u64>,
    latest_reasoning: Option<u64>,
    known_reasoning: Option<u64>,
    first_observed_at: Option<chrono::DateTime<chrono::Utc>>,
    observed_at: Option<chrono::DateTime<chrono::Utc>>,
}
impl Thread {
    fn mark_fresh(&mut self) {
        if !self.fresh {
            self.fresh = true;
            if let Some(first) = self.first
                && self.known.add(first).is_none()
            {
                self.invalid = true;
            }
        }
    }
}

#[derive(Default)]
struct Stream {
    threads: BTreeMap<String, Thread>,
    root: Option<String>,
    initial_launch: bool,
    root_verified: bool,
    started_at: Option<chrono::DateTime<chrono::Utc>>,
    closed_at: Option<chrono::DateTime<chrono::Utc>>,
    turn_override_seen: bool,
    thread_limit_reached: bool,
    malformed_observation: bool,
    incomplete_audit: bool,
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}

fn safe_id(v: &Value) -> Option<&str> {
    v.as_str().filter(|id| valid_id(id))
}

fn observe_child(s: &mut Stream, id: &str, spawned: bool, model: &Value) {
    if !s.threads.contains_key(id) && s.threads.len() >= MAX_THREADS_PER_STREAM {
        s.thread_limit_reached = true;
        return;
    }
    let t = s.threads.entry(id.to_owned()).or_default();
    t.role = Some("child");
    // A spawn whose notification follows the first usage can establish a zero
    // baseline too. It is applied to that first counter exactly once.
    if spawned {
        t.mark_fresh();
    }
    if let Some(model) = safe_id(model) {
        t.models.insert(model.to_owned());
    }
}

#[cfg(test)]
fn observe(s: &mut Stream, v: &Value) {
    observe_at(s, v, None);
}

fn observe_at(s: &mut Stream, v: &Value, at: Option<chrono::DateTime<chrono::Utc>>) {
    let method = v["method"].as_str().unwrap_or("");
    // Bound the number of thread records returned even for large, valid audits.
    let candidate = match method {
        "thread/started" => safe_id(&v["params"]["thread"]["id"]),
        "thread/settings/updated"
        | "thread/tokenUsage/updated"
        | "turn/started"
        | "turn/completed" => safe_id(&v["params"]["threadId"]),
        "item/started" if v["params"]["item"]["type"] == "subAgentActivity" => {
            safe_id(&v["params"]["item"]["agentThreadId"])
        }
        "" => safe_id(&v["result"]["thread"]["id"]),
        _ => None,
    };
    if let Some(id) = candidate {
        if !s.threads.contains_key(id) && s.threads.len() >= MAX_THREADS_PER_STREAM {
            s.thread_limit_reached = true;
            return;
        }
    }
    // Only a provider's thread result/notification is model evidence, never launch requests.
    let thread = if method == "thread/started" {
        &v["params"]["thread"]
    } else if method.is_empty() {
        &v["result"]["thread"]
    } else {
        &Value::Null
    };
    if let Some(id) = safe_id(&thread["id"]) {
        if s.root.is_none() {
            s.root = Some(id.to_owned());
        }
        let t = s.threads.entry(id.to_owned()).or_default();
        if (at.is_none() || s.root_verified)
            && method == "thread/started"
            && s.initial_launch
            && s.root.as_deref() == Some(id)
        {
            t.mark_fresh();
        }
        if let Some(m) = safe_id(&thread["model"]) {
            t.models.insert(m.to_owned());
        }
        if method.is_empty() {
            if let Some(m) = safe_id(&v["result"]["model"]) {
                t.models.insert(m.to_owned());
            }
        }
    }
    if method == "thread/settings/updated" {
        if let Some(id) = safe_id(&v["params"]["threadId"]) {
            let settings = &v["params"]["threadSettings"];
            let t = s.threads.entry(id.to_owned()).or_default();
            if let Some(m) = safe_id(&settings["model"]) {
                t.models.insert(m.to_owned());
            }
        }
    }
    let params = &v["params"];
    let item = &params["item"];
    if matches!(method, "item/started" | "item/completed")
        && item["type"] == "subAgentActivity"
        && item["kind"] == "started"
    {
        match (
            safe_id(&item["agentThreadId"]),
            safe_id(&params["threadId"]),
        ) {
            (Some(id), Some(parent)) if id != parent => {
                observe_child(s, id, true, &item["model"]);
            }
            _ => s.malformed_observation = true,
        }
    }
    if matches!(method, "item/started" | "item/completed") && item["type"] == "collabAgentToolCall"
    {
        let spawn = item["tool"] == "spawnAgent";
        let parent = safe_id(&item["senderThreadId"]);
        let receivers = item["receiverThreadIds"].as_array().into_iter().flatten();
        for receiver in receivers {
            if let Some(id) = safe_id(receiver).filter(|id| Some(*id) != parent) {
                observe_child(s, id, spawn && parent.is_some(), &item["model"]);
            } else {
                s.malformed_observation = true;
            }
        }
        if let Some(states) = item["agentsStates"].as_object() {
            for id in states.keys() {
                if valid_id(id) && Some(id.as_str()) != parent {
                    observe_child(s, id, false, &Value::Null);
                } else {
                    s.malformed_observation = true;
                }
            }
        }
        if spawn
            && method == "item/completed"
            && item["status"] == "completed"
            && item["receiverThreadIds"]
                .as_array()
                .is_none_or(Vec::is_empty)
        {
            s.malformed_observation = true;
        }
    }
    if matches!(method, "turn/started" | "turn/completed") {
        if let Some(id) = candidate {
            s.threads.entry(id.to_owned()).or_default();
        } else {
            s.malformed_observation = true;
        }
    }
    if method != "thread/tokenUsage/updated" {
        return;
    }
    let Some(id) = safe_id(&v["params"]["threadId"]) else {
        s.malformed_observation = true;
        return;
    };
    let t = s.threads.entry(id.to_owned()).or_default();
    let usage = &v["params"]["tokenUsage"];
    let Some(next) = Tokens::parse(&usage["total"]) else {
        s.malformed_observation = true;
        t.invalid = true;
        return;
    };
    let reasoning = reasoning(&usage["total"], next);
    let prior_tokens = t.previous;
    let prior_reasoning = t.latest_reasoning;
    t.observations += 1;
    if let Some(prev) = t.previous {
        let Some(delta) = next.delta(prev) else {
            t.invalid = true;
            return;
        };
        if t.known.add(delta).is_none() {
            t.invalid = true;
            return;
        }
        if next != prev {
            t.latest_reasoning = reasoning;
        } else if reasoning.is_some() {
            t.latest_reasoning = reasoning;
        }
    } else {
        t.first = Some(next);
        t.first_last = Tokens::parse(&usage["last"]);
        t.first_reasoning = reasoning;
        t.first_last_reasoning = t
            .first_last
            .and_then(|last| self::reasoning(&usage["last"], last));
        t.latest_reasoning = reasoning;
        if t.fresh && t.known.add(next).is_none() {
            t.invalid = true;
        }
        t.baseline_model_observed = t.models.len() == 1;
    }
    if let Some(value) = reasoning {
        if t.known_reasoning.is_some_and(|previous| previous > value) {
            t.latest_reasoning = None;
        } else {
            t.known_reasoning = Some(value);
        }
    }
    t.first_observed_at = t.first_observed_at.or(at);
    if prior_tokens != Some(next) || prior_reasoning != t.latest_reasoning {
        t.observed_at = t.observed_at.max(at);
    }
    t.previous = Some(next);
}
fn reasoning(value: &Value, total: Tokens) -> Option<u64> {
    value["reasoningOutputTokens"]
        .as_u64()
        .filter(|&v| v <= total.output)
}

fn only(set: &BTreeSet<String>) -> Option<&str> {
    if set.len() == 1 {
        set.first().map(String::as_str)
    } else {
        None
    }
}

fn audit_range(
    reserved: Option<f64>,
    started: Option<f64>,
    finished: Option<f64>,
    audit_start: f64,
    audit_end: f64,
) -> Result<(f64, f64), &'static str> {
    let reserved = reserved.ok_or("invalid_sql_time")?;
    if reserved > audit_start + 2.0
        || started.is_some_and(|v| v > audit_start + 2.0)
        || finished.is_some_and(|v| v < audit_end - 2.0)
        || audit_end < audit_start
    {
        return Err("sql_manifest_time_conflict");
    }
    Ok((
        reserved
            .min(started.unwrap_or(audit_start))
            .min(audit_start),
        finished.unwrap_or(audit_end).max(audit_end),
    ))
}
fn ranges_overlap(a: (f64, f64), b: (f64, f64)) -> bool {
    a.0 <= b.1 && b.0 <= a.1
}

// Candidate session history is bounded and only the immediate predecessor's
// audit frames are read. Database reservation times widen, never narrow, the
// validated audit interval; SQLite timestamps are normalised numerically.
async fn session_boundary(
    pool: &sqlx::SqlitePool,
    root: &std::path::Path,
    session: Uuid,
    attempt: Uuid,
    target_start: f64,
    target_end: f64,
) -> anyhow::Result<(Option<&'static str>, Option<Stream>)> {
    let rows = sqlx::query("SELECT r.id AS run_id,a.id AS attempt_id,n.integrity_status,(julianday(a.created_at)-2440587.5)*86400.0 AS reserved,(julianday(a.started_at)-2440587.5)*86400.0 AS started,(julianday(a.finished_at)-2440587.5)*86400.0 AS finished FROM agent_runs r JOIN agent_run_attempts a ON a.agent_run_id=r.id LEFT JOIN native_audit_streams n ON n.run_attempt_id=a.id WHERE r.session_id=? ORDER BY julianday(a.created_at),a.rowid LIMIT 51")
        .bind(session).fetch_all(pool).await?;
    if rows.len() > 50 {
        return Ok((Some("session_history_limit"), None));
    }
    let mut predecessor: Option<(f64, Uuid, Uuid)> = None;
    for row in rows {
        let other: Uuid = row.try_get("attempt_id")?;
        if other == attempt {
            continue;
        }
        let run: Uuid = row.try_get("run_id")?;
        let reserved: Option<f64> = row.try_get("reserved")?;
        let Some(reserved) = reserved else {
            return Ok((Some("invalid_sql_time"), None));
        };
        let later_by_sql = reserved > target_end + 0.01;
        let status: Option<String> = row.try_get("integrity_status")?;
        let dir = root.join(utils::native_audit::attempt_relative_dir(
            session, run, other,
        ));
        let manifest_path = dir.join("manifest.json");
        if std::fs::metadata(&manifest_path).map_or(true, |m| m.len() > 1024 * 1024) {
            if later_by_sql {
                continue;
            }
            return Ok((Some("other_manifest_missing"), None));
        }
        let manifest: executors::runtime::NativeAuditManifest = match std::fs::read(&manifest_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
        {
            Some(m) => m,
            None => return Ok((Some("other_manifest_invalid"), None)),
        };
        if manifest.session_id != session
            || manifest.agent_run_id != run
            || manifest.run_attempt_id != other
            || manifest.provider_id != "codex"
        {
            return Ok((Some("other_manifest_identity"), None));
        }
        let audit_start = manifest.created_at.timestamp_millis() as f64 / 1000.0;
        if reserved > audit_start + 2.0 {
            return Ok((Some("sql_manifest_time_conflict"), None));
        }
        if !matches!(status.as_deref(), Some("complete" | "recovered")) {
            if later_by_sql && audit_start > target_end {
                continue;
            }
            return Ok((Some("other_audit_incomplete"), None));
        }
        if !matches!(
            manifest.integrity_status,
            executors::runtime::NativeAuditIntegrityStatus::Complete
                | executors::runtime::NativeAuditIntegrityStatus::Recovered
        ) {
            return Ok((Some("other_manifest_integrity"), None));
        }
        let Some(closed) = manifest.closed_at else {
            return Ok((Some("other_audit_incomplete"), None));
        };
        let audit_end = closed.timestamp_millis() as f64 / 1000.0;
        let started: Option<f64> = row.try_get("started")?;
        let finished: Option<f64> = row.try_get("finished")?;
        let (other_start, other_end) =
            match audit_range(Some(reserved), started, finished, audit_start, audit_end) {
                Ok(range) => range,
                Err(reason) => return Ok((Some(reason), None)),
            };
        if ranges_overlap((other_start, other_end), (target_start, target_end)) {
            return Ok((Some("overlapping_attempt"), None));
        }
        if other_end < target_start && predecessor.as_ref().is_none_or(|p| other_end > p.0) {
            predecessor = Some((other_end, run, other));
        }
    }
    let Some((_, run, prior)) = predecessor else {
        return Ok((None, None));
    };
    let dir = root.join(utils::native_audit::attempt_relative_dir(
        session, run, prior,
    ));
    if std::fs::metadata(dir.join("frames.jsonl")).map_or(true, |m| m.len() > MAX_STREAM_BYTES) {
        return Ok((Some("prior_audit_missing_or_too_large"), None));
    }
    let audit = match NativeAuditReader::read(dir) {
        Ok(a) => a,
        Err(_) => return Ok((Some("prior_audit_integrity"), None)),
    };
    Ok((None, Some(scan(&audit))))
}

fn scan(audit: &NativeAuditReader) -> Stream {
    let m = audit.manifest();
    let mut stream = Stream {
        started_at: Some(m.created_at),
        closed_at: m.closed_at,
        ..Stream::default()
    };
    let mut launch: Option<(Value, bool)> = None;
    let mut started_threads = BTreeSet::new();
    for frame in audit.frames() {
        if !matches!(
            frame.channel,
            NativeAuditChannel::Stdout
                | NativeAuditChannel::Stdin
                | NativeAuditChannel::NativeInput
        ) {
            continue;
        }
        if let Ok(bytes) = frame.payload_bytes() {
            if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                if frame.channel == NativeAuditChannel::NativeInput {
                    stream.initial_launch = v["intent"] == "initial"
                        && v.get("provider_session").is_some_and(Value::is_null);
                } else if frame.channel == NativeAuditChannel::Stdout {
                    if v["method"] == "thread/started"
                        && let Some(id) = safe_id(&v["params"]["thread"]["id"])
                        && started_threads.len() < MAX_THREADS_PER_STREAM
                    {
                        started_threads.insert(id.to_owned());
                    }
                    // The host can omit internal app-server requests from stdin.
                    // Like AgentScope, use the first thread control reply in that case.
                    if !stream.root_verified
                        && v.get("id").is_some_and(|id| !id.is_null())
                        && launch
                            .as_ref()
                            .is_none_or(|(id, _)| v.get("id") == Some(id))
                        && let Some(thread) = safe_id(&v["result"]["thread"]["id"])
                    {
                        stream.root = Some(thread.to_owned());
                        stream.root_verified = true;
                        if launch.as_ref().is_some_and(|(_, start)| !start) {
                            stream.initial_launch = false;
                        }
                        if stream.initial_launch
                            && (launch.is_some() || started_threads.contains(thread))
                            && (stream.threads.contains_key(thread)
                                || stream.threads.len() < MAX_THREADS_PER_STREAM)
                        {
                            stream
                                .threads
                                .entry(thread.to_owned())
                                .or_default()
                                .mark_fresh();
                        }
                    }
                    observe_at(&mut stream, &v, Some(frame.timestamp));
                } else if matches!(v["method"].as_str(), Some("thread/start" | "thread/resume")) {
                    if let Some(id) = v.get("id").filter(|id| !id.is_null()) {
                        launch = Some((id.clone(), v["method"] == "thread/start"));
                    }
                } else if v["method"] == "turn/start"
                    && ["model", "collaborationMode"]
                        .iter()
                        .any(|key| !v["params"][key].is_null())
                {
                    stream.turn_override_seen = true;
                }
            }
        }
    }
    stream
}

fn apply_boundary(t: &mut Thread, prior: Option<&Thread>) -> &'static str {
    if t.fresh {
        return if prior.and_then(|p| p.previous).is_some() {
            "new_thread_conflict"
        } else {
            "new_thread_zero"
        };
    }
    let Some(first) = t.first else {
        return "missing_observation";
    };
    let Some(prior) = prior else {
        return "unknown_baseline";
    };
    if prior.invalid {
        return "prior_invalid";
    }
    let Some(last) = prior.previous else {
        return "prior_missing";
    };
    if first == last {
        return "prior_verified";
    }
    if let (Some(delta), Some(reported_last)) = (first.delta(last), t.first_last) {
        if delta == reported_last && t.known.add(delta).is_some() {
            return "prior_verified_increment";
        }
    }
    "baseline_discontinuous"
}

fn attributable(t: &Thread, baseline: &str, exclusion: Option<&str>, has_prior: bool) -> bool {
    if exclusion.is_some()
        || matches!(
            baseline,
            "baseline_discontinuous" | "new_thread_conflict" | "prior_invalid" | "prior_missing"
        )
        || (has_prior && baseline == "unknown_baseline")
    {
        return false;
    }
    t.fresh || t.observations >= 2 || baseline == "prior_verified_increment"
}

pub(super) async fn call(remote: &Remote, value: Value) -> anyhow::Result<Value> {
    call_in_root(remote, value, utils::assets::asset_dir_path()?).await
}

async fn call_in_root(
    remote: &Remote,
    value: Value,
    root: std::path::PathBuf,
) -> anyhow::Result<Value> {
    let args: Args = arguments(value)?;
    remote
        .require_workspace(args.project_id, args.workspace_id)
        .await?;
    ensure!(
        !args.agent_run_ids.is_empty() && args.agent_run_ids.len() <= MAX_RUNS,
        "Select 1 to 10 runs"
    );
    let unique: BTreeSet<_> = args.agent_run_ids.iter().copied().collect();
    ensure!(
        unique.len() == args.agent_run_ids.len(),
        "Duplicate run IDs"
    );
    let mut streams: Vec<(
        Uuid,
        Uuid,
        Uuid,
        Option<&'static str>,
        Option<Stream>,
        Stream,
    )> = Vec::new();
    let mut missing = Vec::new();
    for run in &args.agent_run_ids {
        let session: Option<Uuid> =
            sqlx::query_scalar("SELECT session_id FROM agent_runs WHERE id=? AND workspace_id=?")
                .bind(run)
                .bind(args.workspace_id)
                .fetch_optional(&remote.pool)
                .await?;
        let session = session.context("Run does not belong to selected Workspace")?;
        let rows=sqlx::query("SELECT a.id, n.integrity_status,(julianday(a.created_at)-2440587.5)*86400.0 AS reserved,(julianday(a.started_at)-2440587.5)*86400.0 AS started,(julianday(a.finished_at)-2440587.5)*86400.0 AS finished FROM agent_run_attempts a LEFT JOIN native_audit_streams n ON n.run_attempt_id=a.id WHERE a.agent_run_id=? ORDER BY a.attempt_number").bind(run).fetch_all(&remote.pool).await?;
        ensure!(
            streams.len() + missing.len() + rows.len() <= MAX_STREAMS,
            "Too many attempts; select fewer runs"
        );
        if rows.is_empty() {
            missing.push(json!({"run_id":run,"reason":"no_attempt"}));
        }
        for row in rows {
            let attempt: Uuid = row.try_get("id")?;
            let status: Option<String> = row.try_get("integrity_status")?;
            let dir = root.join(utils::native_audit::attempt_relative_dir(
                session, *run, attempt,
            ));
            if !matches!(status.as_deref(), Some("complete" | "recovered"))
                || std::fs::metadata(dir.join("frames.jsonl"))
                    .map_or(true, |m| m.len() > MAX_STREAM_BYTES)
            {
                missing.push(json!({"run_id":run,"attempt_id":attempt,"reason":"audit_missing_incomplete_or_too_large"}));
                continue;
            }
            let audit = match NativeAuditReader::read(&dir) {
                Ok(x) => x,
                Err(_) => {
                    missing.push(json!({"run_id":run,"attempt_id":attempt,"reason":"audit_integrity_failed"}));
                    continue;
                }
            };
            let m = audit.manifest();
            if m.session_id != session
                || m.agent_run_id != *run
                || m.run_attempt_id != attempt
                || m.provider_id != "codex"
            {
                missing.push(json!({"run_id":run,"attempt_id":attempt,"reason":"audit_identity_or_provider"}));
                continue;
            }
            let Some(closed) = m.closed_at else {
                missing
                    .push(json!({"run_id":run,"attempt_id":attempt,"reason":"audit_incomplete"}));
                continue;
            };
            let reserved: Option<f64> = row.try_get("reserved")?;
            let started: Option<f64> = row.try_get("started")?;
            let finished: Option<f64> = row.try_get("finished")?;
            let audit_start = m.created_at.timestamp_millis() as f64 / 1000.0;
            let audit_end = closed.timestamp_millis() as f64 / 1000.0;
            let (exclusion, prior) =
                match audit_range(reserved, started, finished, audit_start, audit_end) {
                    Err(reason) => (Some(reason), None),
                    Ok((start, end)) => {
                        session_boundary(&remote.pool, &root, session, attempt, start, end).await?
                    }
                };
            let stream = scan(&audit);
            if stream.malformed_observation {
                missing.push(json!({"run_id":run,"attempt_id":attempt,"reason":"malformed_usage_or_child_observation"}));
            }
            if stream.thread_limit_reached {
                missing.push(
                    json!({"run_id":run,"attempt_id":attempt,"reason":"thread_limit_reached"}),
                );
            }
            streams.push((*run, session, attempt, exclusion, prior, stream));
        }
    }
    let mut items = Vec::new();
    let mut total = Tokens::default();
    let mut counted = 0usize;
    let mut by_model: BTreeMap<String, Tokens> = BTreeMap::new();
    let mut parent = Tokens::default();
    let mut parent_count = 0usize;
    for (run, session, attempt, exclusion, prior, mut s) in streams {
        for (id, t) in &mut s.threads {
            if t.observations == 0 {
                continue;
            }
            let baseline = apply_boundary(t, prior.as_ref().and_then(|p| p.threads.get(id)));
            let available = attributable(t, baseline, exclusion, prior.is_some());
            let exclusion_reason = exclusion.or_else(|| {
                if available {
                    None
                } else {
                    Some(if baseline == "prior_verified" {
                        "insufficient_observations"
                    } else {
                        baseline
                    })
                }
            });
            // Evidence first seen after the baseline cannot identify earlier increments.
            let model = if t.baseline_model_observed && !s.turn_override_seen {
                only(&t.models)
            } else {
                None
            };
            if available {
                total.add(t.known).context("Token total overflow")?;
                counted += 1;
                by_model
                    .entry(model.unwrap_or("unknown").to_owned())
                    .or_default()
                    .add(t.known)
                    .context("Token total overflow")?;
                if s.root.as_deref() == Some(id) {
                    parent.add(t.known).context("Token total overflow")?;
                    parent_count += 1;
                }
            }
            items.push(json!({"run_id":run,"session_id":session,"attempt_id":attempt,"thread_id":id,"role":if s.root.as_deref()==Some(id) {"parent"} else {t.role.unwrap_or("unknown")},"model":model,"known_tokens":if available {Some(t.known)} else {None},"observations":t.observations,"baseline_excluded":!t.fresh && baseline!="prior_verified_increment","baseline_reason":baseline,"exclusion_reason":exclusion_reason,"audit_started_at":s.started_at,"audit_closed_at":s.closed_at,"turn_override_seen":s.turn_override_seen,"partial":true,"out_of_order_or_invalid":t.invalid,"overlapping_stream_excluded":exclusion==Some("overlapping_attempt")}));
        }
    }
    Ok(
        json!({"project_id":args.project_id,"workspace_id":args.workspace_id,"completeness":"partial","reason":"Initial cumulative baseline, missing observations, model and cross-stream overlaps may be unknown", "known_tokens":if counted>0 {Some(total)} else {None},"parent_known_tokens":if parent_count>0 {Some(parent)} else {None},"known_tokens_by_model":by_model,"streams":items,"missing":missing}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn event(id: &str, i: u64, c: u64, o: u64) -> Value {
        json!({"method":"thread/tokenUsage/updated","params":{"threadId":id,"tokenUsage":{"total":{"inputTokens":i,"cachedInputTokens":c,"outputTokens":o,"totalTokens":i+o}}}})
    }
    #[test]
    fn baseline_duplicates_late_and_child() {
        let mut s = Stream::default();
        observe(
            &mut s,
            &json!({"id":1,"result":{"thread":{"id":"p","model":"gpt-6-astra"},"model":"gpt-6-astra","serviceTier":"default"}}),
        );
        observe(
            &mut s,
            &json!({"method":"item/started","params":{"threadId":"p","item":{"type":"subAgentActivity","kind":"started","agentThreadId":"c"}}}),
        );
        for e in [
            event("p", 100, 50, 2),
            event("p", 120, 60, 3),
            event("p", 120, 60, 3),
            event("p", 110, 55, 2),
            event("p", 130, 65, 4),
            event("c", 20, 10, 1),
            event("c", 40, 20, 2),
        ] {
            observe(&mut s, &e);
        }
        assert_eq!(
            s.threads["p"].known,
            Tokens {
                input: 30,
                cached: 15,
                output: 2
            }
        );
        assert!(s.threads["p"].invalid);
        assert_eq!(s.threads["c"].role, Some("child"));
        assert_eq!(
            s.threads["c"].known,
            Tokens {
                input: 40,
                cached: 20,
                output: 2
            }
        );
    }
    #[test]
    fn redacted_observations_keep_child_unknown_and_exclude_baselines() {
        let events: Vec<Value> =
            serde_json::from_str(include_str!("usage_data/observed-redacted.json")).unwrap();
        let mut s = Stream::default();
        for event in events {
            observe(&mut s, &event);
        }
        assert_eq!(
            s.threads["parent"].known,
            Tokens {
                input: 11_709_618,
                cached: 11_554_304,
                output: 43_153
            }
        );
        assert_eq!(
            s.threads["child"].known,
            Tokens {
                input: 1_690_105,
                cached: 1_626_112,
                output: 8_696
            }
        );
        assert_eq!(s.threads["child"].role, Some("child"));
        assert!(s.threads["child"].models.is_empty());
    }

    #[test]
    fn missing_baseline_and_model_changes_remain_unknown() {
        let mut t = Thread::default();
        t.first = Some(Tokens {
            input: 100,
            cached: 50,
            output: 1,
        });
        assert_eq!(apply_boundary(&mut t, None), "unknown_baseline");
        assert_eq!(t.known, Tokens::default());
        let models = BTreeSet::from(["gpt-6-astra".to_string(), "gpt-6.1-terra".to_string()]);
        assert_eq!(only(&models), None);
        t.observations = 2;
        assert!(attributable(&t, "unknown_baseline", None, false));
        assert!(!attributable(&t, "unknown_baseline", None, true));
        assert!(!attributable(&t, "prior_invalid", None, true));
        assert!(!attributable(
            &t,
            "prior_verified",
            Some("overlapping_attempt"),
            true
        ));
        assert!(attributable(&t, "prior_verified", None, true));
    }

    #[test]
    fn sql_manifest_ranges_are_conservative() {
        assert_eq!(
            audit_range(Some(99.9), None, Some(110.1), 100.0, 110.0),
            Ok((99.9, 110.1))
        );
        assert_eq!(
            audit_range(None, None, None, 100.0, 110.0),
            Err("invalid_sql_time")
        );
        assert_eq!(
            audit_range(Some(105.0), None, None, 100.0, 110.0),
            Err("sql_manifest_time_conflict")
        );
        assert!(ranges_overlap((0.0, 10.0), (9.0, 20.0)));
        assert!(!ranges_overlap((0.0, 10.0), (11.0, 20.0)));
    }

    #[test]
    fn boundary_first_increment_and_reset() {
        let mut prior = Thread::default();
        prior.previous = Some(Tokens {
            input: 100,
            cached: 50,
            output: 5,
        });
        let mut next = Thread::default();
        next.first = Some(Tokens {
            input: 120,
            cached: 60,
            output: 6,
        });
        next.first_last = Some(Tokens {
            input: 20,
            cached: 10,
            output: 1,
        });
        assert_eq!(
            apply_boundary(&mut next, Some(&prior)),
            "prior_verified_increment"
        );
        assert_eq!(
            next.known,
            Tokens {
                input: 20,
                cached: 10,
                output: 1
            }
        );
        let mut resent = Thread::default();
        resent.first = prior.previous;
        assert_eq!(apply_boundary(&mut resent, Some(&prior)), "prior_verified");
        let mut reset = Thread::default();
        reset.first = Some(Tokens {
            input: 5,
            cached: 0,
            output: 1,
        });
        assert_eq!(
            apply_boundary(&mut reset, Some(&prior)),
            "baseline_discontinuous"
        );
        let mut fresh = Thread::default();
        fresh.fresh = true;
        assert_eq!(
            apply_boundary(&mut fresh, Some(&prior)),
            "new_thread_conflict"
        );
    }
    #[test]
    fn start_and_child_model_are_observed_not_inherited() {
        let mut stream = Stream {
            initial_launch: true,
            ..Stream::default()
        };
        observe(
            &mut stream,
            &json!({"id":1,"result":{"thread":{"id":"p","model":"gpt-6.1-terra"},"model":"gpt-6.1-terra","serviceTier":null}}),
        );
        observe(
            &mut stream,
            &json!({"method":"thread/started","params":{"thread":{"id":"p","model":"gpt-6.1-terra"}}}),
        );
        observe(&mut stream, &event("p", 68457, 57472, 62));
        observe(
            &mut stream,
            &json!({"method":"item/started","params":{"threadId":"p","item":{"type":"subAgentActivity","kind":"started","agentThreadId":"c","model":"gpt-6.1-terra"}}}),
        );
        observe(&mut stream, &event("c", 22571, 0, 5));
        let p = &stream.threads["p"];
        let c = &stream.threads["c"];
        assert_eq!(
            p.known,
            Tokens {
                input: 68457,
                cached: 57472,
                output: 62
            }
        );
        assert_eq!(
            c.known,
            Tokens {
                input: 22571,
                cached: 0,
                output: 5
            }
        );
        assert_eq!(only(&c.models), Some("gpt-6.1-terra"));
    }

    #[tokio::test]
    async fn rejects_foreign_or_duplicate_runs_and_reports_missing_audit() {
        let (remote, _, _, target, _) = crate::remote_mcp::runtime_write_tests::fixture().await;
        let base = json!({"project_id":target.project_id,"workspace_id":target.workspace_id,"agent_run_ids":[target.agent_run_id]});
        let result = call(&remote, base.clone()).await.unwrap();
        assert_eq!(result["completeness"], "partial");
        assert!(result["known_tokens"].is_null());
        for removed in [
            "rate_version",
            "rate_retrieved_at",
            "rate_scope",
            "estimated_known_credits",
            "estimated_known_credits_by_model",
            "standard_assumed_credits",
            "standard_assumed_credits_by_model",
        ] {
            assert!(result.get(removed).is_none(), "unexpected field: {removed}");
        }
        let mut duplicate = base.clone();
        duplicate["agent_run_ids"] = json!([target.agent_run_id, target.agent_run_id]);
        assert!(call(&remote, duplicate).await.is_err());
        let mut foreign = base;
        foreign["agent_run_ids"] = json!([Uuid::new_v4()]);
        assert!(call(&remote, foreign).await.is_err());
    }

    #[test]
    fn cached_tokens_cannot_exceed_input() {
        assert!(
            Tokens::parse(
                &json!({"inputTokens":1,"cachedInputTokens":2,"outputTokens":0,"totalTokens":1})
            )
            .is_none()
        );
    }

    #[test]
    fn malformed_usage_and_child_identity_are_reported_as_missing() {
        let mut s = Stream::default();
        observe(
            &mut s,
            &json!({"method":"thread/tokenUsage/updated","params":{"tokenUsage":{}}}),
        );
        assert!(s.malformed_observation);
        let mut s = Stream::default();
        observe(
            &mut s,
            &json!({"method":"thread/tokenUsage/updated","params":{"threadId":"p","tokenUsage":{"total":{"inputTokens":"bad"}}}}),
        );
        assert!(s.malformed_observation && s.threads["p"].invalid);
        let mut s = Stream::default();
        observe(
            &mut s,
            &json!({"method":"item/started","params":{"threadId":"p","item":{"type":"subAgentActivity","kind":"started"}}}),
        );
        assert!(s.malformed_observation);
    }

    // Explicit opt-in only: the supplied database is opened read-only and the
    // existing audit files are never modified or copied into the test fixture.
    #[tokio::test]
    #[ignore = "requires explicitly selected existing audit data"]
    async fn real_audits_read_only_493_and_continued_519() {
        use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
        let root = std::path::PathBuf::from(std::env::var("LVK_USAGE_AUDIT_ROOT").unwrap());
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(root.join("db.v2.sqlite"))
                    .read_only(true)
                    .create_if_missing(false),
            )
            .await
            .unwrap();
        let (mut remote, _, _, _, _) = crate::remote_mcp::runtime_write_tests::fixture().await;
        remote.pool = pool;
        let project = Uuid::parse_str("2e066b19-db27-4b8a-943e-ea097aa601c3").unwrap();
        std::sync::Arc::make_mut(&mut remote.config)
            .project_ids
            .insert(project);
        let w493 = Uuid::parse_str("f9be2f7c-fb2e-43b4-9ee3-e786e7b014ff").unwrap();
        let r493 = Uuid::parse_str("e1600357-b375-4cf5-b382-6d613c1cf071").unwrap();
        let r = call_in_root(
            &remote,
            json!({"project_id":project,"workspace_id":w493,"agent_run_ids":[r493]}),
            root.clone(),
        )
        .await
        .unwrap();
        assert_eq!(r["streams"].as_array().unwrap().len(), 2);
        assert_eq!(
            r["known_tokens"],
            json!({"input":91028,"cached":57472,"output":67})
        );
        let w = Uuid::parse_str("dc209c53-8aa6-4fc8-b192-c2c003c21c03").unwrap();
        let ids: Vec<Uuid> = [
            "5604e7a7-f324-42a6-8a6a-7a7c75c8bfa4",
            "78aa2fc5-7fd0-4ea2-947d-014033ff28e2",
            "ca35302a-2406-4891-9484-2924984cd423",
            "b03a556c-f16c-4ad9-a7aa-d33fa0e43ce9",
        ]
        .iter()
        .map(|x| Uuid::parse_str(x).unwrap())
        .collect();
        let combined = call_in_root(
            &remote,
            json!({"project_id":project,"workspace_id":w,"agent_run_ids":ids}),
            root.clone(),
        )
        .await
        .unwrap();
        assert_eq!(
            combined["known_tokens"],
            json!({"input":27540911,"cached":27215360,"output":47903})
        );
        let mut total = Tokens::default();
        for id in ids {
            let one = call_in_root(
                &remote,
                json!({"project_id":project,"workspace_id":w,"agent_run_ids":[id]}),
                root.clone(),
            )
            .await
            .unwrap();
            let v = &one["known_tokens"];
            total
                .add(Tokens {
                    input: v["input"].as_u64().unwrap(),
                    cached: v["cached"].as_u64().unwrap(),
                    output: v["output"].as_u64().unwrap(),
                })
                .unwrap();
        }
        assert_eq!(
            serde_json::to_value(total).unwrap(),
            combined["known_tokens"]
        );
    }
}
