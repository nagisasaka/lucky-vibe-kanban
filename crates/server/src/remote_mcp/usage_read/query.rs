use std::{io, path::PathBuf, time::Duration};

use anyhow::ensure;
use executors::runtime::{
    NativeAuditError, NativeAuditIntegrityStatus, NativeAuditManifest, NativeAuditReader,
};
use futures_util::TryStreamExt;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{Row, Sqlite, SqliteConnection, SqlitePool, pool::PoolConnection};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use utils::mcp_error::Category;

use super::{
    Args, CodexScan, Stream, Tokens, Uuid, apply_boundary, attributable, audit_range, json, only,
    ranges_overlap, safe_id, valid_id,
};
use crate::remote_mcp::{Remote, errors, read::arguments};

mod claude;
mod page;

use claude::ClaudeScan;
use page::{Cursor, KnownTokens, Page, invalid_cursor};

const MANIFEST_BYTES: usize = 1024 * 1024;
const FRAME_BYTES: usize = 32 * 1024 * 1024;
const TRACKING_BYTES: usize = 32 * 1024 * 1024;
const SCAN_TIMEOUT: Duration = Duration::from_secs(30);
static SCANS: Semaphore = Semaphore::const_new(2);
// Filesystem workers never own a scan permit or a DB connection. An abandoned
// OS read cannot allow an unbounded backlog of replacement filesystem tasks.
static AUDIT_IO: Semaphore = Semaphore::const_new(2);

pub(in crate::remote_mcp) async fn call(
    remote: &Remote,
    value: serde_json::Value,
    request_cancel: &CancellationToken,
) -> anyhow::Result<serde_json::Value> {
    call_with_limit(
        remote,
        value,
        utils::assets::asset_dir_path()?.into(),
        request_cancel,
        &SCANS,
        SCAN_TIMEOUT,
    )
    .await
}

#[cfg(test)]
pub(super) async fn call_in_root(
    remote: &Remote,
    value: serde_json::Value,
    root: impl Into<AuditRoot>,
) -> anyhow::Result<serde_json::Value> {
    call_with_limit(
        remote,
        value,
        root.into(),
        &CancellationToken::new(),
        &SCANS,
        SCAN_TIMEOUT,
    )
    .await
}

async fn call_with_limit(
    remote: &Remote,
    value: serde_json::Value,
    root: AuditRoot,
    request_cancel: &CancellationToken,
    slots: &Semaphore,
    timeout: Duration,
) -> anyhow::Result<serde_json::Value> {
    let mut args: Args = arguments(value)?;
    args.run_ids.sort_unstable();
    ensure!(
        !args.run_ids.is_empty() && !args.run_ids.windows(2).any(|pair| pair[0] == pair[1]),
        errors::rejection_with_message(Category::Validation, "Select distinct Run IDs")
    );
    let mut hash = Sha256::new();
    for id in &args.run_ids {
        hash.update(id.as_bytes());
    }
    let selection = format!("{:x}", hash.finalize());
    let cursor = args.cursor.as_deref().map(Cursor::parse).transpose()?;
    if let Some(cursor) = &cursor {
        ensure!(cursor.selection == selection, invalid_cursor());
    }

    let cancel = request_cancel.child_token();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let page = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(errors::rejection_with_message(
            Category::Unavailable, "Usage scan cancelled"
        )),
        // Stateless HTTP cannot deliver a separate cancellation POST to this
        // request. Bound admission, DB work and filesystem waits together.
        _ = tokio::time::sleep(timeout) => {
            cancel.cancel();
            Err(errors::rejection_with_message(
                Category::Unavailable, "Usage scan deadline exceeded; select fewer Runs"
            ))
        },
        result = async {
            let _permit = slots.acquire().await?;
            let mut db = ScanConnection::open(&remote.pool, &cancel).await?;
            let result = async {
                let mut transaction = sqlx::Connection::begin(db.connection()).await?;
                let runs = resolve_runs(remote, &mut transaction, args.run_ids, &cancel).await?;
                let mut page = Page::new(cursor.as_ref().map_or(0, |cursor| cursor.offset));
                for run in &runs {
                    check_cancel(&cancel)?;
                    collect_run(&mut transaction, &root, run, &cancel, &mut page).await?;
                }
                transaction.commit().await?;
                Ok::<_, anyhow::Error>(page)
            }.await;
            db.clear_progress_handler().await?;
            result
        } => result
    }?;
    // Serialization of a completed page needs neither the permit nor a SQLite snapshot.
    page.finish(selection, cursor)
}

