//! Workspace accounting uses verified attempt evidence. The cache holds only
//! parsed counters, never audit frames, and is disposable on restart.
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::SystemTime,
};

use chrono::{DateTime, Utc};
use db::models::workspace_tokens::WorkspaceTokenUsage;
use executors::runtime::{NativeAuditError, NativeAuditIntegrityStatus};
use sqlx::{FromRow, SqlitePool};

use super::*;

const CACHED_WORKSPACES: usize = 8;

type FileVersion = (u64, SystemTime);
type Attempts = BTreeMap<Uuid, CachedAttempt>;
type WorkspaceCaches = VecDeque<(Uuid, Arc<Mutex<Attempts>>)>;
static CACHE: OnceLock<Mutex<WorkspaceCaches>> = OnceLock::new();

#[derive(FromRow)]
struct Attempt {
    session: Uuid,
    run: Uuid,
    id: Option<Uuid>,
    status: Option<String>,
    checksum: Option<String>,
    reserved: Option<f64>,
    started: Option<f64>,
    finished: Option<f64>,
}

struct CachedAttempt {
    checksum: String,
    recovered: bool,
    files: [FileVersion; 2],
    stream: Option<Arc<Stream>>,
}

pub(crate) async fn get(
    pool: &SqlitePool,
    workspace_id: Uuid,
) -> Result<WorkspaceTokenUsage, crate::error::ApiError> {
    get_in_root(pool, workspace_id, None).await
}

async fn get_in_root(
    pool: &SqlitePool,
    workspace_id: Uuid,
    root: Option<PathBuf>,
) -> Result<WorkspaceTokenUsage, crate::error::ApiError> {
    let attempts = sqlx::query_as::<_, Attempt>(
        "SELECT r.session_id AS session, r.id AS run, a.id, n.integrity_status AS status,
                n.final_checksum AS checksum,
                (julianday(COALESCE(a.created_at,r.created_at))-2440587.5)*86400.0 AS reserved,
                (julianday(a.started_at)-2440587.5)*86400.0 AS started,
                (julianday(a.finished_at)-2440587.5)*86400.0 AS finished
         FROM agent_runs r
         LEFT JOIN agent_run_attempts a ON a.agent_run_id=r.id
         LEFT JOIN native_audit_streams n ON n.run_attempt_id=a.id
         WHERE r.workspace_id=? AND r.provider_id='codex'",
    )
    .bind(workspace_id)
    .fetch_all(pool)
    .await?;
    // A legacy Codex row can cover the same parent or include an unknown
    // initial baseline. Codex contributions here come only from verified audit.
    let mut usage = WorkspaceTokenUsage::get_without_codex(pool, workspace_id).await?;
    if attempts.is_empty() {
        return Ok(usage);
    }
    let other_runs: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent_runs WHERE workspace_id=? AND provider_id<>'codex')",
    )
    .bind(workspace_id)
    .fetch_one(pool)
    .await?;
    let root = root.map_or_else(utils::assets::asset_dir_path, Ok)?;
    let cache = workspace_cache(workspace_id);
    let totals = tokio::task::spawn_blocking(move || {
        let mut cache = cache
            .lock()
            .map_err(|_| io::Error::other("Usage cache unavailable"))?;
        let mut entries = Vec::with_capacity(attempts.len());
        let mut seen = BTreeSet::new();
        for attempt in attempts {
            seen.extend(attempt.id);
            let stream = read_attempt(&root, &attempt, &mut cache)?;
            entries.push(Entry::new(attempt, stream));
        }
        cache.retain(|id, _| seen.contains(id));
        let mut totals = summarize(entries)?;
        totals.missing |= other_runs;
        Ok::<_, io::Error>(totals)
    })
    .await
    .map_err(io::Error::other)??;
    totals.merge(&mut usage)?;
    Ok(usage)
}

fn workspace_cache(id: Uuid) -> Arc<Mutex<Attempts>> {
    let mut caches = CACHE
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let cache = caches
        .iter()
        .position(|(key, _)| *key == id)
        .and_then(|index| caches.remove(index))
        .map(|(_, cache)| cache)
        .unwrap_or_default();
    caches.push_back((id, Arc::clone(&cache)));
    if caches.len() > CACHED_WORKSPACES {
        caches.pop_front();
    }
    cache
}

