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
use utils::repository_memory::ChangeManifest;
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
    let result = call(pool, &t, "finalize", json!((attempt, true)), None, None).await;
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
    collect(pool, &a, t, attempt, result?).await
}

pub(super) async fn collect(
    pool: &SqlitePool,
    a: &Assignment,
    t: Target,
    request: Uuid,
    result: serde_json::Value,
) -> Result<()> {
    let success = t.run_id.is_some();
    let ws = Workspace::find_by_id(pool, a.workspace_id)
        .await?
        .context("Missing Workspace")?;
    if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM workspace_collections WHERE workspace_id=? AND generation=? AND request_id=?)")
        .bind(ws.id).bind(a.generation).bind(request).fetch_one(pool).await?{return Ok(())}
    let repos = WorkspaceRepo::find_repos_with_target_branch_for_workspace(pool, ws.id).await?;

    let heads: Heads = from_value(result["heads"].clone())?;
    let manifests: Vec<ChangeManifest> = from_value(result["manifests"].clone())?;
    ensure!(
        heads.len() == repos.len() && !heads.is_empty(),
        "Missing Repository HEADs"
    );
    let mut events = Vec::new();
    for event in manifests {
        let entry = repos
            .iter()
            .find(|r| r.repo.id == event.repository_id)
            .context("Unassigned Repository")?;
        ensure!(
            success
                && event.workspace_id == ws.id
                && t.run_id == Some(event.event_id)
                && heads.get(&event.repository_id) == Some(&event.source_commit)
                && event.target_branch.as_deref() == Some(&entry.target_branch),
            "Wrong Manifest identity"
        );
        event.validate()?;
        events.push((
            RepositoryMemoryStore::for_repository(pool, &entry.repo.name, entry.repo.id)?,
            event,
        ));
    }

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
    let heads = tokio::task::spawn_blocking(move || -> Result<_> {
        verify_heads(&repos, &branch, &heads)?;
        Ok(heads)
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
    for (store, event) in events {
        store.publish_event_on(&mut tx, &event).await?;
    }
    a.record(&mut tx, request, &heads).await?;
    tx.commit().await?;
    Ok(())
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