// SQLite continues an in-progress statement on its worker after a future is
// dropped. Interrupt it with the same token. If cancellation drops the scan
// before handler removal, release pool capacity and drop the SQLite worker
// instead of returning an armed connection or waiting for OS I/O.
struct ScanConnection {
    connection: Option<PoolConnection<Sqlite>>,
    handler_installed: bool,
}

impl ScanConnection {
    async fn open(pool: &SqlitePool, cancel: &CancellationToken) -> anyhow::Result<Self> {
        let mut db = Self {
            connection: Some(pool.acquire().await?),
            handler_installed: true,
        };
        let cancel = cancel.clone();
        db.connection()
            .lock_handle()
            .await?
            .set_progress_handler(1000, move || !cancel.is_cancelled());
        Ok(db)
    }

    fn connection(&mut self) -> &mut SqliteConnection {
        self.connection
            .as_deref_mut()
            .expect("scan connection lives until drop")
    }

    async fn clear_progress_handler(&mut self) -> anyhow::Result<()> {
        self.connection()
            .lock_handle()
            .await?
            .remove_progress_handler();
        self.handler_installed = false;
        Ok(())
    }
}

impl Drop for ScanConnection {
    fn drop(&mut self) {
        if self.handler_installed
            && let Some(connection) = self.connection.take()
        {
            drop(connection.detach());
        }
    }
}

async fn read_audit<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T, NativeAuditError> + Send + 'static,
) -> anyhow::Result<Result<T, NativeAuditError>> {
    let permit = AUDIT_IO.acquire().await?;
    Ok(tokio::task::spawn_blocking(move || {
        let _permit = permit;
        operation()
    })
    .await?)
}

#[derive(Serialize)]
struct Run {
    run_id: Uuid,
    session_id: Uuid,
    workspace_id: Uuid,
    project_id: Option<Uuid>,
    provider: String,
}

async fn resolve_runs(
    remote: &Remote,
    conn: &mut SqliteConnection,
    ids: Vec<Uuid>,
    cancel: &CancellationToken,
) -> anyhow::Result<Vec<Run>> {
    let mut runs = Vec::with_capacity(ids.len());
    for run_id in ids {
        check_cancel(cancel)?;
        let (session_id, workspace_id, provider): (Uuid, Uuid, String) = sqlx::query_as(
            "SELECT r.session_id,r.workspace_id,r.provider_id FROM agent_runs r
             JOIN sessions s ON s.id=r.session_id AND s.workspace_id=r.workspace_id WHERE r.id=?",
        )
        .bind(run_id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| errors::rejection(Category::NotFound))?;
        let (project_id, _) = remote.workspace_membership_on(conn, workspace_id).await?;
        let provider = if valid_id(&provider) {
            provider
        } else {
            "unknown".into()
        };
        runs.push(Run {
            run_id,
            session_id,
            workspace_id,
            project_id,
            provider,
        });
    }
    Ok(runs)
}

#[derive(sqlx::FromRow)]
struct Attempt {
    id: Uuid,
    attempt_number: i64,
    integrity_status: Option<String>,
    reserved: Option<f64>,
    started: Option<f64>,
    finished: Option<f64>,
}

const ATTEMPTS: &str = "SELECT a.id,a.attempt_number,n.integrity_status,
        (julianday(a.created_at)-2440587.5)*86400.0 AS reserved,
        (julianday(a.started_at)-2440587.5)*86400.0 AS started,
        (julianday(a.finished_at)-2440587.5)*86400.0 AS finished
     FROM agent_run_attempts a LEFT JOIN native_audit_streams n ON n.run_attempt_id=a.id
     WHERE a.agent_run_id=? AND a.attempt_number>? ORDER BY a.attempt_number LIMIT 1";

async fn collect_run(
    conn: &mut SqliteConnection,
    root: &AuditRoot,
    run: &Run,
    cancel: &CancellationToken,
    page: &mut Page,
) -> anyhow::Result<()> {
    let mut after = 0;
    loop {
        check_cancel(cancel)?;
        let Some(attempt) = sqlx::query_as::<_, Attempt>(ATTEMPTS)
            .bind(run.run_id)
            .bind(after)
            .fetch_optional(&mut *conn)
            .await?
        else {
            if after == 0 {
                page.missing(run, None, "no_attempt")?;
            }
            break;
        };
        after = attempt.attempt_number;
        collect_attempt(conn, root, run, &attempt, cancel, page).await?;
    }
    Ok(())
}

