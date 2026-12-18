//! A placement builds the destination while the current assignment stays fenced.
//! Never materialize a Main worktree for either end of a remote-to-remote move.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use db::models::{
    session::{CreateSession, Session},
    workspace::Workspace,
    workspace_assignment::{Assignment, Intent},
    workspace_repo::{RepoWithTargetBranch, WorkspaceRepo},
};
use executors::actions::script::{ScriptContext, ScriptRequest};
use git::{GitCli, GitService, bundle, workspace_snapshot as snapshot};
use serde_json::{from_value, json};
use sqlx::SqlitePool;
use uuid::Uuid;
use workspace_manager::{RepoWorkspaceInput, WorkspaceManager};
use worktree_manager::remote::{self, Placement, Repository};

use super::{
    publication::{collect, layout, sync_locked},
    schedule::lane,
    store_path, target,
    transport::{Target, call, online},
};
use crate::services::{
    container::{ContainerService, workspace_scripts},
    file::FileService,
    workspace_lifecycle,
};

async fn send_bundle(
    pool: &SqlitePool,
    t: &Target,
    path: PathBuf,
    repo: &Repository,
    refresh: bool,
) -> Result<()> {
    let have: Vec<String> = from_value(call(pool, t, "offer", json!(repo), None, None).await?)?;
    let start = repo.start.clone();
    let file = tempfile::NamedTempFile::new()?.into_temp_path();
    let (file, send) = tokio::task::spawn_blocking(move || {
        bundle::create(&path, &start, &have, &file).map(|send| (file, send))
    })
    .await??;
    if refresh {
        call(
            pool,
            t,
            "base",
            json!((repo, send)),
            send.then_some(&file),
            None,
        )
        .await?;
    } else if send {
        call(pool, t, "incoming", json!(repo.id), Some(&file), None).await?;
    }
    Ok(())
}

fn descriptor(r: &RepoWithTargetBranch, ws: &Workspace, branch: &str) -> Result<Repository> {
    let start = GitService::new().get_branch_oid(&r.repo.path, branch)?;
    Ok(Repository {
        id: r.repo.id,
        worktree_name: r.repo.worktree_name().to_owned(),
        branch: ws.branch.clone(),
        start,
    })
}

pub async fn refresh_base(pool: &SqlitePool, a: &Assignment) -> Result<()> {
    let lane = lane(a.workspace_id);
    let _guard = lane.lock.lock().await;
    let _lifecycle = workspace_lifecycle::lock(a.workspace_id).await;
    a.check_next_run(&mut *pool.acquire().await?).await?;
    let ws = Workspace::find_by_id(pool, a.workspace_id)
        .await?
        .context("Workspace missing")?;
    for entry in WorkspaceRepo::find_repos_with_target_branch_for_workspace(pool, ws.id).await? {
        let repo = descriptor(&entry, &ws, &entry.target_branch)?;
        send_bundle(pool, &target(a), entry.repo.path, &repo, true).await?;
    }
    Ok(())
}

async fn extras(
    container: &(impl ContainerService + Sync),
    ws: &Workspace,
    a: &Assignment,
    p: Placement,
) -> Result<tempfile::TempPath> {
    let staging = tempfile::tempdir()?;
    container.stage_extras(ws, staging.path()).await?;
    let repos = WorkspaceRepo::find_repos_for_workspace(&container.db().pool, ws.id).await?;
    FileService::new(container.db().pool.clone())
        .copy_for_placement(staging.path(), ws.id, Some(a))
        .await?;
    tokio::task::spawn_blocking(move || {
        let file = tempfile::NamedTempFile::new()?.into_temp_path();
        for repo in &p.repos {
            let source = repos
                .iter()
                .find(|r| r.id == repo.id)
                .context("Repository changed")?;
            bundle::exclude_checkout_files(
                &source.path,
                &repo.start,
                &staging.path().join(&repo.worktree_name),
            )?;
        }
        remote::pack(&p, staging.path(), &file)?;
        Ok(file)
    })
    .await?
}

