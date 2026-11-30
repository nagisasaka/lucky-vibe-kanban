//! Changes have a fixed comparison point and a distinct attribution. A
//! Manifest's base is used for the Manifest's provisional unit only.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
};

use git::change_history::HistoryRepo;
use serde::Deserialize;
use sqlx::{FromRow, SqlitePool, types::Json};
use uuid::Uuid;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Comparison {
    pub repository: Uuid,
    pub base: String,
    pub source: String,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Unit {
    pub issue: Uuid,
    pub comparison: Comparison,
    pub publication: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Inputs {
    pub repositories: BTreeMap<Uuid, PathBuf>,
    pub units: BTreeSet<Unit>,
    pub unavailable: BTreeSet<Uuid>,
    pub unavailable_units: u32,
}

#[derive(Deserialize, FromRow)]
struct Formal {
    repository_id: Uuid,
    repository_path: String,
    target: String,
    target_before: String,
    result: String,
    source: String,
    issue: String,
    workspace: String,
}

#[derive(Deserialize, FromRow)]
struct Workspace {
    issue: Uuid,
    workspace: Uuid,
    repository_id: Uuid,
    repository_path: String,
    target: String,
    branch: String,
    worktree_root: Option<String>,
    worktree_name: String,
}

#[derive(Deserialize, FromRow)]
struct ManualPublication {
    repository_id: Uuid,
    repository_path: String,
    issue: Uuid,
    workspace: Uuid,
    target: String,
    result: String,
    branch: String,
    recorded_at: String,
}

#[derive(Deserialize, FromRow)]
struct Manifest {
    repository_id: Uuid,
    repository_path: String,
    issue: Uuid,
    workspace: Uuid,
    base: String,
    source: String,
    #[sqlx(json)]
    changed_paths: Vec<String>,
    recorded_at: String,
}

#[derive(Deserialize)]
pub(super) struct Records {
    formal: Vec<Formal>,
    workspaces: Vec<Workspace>,
    manifests: Vec<Manifest>,
    manual: Vec<ManualPublication>,
}

pub(super) async fn read(pool: &SqlitePool, project: Uuid) -> sqlx::Result<Records> {
    let mut db = pool.begin().await?;
    if let Some(Json(imported)) = sqlx::query_scalar::<_, Json<Records>>(
        "SELECT evidence FROM kanban_code_history_imports WHERE project_id=?",
    )
    .bind(project)
    .fetch_optional(&mut *db)
    .await?
    {
        db.commit().await?;
        return Ok(imported);
    }
    let formal = sqlx::query_as(
        "SELECT i.repository_id, r.path AS repository_path, i.target_ref AS target,
                coalesce(json_extract(i.payload,'$.base_commit'),
                         json_extract(i.payload,'$.observed_target')) AS target_before,
                json_extract(i.payload,'$.result_commit') AS result,
                json_extract(s.value,'$.commit') AS source,
                json_extract(s.value,'$.selection.card_id') AS issue,
                json_extract(s.value,'$.selection.workspace_id') AS workspace
         FROM integration_runs i JOIN repos r ON r.id=i.repository_id,
              json_each(i.payload,'$.sources') s
         WHERE i.project_id=? AND i.status IN ('post_processing','succeeded')
           AND json_extract(i.payload,'$.published')=1
           AND json_type(i.payload,'$.result_commit')='text'
           AND json_type(s.value,'$.commit')='text'
           AND json_type(s.value,'$.selection.card_id')='text'
           AND json_type(s.value,'$.selection.workspace_id')='text'",
    )
    .bind(project)
    .fetch_all(&mut *db)
    .await?;
    let workspaces = sqlx::query_as(
        "SELECT l.issue_id AS issue, w.id AS workspace,
                wr.repo_id AS repository_id, r.path AS repository_path,
                wr.target_branch AS target, w.branch, w.container_ref AS worktree_root,
                coalesce(wr.worktree_name,r.name) AS worktree_name
         FROM local_workspace_links l JOIN workspaces w ON w.id=l.workspace_id
         JOIN workspace_repos wr ON wr.workspace_id=w.id
         JOIN repos r ON r.id=wr.repo_id
         WHERE l.project_id=?",
    )
    .bind(project)
    .fetch_all(&mut *db)
    .await?;
    let manifests = sqlx::query_as(
        "WITH ranked AS (
           SELECT m.repository_id, r.path AS repository_path, m.workspace_id AS workspace,
                  i.id AS issue,
                  json_extract(m.payload,'$.base_commit') AS base,
                  json_extract(m.payload,'$.source_commit') AS source,
                  json_extract(m.payload,'$.changed_paths') AS changed_paths,
                  json_extract(m.payload,'$.created_at') AS recorded_at,
                  row_number() OVER (
                    PARTITION BY m.repository_id,m.workspace_id,i.id
                    ORDER BY json_extract(m.payload,'$.created_at') DESC,m.id DESC
                  ) AS priority
           FROM repository_change_manifests m JOIN repos r ON r.id=m.repository_id
           JOIN local_issues i ON i.project_id=? AND
                lower(hex(i.id))=lower(replace(json_extract(m.payload,'$.task_id'),'-',''))
           WHERE json_type(m.payload,'$.changed_paths')='array'
             AND json_type(m.payload,'$.base_commit')='text'
             AND json_type(m.payload,'$.source_commit')='text'
             AND json_type(m.payload,'$.created_at')='text'
         )
         SELECT repository_id,repository_path,workspace,issue,base,source,changed_paths,recorded_at
         FROM ranked WHERE priority=1",
    )
    .bind(project)
    .fetch_all(&mut *db)
    .await?;
    let manual = sqlx::query_as(
        "WITH published AS (
            SELECT repo_id,workspace_id,target_branch_name AS target,merge_commit AS result,
                   created_at AS recorded_at
            FROM merges WHERE merge_type='direct' AND merge_commit IS NOT NULL
            UNION ALL
            SELECT repo_id,workspace_id,target_branch_name,merge_commit_sha,
                   coalesce(merged_at,updated_at)
            FROM pull_requests WHERE pr_status='merged' AND merge_commit_sha IS NOT NULL
         )
         SELECT p.repo_id AS repository_id,r.path AS repository_path,l.issue_id AS issue,
                p.workspace_id AS workspace,p.target,p.result,w.branch,p.recorded_at
         FROM published p JOIN local_workspace_links l ON l.workspace_id=p.workspace_id
         JOIN workspaces w ON w.id=p.workspace_id JOIN repos r ON r.id=p.repo_id
         WHERE l.project_id=?",
    )
    .bind(project)
    .fetch_all(&mut *db)
    .await?;
    db.commit().await?;
    Ok(Records {
        formal,
        workspaces,
        manifests,
        manual,
    })
}