#[derive(Clone)]
pub(super) struct AuditRoot {
    path: PathBuf,
    #[cfg(test)]
    reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    #[cfg(test)]
    read_gate: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
}

impl From<PathBuf> for AuditRoot {
    fn from(path: PathBuf) -> Self {
        Self {
            path,
            #[cfg(test)]
            reads: Default::default(),
            #[cfg(test)]
            read_gate: None,
        }
    }
}

#[derive(Clone)]
struct Bundle {
    dir: PathBuf,
    manifest: NativeAuditManifest,
}

impl Bundle {
    async fn read(
        root: &AuditRoot,
        session: Uuid,
        run: Uuid,
        attempt: Uuid,
        cancel: &CancellationToken,
    ) -> anyhow::Result<Result<Self, NativeAuditError>> {
        let root = root.clone();
        let cancel = cancel.clone();
        read_audit(move || {
            check_cancel(&cancel)?;
            #[cfg(test)]
            {
                root.reads
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if let Some(gate) = &root.read_gate {
                    gate();
                }
            }
            check_cancel(&cancel)?;
            let dir = root.path.join(utils::native_audit::attempt_relative_dir(
                session, run, attempt,
            ));
            let manifest = NativeAuditReader::read_manifest(&dir, MANIFEST_BYTES)?;
            Ok(Self { dir, manifest })
        })
        .await
    }

    fn matches(&self, session: Uuid, run: Uuid, attempt: Uuid, provider: &str) -> bool {
        self.manifest.session_id == session
            && self.manifest.agent_run_id == run
            && self.manifest.run_attempt_id == attempt
            && self.manifest.provider_id == provider
    }

    async fn codex(
        &self,
        cancel: &CancellationToken,
    ) -> anyhow::Result<Result<Stream, NativeAuditError>> {
        let bundle = self.clone();
        let cancel = cancel.clone();
        read_audit(move || bundle.scan_codex(&cancel)).await
    }

    fn scan_codex(&self, cancel: &CancellationToken) -> Result<Stream, NativeAuditError> {
        let mut scan = CodexScan::default();
        scan.stream.memory_remaining = Some(TRACKING_BYTES);
        scan.stream.started_at = Some(self.manifest.created_at);
        scan.stream.closed_at = self.manifest.closed_at;
        NativeAuditReader::visit_frames(
            &self.dir,
            &self.manifest,
            FRAME_BYTES,
            || check_cancel(cancel),
            |frame, bytes| {
                scan.observe(&frame.channel, frame.timestamp, bytes);
                if scan.stream.thread_limit_reached {
                    return Err(NativeAuditError::ReadBudgetExceeded);
                }
                Ok(())
            },
        )?;
        Ok(scan.stream)
    }

    async fn claude(
        &self,
        cancel: &CancellationToken,
    ) -> anyhow::Result<Result<ClaudeScan, NativeAuditError>> {
        let bundle = self.clone();
        let cancel = cancel.clone();
        read_audit(move || bundle.scan_claude(&cancel)).await
    }

    fn scan_claude(&self, cancel: &CancellationToken) -> Result<ClaudeScan, NativeAuditError> {
        let mut scan = ClaudeScan::default();
        NativeAuditReader::visit_frames(
            &self.dir,
            &self.manifest,
            FRAME_BYTES,
            || check_cancel(cancel),
            |frame, bytes| {
                scan.observe(&frame, bytes);
                Ok(())
            },
        )?;
        Ok(scan)
    }
}

fn check_cancel(cancel: &CancellationToken) -> io::Result<()> {
    if cancel.is_cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(())
}