pub async fn initial(
    container: &(impl ContainerService + Sync),
    ws: &Workspace,
    worker: Uuid,
) -> Result<String> {
    let pool = &container.db().pool;
    let lane = lane(ws.id);
    let _lane = lane.lock.lock().await;
    let mut created = vec![];
    let placement = async {
        let a = {
            let _guard = workspace_lifecycle::lock(ws.id).await;
            let entries =
                WorkspaceRepo::find_repos_with_target_branch_for_workspace(pool, ws.id).await?;
            ensure!(
                !entries.is_empty() && ws.container_ref.is_none(),
                "Expected fresh Workspace"
            );
            let a = Assignment::find(pool, ws.id)
                .await?
                .context("Initial assignment missing")?;
            ensure!(
                matches!(a.pending, Some(Intent::Place { .. })) && a.worker_id == worker,
                "Placement changed"
            );
            for entry in entries {
                let repo = descriptor(&entry, ws, &entry.target_branch)?;
                GitCli::new().git(
                    &entry.repo.path,
                    [
                        "update-ref",
                        "--no-deref",
                        &format!("refs/heads/{}", ws.branch),
                        &repo.start,
                        "",
                    ],
                )?;
                created.push((entry.repo.path.clone(), repo.start));
            }
            a
        };
        let path = place_remote(container, ws, &a, target(&a), None).await?;
        lane.mark("synced");
        Ok(path)
    }
    .await;
    if placement.is_err() {
        for (path, sha) in created {
            if let Err(error) = GitCli::new().git(
                &path,
                [
                    "update-ref",
                    "--no-deref",
                    "-d",
                    &format!("refs/heads/{}", ws.branch),
                    &sha,
                ],
            ) {
                tracing::warn!(%error,"Could not remove incomplete Workspace branch");
            }
        }
    }
    placement
}

async fn place_remote(
    container: &(impl ContainerService + Sync),
    ws: &Workspace,
    a: &Assignment,
    t: Target,
    seed: Option<(&Path, String)>,
) -> Result<String> {
    let pool = &container.db().pool;
    let entries = WorkspaceRepo::find_repos_with_target_branch_for_workspace(pool, ws.id).await?;
    let mut p = Placement {
        workspace: ws.id,
        generation: t.generation,
        project: ws.shared_project_id(pool).await?,
        repos: vec![],
    };
    let mut targets = BTreeMap::new();
    for entry in &entries {
        let repo = descriptor(entry, ws, &ws.branch)?;
        send_bundle(pool, &t, entry.repo.path.clone(), &repo, false).await?;
        targets.insert(repo.id, entry.target_branch.clone());
        p.repos.push(repo);
    }
    let archive = extras(container, ws, a, p.clone()).await?;
    let tip = if let Some((store, tip)) = seed {
        let file = tempfile::NamedTempFile::new()?.into_temp_path();
        let store = store.to_owned();
        let (file, tip) = tokio::task::spawn_blocking(move || -> Result<_> {
            bundle::create(&store, &tip, &[], &file)?;
            Ok((file, tip))
        })
        .await??;
        call(pool, &t, "incoming", json!(Uuid::nil()), Some(&file), None).await?;
        Some(tip)
    } else {
        None
    };
    let path = call(
        pool,
        &t,
        "place",
        json!((p, targets, tip)),
        Some(&archive),
        None,
    )
    .await?;
    if !matches!(a.pending, Some(Intent::Place { .. })) {
        for entry in &entries {
            let base = descriptor(entry, ws, &entry.target_branch)?;
            send_bundle(pool, &t, entry.repo.path.clone(), &base, true).await?;
        }
    }
    let (warning, _) = sync_locked(pool, a, t).await?;
    *lane(ws.id).warning.lock().unwrap() = warning;
    Ok(from_value(path)?)
}

pub async fn remove(
    pool: &SqlitePool,
    a: &Assignment,
    id: Uuid,
    probe: bool,
    scripts: Vec<ScriptRequest>,
) -> Result<bool> {
    let method = if probe { "absent" } else { "remove" };
    Ok(from_value(
        call(pool, &target(a), method, json!((id, scripts)), None, None).await?,
    )?)
}

