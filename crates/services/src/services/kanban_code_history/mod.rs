//! Background code-history generation using fixed Git facts from the instance
//! DB cache. Graph readers can consume the previous generation immediately.

mod cache;
mod correlate;
mod source;
#[cfg(test)]
mod tests;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, Instant},
};

use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use tokio::sync::{Mutex, Semaphore};
use ts_rs::TS;
use uuid::Uuid;

const CADENCE: Duration = Duration::from_secs(10);
const KEEP_IDLE: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum CodeHistoryState {
    Pending,
    Updating,
    Ready,
    Failed,
}

#[derive(Debug, Clone, Copy, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum CodeIssueHistoryState {
    NoChanges,
    Observed,
    Partial,
    Unavailable,
}

#[derive(Debug, Clone, Default, Serialize, TS)]
pub struct CodeHistoryCoverage {
    pub observed_issues: u32,
    pub issues_without_changes: u32,
    pub unavailable_issues: u32,
    pub partial_issues: u32,
    pub comparison_units: u32,
    pub unavailable_units: u32,
    pub incomparable_files: u32,
    pub diff_reads: u32,
    pub diff_hits: u32,
    pub blame_reads: u32,
    pub blame_hits: u32,
    pub weak_candidates: u32,
    pub accepted_edges: u32,
    pub git_fetch_ms: u32,
    pub ranking_ms: u32,
    pub elapsed_ms: u32,
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CodeHistoryEvidence {
    Blame {
        repository_id: Uuid,
        path: String,
        old_blob: String,
        source: Uuid,
        target: Uuid,
        lines: u32,
        target_lines: u32,
    },
    Overlap {
        repository_id: Uuid,
        path: String,
        old_blob: String,
        lines: u32,
        source_lines: u32,
        target_lines: u32,
    },
    Path {
        repository_id: Uuid,
        path: String,
        score: f64,
    },
}

#[derive(Debug, Clone, Serialize, TS)]
pub struct CodeHistoryEdge {
    pub source: Uuid,
    pub target: Uuid,
    pub evidence: Vec<CodeHistoryEvidence>,
}

#[derive(Debug, Clone, Serialize, TS)]
pub struct CodeHistorySnapshot {
    pub state: CodeHistoryState,
    pub revision: String,
    pub coverage: CodeHistoryCoverage,
    pub edges: Vec<CodeHistoryEdge>,
    #[ts(type = "Record<string, CodeIssueHistoryState>")]
    pub issue_states: BTreeMap<Uuid, CodeIssueHistoryState>,
}

impl Default for CodeHistorySnapshot {
    fn default() -> Self {
        Self {
            state: CodeHistoryState::Pending,
            revision: String::new(),
            coverage: CodeHistoryCoverage::default(),
            edges: Vec::new(),
            issue_states: BTreeMap::new(),
        }
    }
}

struct Project {
    eligible: BTreeSet<Uuid>,
    last_read: Instant,
    checked: Option<Instant>,
    running: bool,
    updating: bool,
    force: bool,
    inputs: Option<source::Inputs>,
    needs_refresh: bool,
    published: CodeHistorySnapshot,
}

#[derive(Clone)]
pub struct CodeHistory {
    projects: Arc<Mutex<BTreeMap<Uuid, Project>>>,
    worker: Arc<Semaphore>,
}

impl Default for CodeHistory {
    fn default() -> Self {
        Self {
            projects: Arc::default(),
            worker: Arc::new(Semaphore::new(1)),
        }
    }
}

impl CodeHistory {
    /// Schedule refresh on initial access, polling or explicit re-generation.
    /// Always apply the current eligible set before returning a cached result.
    pub async fn snapshot(
        &self,
        pool: &SqlitePool,
        project_id: Uuid,
        eligible: &[Uuid],
        force: bool,
    ) -> CodeHistorySnapshot {
        let now = Instant::now();
        let requested: BTreeSet<_> = eligible.iter().copied().collect();
        let (schedule, current) = {
            let mut projects = self.projects.lock().await;
            projects.retain(|_, entry| {
                entry.running || now.duration_since(entry.last_read) < KEEP_IDLE
            });
            let entry = projects.entry(project_id).or_insert_with(|| Project {
                eligible: requested.clone(),
                last_read: now,
                checked: None,
                running: false,
                updating: false,
                force: false,
                inputs: None,
                needs_refresh: true,
                published: CodeHistorySnapshot::default(),
            });
            entry.last_read = now;
            if entry.eligible != requested {
                entry.eligible.clone_from(&requested);
                entry.inputs = None;
                entry.needs_refresh = true;
            }
            if force && !entry.running {
                entry.force = true;
            }
            let schedule = !entry.running
                && (entry.needs_refresh
                    || entry.force
                    || entry.checked.is_none_or(|last| last.elapsed() >= CADENCE));
            if schedule {
                entry.running = true;
            }
            let mut current = entry.published.clone();
            current.edges.retain(|edge| {
                requested.contains(&edge.source) && requested.contains(&edge.target)
            });
            current.issue_states.retain(|id, _| requested.contains(id));
            for issue in &requested {
                current
                    .issue_states
                    .entry(*issue)
                    .or_insert(CodeIssueHistoryState::Unavailable);
            }
            count_states(&mut current.coverage, &current.issue_states);
            current.coverage.accepted_edges = current.edges.len().try_into().unwrap_or(u32::MAX);
            if entry.updating {
                current.state = CodeHistoryState::Updating;
            }
            (schedule, current)
        };
        if schedule {
            let service = self.clone();
            let pool = pool.clone();
            tokio::spawn(async move { service.refresh(pool, project_id).await });
        }
        current
    }

