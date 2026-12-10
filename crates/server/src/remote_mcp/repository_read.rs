use git::repository_read::QueryRequest;
use serde_json::Value;

use super::{
    Remote,
    read::{arguments, definition},
};

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    vec![definition::<QueryRequest>(
        "query_repository",
        "RepositoryまたはWorkspaceのソースコード、ファイル構成、変更履歴、差分を調査する。ファイル一覧、glob、grep、ファイル読み取り、Git log、diff、変更行数の集計に対応する。\n\nイメージに同梱された公開版LVKのソースコードを調査する場合は `source:\"lvk\"` を指定する。\n\n64 KiBの上限は structuredContent のJSONに適用する。転送時はテキストへの複製と再エスケープにより約2倍以上になることがある。HTTPで取り消すには元のリクエストを閉じる。stateless HTTPの独立した取消通知では元のリクエストを特定できない。stdioの取消通知は対応するHTTPリクエストを閉じる。",
    )]
}
pub(super) async fn call(
    remote: &Remote,
    args: Value,
    cancellation: tokio_util::sync::CancellationToken,
) -> anyhow::Result<Value> {
    let request: QueryRequest = arguments(args)?;
    let project = match &request {
        QueryRequest::Project(request) => Some(request.project_id),
        QueryRequest::Bundled(_) => None,
    };
    if let Some(project) = project {
        remote.require_project(project).await?;
    }
    let value =
        crate::repository_read::query_cancellable(&remote.pool, request, cancellation).await?;
    if let Some(project) = project {
        remote.require_project(project).await?;
    }
    Ok(value)
}

#[cfg(all(test, unix))]
pub(super) mod tests {
    use std::{fs, path::Path, process::Command};

    use db::models::{
        repo::Repo,
        workspace_repo::{CreateWorkspaceRepo, WorkspaceRepo},
    };
    use git::repository_read::{Filter, Operation, Request, Target};
    use serde_json::json;
    use uuid::Uuid;

    use super::{Remote, *};

    async fn call(remote: &Remote, args: Value) -> anyhow::Result<Value> {
        super::call(remote, args, tokio_util::sync::CancellationToken::new()).await
    }

