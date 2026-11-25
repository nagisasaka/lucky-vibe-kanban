//! Opt-in production router test, with a fresh task-owned instance and fixture data only.
use std::{fs, path::PathBuf};

use anyhow::ensure;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use db::models::repo::Repo;
use deployment::Deployment;
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

use crate::DeploymentImpl;

#[tokio::test]
#[ignore = "run alone with a fresh lvk-348-http-* LVK_INSTANCE_DIR and local auth"]
async fn isolated_shared_storage_http() -> anyhow::Result<()> {
    let instance = PathBuf::from(std::env::var("LVK_INSTANCE_DIR")?);
    ensure!(
        instance.is_absolute()
            && instance
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("lvk-348-http-")
    );
    ensure!(!instance.join("data/db.v2.sqlite").exists());
    ensure!(std::env::var("LVK_ACCESS_DEPLOYMENT").as_deref() == Ok("local"));
    ensure!(std::env::var("LVK_AUTH_MODE").as_deref() == Ok("local"));
    ensure!(
        std::env::var("LVK_PUBLIC_URL")
            .unwrap_or_default()
            .is_empty(),
        "Use isolated local HTTP configuration"
    );
    let shutdown = tokio_util::sync::CancellationToken::new();
    let d = DeploymentImpl::new(shutdown.clone()).await?;
    let result = async {
        let source = instance.join("source");
        fs::create_dir(&source)?;
        fs::write(source.join("source.rs"), "keep source")?;
        fs::create_dir(source.join(".lvk"))?;
        fs::write(source.join(".lvk/custom-config.json"), "{\"user\":true}\n")?;
        let repo = Repo::find_or_create(&d.db().pool, &source, "fixture").await?;
        let project_id = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'Fixture','FIXTURE')")
            .bind(project_id).execute(&d.db().pool).await?;
        sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order) VALUES(?,?,'Todo','blue',0)")
            .bind(Uuid::new_v4()).bind(project_id).execute(&d.db().pool).await?;
        let root = utils::path::project_shared_resources_dir(project_id);
        ensure!(root.starts_with(&instance));
        for kind in ["cache", "persistent"] {
            fs::create_dir_all(root.join(kind))?;
            fs::write(root.join(kind).join("data"), b"12345")?;
        }
        let other = instance.join("other-repository");
        fs::create_dir(&other)?;
        fs::write(other.join("keep"), b"preserved")?;
        std::os::unix::fs::symlink(&other, root.join("cache/escape"))?;
        let link = instance.join("workspace/.lvk/shared/cache");
        fs::create_dir_all(link.parent().unwrap())?;
        std::os::unix::fs::symlink(root.join("cache"), &link)?;
        let access = server_access::Access::from_env(d.db().pool.clone(), utils::assets::asset_dir())?;
        let app = access.layer(axum::Router::new().nest("/api", crate::routes::repo::router()).with_state(d.clone()));
        // LOCAL-503 settings and LOCAL-426 storage coexist in the same instance.
        let settings_uri = format!("/api/repos/{}/integration-validation", repo.id);
        let content = r#"{"commands":["echo retained validation"]}"#;
        let response = app.clone().oneshot(Request::builder()
            .method("PUT").uri(&settings_uri).header("host", "localhost")
            .header("x-lvk-csrf", "local").header("content-type", "application/json")
            .body(Body::from(serde_json::json!({"expected_revision":"0", "content":content}).to_string()))?).await?;
        ensure!(response.status() == StatusCode::OK);
        let saved: Value = serde_json::from_slice(&to_bytes(response.into_body(), 65536).await?)?;
        ensure!(saved["data"]["content"] == content && saved["data"]["revision"] != "0");
        let frozen = crate::routes::integrations::support::validation_suggestions(&d.db().pool, repo.id).await?;
        let frozen_json = serde_json::to_value(&frozen)?;
        let request = |method: &str, suffix: &str, csrf: bool| {
            let mut req = Request::builder().method(method).uri(format!("/api/projects/{project_id}/shared-storage{suffix}")).header("host", "localhost");
            if csrf { req = req.header("x-lvk-csrf", "local"); }
            req.body(Body::empty()).unwrap()
        };
        let response = app.clone().oneshot(request("GET", "", false)).await?;
        ensure!(response.status() == StatusCode::OK);
        let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), 65536).await?)?;
        ensure!(body["data"].get("tmp").is_none());
        ensure!(app.clone().oneshot(request("DELETE", "/cache", false)).await?.status() == StatusCode::FORBIDDEN);
        ensure!(root.join("cache/data").exists());
        for invalid in ["tmp", "persistent", "source", "%2e%2e%2fpersistent"] {
            let response = app.clone().oneshot(request("DELETE", &format!("/{invalid}"), true)).await?;
            ensure!(response.status().is_client_error());
        }
        owner_cleanup_regression(&d, &app, &repo, project_id, &root).await?;
        let response = app.clone().oneshot(request("DELETE", "/cache", true)).await?;
        ensure!(response.status() == StatusCode::OK);
        let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), 65536).await?)?;
        ensure!(body["data"]["cache"]["bytes"] == 0);
        ensure!(body["data"].get("tmp").is_none());
        ensure!(link.is_dir() && fs::symlink_metadata(&link)?.file_type().is_symlink());
        ensure!(root.join("persistent/data").exists() && source.join("source.rs").exists() && other.join("keep").exists());
        let response = app.clone().oneshot(Request::builder().uri(&settings_uri)
            .header("host", "localhost").body(Body::empty())?).await?;
        ensure!(response.status() == StatusCode::OK);
        let after: Value = serde_json::from_slice(&to_bytes(response.into_body(), 65536).await?)?;
        ensure!(after["data"] == saved["data"]);
        ensure!(serde_json::to_value(crate::routes::integrations::support::validation_suggestions(&d.db().pool, repo.id).await?)? == frozen_json);
        ensure!(fs::read_to_string(source.join(".lvk/custom-config.json"))? == "{\"user\":true}\n");
        println!("Combined Project cache cleanup preserves Repository DB commands/revision, admission suggestions and user .lvk/custom-config.json");
        // Replaced fixed target is an error, never deletion of its external target.
        fs::remove_dir(root.join("cache"))?;
        std::os::unix::fs::symlink(&other, root.join("cache"))?;
        ensure!(app.clone().oneshot(request("DELETE", "/cache", true)).await?.status().is_server_error());
        let response = app.oneshot(request("GET", "", false)).await?;
        let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), 65536).await?)?;
        ensure!(body["data"]["cache"]["bytes"].is_null() && body["data"]["cache"]["error"].is_string());
        ensure!(other.join("keep").exists());
        println!("Production shared-storage routes: CSRF, fixed kinds, preserved links/source/persistent/other Project, refreshed sizes and replaced-target failure passed");
        anyhow::Ok(())
    }.await;
    shutdown.cancel();
    result
}

