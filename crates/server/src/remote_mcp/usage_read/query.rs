use std::{io, path::PathBuf};

use anyhow::ensure;
use executors::runtime::{
    NativeAuditError, NativeAuditFrame, NativeAuditManifest, NativeAuditReader,
};
use serde::Serialize;
use sqlx::SqliteConnection;
use tokio_util::sync::CancellationToken;
use utils::mcp_error::Category;

use super::{
    Args, CodexScan, Stream, Tokens, Uuid, apply_boundary, attributable, audit_range, json, only,
    safe_id, valid_id,
};
use crate::remote_mcp::{Remote, errors, read::arguments};

mod claude;
mod history;
mod page;

use claude::ClaudeScan;
use history::History;
use page::{PAGE_BYTES, PAGE_ENVELOPE_BYTES, RunUsage};
const FRAME_BYTES: usize = 32 * 1024 * 1024;
const TRACKING_BYTES: usize = 32 * 1024 * 1024;

pub(in crate::remote_mcp) async fn call(
    remote: &Remote,
    value: serde_json::Value,
    request_cancel: &CancellationToken,
) -> anyhow::Result<serde_json::Value> {
    scan_runs(
        remote,
        value,
        utils::assets::asset_dir_path()?.into(),
        request_cancel,
        PAGE_BYTES,
    )
    .await
}

#[cfg(test)]
pub(super) async fn call_in_root(
    remote: &Remote,
    value: serde_json::Value,
    root: impl Into<AuditRoot>,
) -> anyhow::Result<serde_json::Value> {
    scan_runs(
        remote,
        value,
        root.into(),
        &CancellationToken::new(),
        PAGE_BYTES,
    )
    .await
}