    fn git(root: &Path, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    pub(in crate::remote_mcp) async fn fixture() -> (tempfile::TempDir, Remote, Value) {
        let (remote, _, _, run, _) = super::super::runtime_write_tests::fixture().await;
        let temp = tempfile::tempdir().unwrap();
        let repo = Repo::find_or_create(&remote.pool, temp.path(), "code-fixture")
            .await
            .unwrap();
        // Use DirectFolder to exercise the other root resolution branch too.
        sqlx::query(
            "UPDATE workspaces SET workspace_kind='direct_folder',container_ref=? WHERE id=?",
        )
        .bind(temp.path().to_str().unwrap())
        .bind(run.workspace_id)
        .execute(&remote.pool)
        .await
        .unwrap();
        WorkspaceRepo::create_many(
            &remote.pool,
            run.workspace_id,
            &[CreateWorkspaceRepo {
                repo_id: repo.id,
                target_branch: "main".into(),
            }],
        )
        .await
        .unwrap();
        git(temp.path(), &["init", "-b", "main"]);
        git(temp.path(), &["config", "user.name", "MCP Fixture"]);
        git(
            temp.path(),
            &["config", "user.email", "fixture@example.invalid"],
        );
        fs::create_dir(temp.path().join("src")).unwrap();
        for i in 0..105 {
            fs::write(temp.path().join(format!("src/{i:03}.txt")), "before\n").unwrap();
        }
        fs::write(temp.path().join(".env"), "private-value").unwrap();
        fs::write(temp.path().join("secret.key"), "private-key").unwrap();
        fs::write(temp.path().join("binary.dat"), [0, 1, 2]).unwrap();
        fs::write(
            temp.path().join("huge.txt"),
            "a".repeat(git::reference::MAX_REFERENCE_BYTES + 1),
        )
        .unwrap();
        git(temp.path(), &["add", "."]);
        git(temp.path(), &["commit", "-m", "fixture"]);
        git(temp.path(), &["switch", "-c", "fixture"]);
        (
            temp,
            remote,
            json!({"project_id":run.project_id,"workspace_id":run.workspace_id,"repository_id":repo.id}),
        )
    }

    #[tokio::test]
    async fn repo_ref_shared_service_authorizes_and_reproduces_without_branch_workspace() {
        let (temp, remote, ids) = fixture().await;
        let request:Request=serde_json::from_value(json!({"project_id":ids["project_id"],"repository_id":ids["repository_id"],"target":{"mode":"commit","ref":"main"},"operation":{"kind":"read","path":"src/000.txt","start_line":1,"end_line":1}})).unwrap();
        let input = serde_json::to_value(&request).unwrap();
        let result = call(&remote, input.clone()).await.unwrap();
        assert_eq!(result["items"][0]["lines"][0], "before");
        assert_eq!(result["source_head"].as_str().unwrap().len(), 40);
        let mut invalid = input.clone();
        invalid["operation"] = json!({"kind":"grep","query":"valid","syntax":"literal",
            "case_sensitive":true,"output":"count","context_lines":3});
        let error = call(&remote, invalid).await.unwrap_err();
        let diagnostic = super::super::errors::diagnostic(&error, false);
        assert_eq!(diagnostic.category, utils::mcp_error::Category::Validation);
        assert_eq!(diagnostic.message, "context_lines must be between 0 and 2");
        let shared = crate::repository_read::read(&remote.pool, request.clone())
            .await
            .unwrap();
        for key in [
            "items",
            "revision",
            "source_head",
            "base_commit",
            "end_commit",
            "snapshot",
        ] {
            assert_eq!(shared[key], result[key]);
        }
        std::fs::write(temp.path().join("tracked-observation.txt"), "live\n").unwrap();
        let live_args = json!({
            "project_id":ids["project_id"],"repository_id":ids["repository_id"],
            "target":{"mode":"workspace","workspace_id":ids["workspace_id"]},
            "operation":{"kind":"diff","comparison":"worktree","stats":"summary"},
        });
        let before_observation = chrono::Utc::now();
        let live = call(&remote, live_args).await.unwrap();
        let observation = live["observed_at"]
            .as_str()
            .unwrap()
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap();
        assert!(observation >= before_observation);
        assert!(observation <= chrono::Utc::now());
        assert_eq!(live["end_kind"], "workspace_observation");
        assert_eq!(live["stats"]["known_text_additions"], 1);
        // No main Workspace: the fixture Workspace checks out `fixture` only.
        let mut bad = request.clone();
        bad.repository_id = Uuid::new_v4();
        assert!(
            call(&remote, serde_json::to_value(&bad).unwrap())
                .await
                .is_err()
        );
        bad = request.clone();
        bad.project_id = Uuid::new_v4();
        assert!(
            call(&remote, serde_json::to_value(&bad).unwrap())
                .await
                .is_err()
        );
        bad = request.clone();
        bad.target = Target::Workspace {
            workspace_id: Uuid::new_v4(),
        };
        assert!(
            call(&remote, serde_json::to_value(&bad).unwrap())
                .await
                .is_err()
        );
        let mut list = request.clone();
        list.operation = Operation::List {
            filter: Filter::default(),
        };
        list.limit = 1;
        let first = call(&remote, serde_json::to_value(&list).unwrap())
            .await
            .unwrap();
        list.cursor = Some(first["next_cursor"].as_str().unwrap().into());
        list.operation = Operation::List {
            filter: Filter {
                directory_prefix: Some("src".into()),
                ..Default::default()
            },
        };
        assert!(
            call(&remote, serde_json::to_value(&list).unwrap())
                .await
                .is_err()
        );
        let index = std::fs::read(temp.path().join(".git/index")).unwrap();
        call(&remote, input).await.unwrap();
        assert_eq!(
            std::fs::read(temp.path().join(".git/index")).unwrap(),
            index
        );
        let diff = json!({"project_id":ids["project_id"],"repository_id":ids["repository_id"],"target":{"mode":"workspace","workspace_id":ids["workspace_id"]},"operation":{"kind":"diff","comparison":"workspace_target","stats":"summary"}});
        let target = call(&remote, diff.clone()).await.unwrap();
        assert_eq!(target["base_commit"], first["source_head"]);
        assert_eq!(target["target_commit"], first["source_head"]);
        git(temp.path(), &["switch", "main"]);
        assert!(call(&remote, diff).await.is_err());
        // Unlinking the only Project association revokes subsequent commit reads.
        sqlx::query("DELETE FROM workspace_repos WHERE repo_id=?")
            .bind(request.repository_id)
            .execute(&remote.pool)
            .await
            .unwrap();
        assert!(
            call(&remote, serde_json::to_value(&request).unwrap())
                .await
                .is_err()
        );
    }
    #[tokio::test]
    async fn repository_read_http_disconnect_releases_the_detached_worker_slot() {
        use std::{
            sync::Arc,
            time::{Duration, Instant},
        };

        use axum::{Extension, Router};
        use rmcp::{
            ErrorData, RoleServer, ServerHandler,
            model::{CallToolRequestParams, CallToolResult},
            service::RequestContext,
            transport::streamable_http_server::{
                StreamableHttpServerConfig, StreamableHttpService,
                session::local::LocalSessionManager,
            },
        };
        use tokio::{
            io::AsyncWriteExt,
            sync::{Notify, Semaphore},
        };

        #[derive(Clone)]
        struct Probe {
            slots: Arc<Semaphore>,
            started: Arc<Notify>,
            cancelled: Arc<Notify>,
        }

        impl ServerHandler for Probe {
            async fn call_tool(
                &self,
                _request: CallToolRequestParams,
                context: RequestContext<RoleServer>,
            ) -> Result<CallToolResult, ErrorData> {
                let token = super::super::repository_request_cancellation(&context);
                let started = self.started.clone();
                let cancelled = self.cancelled.clone();
                crate::repository_read::run_query_worker(&self.slots, move || {
                    started.notify_one();
                    let timer = Instant::now();
                    while !token.is_cancelled() && timer.elapsed() < Duration::from_secs(5) {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    if token.is_cancelled() {
                        cancelled.notify_one();
                    }
                    Ok(())
                })
                .await
                .unwrap();
                Ok(CallToolResult::structured(json!({})))
            }
        }

        let probe = Probe {
            slots: Arc::new(Semaphore::new(1)),
            started: Arc::new(Notify::new()),
            cancelled: Arc::new(Notify::new()),
        };
        let service: StreamableHttpService<Probe, LocalSessionManager> = {
            let probe = probe.clone();
            StreamableHttpService::new(
                move || Ok(probe.clone()),
                Default::default(),
                StreamableHttpServerConfig::default()
                    .with_stateful_mode(false)
                    .with_json_response(true),
            )
        };
        let app = Router::new()
            .nest_service("/mcp", service)
            .layer(axum::middleware::from_fn_with_state(
                String::new(),
                super::super::require_operation_scope,
            ))
            .layer(Extension(super::super::Principal {
                subject: "fixture".into(),
                scopes: ["lvk:read".into()].into(),
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"query_repository","arguments":{}}});
        let body = request.to_string();
        client.write_all(format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nMCP-Protocol-Version: 2025-03-26\r\nContent-Length: {}\r\n\r\n{body}",
            body.len(),
        ).as_bytes()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), probe.started.notified())
            .await
            .unwrap();
        assert_eq!(probe.slots.available_permits(), 0);

        drop(client);
        tokio::time::timeout(Duration::from_secs(2), probe.cancelled.notified())
            .await
            .expect("disconnect must reach the detached worker before its timeout");
        let _slot = tokio::time::timeout(Duration::from_secs(2), probe.slots.acquire())
            .await
            .expect("worker slot should reopen")
            .unwrap();
        server.abort();
    }

