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

const RATES: &str = include_str!("usage_data/codex-rates.json");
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
        "Read partial Codex token accounting for up to 10 runs in one Workspace, including bounded prior audit evidence. Standard-assumed estimates are separate from observed-tier estimates. Never returns audit frame contents. Estimates are not charges.",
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

#[derive(Default)]
struct Thread {
    previous: Option<Tokens>,
    first: Option<Tokens>,
    first_last: Option<Tokens>,
    fresh: bool,
    known: Tokens,
    observations: usize,
    baseline_model_observed: bool,
    baseline_tier_observed: bool,
    invalid: bool,
    models: BTreeSet<String>,
    tiers: BTreeSet<String>,
    role: Option<&'static str>,
}
#[derive(Default)]
struct Stream {
    threads: BTreeMap<String, Thread>,
    root: Option<String>,
    initial_launch: bool,
    started_at: Option<chrono::DateTime<chrono::Utc>>,
    closed_at: Option<chrono::DateTime<chrono::Utc>>,
    turn_override_seen: bool,
    thread_limit_reached: bool,
    malformed_observation: bool,
}
fn safe_id(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| {
        !s.is_empty()
            && s.len() <= 128
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    })
}
fn observe(s: &mut Stream, v: &Value) {
    let method = v["method"].as_str().unwrap_or("");
    // Bound the number of thread records returned even for large, valid audits.
    let candidate = match method {
        "thread/started" => safe_id(&v["params"]["thread"]["id"]),
        "thread/settings/updated" | "thread/tokenUsage/updated" => {
            safe_id(&v["params"]["threadId"])
        }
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
        if method == "thread/started"
            && s.initial_launch
            && s.root.as_deref() == Some(id)
            && t.previous.is_none()
        {
            t.fresh = true;
        }
        if let Some(m) = safe_id(&thread["model"]) {
            t.models.insert(m.to_owned());
        }
        // 0.163 start/resume returns serviceTier alongside thread, not inside it.
        if method.is_empty() {
            if let Some(m) = safe_id(&v["result"]["model"]) {
                t.models.insert(m.to_owned());
            }
            if let Some(tier) = safe_id(&v["result"]["serviceTier"]) {
                t.tiers.insert(tier.to_owned());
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
            if let Some(tier) = safe_id(&settings["serviceTier"]) {
                t.tiers.insert(tier.to_owned());
            }
        }
    }
    let item = &v["params"]["item"];
    if method == "item/started"
        && item["type"] == "subAgentActivity"
        && item["kind"] == "started"
        && (safe_id(&item["agentThreadId"]).is_none()
            || safe_id(&v["params"]["threadId"]).is_none())
    {
        s.malformed_observation = true;
    }
    if method == "item/started" && item["type"] == "subAgentActivity" && item["kind"] == "started" {
        if let Some(id) = safe_id(&item["agentThreadId"])
            && safe_id(&v["params"]["threadId"]).is_some_and(|parent| parent != id)
        {
            let t = s.threads.entry(id.to_owned()).or_default();
            t.role = Some("child");
            if t.previous.is_none() {
                t.fresh = true;
            }
            if let Some(m) = safe_id(&item["model"]) {
                t.models.insert(m.to_owned());
            }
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
    let Some(next) = Tokens::parse(&v["params"]["tokenUsage"]["total"]) else {
        s.malformed_observation = true;
        t.invalid = true;
        return;
    };
    t.observations += 1;
    if let Some(prev) = t.previous {
        if let Some(delta) = next.delta(prev) {
            if t.known.add(delta).is_none() {
                t.invalid = true;
                return;
            }
            t.previous = Some(next);
        } else {
            t.invalid = true;
        }
    } else {
        t.first = Some(next);
        t.first_last = Tokens::parse(&v["params"]["tokenUsage"]["last"]);
        if t.fresh && t.known.add(next).is_none() {
            t.invalid = true;
        }
        t.baseline_model_observed = t.models.len() == 1;
        t.baseline_tier_observed = t.tiers.len() == 1;
        t.previous = Some(next);
    }
}
fn credit(t: Tokens, model: Option<&str>, tier: Option<&str>) -> Option<f64> {
    let rates: Value = serde_json::from_str(RATES).ok()?;
    let multiplier = rates["tier_multipliers"][tier?].as_f64()?;
    let rate = &rates["models"][model?];
    Some(
        ((t.input - t.cached) as f64 * rate["input"].as_f64()?
            + t.cached as f64 * rate["cached"].as_f64()?
            + t.output as f64 * rate["output"].as_f64()?)
            * multiplier
            / 1_000_000.0,
    )
}
// Observation dates are included in the report but never treated as the rate's expiry.
fn reference_estimate(
    t: Tokens,
    model: Option<&str>,
    tier: Option<&str>,
    _started: chrono::DateTime<chrono::Utc>,
    _closed: chrono::DateTime<chrono::Utc>,
) -> Option<f64> {
    credit(t, model, tier)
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
    let mut stream = Stream::default();
    for frame in audit.frames() {
        if frame.channel == NativeAuditChannel::Stdout {
            if let Ok(bytes) = frame.payload_bytes() {
                if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                    observe(&mut stream, &v);
                }
            }
        }
    }
    Ok((None, Some(stream)))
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
            let mut stream = Stream {
                started_at: Some(m.created_at),
                closed_at: m.closed_at,
                ..Stream::default()
            };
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
                            observe(&mut stream, &v);
                        } else if v["method"] == "turn/start"
                            && [
                                "model",
                                "serviceTier",
                                "serviceTierForTurn",
                                "collaborationMode",
                            ]
                            .iter()
                            .any(|key| !v["params"][key].is_null())
                        {
                            stream.turn_override_seen = true;
                        }
                    }
                }
            }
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
    let mut known_credit = 0.0;
    let mut priced = 0usize;
    let mut counted = 0usize;
    let mut by_model: BTreeMap<String, Tokens> = BTreeMap::new();
    let mut credits_by_model: BTreeMap<String, f64> = BTreeMap::new();
    let mut parent = Tokens::default();
    let mut parent_count = 0usize;
    let mut assumed_total = 0.0;
    let mut assumed_count = 0usize;
    let mut assumed_by_model: BTreeMap<String, f64> = BTreeMap::new();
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
            let tier = if t.baseline_tier_observed && !s.turn_override_seen {
                only(&t.tiers)
            } else {
                None
            };
            let amount = if !available
                || t.invalid
                || !t.baseline_model_observed
                || !t.baseline_tier_observed
            {
                None
            } else {
                s.started_at
                    .zip(s.closed_at)
                    .and_then(|(start, end)| reference_estimate(t.known, model, tier, start, end))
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
            let assumed = if available
                && model.is_some()
                && tier.is_none()
                && !s.turn_override_seen
                && !t.invalid
            {
                credit(t.known, model, Some("default"))
            } else {
                None
            };
            if let Some(c) = assumed {
                assumed_total += c;
                assumed_count += 1;
                if let Some(model) = model {
                    *assumed_by_model.entry(model.to_owned()).or_default() += c;
                }
            }
            if let Some(c) = amount {
                known_credit += c;
                if let Some(model) = model {
                    *credits_by_model.entry(model.to_owned()).or_default() += c;
                }
                priced += 1;
            }
            items.push(json!({"run_id":run,"session_id":session,"attempt_id":attempt,"thread_id":id,"role":if s.root.as_deref()==Some(id) {"parent"} else {t.role.unwrap_or("unknown")},"model":model,"service_tier":tier,"known_tokens":if available {Some(t.known)} else {None},"estimated_credits":amount,"observations":t.observations,"baseline_excluded":!t.fresh && baseline!="prior_verified_increment","baseline_reason":baseline,"exclusion_reason":exclusion_reason,"audit_started_at":s.started_at,"audit_closed_at":s.closed_at,"turn_override_seen":s.turn_override_seen,"partial":true,"out_of_order_or_invalid":t.invalid,"overlapping_stream_excluded":exclusion==Some("overlapping_attempt"),"standard_assumed_credits":assumed}));
        }
    }
    let rate_data: Value = serde_json::from_str(RATES)?;
    Ok(
        json!({"project_id":args.project_id,"workspace_id":args.workspace_id,"rate_version":rate_data["version"],"rate_retrieved_at":rate_data["retrieved_at"],"rate_scope":"Reference estimate using this rate version; historical applicability, plan and actual charges are unverified","completeness":"partial","reason":"Initial cumulative baseline, missing observations, model, tier and cross-stream overlaps may be unknown", "known_tokens":if counted>0 {Some(total)} else {None},"parent_known_tokens":if parent_count>0 {Some(parent)} else {None},"known_tokens_by_model":by_model,"standard_assumed_credits_by_model":assumed_by_model,"standard_assumed_credits":if assumed_count>0 {Some(assumed_total)} else {None},"estimated_known_credits_by_model":credits_by_model,"estimated_known_credits":if priced>0 {Some(known_credit)} else {None},"streams":items,"missing":missing}),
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
        assert_eq!(credit(s.threads["c"].known, None, None), None);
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
        assert!(!s.threads["parent"].baseline_tier_observed);
        assert_eq!(credit(s.threads["child"].known, None, None), None);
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
        assert_eq!(credit(c.known, only(&c.models), None), None);
        assert!((credit(c.known, only(&c.models), Some("default")).unwrap() - 0.5649).abs() < 1e-9);
    }

    #[tokio::test]
    async fn rejects_foreign_or_duplicate_runs_and_reports_missing_audit() {
        let (remote, _, _, target, _) = crate::remote_mcp::runtime_write_tests::fixture().await;
        let base = json!({"project_id":target.project_id,"workspace_id":target.workspace_id,"agent_run_ids":[target.agent_run_id]});
        let result = call(&remote, base.clone()).await.unwrap();
        assert_eq!(result["completeness"], "partial");
        assert!(result["estimated_known_credits"].is_null());
        assert!(result["known_tokens"].is_null());
        let mut duplicate = base.clone();
        duplicate["agent_run_ids"] = json!([target.agent_run_id, target.agent_run_id]);
        assert!(call(&remote, duplicate).await.is_err());
        let mut foreign = base;
        foreign["agent_run_ids"] = json!([Uuid::new_v4()]);
        assert!(call(&remote, foreign).await.is_err());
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

    #[test]
    fn response_sibling_tier_and_reference_rate_crossing_midnight() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../executors/fixtures/codex-app-server-0.163.0.json"
        ))
        .unwrap();
        let mut unknown = Stream::default();
        observe(&mut unknown, &json!({"id":1,"result":fixture["start"]}));
        assert!(unknown.threads.values().next().unwrap().tiers.is_empty());
        let mut s = Stream::default();
        observe(
            &mut s,
            &json!({"id":1,"result":{"thread":{"id":"p","model":"gpt-6-astra"},"model":"gpt-6-astra","serviceTier":"priority"}}),
        );
        observe(&mut s, &event("p", 0, 0, 0));
        observe(&mut s, &event("p", 19376, 12160, 5));
        let t = &s.threads["p"];
        let start = chrono::DateTime::parse_from_rfc3339("2026-11-27T23:59:00Z")
            .unwrap()
            .to_utc();
        let end = chrono::DateTime::parse_from_rfc3339("2026-11-28T00:01:00Z")
            .unwrap()
            .to_utc();
        assert!(
            (reference_estimate(t.known, only(&t.models), only(&t.tiers), start, end).unwrap()
                - 4.2285)
                .abs()
                < 1e-10
        );
        assert!(t.baseline_tier_observed);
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
        assert!((r["standard_assumed_credits"].as_f64().unwrap() - 0.919115).abs() < 1e-8);
        assert!(r["estimated_known_credits"].is_null());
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
        assert!((combined["standard_assumed_credits"].as_f64().unwrap() - 48.14585).abs() < 1e-8);
        let mut total = Tokens::default();
        let mut credits = 0.0;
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
            credits += one["standard_assumed_credits"].as_f64().unwrap();
        }
        assert_eq!(
            serde_json::to_value(total).unwrap(),
            combined["known_tokens"]
        );
        assert!((credits - combined["standard_assumed_credits"].as_f64().unwrap()).abs() < 1e-8);
    }

    #[test]
    fn official_rate_examples_and_unknowns() {
        assert!(
            (credit(
                Tokens {
                    input: 19376,
                    cached: 12160,
                    output: 5
                },
                Some("gpt-6-astra"),
                Some("default")
            )
            .unwrap()
                - 2.11425)
                .abs()
                < 1e-10
        );
        assert!(
            (credit(
                Tokens {
                    input: 20881,
                    cached: 12160,
                    output: 5
                },
                Some("gpt-6.1-terra"),
                Some("default")
            )
            .unwrap()
                - 0.23385)
                .abs()
                < 1e-10
        );
        assert_eq!(credit(Tokens::default(), Some("gpt-6-astra"), None), None);
        assert_eq!(
            credit(Tokens::default(), Some("unknown"), Some("default")),
            None
        );
        assert!(
            Tokens::parse(
                &json!({"inputTokens":1,"cachedInputTokens":2,"outputTokens":0,"totalTokens":1})
            )
            .is_none()
        );
    }
}
