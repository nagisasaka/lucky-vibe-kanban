//! Inject only the transfer failure. Git, publication, SQLite and fences use production paths.
use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

use anyhow::Result;
use git::{
    GitCli,
    workspace_snapshot::{self as snapshot, Layout},
};
use serde_json::{Value, json};
use sqlx::sqlite::SqlitePoolOptions;

use super::*;

async fn fixture() -> Result<(SqlitePool, Assignment)> {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await?;
    db::run_migrations(&pool).await?;
    let ws = Uuid::new_v4();
    let repo = Uuid::new_v4();
    sqlx::query("INSERT INTO workspaces(id,branch) VALUES(?,'topic')")
        .bind(ws)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO repos(id,path,name,display_name) VALUES(?,'/fixture','repo','Repo')")
        .bind(repo)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO workspace_repos(id,workspace_id,repo_id,target_branch,worktree_name) VALUES(?,?,?,'main','repo')")
        .bind(Uuid::new_v4()).bind(ws).bind(repo).execute(&pool).await?;
    let assignment = Assignment::assign(&pool, ws, Uuid::new_v4(), Uuid::new_v4()).await?;
    Ok((pool, assignment))
}

#[tokio::test]
async fn only_setup_scripts_schedule_progress_sync() -> Result<()> {
    let (pool, a) = fixture().await?;
    a.synced(&pool).await?;
    let session = Uuid::new_v4();
    sqlx::query("INSERT INTO sessions(id,workspace_id,assignment_generation) VALUES(?,?,?)")
        .bind(session)
        .bind(a.workspace_id)
        .bind(a.generation)
        .execute(&pool)
        .await?;
    for reason in ["cleanupscript", "archivescript", "devserver", "setupscript"] {
        sqlx::query("INSERT INTO execution_processes(id,session_id,run_reason,status) VALUES(?,?,?,'running')")
            .bind(Uuid::new_v4()).bind(session).bind(reason).execute(&pool).await?;
        let active = schedule::sync_candidates(&pool, a.worker_id).await?;
        assert_eq!(
            active.len(),
            usize::from(reason == "setupscript"),
            "{reason}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn transfer_authorization_is_bound_to_source_destination_and_attempt() -> Result<()> {
    let (pool, a) = fixture().await?;
    let source = target(&a);
    authorize_transfer(&pool, &source, "place").await?;
    assert!(
        authorize_transfer(&pool, &source, "attachments.copy")
            .await
            .is_err()
    );
    a.synced(&pool).await?;
    let a = Assignment::find(&pool, a.workspace_id).await?.unwrap();
    authorize_transfer(&pool, &source, "attachments.copy").await?;
    assert!(authorize_transfer(&pool, &source, "mcp").await.is_err());
    let destination = Target {
        worker_id: Uuid::new_v4(),
        generation: a.generation + 1,
        ..source
    };
    assert!(
        authorize_transfer(&pool, &destination, "incoming")
            .await
            .is_err()
    );
    let moving = a
        .begin(
            &pool,
            Intent::Move {
                request: Uuid::new_v4(),
                destination: Some(destination.worker_id),
                generation: destination.generation,
            },
        )
        .await?;
    authorize_transfer(&pool, &destination, "incoming").await?;
    assert!(
        authorize_transfer(&pool, &destination, "mcp")
            .await
            .is_err()
    );
    assert!(
        authorize_transfer(
            &pool,
            &Target {
                attempt_id: Some(Uuid::new_v4()),
                ..destination
            },
            "snapshot"
        )
        .await
        .is_err()
    );
    assert!(
        authorize_transfer(&pool, &source, "attachments.copy")
            .await
            .is_err()
    );
    moving.revoke(&pool).await?;
    for target in [destination, source] {
        assert!(
            authorize_transfer(&pool, &target, "snapshot")
                .await
                .is_err()
        );
    }
    Ok(())
}

#[derive(Default)]
struct Behavior {
    disconnect: bool,
    full: bool,
    calls: Vec<bool>,
    uploads: usize,
}
struct Inject {
    worker: Layout,
    mode: Mutex<Behavior>,
}

#[async_trait::async_trait]
impl transport::Transport for Inject {
    async fn online(&self, _: Uuid) -> bool {
        true
    }
    async fn call(
        &self,
        _: &Target,
        method: &str,
        input: Value,
        _: Option<&Path>,
        upload: Option<&Path>,
    ) -> Result<Value> {
        assert_eq!(method, "snapshot");
        let (base, rebuild): (Option<String>, bool) = serde_json::from_value(input)?;
        let mut state = self.mode.lock().unwrap();
        state.calls.push(rebuild);
        if state.disconnect {
            anyhow::bail!("connection lost");
        }
        if state.full {
            return Ok(json!({"snapshot_error":"No space left on device"}));
        }
        let (tip, _) = snapshot::capture(&self.worker, rebuild)?;
        let sent = snapshot::progress_bundle(&self.worker.store, &tip, base, upload.unwrap())?;
        if sent {
            state.uploads += 1;
        }
        Ok(json!({"tip":tip,"sent":sent}))
    }
}

#[tokio::test]
async fn progress_uses_public_ref_and_rebuilds_only_once_on_storage_failure() -> Result<()> {
    let (pool, a) = fixture().await?;
    let dir = tempfile::tempdir()?;
    let worker = Layout {
        root: dir.path().join("files"),
        store: dir.path().join("sync"),
        repos: vec!["repo".into()],
    };
    let repo = worker.root.join("repo");
    fs::create_dir_all(&repo)?;
    fs::create_dir_all(worker.root.join(".lvk/local"))?;
    GitCli::new().git(&repo, ["init", "-b", "topic"])?;
    fs::write(repo.join("file"), "one")?;
    let test = Arc::new(Inject {
        worker,
        mode: Default::default(),
    });
    transport::register(&pool, test.clone());
    let store = store_path(&a);
    let first = publication::sync_locked(&pool, &a, target(&a)).await?;
    assert!(first.1);
    let a = active(&pool, a.workspace_id).await?;
    assert!(!progress(&pool, &a).await?);
    assert_eq!(test.mode.lock().unwrap().uploads, 1);
    let public = snapshot::published(&store)?;
    fs::write(repo.join("file"), "two")?;
    *test.mode.lock().unwrap() = Behavior {
        disconnect: true,
        ..Default::default()
    };
    assert!(progress(&pool, &a).await.is_err());
    assert_eq!(test.mode.lock().unwrap().calls, [false]);
    *test.mode.lock().unwrap() = Behavior {
        full: true,
        ..Default::default()
    };
    assert!(progress(&pool, &a).await.is_err());
    assert_eq!(test.mode.lock().unwrap().calls, [false]);
    assert_eq!(snapshot::published(&store)?, public);
    *test.mode.lock().unwrap() = Default::default();
    fs::write(store.join(format!("{}.lock", snapshot::PUBLISHED)), b"busy")?;
    assert!(progress(&pool, &a).await.is_err());
    assert_eq!(test.mode.lock().unwrap().calls, [false]);
    assert_eq!(snapshot::published(&store)?, public);
    fs::remove_file(store.join(format!("{}.lock", snapshot::PUBLISHED)))?;
    fs::remove_file(store.join(snapshot::PUBLISHED))?;
    assert!(progress(&pool, &a).await?);
    assert_eq!(test.mode.lock().unwrap().calls, [false, true]);
    assert_ne!(snapshot::published(&store)?, public);
    assert_eq!(fs::read_to_string(repo.join("file"))?, "two");
    assert!(repo.join(".git").exists());
    fs::remove_dir_all(store)?;
    Ok(())
}