async fn owner_cleanup_regression(
    d: &DeploymentImpl,
    app: &axum::Router,
    repo: &Repo,
    project_id: Uuid,
    root: &std::path::Path,
) -> anyhow::Result<()> {
    use db::models::{
        workspace::Workspace,
        workspace_repo::{CreateWorkspaceRepo, WorkspaceRepo},
        workspace_usage::{
            OPENWIKI_BOOTSTRAP, OPENWIKI_SYNC, WorkspaceExecutionOwner, WorkspaceExecutionResult,
            WorkspaceExecutionTerminalStatus,
        },
    };
    use uuid::Uuid;

    let pool = &d.db().pool;
    let other_project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'Other fixture','OTHER')")
        .bind(other_project)
        .execute(pool)
        .await?;
    let other_root = utils::path::project_shared_resources_dir(other_project);
    fs::create_dir_all(other_root.join("cache"))?;
    let delete = |project_id: Uuid, kind: &str| {
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/projects/{project_id}/shared-storage/{kind}"))
            .header("host", "localhost")
            .header("x-lvk-csrf", "local")
            .body(Body::empty())
            .unwrap()
    };
    for kind in [OPENWIKI_SYNC, OPENWIKI_BOOTSTRAP] {
        for status in [
            WorkspaceExecutionTerminalStatus::Succeeded,
            WorkspaceExecutionTerminalStatus::Failed,
            WorkspaceExecutionTerminalStatus::Cancelled,
        ] {
            let owner = WorkspaceExecutionOwner::new(kind, repo.id, None);
            let workspace = crate::routes::workspaces::create::create_workspace_record_with_owner(
                d,
                Some("No-AgentRun maintenance fixture".into()),
                Some(&owner),
            )
            .await?;
            services::services::workspace_usage::ensure_wiki_board_link_for_project(
                pool,
                &workspace,
                Some(project_id),
            )
            .await?;
            ensure!(
                sqlx::query_scalar::<_, Uuid>(
                    "SELECT project_id FROM local_workspace_links WHERE workspace_id=?"
                )
                .bind(workspace.id)
                .fetch_one(pool)
                .await?
                    == project_id
            );
            // Cover both the preparation gap before membership creation and the
            // bound file-operation owner after membership, without any AgentRun.
            for linked in [false, true] {
                if linked {
                    WorkspaceRepo::create_many(
                        pool,
                        workspace.id,
                        &[CreateWorkspaceRepo {
                            repo_id: repo.id,
                            target_branch: "main".into(),
                        }],
                    )
                    .await?;
                    Workspace::bind_execution_owner(pool, workspace.id, kind, workspace.id).await?;
                }
                {
                    let directory = "cache";
                    fs::write(root.join(directory).join("data"), b"12345")?;
                    let response = app.clone().oneshot(delete(project_id, directory)).await?;
                    ensure!(
                        response.status() == StatusCode::CONFLICT,
                        "{kind} linked={linked} must block {directory} cleanup"
                    );
                    ensure!(fs::read(root.join(directory).join("data"))? == b"12345");
                    fs::write(other_root.join(directory).join("data"), b"other")?;
                    ensure!(
                        app.clone()
                            .oneshot(delete(other_project, directory))
                            .await?
                            .status()
                            == StatusCode::OK
                    );
                    ensure!(!other_root.join(directory).join("data").exists());
                }
            }
            // Project association identifies the target even if an older owner lacks its repo ID.
            sqlx::query("UPDATE workspaces SET execution_owner=json_remove(execution_owner,'$.repository_id') WHERE id=?")
                .bind(workspace.id).execute(pool).await?;
            {
                let directory = "cache";
                ensure!(
                    app.clone()
                        .oneshot(delete(project_id, directory))
                        .await?
                        .status()
                        == StatusCode::CONFLICT
                );
                ensure!(root.join(directory).join("data").exists());
            }
            sqlx::query("UPDATE workspaces SET execution_owner=json_set(execution_owner,'$.repository_id',?) WHERE id=?")
                .bind(repo.id.to_string()).bind(workspace.id).execute(pool).await?;
            ensure!(
                sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM agent_runs WHERE workspace_id=?"
                )
                .bind(workspace.id)
                .fetch_one(pool)
                .await?
                    == 0
            );
            Workspace::save_execution_result(
                pool,
                workspace.id,
                kind,
                Some(workspace.id),
                &WorkspaceExecutionResult {
                    status,
                    completed_at: chrono::Utc::now(),
                    error: None,
                    wiki_commit: None,
                    no_op: true,
                },
            )
            .await?;
            // A still-live preparation future must also fence cleanup even if its
            // terminal result was already saved; dropping the existing guard settles it.
            let preparation =
                crate::routes::openwiki::preparation::begin(pool, workspace.id).await?;
            {
                let directory = "cache";
                ensure!(
                    app.clone()
                        .oneshot(delete(project_id, directory))
                        .await?
                        .status()
                        == StatusCode::CONFLICT
                );
                ensure!(root.join(directory).join("data").exists());
            }
            drop(preparation);
            // Preserve historical execution_only owners: completion, not disappearance
            // of the usage label or workspace, must allow manual cleanup again.
            {
                let directory = "cache";
                ensure!(
                    app.clone()
                        .oneshot(delete(project_id, directory))
                        .await?
                        .status()
                        == StatusCode::OK
                );
                ensure!(!root.join(directory).join("data").exists());
            }
        }
    }
    {
        let kind = "cache";
        fs::write(root.join(kind).join("data"), b"12345")?;
    }
    println!(
        "No-AgentRun sync/bootstrap owners: before/after membership, Project scope, cache 409 + preserved contents, all terminal results permit cleanup, unrelated Project unaffected"
    );
    Ok(())
}