async fn restore_local(
    container: &(impl ContainerService + Sync),
    ws: &Workspace,
    a: &Assignment,
    tip: Option<String>,
    request: Uuid,
) -> Result<PathBuf> {
    let pool = &container.db().pool;
    let mut layout = layout(pool, a).await?;
    let entries = WorkspaceRepo::find_repos_with_target_branch_for_workspace(pool, ws.id).await?;
    let inputs: Vec<_> = entries
        .iter()
        .map(|r| RepoWorkspaceInput::new(r.repo.clone(), r.target_branch.clone()))
        .collect();
    let root = WorkspaceManager::get_workspace_base_dir().join(format!(
        "{}-restored-{request}",
        utils::text::short_uuid(&ws.id)
    ));
    let p = Placement {
        workspace: ws.id,
        generation: a.generation,
        project: ws.shared_project_id(pool).await?,
        repos: entries
            .iter()
            .map(|r| descriptor(r, ws, &ws.branch))
            .collect::<Result<_>>()?,
    };
    let repos: Vec<_> = entries.into_iter().map(|r| r.repo).collect();
    let archive = extras(container, ws, a, p.clone()).await?;
    if root.try_exists()? {
        WorkspaceManager::cleanup_workspace_strict(&root, &repos).await?;
    }
    WorkspaceManager::ensure_workspace_exists(&root, &inputs, &ws.branch).await?;
    layout.root = root.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        if let Some(tip) = tip {
            snapshot::restore(&layout, &tip)?;
        }
        remote::unpack_extras(&p, &layout.root, &archive)?;
        workspace_manager::shared_resources::ensure_for_workspace(&layout.root, p.project)?;
        Ok(())
    })
    .await??;
    executors::actions::script::run_placement_scripts(
        ws.id,
        &root,
        &repos
            .iter()
            .map(|r| r.worktree_name().to_owned())
            .collect::<Vec<_>>(),
        workspace_scripts(&repos, ScriptContext::SetupScript),
    )
    .await?;
    Ok(root)
}