fn file_version(path: &Path) -> io::Result<Option<FileVersion>> {
    match fs::metadata(path) {
        Ok(m) if m.is_file() => Ok(Some((m.len(), m.modified()?))),
        Ok(_) => Err(io::Error::other("Expected a native audit file")),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn read_attempt(
    root: &Path,
    attempt: &Attempt,
    cache: &mut Attempts,
) -> io::Result<Option<Arc<Stream>>> {
    let (Some(id), Some(checksum), Some("complete" | "recovered")) = (
        attempt.id,
        attempt.checksum.as_deref(),
        attempt.status.as_deref(),
    ) else {
        return Ok(None);
    };
    let dir = root.join(utils::native_audit::attempt_relative_dir(
        attempt.session,
        attempt.run,
        id,
    ));
    let (Some(manifest), Some(frames)) = (
        file_version(&dir.join("manifest.json"))?,
        file_version(&dir.join("frames.jsonl"))?,
    ) else {
        cache.remove(&id);
        return Ok(None);
    };
    if manifest.0 > 1024 * 1024 || frames.0 > MAX_STREAM_BYTES {
        return Ok(None);
    }
    let files = [manifest, frames];
    let recovered = attempt.status.as_deref() == Some("recovered");
    if let Some(entry) = cache.get(&id)
        && entry.checksum == checksum
        && entry.recovered == recovered
        && entry.files == files
    {
        return Ok(entry.stream.clone());
    }

    let stream = match NativeAuditReader::read(dir) {
        Ok(audit) => {
            let manifest = audit.manifest();
            (manifest.session_id == attempt.session
                && manifest.agent_run_id == attempt.run
                && manifest.run_attempt_id == id
                && manifest.provider_id == "codex"
                && manifest.raw_content_trusted
                && manifest.final_checksum.as_deref() == Some(checksum))
            .then(|| {
                let mut stream = scan(&audit);
                stream.incomplete_audit = manifest.integrity_status
                    != NativeAuditIntegrityStatus::Complete
                    || attempt.status.as_deref() != Some("complete");
                Arc::new(stream)
            })
        }
        Err(NativeAuditError::Io(e)) if e.kind() != ErrorKind::NotFound => return Err(e),
        Err(_) => None,
    };
    cache.insert(
        id,
        CachedAttempt {
            checksum: checksum.to_owned(),
            recovered,
            files,
            stream: stream.clone(),
        },
    );
    Ok(stream)
}

struct Entry {
    session: Uuid,
    range: (f64, f64),
    stream: Option<Arc<Stream>>,
}

impl Entry {
    fn new(attempt: Attempt, stream: Option<Arc<Stream>>) -> Self {
        let seconds = |at: DateTime<Utc>| at.timestamp_millis() as f64 / 1000.0;
        let range = stream.as_ref().and_then(|s| {
            audit_range(
                attempt.reserved,
                attempt.started,
                attempt.finished,
                seconds(s.started_at?),
                seconds(s.closed_at?),
            )
            .ok()
        });
        Self {
            session: attempt.session,
            // Missing or conflicting evidence cannot prove a boundary. Its SQL
            // interval can only exclude possibly overlapping attempts.
            range: range.unwrap_or((
                attempt.reserved.unwrap_or(f64::NEG_INFINITY).min(
                    stream
                        .as_ref()
                        .and_then(|s| s.started_at)
                        .map_or(f64::INFINITY, seconds),
                ),
                attempt.finished.unwrap_or(f64::INFINITY).max(
                    stream
                        .as_ref()
                        .and_then(|s| s.closed_at)
                        .map_or(f64::NEG_INFINITY, seconds),
                ),
            )),
            stream: range.and(stream),
        }
    }
}

#[derive(Default)]
struct ThreadTotal {
    tokens: Tokens,
    reasoning: Option<u64>,
    reasoning_missing: bool,
    first: Option<DateTime<Utc>>,
    last: Option<DateTime<Utc>>,
}

#[derive(Default)]
struct Totals {
    threads: BTreeMap<String, ThreadTotal>,
    missing: bool,
}

fn overflow() -> io::Error {
    io::Error::other("Workspace token total overflow")
}

fn summarize(mut entries: Vec<Entry>) -> io::Result<Totals> {
    let mut totals = Totals::default();
    let mut owners = BTreeMap::new();
    let mut conflicts = BTreeSet::new();
    for entry in &entries {
        if let Some(stream) = &entry.stream {
            for id in stream.threads.keys() {
                if owners
                    .insert(id.clone(), entry.session)
                    .is_some_and(|s| s != entry.session)
                {
                    conflicts.insert(id.clone());
                }
            }
        }
    }
    entries.sort_by(|a, b| {
        a.session
            .cmp(&b.session)
            .then(a.range.0.total_cmp(&b.range.0))
    });
    for session in entries.chunk_by(|a, b| a.session == b.session) {
        let mut high_water = BTreeMap::<&str, Tokens>::new();
        let mut previous: Option<&Stream> = None;
        let mut latest_end = f64::NEG_INFINITY;
        for (index, entry) in session.iter().enumerate() {
            let overlaps = latest_end >= entry.range.0
                || session
                    .get(index + 1)
                    .is_some_and(|next| next.range.0 <= entry.range.1);
            latest_end = latest_end.max(entry.range.1);
            let Some(stream) = entry.stream.as_deref().filter(|_| !overlaps) else {
                totals.missing = true;
                previous = None;
                continue;
            };
            let clean = !stream.incomplete_audit && !stream.malformed_observation;
            totals.missing |= !clean || !stream.root_verified || stream.threads.is_empty();
            for (id, observed) in &stream.threads {
                let (Some(first), Some(last)) = (observed.first, observed.previous) else {
                    totals.missing = true;
                    continue;
                };
                if conflicts.contains(id)
                    || high_water
                        .get(id.as_str())
                        .is_some_and(|old| observed.fresh || first.delta(*old).is_none())
                {
                    totals.missing = true;
                    continue;
                }
                high_water.insert(id, last);
                let prior = previous.and_then(|s| s.threads.get(id));
                let mut thread = observed.clone();
                let baseline = apply_boundary(&mut thread, prior);
                let verified = matches!(
                    baseline,
                    "new_thread_zero" | "prior_verified" | "prior_verified_increment"
                );
                totals.missing |= !verified || thread.invalid;
                // A lone, unchanged resumed counter can be a replay. It does
                // not establish a measured zero for this attempt.
                if baseline == "prior_verified" && thread.known == Tokens::default() {
                    totals.missing = true;
                    continue;
                }
                if !verified
                    && (thread.known == Tokens::default()
                        || !attributable(&thread, baseline, previous.is_some()))
                {
                    continue;
                }

                let baseline_reasoning = match baseline {
                    "new_thread_zero" => Some(0),
                    "prior_verified_increment" => {
                        prior.and_then(|p| p.latest_reasoning).filter(|before| {
                            thread
                                .first_reasoning
                                .zip(thread.first_last_reasoning)
                                .is_some_and(|(current, increment)| {
                                    current.checked_sub(*before) == Some(increment)
                                })
                        })
                    }
                    "prior_verified" => prior
                        .and_then(|p| p.latest_reasoning)
                        .or(thread.first_reasoning)
                        .filter(|before| {
                            thread
                                .first_reasoning
                                .is_none_or(|current| *before == current)
                        }),
                    _ => thread.first_reasoning,
                };
                let reasoning_delta = |value: Option<u64>| {
                    value?
                        .checked_sub(baseline_reasoning?)
                        .filter(|&delta| delta <= thread.known.output)
                };
                let reason = reasoning_delta(thread.known_reasoning);
                let total = totals.threads.entry(id.clone()).or_default();
                total.tokens.add(thread.known).ok_or_else(overflow)?;
                if let Some(reason) = reason {
                    total.reasoning = Some(
                        total
                            .reasoning
                            .unwrap_or_default()
                            .checked_add(reason)
                            .ok_or_else(overflow)?,
                    );
                }
                total.reasoning_missing |=
                    reasoning_delta(thread.latest_reasoning).is_none() || thread.invalid;
                total.first = match (total.first, thread.first_observed_at) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                total.last = total.last.max(thread.observed_at);
            }
            previous = clean.then_some(stream);
        }
    }
    Ok(totals)
}

impl Totals {
    fn merge(self, usage: &mut WorkspaceTokenUsage) -> io::Result<()> {
        let add = |field: &mut Option<i64>, delta: u64| -> io::Result<()> {
            let delta = i64::try_from(delta).map_err(|_| overflow())?;
            *field = Some(
                field
                    .unwrap_or_default()
                    .checked_add(delta)
                    .ok_or_else(overflow)?,
            );
            Ok(())
        };
        let formatted = |at: DateTime<Utc>| at.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true);
        if !self.threads.is_empty() {
            usage.providers.push("codex".into());
            usage.providers.sort();
        }
        for thread in self.threads.values() {
            add(
                &mut usage.total_tokens,
                thread
                    .tokens
                    .input
                    .checked_add(thread.tokens.output)
                    .ok_or_else(overflow)?,
            )?;
            add(&mut usage.input_tokens, thread.tokens.input)?;
            add(&mut usage.output_tokens, thread.tokens.output)?;
            add(&mut usage.cached_input_tokens, thread.tokens.cached)?;
            if let Some(reasoning) = thread.reasoning {
                add(&mut usage.reasoning_tokens, reasoning)?;
            }
            usage.thread_count += 1;
            usage.cached_input_observed_threads += 1;
            usage.reasoning_observed_threads += i64::from(!thread.reasoning_missing);
            if let Some(first) = thread.first {
                let current = usage
                    .first_observed_at
                    .as_deref()
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok());
                if current.is_none_or(|at| first < at) {
                    usage.first_observed_at = Some(formatted(first));
                }
            }
            if let Some(last) = thread.last {
                let current = usage
                    .updated_at
                    .as_deref()
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok());
                if current.is_none_or(|at| last > at) {
                    usage.updated_at = Some(formatted(last));
                }
            }
        }
        usage.completeness = if usage.total_tokens.is_none() {
            "unknown"
        } else if self.missing || usage.completeness == "partial" {
            "partial"
        } else {
            "complete"
        }
        .into();
        usage.scope = "Verified Workspace token observations. Cached input is included in input and reasoning in output. Unverified usage remains unknown.".into();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use executors::runtime::{
        NativeAuditDirection, NativeAuditFrame, NativeAuditMetadata, NativeAuditWriter,
    };

    use super::*;
    use crate::remote_mcp::runtime_write_tests::{fixture, insert_run};

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000 + seconds, 0).unwrap()
    }

    fn usage(id: &str, input: u64, cached: u64, output: u64, reasoning: Option<u64>) -> Value {
        json!({"method":"thread/tokenUsage/updated","params":{"threadId":id,"tokenUsage":{"total":{
            "inputTokens":input,"cachedInputTokens":cached,"outputTokens":output,
            "totalTokens":input + output,"reasoningOutputTokens":reasoning}}}})
    }

    fn child(id: &str) -> Value {
        json!({"method":"item/completed","params":{"threadId":"parent","item":{
            "type":"subAgentActivity","kind":"started","agentThreadId":id}}})
    }

    struct Fixture {
        pool: SqlitePool,
        root: tempfile::TempDir,
        workspace: Uuid,
        session: Uuid,
        unattached_run: Option<Uuid>,
    }

    impl Fixture {
        async fn new() -> Self {
            let (remote, _, _, target, _) = fixture().await;
            Self {
                pool: remote.pool,
                root: tempfile::tempdir().unwrap(),
                workspace: target.workspace_id,
                session: target.session_id,
                unattached_run: Some(target.agent_run_id),
            }
        }

        async fn get(&self) -> WorkspaceTokenUsage {
            get_in_root(
                &self.pool,
                self.workspace,
                Some(self.root.path().to_owned()),
            )
            .await
            .unwrap()
        }

        async fn attempt(
            &mut self,
            start: i64,
            initial: bool,
            frames: &[Value],
        ) -> std::path::PathBuf {
            let run = if let Some(run) = self.unattached_run.take() {
                run
            } else {
                let run = Uuid::new_v4();
                insert_run(&self.pool, self.session, self.workspace, run).await;
                run
            };
            let id = Uuid::new_v4();
            let turn = Uuid::new_v4();
            let correlation = Uuid::new_v4();
            sqlx::query("INSERT INTO agent_turns(id,agent_run_id,request_id,intent,input_message) VALUES(?,?,?,'initial','{}')")
                .bind(turn).bind(run).bind(Uuid::new_v4()).execute(&self.pool).await.unwrap();
            sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,attempt_number,mode,transport,schema_version,payload_version,capability_snapshot,request_envelope,status,created_at,started_at,finished_at) VALUES(?,?,?,?,?,1,'launch','stdio_rpc',1,1,'{}','{}','succeeded',?,?,?)")
                .bind(id).bind(run).bind(turn).bind(Uuid::new_v4()).bind(id.to_string()).bind(at(start)).bind(at(start)).bind(at(start+8))
                .execute(&self.pool).await.unwrap();
            let mut writer = NativeAuditWriter::create_in(
                self.root.path(),
                NativeAuditMetadata {
                    session_id: self.session,
                    agent_run_id: run,
                    turn_id: turn,
                    run_attempt_id: id,
                    run_attempt_number: 1,
                    provider_id: "codex".into(),
                    runtime_profile_id: "CODEX:default".into(),
                    workspace_path: "/fixture".into(),
                    runtime_version: None,
                    protocol_version: None,
                    adapter_version: "fixture".into(),
                    mapper_version: "fixture".into(),
                    created_at: at(start),
                },
            )
            .unwrap();
            let launch = if initial {
                json!({"intent":"initial","provider_session":null})
            } else {
                json!({"intent":"follow_up","provider_session":"parent"})
            };
            let reply = json!({"id":2,"result":{"thread":{"id":"parent"}}});
            let started = json!({"method":"thread/started","params":{"thread":{"id":"parent"}}});
            let wire = [
                (NativeAuditChannel::NativeInput, &launch),
                (NativeAuditChannel::Stdout, &reply),
            ]
            .into_iter()
            .chain(initial.then_some((NativeAuditChannel::Stdout, &started)))
            .chain(frames.iter().map(|v| (NativeAuditChannel::Stdout, v)));
            for (seq, (channel, payload)) in wire.enumerate() {
                writer
                    .append_frame(NativeAuditFrame::from_bytes(
                        seq as u64 + 1,
                        at(start + seq as i64),
                        if channel == NativeAuditChannel::NativeInput {
                            NativeAuditDirection::Input
                        } else {
                            NativeAuditDirection::Output
                        },
                        channel,
                        "application/json",
                        correlation,
                        payload.to_string().as_bytes(),
                    ))
                    .unwrap();
            }
            let mut manifest = writer.close().unwrap();
            manifest.closed_at = Some(at(start + 8));
            let path = self.root.path().join(&manifest.manifest_relative_path);
            fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
            sqlx::query("INSERT INTO native_audit_streams(id,session_id,agent_run_id,run_attempt_id,audit_schema_version,adapter_version,mapper_version,manifest_relative_path,frames_relative_path,first_sequence,last_sequence,final_checksum,integrity_status,created_at,closed_at) VALUES(?,?,?,?,1,'fixture','fixture',?,?,?,?,?,'complete',?,?)")
                .bind(Uuid::new_v4()).bind(self.session).bind(run).bind(id)
                .bind(&manifest.manifest_relative_path).bind(&manifest.frames_relative_path)
                .bind(manifest.first_sequence.map(|x| x as i64)).bind(manifest.last_sequence.map(|x| x as i64))
                .bind(&manifest.final_checksum).bind(at(start)).bind(at(start+8))
                .execute(&self.pool).await.unwrap();
            self.root.path().join(&manifest.frames_relative_path)
        }
    }

    #[tokio::test]
    async fn all_twelve_runs_and_child_are_counted_once() {
        let mut f = Fixture::new().await;
        let first = f
            .attempt(0, true, &[usage("parent", 100, 30, 20, Some(5))])
            .await;
        let parent = f.get().await;
        assert_eq!(
            (parent.total_tokens, parent.completeness.as_str()),
            (Some(120), "complete")
        );
        for n in 1..=11 {
            let prev = usage("parent", 99 + n, 30, 20, Some(5));
            let next = usage("parent", 100 + n, 30, 20, Some(5));
            let mut frames = vec![prev, next.clone(), next];
            if n == 11 {
                frames.extend([child("child"), usage("child", 40, 10, 4, Some(2))]);
            }
            f.attempt(n as i64 * 20, false, &frames).await;
        }
        // The restored parent high-water is deliberately also present in the DB.
        sqlx::query(
            "INSERT INTO workspace_token_usage VALUES(?,'codex','parent',131,111,20,30,5,?,?)",
        )
        .bind(f.workspace)
        .bind(at(0))
        .bind(at(200))
        .execute(&f.pool)
        .await
        .unwrap();
        let all = f.get().await;
        assert_eq!(
            (
                all.total_tokens,
                all.input_tokens,
                all.cached_input_tokens,
                all.output_tokens,
                all.reasoning_tokens
            ),
            (Some(175), Some(151), Some(40), Some(24), Some(7))
        );
        assert_eq!(all.thread_count, 2);
        assert_eq!(all.completeness, "complete");
        assert_eq!(all.updated_at.as_deref(), Some("2023-11-14T22:17:06Z"));
        // A refresh reuses the previously decoded attempt, but archival still
        // invalidates its evidence when the source files disappear.
        let caches = workspace_cache(f.workspace);
        let first_stream = caches
            .lock()
            .unwrap()
            .values()
            .find_map(|cached| {
                cached
                    .stream
                    .as_ref()
                    .filter(|s| s.started_at == Some(at(0)))
                    .cloned()
            })
            .unwrap();
        assert_eq!(f.get().await.total_tokens, Some(175));
        assert!(caches.lock().unwrap().values().any(|cached| {
            cached
                .stream
                .as_ref()
                .is_some_and(|s| Arc::ptr_eq(s, &first_stream))
        }));
        fs::remove_file(first).unwrap();
        let remaining = f.get().await;
        assert_eq!(remaining.total_tokens, Some(55));
        assert_eq!(remaining.completeness, "partial");
    }

    #[tokio::test]
    async fn workspace_counts_more_than_256_threads_in_one_audit() {
        let mut fixture = Fixture::new().await;
        let mut frames = vec![usage("parent", 2, 0, 1, Some(0))];
        for i in 0..257 {
            let id = format!("child-{i}");
            frames.extend([child(&id), usage(&id, 2, 0, 1, Some(0))]);
        }
        fixture.attempt(0, true, &frames).await;
        let totals = fixture.get().await;
        assert_eq!(totals.thread_count, 258);
        assert_eq!(totals.total_tokens, Some(774));
        assert_eq!(totals.completeness, "complete");
    }

    #[tokio::test]
    async fn missing_usage_reasoning_and_read_errors_are_distinct() {
        let mut f = Fixture::new().await;
        let none = f.get().await;
        assert_eq!(
            (
                none.total_tokens,
                none.updated_at,
                none.completeness.as_str()
            ),
            (None, None, "unknown")
        );
        let frames = f
            .attempt(
                0,
                true,
                &[
                    usage("parent", 30, 10, 12, Some(4)),
                    usage("parent", 40, 12, 15, None),
                    usage("parent", 35, 11, 13, Some(5)),
                    child("child"),
                ],
            )
            .await;
        let partial = f.get().await;
        assert_eq!(
            (
                partial.total_tokens,
                partial.input_tokens,
                partial.output_tokens,
                partial.reasoning_tokens
            ),
            (Some(55), Some(40), Some(15), Some(4))
        );
        assert_eq!(partial.completeness, "partial");
        assert_eq!(partial.reasoning_observed_threads, 0);
        fs::remove_file(&frames).unwrap();
        assert_eq!(f.get().await.total_tokens, None);
        fs::create_dir(&frames).unwrap();
        assert!(
            get_in_root(&f.pool, f.workspace, Some(f.root.path().to_owned()))
                .await
                .is_err()
        );

        let mut f = Fixture::new().await;
        f.attempt(
            0,
            true,
            &[
                usage("parent", 40, 12, 15, Some(4)),
                child("child"),
                usage("child", 5, 2, 5, None),
            ],
        )
        .await;
        let only_reasoning = f.get().await;
        assert_eq!(
            (
                only_reasoning.total_tokens,
                only_reasoning.reasoning_tokens,
                only_reasoning.reasoning_observed_threads
            ),
            (Some(65), Some(4), 1)
        );
        assert_eq!(only_reasoning.completeness, "complete");
    }

    #[tokio::test]
    async fn unknown_baseline_replay_and_overlap_are_not_added() {
        let mut f = Fixture::new().await;
        let first = usage("parent", 1_000, 100, 30, Some(8));
        f.attempt(0, false, std::slice::from_ref(&first)).await;
        assert_eq!(f.get().await.total_tokens, None);
        f.attempt(10, false, std::slice::from_ref(&first)).await;
        assert_eq!(f.get().await.total_tokens, None);
        let next = usage("parent", 1_010, 104, 32, Some(9));
        f.attempt(20, false, &[first.clone(), next.clone()]).await;
        assert_eq!(f.get().await.total_tokens, Some(12));
        // A reset or replay of an older counter cannot count as another Run.
        f.attempt(40, false, &[first, next.clone()]).await;
        f.attempt(
            60,
            false,
            &[next.clone(), usage("parent", 1_030, 104, 35, Some(9))],
        )
        .await;
        f.attempt(63, false, std::slice::from_ref(&next)).await;
        let partial = f.get().await;
        assert_eq!(
            (partial.total_tokens, partial.completeness.as_str()),
            (Some(12), "partial")
        );
    }
}
