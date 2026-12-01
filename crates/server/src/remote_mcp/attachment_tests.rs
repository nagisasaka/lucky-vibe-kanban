//! Real HTTP MCP and stdio codecs exercise the disabled attachment contract.
use rmcp::ServiceExt;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use utils::mcp_error::MCP_ATTACHMENTS_UNAVAILABLE;

use super::*;

#[test]
fn legacy_attachment_catalog_preserves_host_file_schema_and_write_scope() {
    let catalog = attachments::tools();
    let upload = serde_json::to_value(&catalog[0]).unwrap();
    assert_eq!(upload["_meta"]["openai/fileParams"], json!(["file"]));
    let file = &upload["inputSchema"]["properties"]["file"];
    assert_eq!(file["required"], json!(["download_url", "file_id"]));
    for name in ["download_url", "file_id", "mime_type", "file_name"] {
        assert_eq!(file["properties"][name]["type"], "string");
    }
    for tool in &catalog {
        assert_eq!(operation_scope(&tool.name), Some("lvk:write"));
        assert_eq!(
            tool.description.as_deref(),
            Some(MCP_ATTACHMENTS_UNAVAILABLE)
        );
    }
}

#[tokio::test]
async fn remote_mcp_rejects_legacy_attachments_before_receipt_or_execution() {
    let (_directory, remote, _, _, target, issue, repo) = launch_tests::fixture(false).await;
    let (_, auth, provider) = tests::fixture().await;
    let http = environment_tests::serve(remote.clone(), auth).await;
    let request_id = Uuid::new_v4();
    let attachment_ids = json!([Uuid::new_v4()]);
    let mut start = launch_tests::start_args(&remote, &target, issue, repo).await;
    start["request_id"] = json!(request_id);
    let mut attached_start = start.clone();
    attached_start["attachment_ids"] = attachment_ids.clone();
    let upload = json!({
        "project_id": target.project_id,
        "request_id": request_id,
        "original_name": "material.txt",
        "file": {
            "file_id": "fixture-id",
            "download_url": "https://example.invalid/material?token=secret"
        }
    });
    let placement = json!({
        "project_id": target.project_id, "workspace_id": target.workspace_id,
        "session_id": target.session_id, "request_id": request_id,
        "attachment_ids": attachment_ids,
    });
    let mut attached_change = placement.clone();
    attached_change["agent_run_id"] = json!(target.agent_run_id);
    attached_change["prompt"] = json!("Continue work");

    let (status, _) = http
        .rpc(
            "read-only",
            "tools/call",
            json!({"name": "upload_attachment", "arguments": upload}),
        )
        .await;
    assert_eq!(status, 403);
    for (name, args) in [
        ("upload_attachment", upload),
        ("place_attachments", placement),
        ("start_workspace", attached_start),
        ("continue_execution", attached_change.clone()),
        ("steer_execution", attached_change.clone()),
    ] {
        let result = http.call("runtime", name, args).await;
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(result["content"][0]["text"], MCP_ATTACHMENTS_UNAVAILABLE);
        assert_eq!(
            result["structuredContent"]["error"]["category"],
            "unavailable"
        );
        assert_eq!(result["structuredContent"]["error"]["outcome"], "failed");
    }
    let receipts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM remote_mcp_operations")
        .fetch_one(&remote.pool)
        .await
        .unwrap();
    assert_eq!(receipts, 0);
    let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agent_runs")
        .fetch_one(&remote.pool)
        .await
        .unwrap();
    assert_eq!(runs, 1, "only the existing fixture Run should exist");
    assert_eq!(
        http.value("start_workspace", start).await["status"],
        "succeeded"
    );

    sqlx::query("UPDATE agent_runs SET status='succeeded' WHERE id=?")
        .bind(target.agent_run_id)
        .execute(&remote.pool)
        .await
        .unwrap();
    let continue_id = Uuid::new_v4();
    attached_change["request_id"] = json!(continue_id);
    attached_change["attachment_ids"] = json!([]);
    http.value("continue_execution", attached_change).await;
    assert_eq!(
        http.settle_project(target.project_id, continue_id).await["status"],
        "succeeded"
    );
    provider.abort();
}

