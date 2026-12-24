use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use db::models::{
    repository_state::RepositoryMemoryStore,
    workspace::Workspace,
    workspace_assignment::{Assignment, Collection, Intent},
    workspace_repo::{RepoWithTargetBranch, WorkspaceRepo},
};
use git::{
    GitCli, bundle,
    workspace_snapshot::{self as snapshot, Layout},
};
use serde_json::{from_value, json};
use sqlx::SqlitePool;
use utils::repository_memory::{ChangeManifest, SourceWarning};
use uuid::Uuid;

use super::{
    schedule::lane,
    store_path, target,
    transport::{Target, call},
};
use crate::services::workspace_lifecycle;

pub type Heads = BTreeMap<Uuid, String>;

pub(super) async fn layout(pool: &SqlitePool, assignment: &Assignment) -> Result<Layout> {
    Ok(Layout {
        root: Default::default(),
        store: store_path(assignment),
        repos: WorkspaceRepo::find_repos_for_workspace(pool, assignment.workspace_id)
            .await?
            .into_iter()
            .map(|r| r.worktree_name().to_owned())
            .collect(),
    })
}

/// The only automatic retry is a complete rebuild of both snapshot stores.
/// Transport failures leave the published ref untouched and are caller-visible.
pub(super) async fn sync_locked(
    pool: &SqlitePool,
    authority: &Assignment,
    t: Target,
) -> Result<(Option<String>, bool)> {
    let mut layout = layout(pool, authority).await?;
    if t.generation != authority.generation {
        layout.store = store_path(&Assignment {
            generation: t.generation,
            ..authority.clone()
        });
    }
    for rebuild in [false, true] {
        let base = if rebuild {
            None
        } else {
            match snapshot::published(&layout.store) {
                Ok(None)
                    if authority.last_synced_at.is_some()
                        && t.generation == authority.generation =>
                {
                    continue;
                }
                Ok(tip) => tip,
                Err(e) if snapshot::rebuild_needed(&e) => {
                    tracing::warn!(%e,"Rebuilding missing or corrupt public snapshot");
                    continue;
                }
                Err(e) => return Err(e),
            }
        };
        let incoming = tempfile::NamedTempFile::new()?.into_temp_path();
        let result = call(
            pool,
            &t,
            "snapshot",
            json!((base, rebuild)),
            None,
            Some(&incoming),
        )
        .await?;
        let _guard = workspace_lifecycle::lock(t.workspace_id).await;
        if authority.revoked {
            ensure!(
                Assignment::find(pool, t.workspace_id).await?.as_ref() == Some(authority),
                "Rescue superseded"
            );
        } else {
            authority.check(pool).await?;
        }
        if let Some(reason) = result["snapshot_error"].as_str() {
            if !rebuild && result["rebuild"] == true {
                continue;
            }
            anyhow::bail!("{reason}");
        }
        let warnings: Vec<String> = from_value(result["warnings"].clone()).unwrap_or_default();
        let warning = (!warnings.is_empty())
            .then(|| format!("一部ファイルの同期に失敗しました\n{}", warnings.join("\n")));
        let candidate = layout.clone();
        let published = tokio::task::spawn_blocking(move || {
            let tip = result["tip"].as_str().context("Missing snapshot tip")?;
            let file = (result["sent"] == true).then_some(incoming.as_ref());
            snapshot::publish(&candidate, tip, file, rebuild)
        })
        .await?;
        match published {
            Ok(pair) => {
                if authority.generation == t.generation && !authority.revoked {
                    authority.synced(pool).await?;
                }
                return Ok((warning, pair));
            }
            Err(e) if !rebuild && snapshot::rebuild_needed(&e) => {
                tracing::warn!(%e,"Rebuilding Workspace snapshot")
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

pub async fn progress(pool: &SqlitePool, a: &Assignment) -> Result<bool> {
    let lane = lane(a.workspace_id);
    let _guard = lane.lock.lock().await;
    a.check(pool).await?;
    ensure!(a.pending.is_none(), "Workspace operation incomplete");
    lane.mark("syncing");
    let result = sync_locked(pool, a, target(a)).await;
    *lane.warning.lock().unwrap() = sync_warning(&result);
    lane.mark(if result.is_ok() { "synced" } else { "failed" });
    result.map(|pair| pair.1)
}

pub(super) fn sync_warning(result: &Result<(Option<String>, bool)>) -> Option<String> {
    match result {
        Ok((w, _)) => w.clone(),
        Err(e) => Some(format!("{e:#}")),
    }
}

pub async fn collect_run(
    pool: &SqlitePool,
    workspace: Uuid,
    run: Uuid,
    attempt: Uuid,
    retry: bool,
    warnings: &mut Vec<(Uuid, SourceWarning)>,
) -> Result<()> {
    let lane = lane(workspace);
    let _guard = lane.lock.lock().await;
    let a = Assignment::find(pool, workspace)
        .await?
        .context("No Worker assignment")?;
    a.check_attempt(&mut *pool.acquire().await?, run, attempt, true)
        .await?;
    let t = Target {
        run_id: Some(run),
        attempt_id: Some(attempt),
        ..target(&a)
    };
    let result = call(pool, &t, "finalize", json!((attempt, !retry)), None, None).await;
    if !retry {
        lane.mark("syncing");
        let sync = sync_locked(pool, &a, t).await;
        let warning = sync_warning(&sync);
        *lane.warning.lock().unwrap() = warning.clone();
        lane.mark(if sync.is_ok() { "synced" } else { "failed" });
        if let Err(error) = sqlx::query(
            "UPDATE agent_run_attempts SET sync_error=? WHERE id=? AND remote_terminal IS NOT NULL",
        )
        .bind(warning)
        .bind(attempt)
        .execute(pool)
        .await
        {
            tracing::warn!(%error,"Cannot save sync diagnostic");
        }
    }
    let result = result?;
    if let Some(items) = result["warnings"].as_array() {
        warnings.extend(
            items
                .iter()
                .filter_map(|item| from_value::<(Uuid, SourceWarning)>(item.clone()).ok()),
        );
    }
    if let Some(error) = result["collection_error"].as_str() {
        anyhow::bail!("{error}")
    }
    warnings.extend(collect(pool, &a, t, attempt, result).await?);
    Ok(())
}

pub(super) async fn collect(
    pool: &SqlitePool,
    a: &Assignment,
    t: Target,
    request: Uuid,
    result: serde_json::Value,
) -> Result<Vec<(Uuid, SourceWarning)>> {
    let ws = Workspace::find_by_id(pool, a.workspace_id)
        .await?
        .context("Missing Workspace")?;
    if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM workspace_collections WHERE workspace_id=? AND generation=? AND request_id=?)")
        .bind(ws.id).bind(a.generation).bind(request).fetch_one(pool).await?{return Ok(vec![])}
    let repos = WorkspaceRepo::find_repos_with_target_branch_for_workspace(pool, ws.id).await?;

    let heads: Heads = from_value(result["heads"].clone())?;
    if t.run_id.is_none() {
        ensure!(
            result["manifests"] == json!([]),
            "Unexpected Manifest on move"
        );
    }
    ensure!(
        heads.len() == repos.len() && !heads.is_empty(),
        "Missing Repository HEADs"
    );
    for entry in &repos {
        let repo = entry.repo.clone();
        ensure!(
            ws.branch != entry.target_branch.trim_start_matches("refs/heads/"),
            "Workspace branch collision"
        );
        let sha = heads.get(&repo.id).context("Missing HEAD")?.clone();
        let reference = format!("refs/heads/{}", ws.branch);
        let path = repo.path.clone();
        let wanted = sha.clone();
        let have =
            tokio::task::spawn_blocking(move || bundle::offer(&path, &[&reference], &wanted))
                .await??;
        let incoming = tempfile::NamedTempFile::new()?.into_temp_path();
        let missing = !have.contains(&sha);
        if missing {
            call(
                pool,
                &t,
                "development",
                json!((repo.id, &sha, have)),
                None,
                Some(&incoming),
            )
            .await?;
        }
        let guard = workspace_lifecycle::lock(ws.id).await;
        a.check(pool).await?;
        if let Some(run) = t.run_id {
            a.check_attempt(&mut *pool.acquire().await?, run, request, true)
                .await?;
        }
        let branch = ws.branch.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            if missing {
                bundle::import(&repo.path, &sha, &incoming)?;
            }
            bundle::accept_head(&repo.path, &branch, &sha)
        })
        .await??;
    }
    let _guard = workspace_lifecycle::lock(ws.id).await;
    let branch = ws.branch;
    let (repos, heads) = tokio::task::spawn_blocking(move || -> Result<_> {
        verify_heads(&repos, &branch, &heads)?;
        Ok((repos, heads))
    })
    .await??;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if let Some(run) = t.run_id {
        a.check_attempt(&mut tx, run, request, true).await?;
    } else {
        ensure!(
            matches!(a.pending,Some(Intent::Move{request:id,..}) if id==request),
            "Unexpected move request"
        );
    }
    a.record(&mut tx, request, &heads).await?;
    tx.commit().await?;
    drop(_guard);

    // Only the first successful receipt may publish its accompanying manifests.
    // Each immutable event and its search index have their own transaction.
    let mut warnings = vec![];
    if let Some(run) = t.run_id {
        let Some(items) = result["manifests"].as_array() else {
            return Ok(repos
                .iter()
                .map(|r| {
                    (
                        r.repo.id,
                        SourceWarning::Manifest("Manifest 一覧が不正です".into()),
                    )
                })
                .collect());
        };
        for item in items {
            let id = from_value::<Uuid>(item["repository_id"].clone()).unwrap_or_default();
            let event = from_value::<ChangeManifest>(item.clone());
            let Some(entry) = repos.iter().find(|r| r.repo.id == id) else {
                warnings.push((
                    id,
                    SourceWarning::Manifest("Repository が割当と一致しません".into()),
                ));
                continue;
            };
            let Ok(event) = event else {
                warnings.push((
                    id,
                    SourceWarning::Manifest("Manifest の形式が不正です".into()),
                ));
                continue;
            };
            if event.workspace_id != ws.id
                || event.event_id != run
                || heads.get(&id) != Some(&event.source_commit)
                || event.target_branch.as_deref() != Some(&entry.target_branch)
                || event.validate().is_err()
            {
                warnings.push((
                    id,
                    SourceWarning::Manifest(
                        "回収した成果との照合または内容の検証に失敗しました".into(),
                    ),
                ));
                continue;
            }
            let saved = async {
                let store = RepositoryMemoryStore::for_repository(pool, &entry.repo.name, id)?;
                store.publish_event(&event).await
            }
            .await;
            if let Err(error) = saved {
                tracing::warn!(%error,%run,%id,"Cannot store Worker Change Manifest");
                warnings.push((
                    id,
                    SourceWarning::Manifest("DB への保存に失敗しました".into()),
                ));
            }
        }
    }
    Ok(warnings)
}
fn verify_heads(repos: &[RepoWithTargetBranch], branch: &str, heads: &Heads) -> Result<()> {
    ensure!(
        repos.len() == heads.len() && !repos.is_empty(),
        "Repository membership changed"
    );
    for entry in repos {
        let sha = heads.get(&entry.repo.id).context("Missing collected SHA")?;
        let actual = GitCli::new().git(
            &entry.repo.path,
            [
                "show-ref",
                "--verify",
                "--hash",
                &format!("refs/heads/{branch}"),
            ],
        )?;
        ensure!(
            actual.trim() == sha && bundle::healthy(&entry.repo.path, sha),
            "Collected commit unavailable or changed"
        );
    }
    Ok(())
}

/// This check works after Main restart with Worker offline, including after
/// archive. Never fall back to HEAD if a remote receipt is unavailable.
pub async fn verified_collection(pool: &SqlitePool, assignment: &Assignment) -> Result<Collection> {
    let _guard = workspace_lifecycle::lock(assignment.workspace_id).await;
    let receipt = assignment.current_collection(pool).await?;
    let ws = Workspace::find_by_id(pool, assignment.workspace_id)
        .await?
        .context("Workspace missing")?;
    let repos = WorkspaceRepo::find_repos_with_target_branch_for_workspace(pool, ws.id).await?;
    tokio::task::spawn_blocking(move || {
        verify_heads(&repos, &ws.branch, &receipt.heads)?;
        Ok(receipt)
    })
    .await?
}