impl Inputs {
    fn unavailable(&mut self, issue: Uuid) {
        self.unavailable.insert(issue);
        self.unavailable_units += 1;
    }

    fn insert(
        &mut self,
        issue: Uuid,
        repository: Uuid,
        base: String,
        source: String,
        publication: Option<String>,
    ) {
        self.units.insert(Unit {
            issue,
            comparison: Comparison {
                repository,
                base,
                source,
            },
            publication,
        });
    }
}

pub(super) fn resolve(records: Records, eligible: &BTreeSet<Uuid>) -> Inputs {
    let mut input = Inputs::default();
    let mut repos = BTreeMap::new();
    let mut formal = BTreeMap::<_, BTreeSet<String>>::new();
    let mut manifests: BTreeMap<_, _> = records
        .manifests
        .into_iter()
        .filter(|row| eligible.contains(&row.issue))
        .map(|row| ((row.repository_id, row.workspace, row.issue), row))
        .collect();

    for row in records.formal {
        let (Ok(issue), Ok(workspace)) =
            (Uuid::parse_str(&row.issue), Uuid::parse_str(&row.workspace))
        else {
            continue;
        };
        if !eligible.contains(&issue) {
            continue;
        }
        let key = (row.repository_id, workspace, issue);
        let repo = get_repo(
            &mut repos,
            &mut input.repositories,
            row.repository_id,
            &row.repository_path,
        );
        let comparison = (|| -> anyhow::Result<_> {
            let repo = repo.ok_or_else(|| anyhow::anyhow!("Repository unavailable"))?;
            let target = repo.ref_head(&row.target)?;
            anyhow::ensure!(
                repo.ancestor(&row.result, &target)?,
                "Publication not in target"
            );
            anyhow::ensure!(
                repo.ancestor(&row.target_before, &row.result)?,
                "Recorded target not in result"
            );
            let base = repo.merge_base(&row.target_before, &row.source)?;
            Ok(base)
        })();
        match comparison {
            Ok(base) => {
                formal.entry(key).or_default().insert(row.source.clone());
                input.insert(issue, row.repository_id, base, row.source, Some(row.result));
            }
            Err(_) => input.unavailable(issue),
        }
    }

    for row in records
        .manual
        .into_iter()
        .filter(|r| eligible.contains(&r.issue))
    {
        let key = (row.repository_id, row.workspace, row.issue);
        if input.units.iter().any(|unit| {
            unit.issue == row.issue
                && unit.comparison.repository == row.repository_id
                && unit.publication.as_ref() == Some(&row.result)
        }) {
            continue;
        }
        let repo = get_repo(
            &mut repos,
            &mut input.repositories,
            row.repository_id,
            &row.repository_path,
        );
        let resolved = (|| -> anyhow::Result<_> {
            let repo = repo.ok_or_else(|| anyhow::anyhow!("Repository unavailable"))?;
            let target = repo.ref_head(&row.target)?;
            anyhow::ensure!(
                repo.ancestor(&row.result, &target)?,
                "Publication not in target"
            );
            let parents = repo.parents(&row.result)?;
            let (before, source) = match parents.as_slice() {
                [before, source] => (before, source.clone()),
                [before] => {
                    let known = manifests
                        .get(&key)
                        .filter(|m| {
                            // Do not backfill a frozen source from a later Manifest.
                            stamped_before(&m.recorded_at, &row.recorded_at)
                        })
                        .map(|m| m.source.clone());
                    let branch = repo.ref_head(&row.branch).ok();
                    let source = known
                        .into_iter()
                        .chain(branch)
                        .find(|source| {
                            source != &row.result
                                && repo.same_tree(source, &row.result).unwrap_or(false)
                        })
                        .ok_or_else(|| {
                            anyhow::anyhow!("No verified source for single-parent publication")
                        })?;
                    (before, source)
                }
                _ => {
                    anyhow::bail!("Publication's Git parents do not identify an unambiguous source")
                }
            };
            let base = repo.merge_base(before, &source)?;
            Ok((base, source))
        })();
        match resolved {
            Ok((base, source)) => {
                formal.entry(key).or_default().insert(source.clone());
                input.insert(row.issue, row.repository_id, base, source, Some(row.result));
            }
            Err(_) => input.unavailable(row.issue),
        }
    }

    for row in records
        .workspaces
        .into_iter()
        .filter(|r| eligible.contains(&r.issue))
    {
        let key = (row.repository_id, row.workspace, row.issue);
        let manifest = manifests.remove(&key);
        let repo = get_repo(
            &mut repos,
            &mut input.repositories,
            row.repository_id,
            &row.repository_path,
        );
        let Some(repo) = repo else {
            input.unavailable(row.issue);
            continue;
        };
        let source = row
            .worktree_root
            .as_deref()
            .filter(|_| {
                matches!(
                    Path::new(&row.worktree_name)
                        .components()
                        .collect::<Vec<_>>()
                        .as_slice(),
                    [Component::Normal(_)]
                )
            })
            .and_then(|root| {
                repo.workspace_head(&Path::new(root).join(&row.worktree_name))
                    .ok()
            })
            .or_else(|| repo.ref_head(&row.branch).ok());
        match source {
            Some(source)
                if formal
                    .get(&key)
                    .is_some_and(|heads| heads.contains(&source)) => {}
            Some(source) => {
                let base = repo
                    .ref_head(&row.target)
                    .and_then(|target| repo.merge_base(&target, &source))
                    .and_then(|base| after_adopted(repo, base, &source, formal.get(&key)));
                match base {
                    Ok(base) if base != source => {
                        input.insert(row.issue, row.repository_id, base, source, None);
                    }
                    _ if manifest
                        .as_ref()
                        .is_some_and(|entry| entry.source == source) =>
                    {
                        // A manual integration can make the live tip an
                        // ancestor of target. Preserve an independently saved
                        // comparison when its exact source is known.
                        insert_manifest(
                            &mut input,
                            repo,
                            manifest.as_ref().unwrap(),
                            formal.get(&key),
                        );
                    }
                    Ok(base)
                        if repo
                            .ref_head(&row.target)
                            .is_ok_and(|target| target == source)
                            && formal.get(&key).is_none() =>
                    {
                        input.insert(row.issue, row.repository_id, base, source, None);
                    }
                    _ => input.unavailable(row.issue),
                }
            }
            None => {
                if let Some(manifest) = manifest {
                    insert_manifest(&mut input, repo, &manifest, formal.get(&key));
                } else if !formal.contains_key(&key) {
                    input.unavailable(row.issue);
                }
            }
        }
    }

    for (key, manifest) in manifests {
        let repo = get_repo(
            &mut repos,
            &mut input.repositories,
            manifest.repository_id,
            &manifest.repository_path,
        );
        if let Some(repo) = repo {
            insert_manifest(&mut input, repo, &manifest, formal.get(&key));
        } else {
            input.unavailable(manifest.issue);
        }
    }
    input
}