pub async fn relocate(
    container: &(impl ContainerService + Sync),
    id: Uuid,
    expected: i64,
    destination: Option<Uuid>,
    rescue: bool,
) -> Result<Vec<String>> {
    let pool = &container.db().pool;
    let lane = lane(id);
    let _lane = lane
        .lock
        .try_lock()
        .context("Workspace synchronization in progress")?;
    if let Some(worker) = destination {
        ensure!(online(pool, worker).await, "Destination disconnected");
    }
    let (ws, a) = {
        let _admission = crate::services::integration_admission::MUTATIONS
            .lock()
            .await;
        let _guard = workspace_lifecycle::lock(id).await;
        let ws = Workspace::find_by_id(pool, id)
            .await?
            .context("Workspace missing")?;
        ensure!(
            !ws.archived
                && !ws.worktree_deleted
                && ws.is_managed_container()
                && !ws.is_direct_folder()
                && !ws.is_execution_only(),
            "Workspace cannot be moved"
        );
        let current = Assignment::find(pool, id).await?;
        let mut conn = pool.acquire().await?;
        ensure!(
            !workspace_lifecycle::has_active_writers(&mut conn, id).await?,
            "Workspace has active writers"
        );
        drop(conn);
        ensure!(
            container.scripts_settled(id).await?,
            "Scripts still running"
        );
        let request = Uuid::new_v4();
        let a = match current {
            Some(a) => {
                ensure!(
                    a.generation == expected
                        && destination != Some(a.worker_id)
                        && a.revoked == rescue,
                    "Source changed"
                );
                let intent = Intent::Move {
                    request,
                    destination,
                    generation: 1 + (request.as_u128() % 4503599627370495) as i64,
                };
                if rescue {
                    sqlx::query_as("UPDATE workspace_assignments SET pending=? WHERE workspace_id=? AND revoked=1 RETURNING *")
                        .bind(sqlx::types::Json(intent)).bind(id).fetch_one(pool).await?
                } else {
                    ensure!(online(pool, a.worker_id).await, "Source disconnected");
                    a.begin(pool, intent).await?
                }
            }
            None => {
                ensure!(
                    expected == 0 && !rescue && ws.container_ref.is_some(),
                    "Source changed"
                );
                let worker = destination.context("Already local")?;
                let intent = Intent::Move {
                    request,
                    destination,
                    generation: 1 + (request.as_u128() % 4503599627370495) as i64,
                };
                sqlx::query_as("INSERT INTO workspace_assignments(workspace_id,worker_id,generation,pending) VALUES(?,?,?,?) RETURNING *")
                    .bind(id).bind(worker).bind(1+(Uuid::new_v4().as_u128()%4503599627370495) as i64).bind(sqlx::types::Json(intent)).fetch_one(pool).await?
            }
        };
        (ws, a)
    };
    let Some(Intent::Move { request, .. }) = a.pending else {
        unreachable!()
    };
    let mut warnings = Vec::new();
    let store = store_path(&a);
    let repos = match build_and_switch(container, &ws, &a, rescue, &mut warnings).await {
        Ok(repos) => repos,
        Err(error) => {
            abort_move(pool, &a).await?;
            drop(_lane);
            discard_destination(pool, &a).await;
            return Err(error);
        }
    };
    lane.mark("synced");
    drop(_lane);
    let cleanup = async {
        if let Some(root) = ws.container_ref {
            WorkspaceManager::cleanup_workspace_strict(Path::new(&root), &repos).await?;
        } else if !rescue {
            ensure!(
                remove(pool, &a, request, false, vec![]).await?,
                "Source cleanup incomplete"
            );
        }
        if store.try_exists()? {
            tokio::fs::remove_dir_all(store).await?;
        }
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if let Err(error) = cleanup {
        warnings.push(format!(
            "Relocated Workspace, source cleanup incomplete: {error:#}"
        ));
    }
    Ok(warnings)
}

async fn build_and_switch(
    container: &(impl ContainerService + Sync),
    ws: &Workspace,
    a: &Assignment,
    rescue: bool,
    warnings: &mut Vec<String>,
) -> Result<Vec<db::models::repo::Repo>> {
    let Some(Intent::Move {
        request,
        generation,
        destination,
    }) = a.pending
    else {
        unreachable!()
    };

    let pool = &container.db().pool;
    let id = ws.id;
    let store = store_path(a);
    let repos = WorkspaceRepo::find_repos_for_workspace(pool, id).await?;
    let tip = if rescue {
        Some(snapshot::published(&store)?.context("No usable published snapshot")?)
    } else {
        let captured = if let Some(root) = &ws.container_ref {
            let mut layout = layout(pool, a).await?;
            layout.root = root.into();
            for r in &repos {
                bundle::head(&r.worktree_dir(&layout.root), &ws.branch)?;
            }
            tokio::task::spawn_blocking(move || snapshot::capture(&layout, false))
                .await?
                .map(|(tip, paths)| {
                    if !paths.is_empty() {
                        warnings.push(format!(
                            "一部ファイルの同期に失敗しました\n{}",
                            paths.join("\n")
                        ));
                    }
                    Some(tip)
                })
        } else {
            let t = target(a);
            let sync = sync_locked(pool, a, t).await;
            let result = call(pool, &t, "finalize", json!((request, false)), None, None).await?;
            collect(pool, a, t, request, result).await?;
            sync.and_then(|(warning, _)| {
                warnings.extend(warning);
                snapshot::published(&store)
            })
        };
        let tip = match captured {
            Ok(tip) => tip,
            Err(e) => {
                warnings.push(format!("Snapshot: {e:#}"));
                None
            }
        };
        if !warnings.is_empty() {
            warnings.push("Unsynchronized changes may be lost when the source is deleted.".into());
        }
        tip
    };
    let root = if let Some(worker) = destination {
        let t = Target {
            worker_id: worker,
            generation,
            ..target(a)
        };
        place_remote(container, ws, a, t, tip.map(|tip| (store.as_path(), tip))).await?;
        let scripts = workspace_scripts(&repos, ScriptContext::SetupScript);
        if !scripts.is_empty() {
            call(pool, &t, "setup", json!(scripts), None, None).await?;
        }
        None
    } else {
        Some(
            restore_local(container, ws, a, tip, request)
                .await?
                .to_string_lossy()
                .into_owned(),
        )
    };
    {
        let _guard = workspace_lifecycle::lock(id).await;
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        let current = Assignment::find(&mut *tx, id)
            .await?
            .context("Lost placement")?;
        ensure!(
            a.pending == current.pending
                && a.generation == current.generation
                && a.revoked == current.revoked,
            "Placement superseded"
        );
        sqlx::query("UPDATE sessions SET assignment_generation=-1 WHERE workspace_id=? AND assignment_generation IS NULL").bind(id).execute(&mut *tx).await?;
        if let Some(worker) = destination {
            sqlx::query("UPDATE workspace_assignments SET worker_id=?,generation=?,revoked=0,pending=NULL,last_synced_at=datetime('now','subsec') WHERE workspace_id=?")
                .bind(worker).bind(generation).bind(id).execute(&mut *tx).await?;
        } else {
            sqlx::query("DELETE FROM workspace_assignments WHERE workspace_id=?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(
            "UPDATE workspaces SET container_ref=?,updated_at=datetime('now','subsec') WHERE id=?",
        )
        .bind(root)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        Session::create_with_working_dir(
            &mut tx,
            &CreateSession {
                executor: None,
                name: None,
            },
            Uuid::new_v4(),
            id,
            None,
        )
        .await?;
        db::ui_changes::commit(tx, pool, db::ui_changes::UiChange::Workspaces).await?;
    }
    Ok(repos)
}

async fn discard(pool: &SqlitePool, a: &Assignment) {
    let store = store_path(a);
    if store.exists() {
        let _ = tokio::fs::remove_dir_all(store).await;
    }
    if online(pool, a.worker_id).await {
        let pool = pool.clone();
        let t = target(a);
        tokio::spawn(async move {
            if let Err(error) = call(&pool, &t, "discard", json!(null), None, None).await {
                tracing::warn!(%error,"Incomplete destination cleanup");
            }
        });
    }
}

pub async fn fail_initial(pool: &SqlitePool, id: Uuid) -> Result<(), sqlx::Error> {
    if let Some(a) = Assignment::find(pool, id).await?
        && matches!(a.pending, Some(Intent::Place { .. }))
    {
        a.revoke(pool).await?;
        discard(pool, &a).await;
    }
    Ok(())
}

async fn abort_move(pool: &SqlitePool, a: &Assignment) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::query("DELETE FROM workspace_assignments WHERE workspace_id=? AND generation=? AND pending=? AND EXISTS(SELECT 1 FROM workspaces WHERE id=? AND container_ref IS NOT NULL)")
        .bind(a.workspace_id).bind(a.generation).bind(sqlx::types::Json(a.pending)).bind(a.workspace_id).execute(&mut *tx).await?;
    sqlx::query("UPDATE workspace_assignments SET pending=NULL,revoked=0 WHERE workspace_id=? AND generation=? AND pending=?")
        .bind(a.workspace_id).bind(a.generation).bind(sqlx::types::Json(a.pending)).execute(&mut *tx).await?;
    tx.commit().await
}

async fn discard_destination(pool: &SqlitePool, a: &Assignment) {
    if let Some(Intent::Move {
        request,
        destination,
        generation,
    }) = a.pending
    {
        if let Some(worker_id) = destination {
            discard(
                pool,
                &Assignment {
                    worker_id,
                    generation,
                    ..a.clone()
                },
            )
            .await;
        } else if let Ok(repos) =
            WorkspaceRepo::find_repos_for_workspace(pool, a.workspace_id).await
        {
            let root = WorkspaceManager::get_workspace_base_dir().join(format!(
                "{}-restored-{request}",
                utils::text::short_uuid(&a.workspace_id)
            ));
            if root.exists() {
                let _ = WorkspaceManager::cleanup_workspace_strict(&root, &repos).await;
            }
        }
    }
}

pub async fn close_interrupted(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    for a in sqlx::query_as::<_, Assignment>(
        "SELECT * FROM workspace_assignments WHERE pending IS NOT NULL",
    )
    .fetch_all(pool)
    .await?
    {
        match a.pending {
            Some(Intent::Place { .. }) => fail_initial(pool, a.workspace_id).await?,
            Some(Intent::Move { .. }) => {
                abort_move(pool, &a).await?;
                discard_destination(pool, &a).await;
            }
            _ => {}
        }
    }
    Ok(())
}
