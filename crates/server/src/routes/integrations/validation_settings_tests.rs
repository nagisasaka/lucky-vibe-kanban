//! Opt-in real repository settings HTTP boundary and frozen worker suggestions.
//! Must run alone with fresh process-wide instance paths; no live DB/repository.
use std::{path::PathBuf, time::Duration};

use anyhow::{Context, ensure};
use db::models::repo::Repo;
use deployment::Deployment;
use serde_json::{Value, json};

use super::support;
use crate::DeploymentImpl;

#[tokio::test]
#[ignore = "requires a fresh isolated test instance; run alone"]
async fn isolated_validation_settings_http_and_worker_context() -> anyhow::Result<()> {
    let instance = PathBuf::from(std::env::var("LVK_INSTANCE_DIR")?);
    ensure!(instance.is_absolute());
    let name = instance
        .file_name()
        .context("test instance")?
        .to_string_lossy();
    ensure!(
        name.starts_with("local130-validation-")
            || name.starts_with("lvk-dev-cargo-test-instance-")
    );
    ensure!(
        !instance.join("data/db.v2.sqlite").exists(),
        "Use fresh isolated state"
    );
    ensure!(std::env::var("LVK_ACCESS_DEPLOYMENT").as_deref() == Ok("local"));
    ensure!(std::env::var("LVK_AUTH_MODE").as_deref() == Ok("local"));
    let shutdown = tokio_util::sync::CancellationToken::new();
    let deployment = DeploymentImpl::new(shutdown.clone()).await?;
    ensure!(utils::assets::asset_dir().starts_with(&instance));
    let root = instance.join("fixture-repository");
    std::fs::create_dir(&root)?;
    let git = |args: &[&str]| support::git(&root, args);
    git(&["init", "-b", "main"])?;
    git(&["config", "user.name", "Validation fixture"])?;
    git(&["config", "user.email", "fixture@example.test"])?;
    std::fs::write(root.join("feature"), "fixture\n")?;
    git(&["add", "."])?;
    git(&["commit", "-m", "base"])?;
    let base = git(&["rev-parse", "HEAD"])?;
    let repo = Repo::find_or_create(&deployment.db().pool, &root, "fixture").await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let access =
        server_access::Access::from_env(deployment.db().pool.clone(), utils::assets::asset_dir())?;
    // Use the production repository route registration and access/CSRF layer.
    let router = access.layer(
        axum::Router::new()
            .nest("/api", crate::routes::repo::router())
            .with_state(deployment.clone()),
    );
    let stop = shutdown.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move { stop.cancelled().await })
            .await
    });
    let result = async {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()?;
        let url = format!(
            "http://{address}/api/repos/{}/integration-validation",
            repo.id
        );
        let initial: Value = client
            .get(&url)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        ensure!(initial["success"] == true && initial["data"]["content"].is_null());

        let revision = initial["data"]["revision"].as_str().context("revision")?;
        let marker = root.join("executed-marker");
        let command = "test -f feature && printf executed > executed-marker";
        let commands = [command, "git status --short"];
        let content = serde_json::to_string(&json!({"commands": commands}))?;
        let request = json!({"expected_revision": revision, "content": content});
        ensure!(
            client.put(&url).json(&request).send().await?.status()
                == reqwest::StatusCode::FORBIDDEN
        );
        let invalid = json!({"expected_revision": revision, "content": "{\"commands\":[]}"});
        ensure!(
            client
                .put(&url)
                .header("x-lvk-csrf", "local")
                .json(&invalid)
                .send()
                .await?
                .status()
                == reqwest::StatusCode::BAD_REQUEST
        );
        ensure!(!root.join(".lvk/integration-validation.json").exists());
        let saved: Value = client
            .put(&url)
            .header("x-lvk-csrf", "local")
            .json(&request)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        ensure!(saved["success"] == true && saved["data"]["content"] == content);
        ensure!(!marker.exists(), "Saving must not execute commands");
        ensure!(git(&["rev-parse", "HEAD"])? == base);
        ensure!(git(&["diff", "--cached", "--name-only"])?.is_empty());
        let readback: Value = client
            .get(&url)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        ensure!(saved == readback);
        ensure!(
            client
                .put(&url)
                .header("x-lvk-csrf", "local")
                .json(&request)
                .send()
                .await?
                .status()
                == reqwest::StatusCode::CONFLICT
        );
        let plan = support::validation_suggestions(&deployment.db().pool, repo.id)
            .await?
            .1;
        let evidence = format!(
            "repository:{}:validation-settings:{}",
            repo.id,
            saved["data"]["revision"].as_str().unwrap()
        );
        let expected = commands.map(|command| {
            json!({
                "command": command, "cwd": ".", "evidence": evidence
            })
        });
        ensure!(json!(plan) == json!(expected));
        let mut run = super::conversation::context_tests::frozen_run();
        run.payload.validation_suggestions = plan;
        let clear = json!({"expected_revision": saved["data"]["revision"], "content": null});
        client
            .put(&url)
            .header("x-lvk-csrf", "local")
            .json(&clear)
            .send()
            .await?
            .error_for_status()?;
        ensure!(
            support::validation_suggestions(&deployment.db().pool, repo.id)
                .await?
                .1
                .is_empty()
        );
        let instructions =
            services::services::integration_admission::worker_context(&run, "worker", &root, None);
        let context: Value =
            serde_json::from_str(instructions.lines().last().context("worker context")?)?;
        ensure!(context["validation_suggestions"] == json!(expected));
        ensure!(
            !marker.exists()
                && git(&["rev-parse", "HEAD"])? == base
                && git(&["status", "--porcelain"])?.is_empty()
        );
        anyhow::Ok(())
    }
    .await;
    shutdown.cancel();
    server.await??;
    result
}