fn stamped_before(earlier: &str, later: &str) -> bool {
    fn timestamp(value: &str) -> Option<chrono::DateTime<chrono::Utc>> {
        value.parse().ok().or_else(|| {
            chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f")
                .ok()
                .map(|value| value.and_utc())
        })
    }
    timestamp(earlier)
        .zip(timestamp(later))
        .is_some_and(|(a, b)| a <= b)
}

fn insert_manifest(
    input: &mut Inputs,
    repo: &HistoryRepo,
    row: &Manifest,
    published: Option<&BTreeSet<String>>,
) {
    if published.is_some_and(|heads| {
        heads
            .iter()
            .any(|head| repo.ancestor(&row.source, head).unwrap_or(false))
    }) {
        return;
    }
    // The complete, latest working tip remains authoritative; the Manifest
    // identifies the fixed fallback and candidates, not a patch.
    if row.changed_paths.is_empty() && row.base != row.source {
        input.unavailable(row.issue);
    } else if repo.ancestor(&row.base, &row.source).unwrap_or(false) {
        match after_adopted(repo, row.base.clone(), &row.source, published) {
            Ok(base) => input.insert(row.issue, row.repository_id, base, row.source.clone(), None),
            Err(_) => input.unavailable(row.issue),
        }
    } else {
        input.unavailable(row.issue);
    }
}

fn after_adopted(
    repo: &HistoryRepo,
    mut base: String,
    source: &str,
    published: Option<&BTreeSet<String>>,
) -> anyhow::Result<String> {
    for adopted in published.into_iter().flatten() {
        if !repo.ancestor(adopted, source)? || repo.ancestor(adopted, &base)? {
            continue;
        }
        // After a squash, an older source can still be in the work branch
        // without being an ancestor of target. Attribute only its later work.
        anyhow::ensure!(repo.ancestor(&base, adopted)?, "Competing fixed bases");
        base.clone_from(adopted);
    }
    Ok(base)
}

fn get_repo<'a>(
    open: &'a mut BTreeMap<Uuid, Option<HistoryRepo>>,
    paths: &mut BTreeMap<Uuid, PathBuf>,
    id: Uuid,
    path: &str,
) -> Option<&'a HistoryRepo> {
    paths.entry(id).or_insert_with(|| PathBuf::from(path));
    open.entry(id)
        .or_insert_with(|| HistoryRepo::open(Path::new(path)).ok())
        .as_ref()
}
