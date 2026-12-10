use std::{collections::HashMap, io};

use executors::runtime::{NativeAuditError, NativeAuditIntegrityStatus, NativeAuditReader};
use sqlx::SqliteConnection;
use tokio_util::sync::CancellationToken;

use super::{AuditRoot, Bundle, Uuid, audit_range, check_cancel, read_failure};

const MANIFEST_BYTES: usize = 1024 * 1024;

#[derive(sqlx::FromRow)]
struct AttemptRow {
    run_id: Uuid,
    id: Uuid,
    number: i64,
    provider: String,
    status: Option<String>,
    reserved: Option<f64>,
    started: Option<f64>,
    finished: Option<f64>,
}

pub(super) struct Attempt {
    pub(super) number: i64,
    pub(super) bundle: Result<Bundle, &'static str>,
    boundary: Result<Option<usize>, &'static str>,
}

#[derive(Default)]
pub(super) struct History {
    attempts: Vec<Attempt>,
    by_run: HashMap<Uuid, Vec<usize>>,
}

impl History {
    pub(super) async fn read(
        conn: &mut SqliteConnection,
        root: &AuditRoot,
        session: Uuid,
        cancel: &CancellationToken,
    ) -> anyhow::Result<Self> {
        let rows = sqlx::query_as(
            "SELECT r.id AS run_id,a.id,a.attempt_number AS number,r.provider_id AS provider,
                    n.integrity_status AS status,
                    (julianday(a.created_at)-2440587.5)*86400.0 AS reserved,
                    (julianday(a.started_at)-2440587.5)*86400.0 AS started,
                    (julianday(a.finished_at)-2440587.5)*86400.0 AS finished
             FROM agent_runs r JOIN agent_run_attempts a ON a.agent_run_id=r.id
             LEFT JOIN native_audit_streams n ON n.run_attempt_id=a.id
             WHERE r.session_id=? ORDER BY julianday(a.created_at),a.rowid",
        )
        .bind(session)
        .fetch_all(conn)
        .await?;
        let root = root.clone();
        let cancel = cancel.clone();
        Ok(
            tokio::task::spawn_blocking(move || Self::load(rows, &root, session, &cancel))
                .await??,
        )
    }

    fn load(
        rows: Vec<AttemptRow>,
        root: &AuditRoot,
        session: Uuid,
        cancel: &CancellationToken,
    ) -> io::Result<Self> {
        let mut history = Self::default();
        let mut ranges = Vec::new();
        let mut blocker: Option<(f64, &'static str)> = None;
        let mut provider = None;
        for row in rows {
            check_cancel(cancel)?;
            let index = history.attempts.len();
            history.by_run.entry(row.run_id).or_default().push(index);
            let bundle = match row.read(root, session, &mut provider) {
                Ok((bundle, range)) => {
                    ranges.push((index, range));
                    Ok(bundle)
                }
                Err(error) => {
                    if blocker.is_none_or(|(from, _)| error.blocks_from < from) {
                        blocker = Some((error.blocks_from, error.boundary_reason));
                    }
                    Err(error.reason)
                }
            };
            history.attempts.push(Attempt {
                number: row.number,
                bundle,
                boundary: Ok(None),
            });
        }

        // In start order, the maximum earlier end detects overlap and supplies
        // the predecessor. The next start detects overlap on the later side.
        ranges.sort_by(|a, b| a.1.0.total_cmp(&b.1.0));
        let mut latest_end: Option<(f64, usize)> = None;
        for (index, &(attempt, (start, end))) in ranges.iter().enumerate() {
            check_cancel(cancel)?;
            history.attempts[attempt].boundary =
                if let Some((_, reason)) = blocker.filter(|(from, _)| end >= *from) {
                    Err(reason)
                } else if latest_end.is_some_and(|(earlier_end, _)| earlier_end >= start)
                    || ranges
                        .get(index + 1)
                        .is_some_and(|(_, (next_start, _))| *next_start <= end)
                {
                    Err("overlapping_attempt")
                } else {
                    Ok(latest_end.map(|(_, prior)| prior))
                };
            if latest_end.is_none_or(|(previous, _)| end > previous) {
                latest_end = Some((end, attempt));
            }
        }
        Ok(history)
    }

    pub(super) fn for_run(
        &self,
        run: Uuid,
    ) -> impl Iterator<Item = (&Attempt, Result<Option<&Bundle>, &'static str>)> {
        self.by_run.get(&run).into_iter().flatten().map(|&index| {
            let attempt = &self.attempts[index];
            (
                attempt,
                attempt.boundary.map(|prior| {
                    prior.map(|index| {
                        self.attempts[index]
                            .bundle
                            .as_ref()
                            .expect("predecessor has a validated manifest")
                    })
                }),
            )
        })
    }
}

struct Unavailable {
    reason: &'static str,
    boundary_reason: &'static str,
    // A later, still-open or absent audit cannot affect an earlier interval.
    blocks_from: f64,
}

impl Unavailable {
    fn new(reason: &'static str, boundary_reason: &'static str) -> Self {
        Self {
            reason,
            boundary_reason,
            blocks_from: f64::NEG_INFINITY,
        }
    }

