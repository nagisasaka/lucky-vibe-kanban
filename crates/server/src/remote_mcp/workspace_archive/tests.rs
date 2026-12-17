//! Exercise the public surface with real scope checks and isolated SQLite state.
use serde_json::json;
use uuid::Uuid;

use crate::remote_mcp::{environment_tests::serve, runtime_write_tests, tests};

#[tokio::test]
async fn workspace_scope_filters_history_and_refuses_archive_of_active_run() {
    let (remote, _, _, target, issue) = runtime_write_tests::fixture().await;
    let (_, auth, provider) = tests::fixture().await;
    let http = serve(remote.clone(), auth).await;
    let listed = http.value("list_runs", json!({"issue_id":issue})).await;
    assert_eq!(
        listed["items"][0]["run_id"],
        json!(target.agent_run_id),
        "{listed}"
    );
    let request = Uuid::new_v4();
    let args = json!({"workspace_id": target.workspace_id, "request_id": request});
    let result = http
        .call("runtime", "archive_workspace", args.clone())
        .await;
    assert_eq!(result["structuredContent"]["status"], "failed", "{result}");
    let replay = http.call("runtime", "archive_workspace", args).await;
    assert_eq!(result["structuredContent"], replay["structuredContent"]);
    assert!(
        !sqlx::query_scalar::<_, bool>("SELECT archived FROM workspaces WHERE id=?")
            .bind(target.workspace_id)
            .fetch_one(&remote.pool)
            .await
            .unwrap()
    );
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM remote_mcp_operations")
        .fetch_one(&remote.pool)
        .await
        .unwrap();
    let (status,denied)=http.rpc("read-only","tools/call",json!({"name":"archive_workspace","arguments":{"workspace_id":target.workspace_id,"request_id":Uuid::new_v4()}})).await;
    assert_eq!(status, 403, "{denied}");
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM remote_mcp_operations")
        .fetch_one(&remote.pool)
        .await
        .unwrap();
    assert_eq!(before, after);
    provider.abort();
}

#[tokio::test]
async fn archive_replay_after_disconnect_keeps_committed_targets() -> anyhow::Result<()> {
    use std::{path::Path, time::Duration};

    use services::services::{integration_admission::MUTATIONS, workspace_lifecycle};

    use crate::{
        remote_mcp::{issue_archive, issue_write},
        routes::workspaces::archive::tests as ws_tests,
    };

    for (name, reject_result) in [
        ("archive_workspace", false),
        ("archive_issue", false),
        ("archive_workspace", true),
        ("archive_issue", true),
    ] {
        let (remote, _, principal, target, issue) = runtime_write_tests::fixture().await;
        let (_root, pool, ws, _, _) = ws_tests::fixture_on(remote.pool.clone(), None).await;
        sqlx::query("UPDATE local_workspace_links SET workspace_id=? WHERE workspace_id=?")
            .bind(ws.id)
            .bind(target.workspace_id)
            .execute(&pool)
            .await?;
        let key = Uuid::new_v4();
        let input = if name == "archive_workspace" {
            json!({"workspace_id": ws.id,"request_id": key})
        } else {
            json!({"project_id":target.project_id,"issue_id":issue,"archive_workspaces":true,"request_id": key})
        };
        let call = async |remote: &crate::remote_mcp::Remote| {
            if name == "archive_workspace" {
                super::call(remote, &principal, name, input.clone()).await
            } else {
                issue_archive::call(remote, &principal, name, input.clone()).await
            }
        };
        let path = Path::new(ws.container_ref.as_ref().unwrap());
        let (entered, resume) = workspace_manager::WorkspaceManager::pause_before_removal(path);
        tokio::select! {
            result = call(&remote) => panic!("premature response {result:?}"),
            entered = tokio::time::timeout(Duration::from_secs(20), entered) => entered??,
        }
        // Dropping the caller leaves the admitted task holding both guards.
        assert!(MUTATIONS.try_lock().is_err());
        assert!(futures_util::poll!(Box::pin(workspace_lifecycle::lock(ws.id))).is_pending());
        let pending = call(&remote).await?;
        assert_eq!(pending["status"], "running");
        assert_eq!(pending["targets"]["archive_commit_confirmed"], true);
        assert_eq!(pending["targets"]["workspace_ids"], json!([ws.id]));
        assert!(pending["result"].is_null());
        let mut restarted = remote.clone();
        restarted.process_instance = Uuid::new_v4();
        let recovery = call(&restarted).await?;
        assert_eq!(recovery["status"], "uncertain");
        assert_eq!(recovery["targets"], pending["targets"]);
        if reject_result {
            sqlx::query("CREATE TRIGGER reject_result BEFORE UPDATE OF worktree_deleted ON workspaces WHEN NEW.worktree_deleted=1 BEGIN SELECT RAISE(ABORT,'write rejected'); END").execute(&pool).await?;
        }
        resume.send(()).unwrap();
        let settled = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let receipt = issue_write::call(
                    &remote,
                    &principal,
                    "get_operation",
                    json!({"request_id":key}),
                )
                .await?;
                if receipt["status"] != "running" {
                    return anyhow::Ok(receipt);
                }
                tokio::task::yield_now().await;
            }
        })
        .await??;
        assert_eq!(
            settled["status"],
            if reject_result {
                "uncertain"
            } else {
                "succeeded"
            }
        );
        let stored = db::models::workspace::Workspace::find_by_id(&pool, ws.id)
            .await?
            .unwrap();
        assert!(stored.archived);
        assert_eq!(stored.worktree_deleted, !reject_result);
        assert_eq!(settled["targets"], pending["targets"]);
        assert!(!path.exists());
        std::fs::create_dir(path)?;
        assert_eq!(call(&remote).await?, settled);
        assert!(path.is_dir());
    }
    Ok(())
}