async fn scan_runs(
    remote: &Remote,
    value: serde_json::Value,
    root: AuditRoot,
    request_cancel: &CancellationToken,
    page_bytes: usize,
) -> anyhow::Result<serde_json::Value> {
    let mut args: Args = arguments(value)?;
    args.run_ids.sort_unstable();
    ensure!(
        !args.run_ids.is_empty() && !args.run_ids.windows(2).any(|pair| pair[0] == pair[1]),
        errors::rejection_with_message(Category::Validation, "Select distinct Run IDs")
    );
    let offset = args.cursor.unwrap_or(0);
    ensure!(
        offset < args.run_ids.len(),
        errors::rejection_with_message(
            Category::Validation,
            "Usage cursor is outside the Run list"
        )
    );
    let cancel = request_cancel.child_token();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let mut transaction = remote.pool.begin().await?;
    let mut runs = resolve_runs(remote, &mut transaction, args.run_ids, &cancel).await?;
    // A stable order also keeps each Session's history together in memory.
    runs.sort_unstable_by_key(|run| (run.session_id, run.run_id));
    let mut history = None;
    let mut rows = Vec::new();
    let mut bytes = PAGE_ENVELOPE_BYTES;
    for run in &runs[offset..] {
        check_cancel(&cancel)?;
        let mut usage = RunUsage::default();
        if matches!(run.provider.as_str(), "codex" | "claude_code") {
            if history.as_ref().is_none_or(|(id, _)| *id != run.session_id) {
                history = Some((
                    run.session_id,
                    History::read(&mut transaction, &root, run.session_id, &cancel).await?,
                ));
            }
            let (_, history) = history.as_ref().expect("history was just loaded");
            collect_run(history, run, &cancel, &mut usage).await?;
        } else {
            usage.missing("unsupported_provider");
        }
        let (row, size) = usage.row(run, page_bytes - PAGE_ENVELOPE_BYTES - 1)?;
        if bytes + size + 1 > page_bytes {
            ensure!(
                !rows.is_empty(),
                "Run usage row exceeds the response byte budget"
            );
            break;
        }
        bytes += size + 1;
        rows.push(row);
    }
    transaction.commit().await?;
    let end = offset + rows.len();
    let next = (end < runs.len()).then_some(end);
    Ok(json!({"runs":rows,"completeness":"partial","has_more":next.is_some(),"next_cursor":next}))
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

#[derive(Clone)]
pub(super) struct AuditRoot {
    path: PathBuf,
    #[cfg(test)]
    reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl From<PathBuf> for AuditRoot {
    fn from(path: PathBuf) -> Self {
        Self {
            path,
            #[cfg(test)]
            reads: Default::default(),
        }
    }
}

#[derive(Clone)]
struct Bundle {
    dir: PathBuf,
    manifest: NativeAuditManifest,
}

impl Bundle {
    async fn scan<T: Send + 'static>(
        &self,
        cancel: &CancellationToken,
        mut state: T,
        mut observe: impl FnMut(&mut T, NativeAuditFrame, &[u8]) -> Result<(), NativeAuditError>
        + Send
        + 'static,
    ) -> anyhow::Result<Result<T, NativeAuditError>> {
        let bundle = self.clone();
        let cancel = cancel.clone();
        Ok(tokio::task::spawn_blocking(move || {
            NativeAuditReader::visit_frames(
                &bundle.dir,
                &bundle.manifest,
                FRAME_BYTES,
                || check_cancel(&cancel),
                |frame, bytes| observe(&mut state, frame, bytes),
            )?;
            Ok(state)
        })
        .await?)
    }

    async fn codex(
        &self,
        cancel: &CancellationToken,
    ) -> anyhow::Result<Result<Stream, NativeAuditError>> {
        let mut scan = CodexScan::default();
        scan.stream.memory_remaining = Some(TRACKING_BYTES);
        Ok(self
            .scan(cancel, scan, |scan, frame, bytes| {
                scan.observe(&frame.channel, frame.timestamp, bytes);
                if scan.stream.thread_limit_reached {
                    return Err(NativeAuditError::ReadBudgetExceeded);
                }
                Ok(())
            })
            .await?
            .map(|scan| scan.stream))
    }
}

fn check_cancel(cancel: &CancellationToken) -> io::Result<()> {
    if cancel.is_cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(())
}

fn read_failure(error: &NativeAuditError, fallback: &'static str) -> &'static str {
    match error {
        NativeAuditError::ReadBudgetExceeded => "audit_read_budget_exceeded",
        NativeAuditError::Io(error) if error.kind() == io::ErrorKind::NotFound => "audit_missing",
        _ => fallback,
    }
}

async fn collect_run(
    history: &History,
    run: &Run,
    cancel: &CancellationToken,
    usage: &mut RunUsage,
) -> anyhow::Result<()> {
    let mut attempts = history.for_run(run.run_id).peekable();
    if attempts.peek().is_none() {
        usage.missing("no_attempt");
    }
    for (attempt, boundary) in attempts {
        check_cancel(cancel)?;
        let bundle = match &attempt.bundle {
            Ok(bundle) => bundle,
            Err(reason) => {
                usage.missing(reason);
                continue;
            }
        };
        let prior = match boundary {
            Ok(prior) => prior,
            Err(reason) => {
                usage.missing(reason);
                continue;
            }
        };
        if run.provider == "claude_code" {
            if attempt.number != 1 {
                usage.missing("claude_run_baseline_unverified");
                continue;
            }
            match bundle
                .scan(cancel, ClaudeScan::default(), |scan, frame, bytes| {
                    scan.observe(&frame.channel, bytes);
                    Ok(())
                })
                .await?
            {
                Ok(scan) => {
                    if let Some(tokens) = scan.known() {
                        usage.count(tokens, Some("parent"), None)?;
                        usage.missing("claude_model_usage_unverified");
                        usage.missing("claude_child_usage_unverified");
                    } else {
                        usage.missing("claude_run_usage_unverified");
                    }
                }
                Err(error) => {
                    check_cancel(cancel)?;
                    usage.missing(read_failure(&error, "audit_integrity_failed"));
                }
            }
        } else {
            collect_codex(bundle, prior, cancel, usage).await?;
        }
    }
    Ok(())
}

async fn collect_codex(
    bundle: &Bundle,
    prior: Option<&Bundle>,
    cancel: &CancellationToken,
    usage: &mut RunUsage,
) -> anyhow::Result<()> {
    let mut current = match bundle.codex(cancel).await? {
        Ok(stream) => stream,
        Err(error) => {
            check_cancel(cancel)?;
            usage.missing(read_failure(&error, "audit_integrity_failed"));
            return Ok(());
        }
    };
    let prior = if let Some(prior) = prior {
        match prior.codex(cancel).await? {
            Ok(stream) => Some(stream),
            Err(error) => {
                check_cancel(cancel)?;
                usage.missing(read_failure(&error, "prior_audit_integrity"));
                return Ok(());
            }
        }
    } else {
        None
    };
    if current.malformed_observation {
        usage.missing("malformed_usage_or_child_observation");
    }
    let mut observed = false;
    for (id, thread) in &mut current.threads {
        if thread.observations == 0 {
            continue;
        }
        observed = true;
        if thread.invalid {
            usage.missing("out_of_order_or_invalid");
        }
        let baseline = apply_boundary(
            thread,
            prior.as_ref().and_then(|stream| stream.threads.get(id)),
        );
        if !attributable(thread, baseline, None, prior.is_some()) {
            usage.missing(if baseline == "prior_verified" {
                "insufficient_observations"
            } else {
                baseline
            });
            continue;
        }
        let role = if current.root.as_deref() == Some(id) {
            Some("parent")
        } else {
            thread.role
        };
        let model = if thread.baseline_model_observed && !current.turn_override_seen {
            only(&thread.models)
        } else {
            None
        };
        if model.is_none() {
            usage.missing("model_attribution_unverified");
        }
        usage.count(thread.known.into(), role, model)?;
    }
    if !observed {
        usage.missing("missing_observation");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