    fn later(mut self, blocks_from: f64) -> Self {
        self.blocks_from = blocks_from;
        self
    }
}

impl AttemptRow {
    fn read(
        &self,
        root: &AuditRoot,
        session: Uuid,
        provider: &mut Option<String>,
    ) -> Result<(Bundle, (f64, f64)), Unavailable> {
        let reserved = self
            .reserved
            .ok_or_else(|| Unavailable::new("invalid_sql_time", "invalid_sql_time"))?;
        let dir = root.path.join(utils::native_audit::attempt_relative_dir(
            session,
            self.run_id,
            self.id,
        ));
        #[cfg(test)]
        root.reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let complete = matches!(self.status.as_deref(), Some("complete" | "recovered"));
        let manifest = NativeAuditReader::read_manifest(&dir, MANIFEST_BYTES).map_err(|error| {
            let ignorable_if_later = matches!(&error, NativeAuditError::ReadBudgetExceeded)
                || matches!(&error, NativeAuditError::Io(error) if error.kind() == io::ErrorKind::NotFound);
            let own_reason = if complete { read_failure(&error, "audit_integrity_failed") }
                else { "audit_missing_or_incomplete" };
            let issue = Unavailable::new(own_reason, read_failure(&error, "other_manifest_invalid"));
            if ignorable_if_later { issue.later(reserved - 0.01) } else { issue }
        })?;
        if manifest.session_id != session
            || manifest.agent_run_id != self.run_id
            || manifest.run_attempt_id != self.id
            || manifest.provider_id != self.provider
            || i64::from(manifest.run_attempt_number) != self.number
            || provider
                .as_ref()
                .is_some_and(|other| *other != manifest.provider_id)
        {
            return Err(Unavailable::new(
                "audit_identity_or_provider",
                "other_manifest_identity",
            ));
        }
        provider.get_or_insert_with(|| manifest.provider_id.clone());

        let start = manifest.created_at.timestamp_millis() as f64 / 1000.0;
        if reserved > start + 2.0 {
            return Err(Unavailable::new(
                "sql_manifest_time_conflict",
                "sql_manifest_time_conflict",
            ));
        }
        if !complete {
            return Err(
                Unavailable::new("audit_missing_or_incomplete", "other_audit_incomplete")
                    .later((reserved - 0.01).min(start)),
            );
        }
        if !matches!(
            manifest.integrity_status,
            NativeAuditIntegrityStatus::Complete | NativeAuditIntegrityStatus::Recovered
        ) {
            return Err(Unavailable::new(
                "audit_integrity_failed",
                "other_manifest_integrity",
            ));
        }
        let closed = manifest
            .closed_at
            .ok_or_else(|| Unavailable::new("audit_incomplete", "other_audit_incomplete"))?;
        let range = audit_range(
            self.reserved,
            self.started,
            self.finished,
            start,
            closed.timestamp_millis() as f64 / 1000.0,
        )
        .map_err(|reason| Unavailable::new(reason, reason))?;
        Ok((Bundle { dir, manifest }, range))
    }
}
