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
