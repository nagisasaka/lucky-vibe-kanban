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
        "Read partial Codex token accounting from up to 10 explicitly selected runs in one Workspace. Baselines, missing evidence and overlapping thread streams are excluded; credits require observed model and tier and matching dated rates. Never returns audit frame contents. Results are estimates, not charges; do not add separately queried results without deduplicating their scope.",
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
    started_at: Option<chrono::DateTime<chrono::Utc>>,
    closed_at: Option<chrono::DateTime<chrono::Utc>>,
    turn_override_seen: bool,
    thread_limit_reached: bool,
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
    if method == "item/started" && item["type"] == "subAgentActivity" && item["kind"] == "started" {
        if let Some(id) = safe_id(&item["agentThreadId"]) {
            s.threads.entry(id.to_owned()).or_default().role = Some("child");
        }
    }
    if method != "thread/tokenUsage/updated" {
        return;
    }
    let Some(id) = safe_id(&v["params"]["threadId"]) else {
        return;
    };
    let t = s.threads.entry(id.to_owned()).or_default();
    let Some(next) = Tokens::parse(&v["params"]["tokenUsage"]["total"]) else {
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
fn eligible(observations: usize, occurrences: usize, concurrent: bool) -> bool {
    observations >= 2 && occurrences == 1 && !concurrent
}
fn only(set: &BTreeSet<String>) -> Option<&str> {
    if set.len() == 1 {
        set.first().map(String::as_str)
    } else {
        None
    }
}

pub(super) async fn call(remote: &Remote, value: Value) -> anyhow::Result<Value> {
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
    let root = utils::assets::asset_dir_path()?;
    let mut streams: Vec<(Uuid, Uuid, Uuid, bool, Stream)> = Vec::new();
    let mut missing = Vec::new();
    for run in &args.agent_run_ids {
        let session: Option<Uuid> =
            sqlx::query_scalar("SELECT session_id FROM agent_runs WHERE id=? AND workspace_id=?")
                .bind(run)
                .bind(args.workspace_id)
                .fetch_optional(&remote.pool)
                .await?;
        let session = session.context("Run does not belong to selected Workspace")?;
        let rows=sqlx::query("SELECT a.id, n.integrity_status FROM agent_run_attempts a LEFT JOIN native_audit_streams n ON n.run_attempt_id=a.id WHERE a.agent_run_id=? ORDER BY a.attempt_number").bind(run).fetch_all(&remote.pool).await?;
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
            let contemporaneous: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_run_attempts other JOIN agent_runs r ON r.id=other.agent_run_id JOIN agent_run_attempts current ON current.id=? WHERE r.session_id=? AND other.id<>current.id AND (current.started_at IS NULL OR current.finished_at IS NULL OR other.started_at IS NULL OR other.finished_at IS NULL OR julianday(current.started_at) IS NULL OR julianday(current.finished_at) IS NULL OR julianday(other.started_at) IS NULL OR julianday(other.finished_at) IS NULL OR (julianday(other.started_at)<=julianday(current.finished_at) AND julianday(current.started_at)<=julianday(other.finished_at))))")
                .bind(attempt).bind(session).fetch_one(&remote.pool).await?;
            let mut stream = Stream {
                started_at: Some(m.created_at),
                closed_at: m.closed_at,
                ..Stream::default()
            };
            for frame in audit.frames() {
                if !matches!(
                    frame.channel,
                    NativeAuditChannel::Stdout | NativeAuditChannel::Stdin
                ) {
                    continue;
                }
                if let Ok(bytes) = frame.payload_bytes() {
                    if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                        if frame.channel == NativeAuditChannel::Stdout {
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
            if stream.thread_limit_reached {
                missing.push(
                    json!({"run_id":run,"attempt_id":attempt,"reason":"thread_limit_reached"}),
                );
            }
            streams.push((*run, session, attempt, contemporaneous, stream));
        }
    }
    // A thread appearing in multiple streams may overlap, including across runs or reconnects.
    // Exclude all its intervals until a cross-stream baseline can be proven.
    let mut occurrences: BTreeMap<String, usize> = BTreeMap::new();
    for (_, _, _, _, s) in &streams {
        for (id, t) in &s.threads {
            if t.observations > 0 {
                *occurrences.entry(id.clone()).or_default() += 1;
            }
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
    for (run, session, attempt, contemporaneous, s) in streams {
        for (id, t) in &s.threads {
            if t.observations == 0 {
                continue;
            }
            let overlap = occurrences[id] > 1 || contemporaneous;
            let available = eligible(t.observations, occurrences[id], contemporaneous);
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
            let amount = if !available || !t.baseline_model_observed || !t.baseline_tier_observed {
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
            if let Some(c) = amount {
                known_credit += c;
                if let Some(model) = model {
                    *credits_by_model.entry(model.to_owned()).or_default() += c;
                }
                priced += 1;
            }
            items.push(json!({"run_id":run,"session_id":session,"attempt_id":attempt,"thread_id":id,"role":if s.root.as_deref()==Some(id) {"parent"} else {t.role.unwrap_or("unknown")},"model":model,"service_tier":tier,"known_tokens":if available {Some(t.known)} else {None},"estimated_credits":amount,"observations":t.observations,"baseline_excluded":true,"audit_started_at":s.started_at,"audit_closed_at":s.closed_at,"turn_override_seen":s.turn_override_seen,"partial":true,"out_of_order_or_invalid":t.invalid,"overlapping_stream_excluded":overlap}));
        }
    }
    let rate_data: Value = serde_json::from_str(RATES)?;
    Ok(
        json!({"project_id":args.project_id,"workspace_id":args.workspace_id,"rate_version":rate_data["version"],"rate_retrieved_at":rate_data["retrieved_at"],"rate_scope":"Reference estimate using this rate version; historical applicability, plan and actual charges are unverified","completeness":"partial","reason":"Initial cumulative baseline, missing observations, model, tier and cross-stream overlaps may be unknown", "known_tokens":if counted>0 {Some(total)} else {None},"parent_known_tokens":if parent_count>0 {Some(parent)} else {None},"known_tokens_by_model":by_model,"estimated_known_credits_by_model":credits_by_model,"estimated_known_credits":if priced>0 {Some(known_credit)} else {None},"streams":items,"missing":missing}),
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
            &json!({"method":"item/started","params":{"item":{"type":"subAgentActivity","kind":"started","agentThreadId":"c"}}}),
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
                input: 20,
                cached: 10,
                output: 1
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
                input: 1_668_612,
                cached: 1_614_208,
                output: 8_630
            }
        );
        assert_eq!(s.threads["child"].role, Some("child"));
        assert!(s.threads["child"].models.is_empty());
        assert!(!s.threads["parent"].baseline_tier_observed);
        assert_eq!(credit(s.threads["child"].known, None, None), None);
    }

    #[test]
    fn missing_baseline_and_concurrent_or_reconnected_streams_are_excluded() {
        assert!(!eligible(1, 1, false));
        assert!(!eligible(2, 2, false));
        assert!(!eligible(2, 1, true));
        assert!(eligible(2, 1, false));
        let models = BTreeSet::from(["gpt-6-astra".to_string(), "gpt-6.1-terra".to_string()]);
        assert_eq!(only(&models), None);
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