fn read_failure(error: NativeAuditError, fallback: &'static str) -> &'static str {
    match error {
        NativeAuditError::ReadBudgetExceeded => "audit_read_budget_exceeded",
        NativeAuditError::Io(error) if error.kind() == io::ErrorKind::NotFound => "audit_missing",
        _ => fallback,
    }
}

async fn collect_attempt(
    conn: &mut SqliteConnection,
    root: &AuditRoot,
    run: &Run,
    attempt: &Attempt,
    cancel: &CancellationToken,
    page: &mut Page,
) -> anyhow::Result<()> {
    let missing = |page: &mut Page, reason| page.missing(run, Some(attempt.id), reason);
    if !matches!(run.provider.as_str(), "codex" | "claude_code") {
        return missing(page, "unsupported_provider");
    }
    if !matches!(
        attempt.integrity_status.as_deref(),
        Some("complete" | "recovered")
    ) {
        return missing(page, "audit_missing_or_incomplete");
    }
    let bundle = match Bundle::read(root, run.session_id, run.run_id, attempt.id, cancel).await? {
        Ok(bundle) => bundle,
        Err(error) => return missing(page, read_failure(error, "audit_integrity_failed")),
    };
    if !bundle.matches(run.session_id, run.run_id, attempt.id, &run.provider)
        || i64::from(bundle.manifest.run_attempt_number) != attempt.attempt_number
    {
        return missing(page, "audit_identity_or_provider");
    }
    let Some(closed) = bundle.manifest.closed_at else {
        return missing(page, "audit_incomplete");
    };
    let range = audit_range(
        attempt.reserved,
        attempt.started,
        attempt.finished,
        bundle.manifest.created_at.timestamp_millis() as f64 / 1000.0,
        closed.timestamp_millis() as f64 / 1000.0,
    );
    let boundary = match range {
        Ok(range) => session_boundary(conn, root, run, attempt.id, range, cancel).await?,
        Err(reason) => Err(reason),
    };
    if run.provider == "claude_code" {
        let scan = match bundle.claude(cancel).await? {
            Ok(scan) => scan,
            Err(error) => {
                check_cancel(cancel)?;
                return missing(page, read_failure(error, "audit_integrity_failed"));
            }
        };
        match boundary {
            Ok(None) if attempt.attempt_number == 1 => {
                if let Some(usage) = scan.known() {
                    let parent = usage.parent.present();
                    if let Some(tokens) = parent {
                        page.parent.add(tokens)?;
                        page.stream(
                            run,
                            json!({
                                "kind":"run_usage","attempt_id":attempt.id,
                                "thread_id":null,"role":"parent","model":null,"known_tokens":tokens,
                                "source":"claude_initial_result","partial":true
                            }),
                        )?;
                    }
                    if usage.models_cover_parent() {
                        let mut complete_breakdown = true;
                        for (model, tokens) in usage.models {
                            tokio::task::consume_budget().await;
                            check_cancel(cancel)?;
                            complete_breakdown &= page.count(tokens, false, Some(&model))?;
                            page.stream(run, json!({
                                "kind":"run_model_usage","attempt_id":attempt.id,
                                "thread_id":null,"role":"unknown","model":model,"known_tokens":tokens,
                                "source":"claude_initial_model_usage","partial":true
                            }))?;
                        }
                        if !complete_breakdown {
                            missing(page, "model_breakdown_budget_exceeded")?;
                        }
                    } else {
                        missing(page, "claude_model_usage_unverified")?;
                        if let Some(tokens) = parent {
                            page.count(tokens, false, None)?;
                        }
                    }
                    return Ok(());
                }
                return missing(page, "claude_run_usage_unverified");
            }
            Ok(_) => return missing(page, "claude_run_baseline_unverified"),
            Err(reason) => return missing(page, reason),
        }
    }

    let mut stream = match bundle.codex(cancel).await? {
        Ok(stream) => stream,
        Err(error) => {
            check_cancel(cancel)?;
            return missing(page, read_failure(error, "audit_integrity_failed"));
        }
    };
    let (exclusion, prior) = match boundary {
        Ok(Some(prior)) => match prior.codex(cancel).await? {
            Ok(prior) => (None, Some(prior)),
            Err(error) => {
                check_cancel(cancel)?;
                (Some(read_failure(error, "prior_audit_integrity")), None)
            }
        },
        Ok(None) => (None, None),
        Err(reason) => (Some(reason), None),
    };
    if stream.malformed_observation {
        missing(page, "malformed_usage_or_child_observation")?;
    }
    let mut observed = false;
    let mut complete_breakdown = true;
    for (id, thread) in &mut stream.threads {
        tokio::task::consume_budget().await;
        check_cancel(cancel)?;
        if thread.observations == 0 {
            continue;
        }
        observed = true;
        let baseline = apply_boundary(thread, prior.as_ref().and_then(|p| p.threads.get(id)));
        let available = attributable(thread, baseline, exclusion, prior.is_some());
        let reason = exclusion.or_else(|| {
            (!available).then_some(if baseline == "prior_verified" {
                "insufficient_observations"
            } else {
                baseline
            })
        });
        let model = if thread.baseline_model_observed && !stream.turn_override_seen {
            only(&thread.models)
        } else {
            None
        };
        let parent = stream.root.as_deref() == Some(id);
        let tokens = available.then(|| KnownTokens::from(thread.known));
        if let Some(tokens) = tokens {
            complete_breakdown &= page.count(tokens, parent, model)?;
        }
        page.stream(
            run,
            json!({
                "kind":"thread","attempt_id":attempt.id,"thread_id":id,
                "role":if parent {"parent"} else {thread.role.unwrap_or("unknown")},
                "model":model,"known_tokens":tokens,"observations":thread.observations,
                "baseline_excluded":!thread.fresh && baseline!="prior_verified_increment",
                "baseline_reason":baseline,"exclusion_reason":reason,
                "audit_started_at":stream.started_at,"audit_closed_at":stream.closed_at,
                "turn_override_seen":stream.turn_override_seen,"partial":true,
                "out_of_order_or_invalid":thread.invalid,
                "overlapping_stream_excluded":exclusion==Some("overlapping_attempt")
            }),
        )?;
    }
    if !observed {
        missing(page, exclusion.unwrap_or("missing_observation"))?;
    }
    if !complete_breakdown {
        missing(page, "model_breakdown_budget_exceeded")?;
    }
    Ok(())
}

// Read history incrementally and keep only the immediate predecessor's manifest.
// SQL reservation times widen the validated audit interval.
async fn session_boundary(
    conn: &mut SqliteConnection,
    root: &AuditRoot,
    run: &Run,
    attempt: Uuid,
    target: (f64, f64),
    cancel: &CancellationToken,
) -> anyhow::Result<Result<Option<Bundle>, &'static str>> {
    let mut rows = sqlx::query(
        "SELECT r.id AS run_id,a.id AS attempt_id,n.integrity_status,
            (julianday(a.created_at)-2440587.5)*86400.0 AS reserved,
            (julianday(a.started_at)-2440587.5)*86400.0 AS started,
            (julianday(a.finished_at)-2440587.5)*86400.0 AS finished
         FROM agent_runs r JOIN agent_run_attempts a ON a.agent_run_id=r.id
         LEFT JOIN native_audit_streams n ON n.run_attempt_id=a.id
         WHERE r.session_id=? ORDER BY julianday(a.created_at),a.rowid",
    )
    .bind(run.session_id)
    .fetch(conn);
    let mut predecessor: Option<(f64, Bundle)> = None;
    while let Some(row) = rows.try_next().await? {
        check_cancel(cancel)?;
        let other: Uuid = row.try_get("attempt_id")?;
        if other == attempt {
            continue;
        }
        let other_run = row.try_get("run_id")?;
        let Some(reserved): Option<f64> = row.try_get("reserved")? else {
            return Ok(Err("invalid_sql_time"));
        };
        let later = reserved > target.1 + 0.01;
        let bundle = match Bundle::read(root, run.session_id, other_run, other, cancel).await? {
            Ok(bundle) => bundle,
            Err(NativeAuditError::Io(error))
                if later && error.kind() == io::ErrorKind::NotFound =>
            {
                continue;
            }
            Err(NativeAuditError::ReadBudgetExceeded) if later => continue,
            Err(error) => return Ok(Err(read_failure(error, "other_manifest_invalid"))),
        };
        if !bundle.matches(run.session_id, other_run, other, &run.provider) {
            return Ok(Err("other_manifest_identity"));
        }
        let start = bundle.manifest.created_at.timestamp_millis() as f64 / 1000.0;
        if reserved > start + 2.0 {
            return Ok(Err("sql_manifest_time_conflict"));
        }
        let status: Option<String> = row.try_get("integrity_status")?;
        if !matches!(status.as_deref(), Some("complete" | "recovered")) {
            if later && start > target.1 {
                continue;
            }
            return Ok(Err("other_audit_incomplete"));
        }
        if !matches!(
            bundle.manifest.integrity_status,
            NativeAuditIntegrityStatus::Complete | NativeAuditIntegrityStatus::Recovered
        ) {
            return Ok(Err("other_manifest_integrity"));
        }
        let Some(closed) = bundle.manifest.closed_at else {
            return Ok(Err("other_audit_incomplete"));
        };
        let range = audit_range(
            Some(reserved),
            row.try_get("started")?,
            row.try_get("finished")?,
            start,
            closed.timestamp_millis() as f64 / 1000.0,
        );
        let range = match range {
            Ok(range) => range,
            Err(reason) => return Ok(Err(reason)),
        };
        if ranges_overlap(range, target) {
            return Ok(Err("overlapping_attempt"));
        }
        if range.1 < target.0 && predecessor.as_ref().is_none_or(|(end, _)| range.1 > *end) {
            predecessor = Some((range.1, bundle));
        }
    }
    Ok(Ok(predecessor.map(|(_, bundle)| bundle)))
}

#[cfg(test)]
mod tests;