    #[tokio::test]
    async fn repository_read_remote_and_native_share_schema_cursor_and_output_budget() {
        use axum::{
            body::{Body, to_bytes},
            http::Request as HttpRequest,
        };
        use tower::ServiceExt;

        let (repo, fixture, ids) = fixture().await;
        let text = "é🐱\t\u{1f}".repeat(16_000);
        fs::write(repo.path().join("wide.txt"), &text).unwrap();
        git(repo.path(), &["switch", "main"]);
        git(repo.path(), &["add", "wide.txt"]);
        git(repo.path(), &["commit", "-m", "wide line"]);

        let (mut remote, auth, provider) = super::super::tests::fixture().await;
        remote.pool = fixture.pool.clone();
        let external = super::super::environment_tests::serve(remote, auth).await;

        let access_dir = tempfile::tempdir().unwrap();
        let access_pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        let access = server_access::test_support::access(
            access_pool,
            access_dir.path().to_owned(),
            json!({"keys":[]}),
        )
        .await;
        let token = server_access::test_support::internal_token(&access);
        let native = access.layer(super::super::access_router(
            fixture.pool,
            None,
            None,
            access.clone(),
            None,
        ));
        let native_rpc = |method, params| {
            let native = native.clone();
            let request = HttpRequest::post(super::super::native_issue::PATH)
                .header("host", "localhost")
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .header("mcp-protocol-version", "2025-03-26")
                .header("x-lvk-internal-token", &token)
                .body(Body::from(
                    json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string(),
                ))
                .unwrap();
            async move {
                let response = native.oneshot(request).await.unwrap();
                assert_eq!(response.status(), 200);
                let body = to_bytes(response.into_body(), 1_000_000).await.unwrap();
                let envelope: Value = serde_json::from_slice(&body).unwrap();
                assert!(envelope.get("error").is_none(), "{envelope}");
                (body.len(), envelope["result"].clone())
            }
        };

        let (_, native_tools) = native_rpc("tools/list", json!({})).await;
        let (status, remote_tools) = external.rpc("valid", "tools/list", json!({})).await;
        assert_eq!(status, 200);
        let query = |tools: &Value| {
            tools
                .as_array()
                .unwrap()
                .iter()
                .find(|tool| tool["name"] == "query_repository")
                .unwrap()
                .clone()
        };
        assert_eq!(
            query(&native_tools["tools"])["inputSchema"],
            query(&remote_tools["result"]["tools"])["inputSchema"]
        );

        let mut request = json!({
            "project_id":ids["project_id"],"repository_id":ids["repository_id"],
            "target":{"mode":"commit","ref":"main"},
            "operation":{"kind":"read","path":"wide.txt","start_line":1,"end_line":201}
        });
        let mut restored = String::new();
        for page in 0..8 {
            let (wire, native) = native_rpc(
                "tools/call",
                json!({"name":"query_repository","arguments":request}),
            )
            .await;
            let remote = external
                .call("valid", "query_repository", request.clone())
                .await;
            assert_eq!(native["isError"], false, "{native}");
            assert_eq!(remote["isError"], false, "{remote}");
            let result = &native["structuredContent"];
            for field in [
                "items",
                "revision",
                "next_cursor",
                "complete",
                "search_complete",
                "stop_reason",
            ] {
                assert_eq!(result[field], remote["structuredContent"][field], "{field}");
            }
            let size = result.to_string().len();
            assert!(size <= git::repository_read::OUTPUT);
            assert!(wire > size);
            let item = &result["items"][0];
            assert_eq!(item["range_index"], 1);
            assert_eq!(item["actual_start_line"], 1);
            if page == 0 {
                assert_eq!(result["stop_reason"], "output_byte_limit");
                println!(
                    "repository_read first result: {size} structured bytes, {wire} native wire bytes"
                );
            }
            restored.push_str(item["lines"][0].as_str().unwrap());
            let Some(next) = result["next_cursor"].as_str() else {
                assert_eq!(result["complete"], true);
                break;
            };
            request["cursor"] = json!(next);
        }
        assert_eq!(restored, text);

        if let Some(binary) = std::env::var_os("LVK_TEST_STDIO_BINARY") {
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let app = native.clone();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let token_file = access_dir.path().join("stdio.token");
            fs::write(&token_file, &token).unwrap();
            let mut child = tokio::process::Command::new(binary)
                .env("LVK_MCP_BACKEND_URL", base)
                .env("LVK_MCP_TOKEN_FILE", token_file)
                .env_remove("LVK_MCP_MEMBER_BEARER_FILE")
                .env_remove("VK_WORKSPACE_ID")
                .env_remove("VK_AGENT_RUN_ID")
                .env_remove("VK_RUN_ATTEMPT_ID")
                .kill_on_drop(true)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let mut input = child.stdin.take().unwrap();
            let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
            let mut first = request.clone();
            first.as_object_mut().unwrap().remove("cursor");
            let messages = [
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                    "protocolVersion":"2025-03-26","capabilities":{},
                    "clientInfo":{"name":"repository-read-test","version":"1"}
                }}),
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
                    "name":"query_repository","arguments":first
                }}),
            ];
            for (number, message) in messages.into_iter().enumerate() {
                input
                    .write_all(format!("{message}\n").as_bytes())
                    .await
                    .unwrap();
                input.flush().await.unwrap();
                let line =
                    tokio::time::timeout(std::time::Duration::from_secs(10), lines.next_line())
                        .await
                        .unwrap()
                        .unwrap()
                        .unwrap();
                let reply: Value = serde_json::from_str(&line).unwrap();
                assert!(reply.get("error").is_none(), "{reply}");
                if number == 1 {
                    assert_eq!(reply["result"]["isError"], false, "{reply}");
                    assert_eq!(
                        reply["result"]["structuredContent"]["stop_reason"],
                        "output_byte_limit"
                    );
                    println!("repository_read stdio wire bytes: {}", line.len() + 1);
                }
            }
            child.kill().await.unwrap();
            server.abort();
        }

        request["cursor"] = json!("foreign cursor");
        let (_, native) = native_rpc(
            "tools/call",
            json!({"name":"query_repository","arguments":request}),
        )
        .await;
        let remote = external.call("valid", "query_repository", request).await;
        assert_eq!(native["isError"], true);
        assert_eq!(remote["isError"], true);
        assert_eq!(
            native["structuredContent"]["error"]["category"],
            remote["structuredContent"]["error"]["category"]
        );
        provider.abort();
    }

    #[test]
    fn remote_catalogue_has_read_only_typed_tool() {
        let t = tools().remove(0);
        assert_eq!(t.name, "query_repository");
        let value = serde_json::to_value(t).unwrap();
        assert_eq!(value["annotations"]["readOnlyHint"], true);
        let description = value["description"].as_str().unwrap();
        assert!(description.contains("structuredContent"));
        assert!(description.contains("再エスケープ"));
        let schema = &value["inputSchema"]["$defs"]["Request"];
        for field in [
            "project_id",
            "repository_id",
            "target",
            "operation",
            "cursor",
            "expected_revision",
        ] {
            assert!(schema["properties"].get(field).is_some());
        }
        let variants = value["inputSchema"]["$defs"]["Operation"]["oneOf"]
            .as_array()
            .unwrap();
        let grep = variants
            .iter()
            .find(|variant| variant["properties"]["kind"]["const"] == "grep")
            .unwrap();
        assert_eq!(grep["properties"]["context_lines"]["maximum"], 2);
        let read = variants
            .iter()
            .find(|variant| variant["properties"]["kind"]["const"] == "read")
            .unwrap();
        assert!(read["properties"]["ranges"].get("maxItems").is_none());
        assert!(
            read["description"]
                .as_str()
                .unwrap()
                .contains("UTF-8 byte span")
        );
    }
}