    async fn refresh(&self, pool: SqlitePool, project_id: Uuid) {
        let Ok(_permit) = self.worker.acquire().await else {
            return;
        };
        loop {
            let Some((eligible, previous)) = ({
                let mut projects = self.projects.lock().await;
                projects.get_mut(&project_id).map(|entry| {
                    entry.needs_refresh = false;
                    let force = std::mem::take(&mut entry.force);
                    let previous = if force || entry.published.state == CodeHistoryState::Failed {
                        None
                    } else {
                        entry.inputs.clone()
                    };
                    (entry.eligible.clone(), previous)
                })
            }) else {
                return;
            };

            let result = self.generate(&pool, project_id, &eligible, previous).await;
            let mut projects = self.projects.lock().await;
            let Some(entry) = projects.get_mut(&project_id) else {
                return;
            };
            entry.updating = false;
            if entry.eligible != eligible || entry.needs_refresh || entry.force {
                continue;
            }
            match result {
                Ok(Generation::Superseded) => continue,
                Ok(Generation::Updated(inputs, snapshot)) => {
                    entry.inputs = Some(inputs);
                    entry.published = *snapshot;
                }
                Ok(Generation::Unchanged) => {}
                Err(error) => {
                    tracing::warn!(%project_id, %error, "Kanban code history generation failed");
                    entry.published.state = CodeHistoryState::Failed;
                }
            }
            entry.running = false;
            entry.checked = Some(Instant::now());
            return;
        }
    }

    async fn generate(
        &self,
        pool: &SqlitePool,
        project_id: Uuid,
        eligible: &BTreeSet<Uuid>,
        previous: Option<source::Inputs>,
    ) -> anyhow::Result<Generation> {
        let started = Instant::now();
        let inputs = resolve(pool, project_id, eligible).await?;
        if previous.as_ref() == Some(&inputs) {
            tracing::debug!(%project_id, elapsed_ms = elapsed_ms(started),
                diff_reads = 0, diff_hits = 0, blame_reads = 0, blame_hits = 0,
                "Kanban code history unchanged");
            return Ok(Generation::Unchanged);
        }
        let mut projects = self.projects.lock().await;
        if let Some(entry) = projects.get_mut(&project_id) {
            entry.updating = true;
        }
        drop(projects);

        let mut snapshot = calculate(pool.clone(), eligible.clone(), inputs.clone()).await?;
        if resolve(pool, project_id, eligible).await? != inputs {
            // Workspace or publication tips changed while Git facts were read.
            return Ok(Generation::Superseded);
        }
        snapshot.coverage.elapsed_ms = elapsed_ms(started);
        tracing::debug!(%project_id, coverage = ?snapshot.coverage, "Kanban code history updated");
        Ok(Generation::Updated(inputs, Box::new(snapshot)))
    }
}

enum Generation {
    Unchanged,
    Superseded,
    Updated(source::Inputs, Box<CodeHistorySnapshot>),
}

async fn resolve(
    pool: &SqlitePool,
    project_id: Uuid,
    eligible: &BTreeSet<Uuid>,
) -> anyhow::Result<source::Inputs> {
    let raw = source::read(pool, project_id).await?;
    let eligible = eligible.clone();
    Ok(tokio::task::spawn_blocking(move || {
        let started = Instant::now();
        let (inputs, calls) =
            git::change_history::measure_calls(|| source::resolve(raw, &eligible));
        tracing::debug!(%project_id, elapsed_ms = elapsed_ms(started), ?calls,
            "Kanban Git resolution (count, microseconds)");
        inputs
    })
    .await?)
}

async fn calculate(
    pool: SqlitePool,
    eligible: BTreeSet<Uuid>,
    inputs: source::Inputs,
) -> anyhow::Result<CodeHistorySnapshot> {
    let rt = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        let started = Instant::now();
        let mut coverage = CodeHistoryCoverage::default();
        let cache = cache::Cache {
            pool: &pool,
            runtime: &rt,
        };
        let (facts, calls) =
            git::change_history::measure_calls(|| cache.read(&inputs, &mut coverage));
        tracing::debug!(?calls, "Kanban Git facts (count, microseconds)");
        let facts = facts?;
        coverage.git_fetch_ms = elapsed_ms(started);
        let rank_started = Instant::now();
        let (edges, issue_states) = correlate::rank(&eligible, &inputs, &facts, &mut coverage);
        coverage.ranking_ms = elapsed_ms(rank_started);
        coverage.accepted_edges = edges.len().try_into().unwrap_or(u32::MAX);
        count_states(&mut coverage, &issue_states);
        let revision = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(&edges, &issue_states))?)
        );
        Ok(CodeHistorySnapshot {
            state: CodeHistoryState::Ready,
            revision,
            coverage,
            edges,
            issue_states,
        })
    })
    .await?
}

fn count_states(
    coverage: &mut CodeHistoryCoverage,
    states: &BTreeMap<Uuid, CodeIssueHistoryState>,
) {
    coverage.observed_issues = 0;
    coverage.issues_without_changes = 0;
    coverage.unavailable_issues = 0;
    coverage.partial_issues = 0;
    for state in states.values() {
        match state {
            CodeIssueHistoryState::NoChanges => coverage.issues_without_changes += 1,
            CodeIssueHistoryState::Observed => coverage.observed_issues += 1,
            CodeIssueHistoryState::Partial => coverage.partial_issues += 1,
            CodeIssueHistoryState::Unavailable => coverage.unavailable_issues += 1,
        }
    }
}

fn elapsed_ms(start: Instant) -> u32 {
    start.elapsed().as_millis().min(u128::from(u32::MAX)) as u32
}
