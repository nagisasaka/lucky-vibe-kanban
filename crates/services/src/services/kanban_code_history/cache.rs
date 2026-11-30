use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use git::change_history::{BlamedLines, Change, HistoryRepo, LineRange};
use sqlx::SqlitePool;
use tokio::runtime::Handle;
use uuid::Uuid;

use super::{
    CodeHistoryCoverage, correlate,
    source::{Comparison, Inputs},
};

// Increment after changing the corresponding analysis options or semantics.
const DIFF_POLICY: i64 = 1;
const BLAME_POLICY: i64 = 2;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct BlameKey {
    pub repository: Uuid,
    pub base: String,
    pub path: String,
}

#[derive(Default)]
pub(super) struct Facts {
    pub changes: BTreeMap<Comparison, Change>,
    pub blame: BTreeMap<BlameKey, Vec<BlamedLines>>,
    pub failed_blame: BTreeSet<BlameKey>,
    pub publication_blobs: BTreeMap<(Uuid, String, String), String>,
}

pub(super) struct Cache<'a> {
    pub pool: &'a SqlitePool,
    pub runtime: &'a Handle,
}

impl Cache<'_> {
    pub fn read(&self, input: &Inputs, coverage: &mut CodeHistoryCoverage) -> Result<Facts> {
        let mut facts = Facts::default();
        coverage.comparison_units = input
            .units
            .iter()
            .map(|unit| (&unit.issue, &unit.comparison))
            .collect::<BTreeSet<_>>()
            .len()
            .try_into()
            .unwrap_or(u32::MAX);
        coverage.unavailable_units = input.unavailable_units;
        let repos: BTreeMap<_, _> = input
            .repositories
            .iter()
            .filter_map(|(&id, root)| HistoryRepo::open(root).ok().map(|repo| (id, repo)))
            .collect();
        let comparisons: BTreeSet<_> = input.units.iter().map(|unit| &unit.comparison).collect();
        for comparison in comparisons {
            if let Some(change) =
                self.read_change(comparison, repos.get(&comparison.repository), coverage)?
            {
                facts.changes.insert(comparison.clone(), change);
            }
        }

        let mut ranges = BTreeMap::<BlameKey, Vec<LineRange>>::new();
        // Plan blame only after applying the exact attribution exclusions
        // used by ranking. Foreign/merge-only paths cannot produce evidence.
        let (edits, _) = correlate::attributed(
            input,
            &facts.changes,
            &mut BTreeSet::new(),
            &mut CodeHistoryCoverage::default(),
        );
        for (unit, files) in edits {
            let comparison = &unit.comparison;
            for file in files {
                if let Some(path) = &file.old_path
                    && !file.old_lines.is_empty()
                {
                    ranges
                        .entry(BlameKey {
                            repository: comparison.repository,
                            base: comparison.base.clone(),
                            path: path.clone(),
                        })
                        .or_default()
                        .extend(&file.old_lines);
                }
                if !file.new_lines.is_empty() {
                    ranges
                        .entry(BlameKey {
                            repository: comparison.repository,
                            base: comparison.source.clone(),
                            path: file.path.clone(),
                        })
                        .or_default()
                        .extend(&file.new_lines);
                }
            }
        }
        // Collect affected intervals for each fixed commit and path before
        // invoking Git. Existing cache windows are subtracted first.
        for (key, mut needed) in ranges {
            normalize(&mut needed);
            if let Some(repo) = repos.get(&key.repository) {
                let (blame, failed) = self.read_blame(&key, repo, &needed, coverage)?;
                facts.blame.insert(key.clone(), blame);
                if failed {
                    facts.failed_blame.insert(key);
                }
            } else {
                facts.failed_blame.insert(key);
            }
        }

        // A squash has no original source commits in the target history. Use
        // exact source blobs for a potential attribution, limited to files
        // that a later blame identifies at a known publication commit.
        let publications: BTreeSet<_> = input
            .units
            .iter()
            .filter_map(|unit| {
                unit.publication
                    .as_ref()
                    .map(|id| (unit.comparison.repository, id.as_str()))
            })
            .collect();
        for (key, lines) in &facts.blame {
            for line in lines {
                if !publications.contains(&(key.repository, line.commit.as_str())) {
                    continue;
                }
                let path = line.path.as_ref().unwrap_or(&key.path);
                let identity = (key.repository, line.commit.clone(), path.clone());
                if !facts.publication_blobs.contains_key(&identity)
                    && let Some(repo) = repos.get(&key.repository)
                    && let Ok(blob) = repo.file_blob(&line.commit, path)
                {
                    facts.publication_blobs.insert(identity, blob);
                }
            }
        }
        Ok(facts)
    }

    fn read_change(
        &self,
        comparison: &Comparison,
        repo: Option<&HistoryRepo>,
        coverage: &mut CodeHistoryCoverage,
    ) -> Result<Option<Change>> {
        let payload: Option<String> = self.runtime.block_on(
            sqlx::query_scalar(
                "SELECT payload FROM kanban_code_comparisons
             WHERE repository_id=? AND policy=? AND base_commit=? AND source_commit=?",
            )
            .bind(comparison.repository)
            .bind(DIFF_POLICY)
            .bind(&comparison.base)
            .bind(&comparison.source)
            .fetch_optional(self.pool),
        )?;
        if let Some(change) = payload.and_then(|value| serde_json::from_str(&value).ok()) {
            coverage.diff_hits += 1;
            return Ok(Some(change));
        }
        let Some(repo) = repo else { return Ok(None) };
        coverage.diff_reads += 1;
        let Ok(change) = repo.change(&comparison.base, &comparison.source) else {
            return Ok(None);
        };
        self.runtime.block_on(sqlx::query(
            "INSERT INTO kanban_code_comparisons(repository_id,policy,base_commit,source_commit,payload)
             VALUES(?,?,?,?,?) ON CONFLICT DO UPDATE SET payload=excluded.payload",
        )
        .bind(comparison.repository)
        .bind(DIFF_POLICY)
        .bind(&comparison.base)
        .bind(&comparison.source)
        .bind(serde_json::to_string(&change)?)
        .execute(self.pool))?;
        Ok(Some(change))
    }

    fn read_blame(
        &self,
        key: &BlameKey,
        repo: &HistoryRepo,
        requested: &[LineRange],
        coverage: &mut CodeHistoryCoverage,
    ) -> Result<(Vec<BlamedLines>, bool)> {
        let rows: Vec<(u32, u32, String)> = self.runtime.block_on(
            sqlx::query_as(
                "SELECT first_line,after_line,payload FROM kanban_code_blame
             WHERE repository_id=? AND policy=? AND base_commit=? AND path=?",
            )
            .bind(key.repository)
            .bind(BLAME_POLICY)
            .bind(&key.base)
            .bind(&key.path)
            .fetch_all(self.pool),
        )?;
        let mut cached = Vec::new();
        for (start, end, json) in rows {
            let range = LineRange { start, end };
            if requested.iter().any(|item| intersects(range, *item))
                && let Ok(lines) = serde_json::from_str::<Vec<BlamedLines>>(&json)
            {
                cached.push((range, lines));
            }
        }
        let mut windows: Vec<_> = cached.iter().map(|(range, _)| *range).collect();
        normalize(&mut windows);
        let missing: Vec<_> = requested
            .iter()
            .flat_map(|&range| subtract(range, &windows))
            .collect();
        let mut failed = false;
        if let (Some(first), Some(last)) = (missing.first(), missing.last()) {
            // Git follows the same file history on each invocation. Fetch
            // the envelope once; ranking still intersects with the actual
            // edited lines. A cached gap is verified reusable Git output.
            let envelope = LineRange {
                start: first.start,
                end: last.end,
            };
            coverage.blame_reads += 1;
            if let Ok(lines) = repo.blame(&key.base, &key.path, envelope) {
                self.runtime.block_on(async {
                    let mut tx = self.pool.begin().await?;
                    sqlx::query(
                        "DELETE FROM kanban_code_blame WHERE repository_id=? AND policy=?
                         AND base_commit=? AND path=? AND first_line>=? AND after_line<=?",
                    )
                    .bind(key.repository)
                    .bind(BLAME_POLICY)
                    .bind(&key.base)
                    .bind(&key.path)
                    .bind(envelope.start)
                    .bind(envelope.end)
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query(
                        "INSERT INTO kanban_code_blame(repository_id,policy,base_commit,path,first_line,after_line,payload)
                         VALUES(?,?,?,?,?,?,?) ON CONFLICT DO UPDATE SET payload=excluded.payload",
                    )
                    .bind(key.repository)
                    .bind(BLAME_POLICY)
                    .bind(&key.base)
                    .bind(&key.path)
                    .bind(envelope.start)
                    .bind(envelope.end)
                    .bind(serde_json::to_string(&lines)?)
                    .execute(&mut *tx)
                    .await?;
                    tx.commit().await?;
                    Ok::<_, anyhow::Error>(())
                })?;
                cached
                    .retain(|(range, _)| range.start < envelope.start || range.end > envelope.end);
                coverage.blame_hits += cached.len() as u32;
                cached.push((envelope, lines));
            } else {
                failed = true;
                coverage.blame_hits += cached.len() as u32;
            }
        } else {
            coverage.blame_hits += cached.len() as u32;
        }
        let blamed = cached.into_iter().flat_map(|(_, lines)| lines).collect();
        Ok((blamed, failed))
    }
}