#[tokio::test]
async fn stdio_mcp_catalog_and_calls_present_the_same_fixed_attachment_error() -> anyhow::Result<()>
{
    // A local mock listener observes any accidental attempts to send attachments.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let server = mcp::task_server::McpServer::new_global(&url);
    let (client, transport) = tokio::io::duplex(64 * 1024);
    let (read, write) = tokio::io::split(transport);
    let serving = tokio::spawn(async move {
        server
            .serve((read, write))
            .await
            .unwrap()
            .waiting()
            .await
            .unwrap()
    });
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    let exchange = async |write: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
                          lines: &mut tokio::io::Lines<
        BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
    >,
                          id: u8,
                          method: &str,
                          params: Value|
           -> anyhow::Result<Value> {
        let command = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        write.write_all(format!("{command}\n").as_bytes()).await?;
        let line =
            tokio::time::timeout(std::time::Duration::from_secs(3), lines.next_line()).await??;
        Ok(serde_json::from_str(&line.expect("stdio reply"))?)
    };
    let init = exchange(
        &mut write,
        &mut lines,
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-03-26", "capabilities": {},
            "clientInfo": {"name": "attachment-fixture", "version": "1"},
        }),
    )
    .await?;
    assert!(init.get("result").is_some(), "{init}");
    write
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .await?;
    let catalog = exchange(&mut write, &mut lines, 2, "tools/list", json!({})).await?;
    let tools = catalog["result"]["tools"].as_array().unwrap();

    let id = Uuid::new_v4();
    let cases = [
        (
            "upload_attachment",
            json!({"project_id":id,"request_id":id,"original_name":"material.txt","data_base64":"YQ=="}),
        ),
        (
            "place_attachments",
            json!({"project_id":id,"request_id":id,"workspace_id":id,"session_id":id,"attachment_ids":[id]}),
        ),
        (
            "get_attachment_operation",
            json!({"project_id":id,"request_id":id}),
        ),
        (
            "start_workspace",
            json!({"name":"start","executor":"CODEX","issue_id":id,"repositories":[{"repo_id":id,"branch":"main"}],"attachment_ids":[id]}),
        ),
        (
            "run_session_prompt",
            json!({"session_id":id,"prompt":"Continue","attachment_ids":[id]}),
        ),
    ];
    for (index, (name, args)) in cases.into_iter().enumerate() {
        assert!(tools.iter().any(|tool| tool["name"] == name), "{name}");
        let response = exchange(
            &mut write,
            &mut lines,
            index as u8 + 3,
            "tools/call",
            json!({"name":name,"arguments":args}),
        )
        .await?;
        let result = &response["result"];
        assert_eq!(result["isError"], true, "{response}");
        assert_eq!(
            result["structuredContent"]["error"],
            MCP_ATTACHMENTS_UNAVAILABLE
        );
        assert_eq!(
            result["structuredContent"]["diagnostic"]["category"],
            "unavailable"
        );
        assert_eq!(
            result["structuredContent"]["diagnostic"]["outcome"],
            "failed"
        );
    }
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), listener.accept())
            .await
            .is_err(),
        "stdio attachment calls reached the HTTP backend"
    );
    drop((lines, write));
    serving.await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a fresh, task-owned LVK_INSTANCE_DIR named attachment-fixture-*"]
async fn stdio_http_adapters_reject_attachment_ids_from_older_clients() -> anyhow::Result<()> {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    let root = std::path::PathBuf::from(std::env::var("LVK_INSTANCE_DIR")?);
    anyhow::ensure!(
        root.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("attachment-fixture-"))
            && !root.join("data/db.v2.sqlite").exists(),
        "fresh attachment fixture required"
    );
    anyhow::ensure!(
        std::path::PathBuf::from(std::env::var("XDG_CACHE_HOME")?).starts_with(&root),
        "fixture cache must be isolated too"
    );
    let shutdown = tokio_util::sync::CancellationToken::new();
    let deployment = DeploymentImpl::new(shutdown.clone()).await?;
    let pool = &deployment.db().pool;
    let data = utils::assets::asset_dir();
    let access = server_access::Access::from_env(pool.clone(), data.clone())?;
    let token = std::fs::read_to_string(data.join("access-internal.token"))?;
    let router = access.layer(
        axum::Router::new()
            .nest("/api", execution_router())
            .with_state(deployment.clone()),
    );
    let result = async {
        let attachment_id = Uuid::new_v4();
        let request_id = Uuid::new_v4();
        let cases = [
            (
                "/api/mcp-stdio/start-workspace",
                json!({
                    "request_id": request_id,
                    "request": {
                        "name":"fixture", "repos": [],
                        "executor_config": {"executor":"CODEX"},
                        "prompt":"Start", "attachment_ids":[attachment_id]
                    }
                }),
            ),
            (
                "/api/mcp-stdio/continue",
                json!({
                    "request_id":request_id, "session_id":Uuid::new_v4(),
                    "prompt":"Continue", "attachment_ids":[attachment_id]
                }),
            ),
        ];
        for (path, args) in cases {
            let response = router
                .clone()
                .oneshot(
                    Request::post(path)
                        .header("host", "127.0.0.1")
                        .header("content-type", "application/json")
                        .header("x-lvk-internal-token", token.trim())
                        .header("x-lvk-csrf", "local")
                        .body(Body::from(args.to_string()))?,
                )
                .await?;
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024).await?;
            let payload: Value = serde_json::from_slice(&bytes)?;
            anyhow::ensure!(status.is_success(), "{status} {payload}");
            anyhow::ensure!(payload["data"]["status"] == "failed", "{payload}");
            anyhow::ensure!(
                payload["data"]["error"]["message"] == MCP_ATTACHMENTS_UNAVAILABLE,
                "{payload}"
            );
            anyhow::ensure!(
                payload["data"]["result"]["execution_accepted"] == false,
                "{payload}"
            );
        }
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM remote_mcp_operations")
            .fetch_one(pool)
            .await?;
        anyhow::ensure!(count == 0, "attachment requests reserved receipts");
        Ok(())
    }
    .await;
    shutdown.cancel();
    result
}