pub(super) fn normalize(ranges: &mut Vec<LineRange>) {
    ranges.sort_unstable_by_key(|range| (range.start, range.end));
    let mut kept = 0;
    for i in 0..ranges.len() {
        let current = ranges[i];
        if kept > 0 && ranges[kept - 1].end >= current.start {
            let last = &mut ranges[kept - 1];
            last.end = last.end.max(current.end);
        } else {
            ranges[kept] = current;
            kept += 1;
        }
    }
    ranges.truncate(kept);
}

pub(super) fn intersection(a: LineRange, b: LineRange) -> Option<LineRange> {
    let start = a.start.max(b.start);
    let end = a.end.min(b.end);
    (start < end).then_some(LineRange { start, end })
}

fn intersects(a: LineRange, b: LineRange) -> bool {
    intersection(a, b).is_some()
}

fn subtract(range: LineRange, covered: &[LineRange]) -> Vec<LineRange> {
    let mut cursor = range.start;
    let mut remaining = Vec::new();
    for overlap in covered
        .iter()
        .filter_map(|&window| intersection(range, window))
    {
        if cursor < overlap.start {
            remaining.push(LineRange {
                start: cursor,
                end: overlap.start,
            });
        }
        cursor = overlap.end;
    }
    if cursor < range.end {
        remaining.push(LineRange {
            start: cursor,
            end: range.end,
        });
    }
    remaining
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn added_blame_ranges_reuse_covered_portions() {
        let mut cached = vec![
            LineRange { start: 3, end: 5 },
            LineRange { start: 1, end: 3 },
            LineRange { start: 7, end: 12 },
        ];
        normalize(&mut cached);
        assert_eq!(
            subtract(LineRange { start: 2, end: 16 }, &cached),
            [
                LineRange { start: 5, end: 7 },
                LineRange { start: 12, end: 16 }
            ]
        );
    }
}
