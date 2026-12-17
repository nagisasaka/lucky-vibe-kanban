//! Exercise the real external HTTP MCP router with a local mock introspection provider.
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use super::{
    environment::{Environment, RuntimeAccessSettings},
    *,
};

pub(super) struct Http {
    pub(super) base: String,
    pub(super) task: tokio::task::JoinHandle<()>,
}
impl Drop for Http {
    fn drop(&mut self) {
        self.task.abort();
    }
}
pub(super) async fn serve(remote: Remote, auth: Auth) -> Http {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task =
        tokio::spawn(async move { axum::serve(listener, router(remote, auth)).await.unwrap() });
    Http { base, task }
}
impl Http {
    pub(super) async fn rpc(&self, token: &str, method: &str, params: Value) -> (u16, Value) {
        let response = reqwest::Client::new()
            .post(format!("{}/mcp", self.base))
            .header("Host", "lvk.example")
            .header("Accept", "application/json, text/event-stream")
            .bearer_auth(token)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = response.bytes().await.unwrap();
        (
            status,
            if bytes.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&bytes).unwrap()
            },
        )
    }
    pub(super) async fn call(&self, token: &str, name: &str, input: Value) -> Value {
        let (status, body) = self
            .rpc(token, "tools/call", json!({"name":name,"arguments":input}))
            .await;
        assert_eq!(status, 200, "{body}");
        assert!(body.get("error").is_none(), "{body}");
        body["result"].clone()
    }
    pub(super) async fn value(&self, name: &str, input: Value) -> Value {
        let result = self.call("runtime", name, input).await;
        assert_ne!(result["isError"], true, "{result}");
        result["structuredContent"].clone()
    }
    pub(super) async fn settle(&self, request: Uuid) -> Value {
        self.settle_project(Uuid::from_u128(1), request).await
    }
    pub(super) async fn settle_project(&self, project: Uuid, request: Uuid) -> Value {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let result = self
                    .call(
                        "runtime",
                        "get_operation",
                        json!({"project_id":project,"request_id":request}),
                    )
                    .await;
                let receipt = &result["structuredContent"];
                if let Some(status) = receipt["status"].as_str() {
                    if !matches!(status, "accepted" | "running") {
                        return receipt.clone();
                    }
                } else {
                    panic!("Expected an operation receipt: {result}");
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap()
    }
}
pub(super) fn settings(root: &Path) -> RuntimeAccessSettings {
    RuntimeAccessSettings {
        file_roots: vec![root.into()],
        ..Default::default()
    }
}
pub(super) async fn runtime_fixture() -> (Remote, Auth, tokio::task::JoinHandle<()>) {
    let (mut remote, auth, provider) = tests::fixture().await;
    remote.pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::migrate!("../db/migrations")
        .run(&remote.pool)
        .await
        .unwrap();
    for id in [1, 2] {
        sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'Runtime fixture',?)")
            .bind(Uuid::from_u128(id))
            .bind(format!("TEST{id}"))
            .execute(&remote.pool)
            .await
            .unwrap();
    }
    (remote, auth, provider)
}
fn project(mut input: Value) -> Value {
    input["project_id"] = json!(Uuid::from_u128(1));
    input
}
async fn change(http: &Http, action: &str, path: &Path, extra: Value) -> Value {
    let id = Uuid::new_v4();
    let mut a = project(
        json!({"action":action,"path":path,"request_id":id,"purpose":"isolated file operation"}),
    );
    a.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    http.value("change_filesystem", a.clone()).await;
    let result = http.settle(id).await;
    let repeated = http.value("change_filesystem", a).await;
    assert_eq!(repeated["operation_id"], result["operation_id"]);
    result
}

#[tokio::test]
async fn environment_http_catalog_scopes_projects_and_toggle_matrix() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("log"), "hello").unwrap();
    for files_enabled in [false, true] {
        for execution_enabled in [false, true] {
            let (mut remote, auth, provider) = runtime_fixture().await;
            let s = RuntimeAccessSettings {
                files_enabled,
                execution_enabled,
                ..settings(dir.path())
            };
            remote.environment = Some(Arc::new(Environment::new(s).unwrap()));
            let http = serve(remote, auth).await;
            let (_, catalog) = http.rpc("runtime", "tools/list", json!({})).await;
            let tools = catalog["result"]["tools"].as_array().unwrap();
            for obsolete in [
                "read_runtime_path",
                "change_runtime_path",
                "read_runtime_file",
                "list_runtime_files",
                "list_processes",
                "inspect_process",
                "read_process_output",
            ] {
                assert!(!tools.iter().any(|t| t["name"] == obsolete));
            }
            let read = tools
                .iter()
                .find(|t| t["name"] == "query_filesystem")
                .unwrap();
            assert_eq!(
                read["inputSchema"]["properties"]["action"]["enum"],
                json!(["list", "read", "glob", "grep"])
            );
            assert_eq!(
                read["_meta"]["securitySchemes"][0]["scopes"],
                json!(["lvk:read", "lvk:runtime:read"])
            );
            let change_tool = tools
                .iter()
                .find(|t| t["name"] == "change_filesystem")
                .unwrap();
            assert_eq!(
                change_tool["_meta"]["securitySchemes"][0]["scopes"],
                json!(["lvk:read", "lvk:runtime:read", "lvk:write"])
            );
            assert_eq!(
                read["inputSchema"]["properties"]["max_bytes"]["maximum"],
                524288
            );
            assert_eq!(
                read["inputSchema"]["properties"]["max_bytes"]["default"],
                16384
            );
            assert_eq!(
                http.value("get_settings", json!({"scope":"runtime"})).await["settings"]["files_enabled"],
                files_enabled
            );
            for (token, name, expected) in [
                ("revoked", "get_settings", 401),
                ("read-only", "get_settings", 403),
                ("runtime-read", "run_process", 403),
                ("runtime-read", "change_filesystem", 403),
                ("valid", "change_filesystem", 403),
                ("runtime-files", "run_process", 403),
            ] {
                assert_eq!(
                    http.rpc(token, "tools/call", json!({"name":name,"arguments":if name=="get_settings" {json!({"scope":"runtime"})}else{json!({})}}))
                        .await
                        .0,
                    expected
                );
            }
            let read = project(json!({"action":"read","path":dir.path().join("log")}));
            assert_eq!(
                http.call("runtime", "query_filesystem", read.clone()).await["isError"] == true,
                !files_enabled
            );
            let mut denied = read;
            denied["project_id"] = json!(Uuid::from_u128(106));
            assert_eq!(
                http.call("runtime", "query_filesystem", denied).await["isError"],
                true
            );
            if files_enabled {
                http.value(
                    "query_filesystem",
                    project(json!({"action":"list","path":dir.path()})),
                )
                .await;
                let path = dir.path().join("written");
                let file_scope = project(
                    json!({"request_id":Uuid::new_v4(),"purpose":"write scope without execute scope","action":"write","path":path,"content":"scope"}),
                );
                assert_ne!(
                    http.call("runtime-files", "change_filesystem", file_scope)
                        .await["isError"],
                    true
                );
                assert_eq!(
                    change(&http, "write", &path, json!({"content":"new"})).await["result"]["status"],
                    "written"
                );
                assert_eq!(
                    change(&http, "delete", &path, json!({})).await["result"]["status"],
                    "deleted"
                );
            } else {
                assert_eq!(http.call("runtime","change_filesystem",project(json!({"request_id":Uuid::new_v4(),"purpose":"denied","action":"write","path":dir.path().join("denied"),"content":"x"}))).await["isError"],true);
            }
            let req = Uuid::new_v4();
            let launch = project(
                json!({"request_id":req,"purpose":"matrix","executable":"/bin/echo","args":["hello"],"cwd":dir.path(),"wait":false,"lifetime_seconds":5}),
            );
            let result = http.call("runtime", "run_process", launch).await;
            if execution_enabled {
                assert_ne!(result["isError"], true, "{result}");
                assert_eq!(http.settle(req).await["status"], "succeeded");
            } else {
                assert_eq!(result["isError"], true);
            }
            assert_eq!(
                http.call(
                    "runtime",
                    "observe_process",
                    project(json!({"action":"list"}))
                )
                .await["isError"]
                    == true,
                !execution_enabled
            );
            provider.abort();
        }
    }
}

#[tokio::test]
async fn environment_http_legacy_file_receipts_and_operation_conflicts() {
    let (mut remote, auth, provider) = runtime_fixture().await;
    let dir = tempfile::tempdir().unwrap();
    remote.environment = Some(Arc::new(Environment::new(settings(dir.path())).unwrap()));
    let project_id = Uuid::from_u128(1);
    let id = Uuid::new_v4();
    let path = dir.path().join("old");
    let input =
        json!({"action":"write","path":path,"request_id":id,"purpose":"fixture","content":"old"});
    let owner = remote.principal_key(&Principal {
        subject: remote.config.owner_subject.clone(),
        scopes: Default::default(),
    });
    let store = remote.operations();
    let saved = store
        .submit(
            owner,
            id,
            project_id,
            "change_runtime_path".into(),
            json!({"project_id":project_id,"arguments":input}),
            json!({}),
            |_| async { ("succeeded", json!({"status":"written"})) },
        )
        .await
        .unwrap();
    let foreign = Uuid::new_v4();
    store
        .admit(
            "another-owner",
            foreign,
            project_id,
            "change_runtime_path",
            &json!({}),
            &json!({}),
        )
        .await
        .unwrap();
    let http = serve(remote, auth).await;
    for retired in ["read_runtime_path", "change_runtime_path"] {
        let (status, body) = http
            .rpc(
                "runtime",
                "tools/call",
                json!({"name":retired,"arguments":{}}),
            )
            .await;
        assert_eq!(status, 200);
        assert_eq!(body["error"]["message"], "Unknown tool", "{body}");
    }

    let receipt = http.settle(id).await;
    assert_eq!(receipt["operation_id"], json!(saved.id));
    assert_eq!(receipt["operation"], "change_runtime_path");
    assert_eq!(receipt["status"], "succeeded");
    for (token, receipt_project, request, category) in [
        ("valid", project_id, id, "permission"),
        ("runtime", Uuid::from_u128(2), id, "not_found"),
        ("runtime", project_id, foreign, "not_found"),
    ] {
        let denied = http
            .call(
                token,
                "get_operation",
                json!({"project_id":receipt_project,"request_id":request}),
            )
            .await;
        assert_eq!(
            denied["structuredContent"]["error"]["category"], category,
            "{denied}"
        );
    }
    let conflict = http
        .call("runtime", "change_filesystem", project(input))
        .await;
    assert_eq!(
        conflict["structuredContent"]["error"]["category"], "conflict",
        "{conflict}"
    );
    assert!(!path.exists());
    assert_eq!(http.settle(id).await["operation_id"], json!(saved.id));

    let mut write = project(
        json!({"action":"write","path":path,"request_id":Uuid::new_v4(),"purpose":"fixture","content":"new"}),
    );
    let receipt = http.value("change_filesystem", write.clone()).await;
    let repeated = http.value("change_filesystem", write.clone()).await;
    assert_eq!(receipt["operation_id"], repeated["operation_id"]);
    assert_eq!(receipt["operation"], "change_filesystem");
    let denied = http
        .call(
            "valid",
            "get_operation",
            json!({"request_id":write["request_id"]}),
        )
        .await;
    assert_eq!(
        denied["structuredContent"]["error"]["category"],
        "permission"
    );
    write["content"] = json!("different");
    let conflict = http.call("runtime", "change_filesystem", write).await;
    assert_eq!(
        conflict["structuredContent"]["error"]["category"], "conflict",
        "{conflict}"
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), "new");
    provider.abort();
}

#[tokio::test]
async fn environment_http_search_authorizes_each_cursor_page() {
    let (mut remote, auth, provider) = runtime_fixture().await;
    let dir = tempfile::tempdir().unwrap();
    let search_root = dir.path().join("logs");
    std::fs::create_dir(&search_root).unwrap();
    for name in ["first.log", "second.log"] {
        std::fs::write(search_root.join(name), "match\n").unwrap();
    }
    let mut config = settings(dir.path());
    let pool = remote.pool.clone();
    sqlx::query("INSERT INTO runtime_access_settings(id,revision,settings) VALUES(1,1,?)")
        .bind(serde_json::to_string(&config).unwrap())
        .execute(&pool)
        .await
        .unwrap();
    remote.environment = Some(Arc::new(Environment::managed(pool.clone())));
    let http = serve(remote, auth).await;
    let mut args = project(json!({
        "action":"glob","path":search_root,"filter":{"glob":"*.log"},"limit":1
    }));
    let first = http.value("query_filesystem", args.clone()).await;
    assert!(first["next_cursor"].is_string(), "{first}");
    args["cursor"] = first["next_cursor"].clone();
    let second = http.value("query_filesystem", args.clone()).await;
    assert!(second["next_cursor"].is_null(), "{second}");
    assert_eq!(second["complete"], true);
    assert_eq!(
        http.rpc(
            "valid",
            "tools/call",
            json!({"name":"query_filesystem","arguments":args})
        )
        .await
        .0,
        403
    );
    for project_id in [Uuid::from_u128(2), Uuid::from_u128(106)] {
        let mut other_project = args.clone();
        other_project["project_id"] = json!(project_id);
        assert_eq!(
            http.call("runtime", "query_filesystem", other_project)
                .await["isError"],
            true
        );
    }

    for (enabled, root) in [(false, dir.path()), (true, search_root.as_path())] {
        config.files_enabled = enabled;
        config.file_roots = vec![root.to_owned()];
        sqlx::query("UPDATE runtime_access_settings SET revision=revision+1,settings=? WHERE id=1")
            .bind(serde_json::to_string(&config).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            http.call("runtime", "query_filesystem", args.clone()).await["isError"],
            true
        );
    }
    // A change in allowed root invalidates continuation even when the same path
    // is still granted. A new search for that path remains available.
    args.as_object_mut().unwrap().remove("cursor");
    assert!(http.value("query_filesystem", args).await["next_cursor"].is_string());
    provider.abort();
}

#[tokio::test]
async fn environment_http_listing_continues_beyond_one_hundred_thousand_entries() {
    let (mut remote, auth, provider) = runtime_fixture().await;
    let dir = tempfile::tempdir().unwrap();
    for index in 0..100_002 {
        std::fs::File::create(dir.path().join(format!("{index:06}"))).unwrap();
    }
    remote.environment = Some(Arc::new(Environment::new(settings(dir.path())).unwrap()));
    let http = serve(remote, auth).await;
    let mut args = project(json!({"action":"list","path":dir.path()}));
    let first = http.value("query_filesystem", args.clone()).await;
    assert_eq!(first["total"], 100_002);
    assert_eq!(first["entries"].as_array().unwrap().len(), 100);
    assert_eq!(first["next_offset"], 100);

    args["limit"] = json!(500);
    args["offset"] = json!(99_501);
    args["snapshot"] = first["snapshot"].clone();
    let page = http.value("query_filesystem", args.clone()).await;
    assert_eq!(page["entries"].as_array().unwrap().len(), 500);
    assert_eq!(page["entries"][499]["name"], "100000");
    assert_eq!(page["next_offset"], 100_001);

    args["offset"] = page["next_offset"].clone();
    let last = http.value("query_filesystem", args.clone()).await;
    assert_eq!(last["entries"], json!([{"name":"100001","kind":"file"}]));
    assert!(last["next_offset"].is_null());
    args["limit"] = json!(501);
    args["offset"] = json!(99_501);
    assert_eq!(
        http.value("query_filesystem", args).await["entries"]
            .as_array()
            .unwrap()
            .len(),
        500
    );
    provider.abort();
}

#[tokio::test]
async fn environment_http_large_write_respects_shared_request_limit_and_expected() {
    use std::io::Read;

    let (mut remote, auth, provider) = runtime_fixture().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, "old version").unwrap();
    let mut original = std::fs::File::open(&path).unwrap();
    remote.environment = Some(Arc::new(Environment::new(settings(dir.path())).unwrap()));
    let http = serve(remote, auth).await;
    let read = http
        .value(
            "query_filesystem",
            project(json!({"action":"read","path":path})),
        )
        .await;
    let snapshot = read["snapshot"].clone();
    let content = "x".repeat(600 * 1024);
    let receipt = change(
        &http,
        "write",
        &path,
        json!({"content":content,"expected":snapshot}),
    )
    .await;
    assert_eq!(receipt["status"], "succeeded", "{receipt}");
    assert_eq!(receipt["result"]["bytes"], content.len());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
    let mut old = String::new();
    original.read_to_string(&mut old).unwrap();
    assert_eq!(old, "old version");

    let stale = change(
        &http,
        "write",
        &path,
        json!({"content":"stale","expected":snapshot}),
    )
    .await;
    assert_eq!(stale["result"]["error"]["category"], "conflict", "{stale}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), content);

    let oversized = project(json!({
        "action":"write","path":path,"request_id":Uuid::new_v4(),"purpose":"shared HTTP limit",
        "content":"x".repeat(4 * 1024 * 1024)
    }));
    let (status, _) = http
        .rpc(
            "runtime",
            "tools/call",
            json!({"name":"change_filesystem","arguments":oversized}),
        )
        .await;
    assert_eq!(status, 413);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
    provider.abort();
}

#[tokio::test]
async fn environment_http_workspace_paths_file_changes_and_launch() {
    let (mut remote, auth, provider) = runtime_fixture().await;
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    let checkout = workspace.join("placed-repo");
    let sibling = dir.path().join("sibling");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&sibling).unwrap();
    let alias = sibling.join("workspace-alias");
    std::os::unix::fs::symlink(&workspace, &alias).unwrap();
    let workspace_id = Uuid::new_v4();
    sqlx::query("INSERT INTO workspaces(id,branch,container_ref) VALUES(?,'fixture',?)")
        .bind(workspace_id)
        .bind(alias.to_str().unwrap())
        .execute(&remote.pool)
        .await
        .unwrap();
    let registered = sibling.join("registered");
    for (name, repo_path, placement) in [
        ("repo", registered.clone(), "placed-repo"),
        ("other", sibling.join("other"), "other-repo"),
    ] {
        let repo = git2::Repository::init(&repo_path).unwrap();
        let signature = git2::Signature::now("Fixture", "fixture@localhost").unwrap();
        let tree = repo
            .find_tree(repo.index().unwrap().write_tree().unwrap())
            .unwrap();
        repo.commit(Some("HEAD"), &signature, &signature, "fixture", &tree, &[])
            .unwrap();
        repo.worktree(placement, &workspace.join(placement), None)
            .unwrap();

        let repo_id = Uuid::new_v4();
        sqlx::query("INSERT INTO repos(id,path,name,display_name) VALUES(?,?,?,?)")
            .bind(repo_id)
            .bind(repo_path.to_str().unwrap())
            .bind(name)
            .bind(name)
            .execute(&remote.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO workspace_repos(id,workspace_id,repo_id,target_branch,worktree_name) VALUES(?,?,?,'main',?)")
            .bind(Uuid::new_v4())
            .bind(workspace_id)
            .bind(repo_id)
            .bind(placement)
            .execute(&remote.pool)
            .await
            .unwrap();
    }
    std::fs::write(checkout.join("source"), "source").unwrap();
    remote.environment = Some(Arc::new(Environment::new(settings(dir.path())).unwrap()));
    let pool = remote.pool.clone();
    let http = serve(remote, auth).await;
    let detail = http
        .value("get_workspace", json!({"workspace_id":workspace_id}))
        .await;
    let reported_root = Path::new(detail["workspace_root"].as_str().unwrap());
    assert_eq!(reported_root, workspace.canonicalize().unwrap());
    assert_eq!(detail["repositories"].as_array().unwrap().len(), 2);
    let checkout = reported_root.join("placed-repo");
    let content = http
        .value(
            "query_filesystem",
            project(json!({"action":"read","path":checkout.join("source")})),
        )
        .await;
    assert_eq!(content["content"], "source");
    for (action, path, extra) in [
        ("write", checkout.join("source"), json!({"content":"bad"})),
        ("write", checkout.join("new"), json!({"content":"bad"})),
        (
            "write",
            reported_root.join("other-repo/new"),
            json!({"content":"bad"}),
        ),
        ("delete", checkout.join("source"), json!({})),
        ("delete", checkout.clone(), json!({"recursive":true})),
        ("delete", workspace.clone(), json!({"recursive":true})),
        ("delete", dir.path().into(), json!({"recursive":true})),
    ] {
        let receipt = change(&http, action, &path, extra).await;
        assert_eq!(receipt["status"], "failed");
        assert_eq!(receipt["result"]["error"]["category"], "permission");
    }
    let local = reported_root.join(".lvk/local");
    std::fs::create_dir_all(&local).unwrap();
    let file = local.join("AGENTS-ja.md");
    assert_eq!(
        change(&http, "write", &file, json!({"content":"original"})).await["status"],
        "succeeded"
    );
    let snapshot = http
        .value(
            "query_filesystem",
            project(json!({"action":"read","path":file})),
        )
        .await["snapshot"]
        .clone();
    let updated = change(
        &http,
        "write",
        &file,
        json!({"content":"共同編集","expected":snapshot.clone()}),
    )
    .await;
    assert_eq!(updated["status"], "succeeded");
    let listed = http
        .value(
            "query_filesystem",
            project(json!({"action":"list","path":local})),
        )
        .await;
    assert_eq!(listed["entries"][0]["name"], "AGENTS-ja.md");
    let readback = http
        .value(
            "query_filesystem",
            project(json!({"action":"read","path":file})),
        )
        .await;
    assert_eq!(readback["content"], "共同編集");
    println!(
        "MCP HTTP: workspace_root={}, repositories={}, .lvk/local entry={}, edit={}, readback={}, both worktree writes denied (permission)",
        detail["workspace_root"],
        detail["repositories"].as_array().unwrap().len(),
        listed["entries"][0]["name"],
        updated["status"],
        readback["content"],
    );
    std::fs::write(&file, "changed").unwrap();
    assert_eq!(
        change(
            &http,
            "write",
            &file,
            json!({"content":"stale","expected":snapshot})
        )
        .await["status"],
        "failed"
    );
    for path in [
        workspace.join("AGENTS.md"),
        registered.join("source"),
        registered.join(".git/fixture"),
    ] {
        assert_eq!(
            change(&http, "write", &path, json!({"content":"allowed"})).await["status"],
            "succeeded"
        );
    }
    assert_eq!(
        change(&http, "delete", &file, json!({})).await["result"]["status"],
        "deleted"
    );
    assert_eq!(
        change(&http, "delete", &local, json!({})).await["result"]["status"],
        "deleted"
    );
    assert_eq!(
        change(&http, "delete", &sibling.join("missing"), json!({})).await["result"]["status"],
        "not_found"
    );
    db::models::workspace_assignment::Assignment::assign(
        &pool,
        workspace_id,
        Uuid::new_v4(),
        Uuid::new_v4(),
    )
    .await
    .unwrap();
    std::fs::create_dir(&local).unwrap();
    for path in [workspace.join("AGENTS.md"), local.join("new.txt")] {
        let blocked = change(&http, "write", &path, json!({"content":"denied"})).await;
        assert_eq!(blocked["result"]["error"]["category"], "permission");
    }
    assert!(!local.join("new.txt").exists());
    assert_eq!(
        std::fs::read_to_string(workspace.join("AGENTS.md")).unwrap(),
        "allowed"
    );
    std::os::unix::fs::symlink(&checkout, sibling.join("alias")).unwrap();
    assert_eq!(
        http.call(
            "runtime",
            "query_filesystem",
            project(json!({"action":"read","path":sibling.join("alias/source")}))
        )
        .await["isError"],
        true
    );
    assert_eq!(
        change(
            &http,
            "write",
            &sibling.join("alias/source"),
            json!({"content":"bad"})
        )
        .await["status"],
        "failed"
    );
    for path in [
        PathBuf::from("relative"),
        dir.path().join("../outside"),
        PathBuf::from("/outside-file-roots"),
    ] {
        assert_eq!(
            http.call(
                "runtime",
                "query_filesystem",
                project(json!({"action":"read","path":path}))
            )
            .await["isError"],
            true
        );
    }
    for (cwd, success) in [
        (sibling.as_path(), true),
        (dir.path(), true),
        (workspace.as_path(), false),
        (sibling.join("alias").as_path(), false),
    ] {
        let id = Uuid::new_v4();
        let result = http.call("runtime","run_process",project(json!({"request_id":id,"purpose":"Workspace boundary","executable":"/bin/echo","cwd":cwd,"wait":false,"lifetime_seconds":5}))).await;
        assert_eq!(result["isError"], !success);
        assert_eq!(http.settle(id).await["status"] == "succeeded", success);
    }
    let request = Uuid::new_v4();
    // Execution file writes are allowed, including inline source. File-root controls do not sandbox them.
    http.value("run_process",project(json!({"request_id":request,"purpose":"permitted command side effect","executable":"/bin/sh","args":["-c","printf command > command-file"],"cwd":&sibling,"wait":false,"lifetime_seconds":5}))).await;
    assert_eq!(http.settle(request).await["status"], "succeeded");
    tokio::time::timeout(Duration::from_secs(3), async {
        while !sibling.join("command-file").exists() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let moving = Uuid::new_v4();
    http.value("run_process",project(json!({"request_id":moving,"purpose":"post-launch cwd is not monitored","executable":"/bin/sh","args":["-c","cd \"$1\"; exec /bin/sleep 30","fixture",workspace.to_str().unwrap()],"cwd":sibling,"wait":false,"lifetime_seconds":35}))).await;
    let moving = http.settle(moving).await["result"].clone();
    let identity = moving["identity"].as_str().unwrap();
    let _cleanup = environment_process::TestProcessCleanup::new(identity).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let observed = http
                .value(
                    "observe_process",
                    project(json!({"action":"inspect","identity":identity})),
                )
                .await;
            if observed["cwd"] == json!(workspace) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let stopping = Uuid::new_v4();
    let stopped = http
        .value(
            "stop_process",
            project(
                json!({"request_id":stopping,"purpose":"stop after chdir","identity":identity}),
            ),
        )
        .await;
    assert_eq!(stopped["status"], "succeeded");
    assert_eq!(stopped["result"]["stopped"], true);
    assert_eq!(
        std::fs::read_to_string(checkout.join("source")).unwrap(),
        "source"
    );
    assert_eq!(
        change(&http, "delete", &sibling, json!({"recursive":true})).await["result"]["status"],
        "deleted"
    );
    assert!(workspace.exists());
    provider.abort();
}

#[tokio::test]
async fn environment_http_multi_repo_placements_and_shared_file_roots() {
    let (mut remote, auth, provider) = runtime_fixture().await;
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    let placed = workspace.join("placed");
    let missing = workspace.join("default-checkout");
    let shared = dir
        .path()
        .join("project-shared")
        .join(Uuid::from_u128(1).to_string());
    std::fs::create_dir_all(&placed).unwrap();
    std::fs::create_dir_all(shared.join("cache")).unwrap();
    std::fs::create_dir_all(shared.join("persistent")).unwrap();
    std::os::unix::fs::symlink(&shared, workspace.join("shared-link")).unwrap();
    let workspace_id = Uuid::new_v4();
    sqlx::query("INSERT INTO workspaces(id,branch,container_ref) VALUES(?,'fixture',?)")
        .bind(workspace_id)
        .bind(workspace.to_str().unwrap())
        .execute(&remote.pool)
        .await
        .unwrap();
    for (name, placement) in [
        ("different-name", Some("placed")),
        ("default-checkout", None),
    ] {
        let repo_id = Uuid::new_v4();
        sqlx::query("INSERT INTO repos(id,path,name,display_name) VALUES(?,?,?,?)")
            .bind(repo_id)
            .bind(dir.path().join(name).to_str().unwrap())
            .bind(name)
            .bind(name)
            .execute(&remote.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO workspace_repos(id,workspace_id,repo_id,target_branch,worktree_name) VALUES(?,?,?,'main',?)")
            .bind(Uuid::new_v4())
            .bind(workspace_id)
            .bind(repo_id)
            .bind(placement)
            .execute(&remote.pool)
            .await
            .unwrap();
    }
    for (kind, ownership, usage) in [
        ("direct_folder", "external", "interactive"),
        ("worktree", "managed", "execution_only"),
    ] {
        let root = dir.path().join(usage);
        std::fs::create_dir(&root).unwrap();
        sqlx::query("INSERT INTO workspaces(id,branch,container_ref,workspace_kind,container_ownership,usage) VALUES(?,'fixture',?,?,?,?)")
            .bind(Uuid::new_v4())
            .bind(root.to_str().unwrap())
            .bind(kind)
            .bind(ownership)
            .bind(usage)
            .execute(&remote.pool)
            .await
            .unwrap();
    }
    let mut access = settings(dir.path());
    access.file_roots = vec![
        workspace.clone(),
        shared.clone(),
        dir.path().join("interactive"),
        dir.path().join("execution_only"),
    ];
    remote.environment = Some(Arc::new(Environment::new(access).unwrap()));
    let http = serve(remote, auth).await;

    for path in [
        placed,
        missing,
        workspace.clone(),
        dir.path().join("interactive"),
        dir.path().join("execution_only"),
    ] {
        let receipt = change(&http, "delete", &path, json!({"recursive":true})).await;
        assert_eq!(
            receipt["result"]["error"]["category"], "permission",
            "{receipt}"
        );
    }
    assert_eq!(
        change(
            &http,
            "write",
            &workspace.join("notes"),
            json!({"content":"shared notes"})
        )
        .await["status"],
        "succeeded"
    );
    for kind in ["cache", "persistent"] {
        let file = shared.join(kind).join("notes");
        for content in ["first", "updated"] {
            assert_eq!(
                change(&http, "write", &file, json!({"content":content})).await["status"],
                "succeeded"
            );
            assert_eq!(
                http.value(
                    "query_filesystem",
                    project(json!({"action":"read","path":file}))
                )
                .await["content"],
                content
            );
        }
        assert_eq!(
            change(&http, "delete", &file, json!({})).await["result"]["status"],
            "deleted"
        );
    }
    let alias = workspace.join("shared-link/cache/notes");
    assert_eq!(
        change(&http, "write", &alias, json!({"content":"denied"})).await["status"],
        "failed"
    );
    let outside = dir.path().join("registered/.git/config");
    assert_eq!(
        http.call("runtime", "change_filesystem", project(json!({"request_id":Uuid::new_v4(),"purpose":"file root","action":"write","path":outside,"content":"denied"}))).await["isError"],
        true
    );
    provider.abort();
}

#[tokio::test]
#[ignore = "96 MiB measurement; run alone so RSS excludes other tests"]
async fn environment_http_grep_large_log_measurement() {
    use std::{
        fs::{File, OpenOptions},
        io::{BufWriter, Write},
        time::Instant,
    };

    fn memory_kib(field: &str) -> u64 {
        std::fs::read_to_string("/proc/self/status")
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix(field))
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap()
    }

    const LINE_BYTES: usize = 256;
    const LINES: usize = 96 * 1024 * 1024 / LINE_BYTES;
    let late = LINES * 9 / 10;
    let expected: Vec<_> = [1, LINES / 2]
        .into_iter()
        .chain(late..late + 60)
        .chain([LINES])
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.log");
    {
        let mut file = BufWriter::new(File::create(&path).unwrap());
        let mut plain = [b'x'; LINE_BYTES];
        plain[LINE_BYTES - 1] = b'\n';
        let mut matching = plain;
        let prefix = "α needle ";
        matching[..prefix.len()].copy_from_slice(prefix.as_bytes());
        let mut hits = expected.iter().copied().peekable();
        for number in 1..=LINES {
            let line = if hits.next_if_eq(&number).is_some() {
                &matching
            } else {
                &plain
            };
            file.write_all(line).unwrap();
        }
        file.flush().unwrap();
    }

    let (mut remote, auth, provider) = runtime_fixture().await;
    remote.environment = Some(Arc::new(Environment::new(settings(dir.path())).unwrap()));
    let http = serve(remote, auth).await;
    let mut args = project(json!({
        "action":"grep","path":dir.path(),"query":r"\bneedle\b","syntax":"regex",
        "case_sensitive":true,"output":"content","context_lines":1
    }));
    let rss_before = memory_kib("VmRSS:");
    let peak_before = memory_kib("VmHWM:");
    let mut lines = Vec::new();
    let mut pages = Vec::new();
    loop {
        let start = Instant::now();
        let page = http.value("query_filesystem", args.clone()).await;
        pages.push(start.elapsed());
        for item in page["items"].as_array().unwrap() {
            assert_eq!(item["path"], "sample.log");
            assert_eq!(item["column"], 3);
            assert_eq!(item["end_column_exclusive"], 9);
            lines.push(item["line"].as_u64().unwrap() as usize);
        }
        if page["complete"] == true {
            assert_eq!(page["search_complete"], true);
            break;
        }
        assert!(page["next_cursor"].is_string(), "{page}");
        args["cursor"] = page["next_cursor"].clone();
        if pages.len() == 1 {
            // The continuation should finish the initial observed range.
            OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(b"needle\n")
                .unwrap();
        }
    }
    assert_eq!(lines, expected);
    assert_eq!(pages.len(), 4);

    args.as_object_mut().unwrap().remove("cursor");
    args["output"] = json!("count");
    let start = Instant::now();
    let count = http.value("query_filesystem", args.clone()).await;
    let count_time = start.elapsed();
    assert_eq!(count["items"][0]["count"], expected.len() + 1);
    assert_eq!(count["search_complete"], true);
    args["output"] = json!("files");
    let files = http.value("query_filesystem", args).await;
    assert_eq!(files["items"].as_array().unwrap().len(), 1);
    assert_eq!(files["items"][0]["path"], "sample.log");
    eprintln!(
        "96 MiB warm log; HTTP page times {pages:?}; count {count_time:?}; process RSS before {rss_before} KiB, high-water {peak_before} -> {} KiB",
        memory_kib("VmHWM:")
    );
    provider.abort();
}

#[tokio::test]
async fn environment_http_large_file_and_process_output_limits() {
    let (mut remote, auth, provider) = runtime_fixture().await;
    let dir = tempfile::tempdir().unwrap();
    remote.environment = Some(Arc::new(Environment::new(settings(dir.path())).unwrap()));
    let http = serve(remote, auth).await;
    for (bytes, encoding) in [
        (vec![b'x'; 524288], "utf-8"),
        (vec![255; 524288], "base64"),
        (vec![1; 524288], "utf-8"),
    ] {
        std::fs::write(dir.path().join("large"), bytes).unwrap();
        let args = project(json!({"action":"read","path":dir.path().join("large")}));
        assert_eq!(
            http.value("query_filesystem", args.clone()).await["bytes"],
            16384
        );
        let mut args = args;
        args["max_bytes"] = json!(524288);
        let response = http.call("runtime", "query_filesystem", args.clone()).await;
        assert_ne!(response["isError"], true, "{response}");
        let response_bytes = serde_json::to_vec(&response).unwrap().len();
        eprintln!("512 KiB {encoding} MCP response: {response_bytes} JSON bytes");
        assert!(response_bytes < 8 * 1024 * 1024);
        let read = &response["structuredContent"];
        assert_eq!(read["bytes"], 524288);
        assert_eq!(read["encoding"], encoding);
        if encoding == "base64" {
            assert_eq!(read["content"].as_str().unwrap().len(), 699052);
        }
        assert!(serde_json::to_vec(&read).unwrap().len() < 3200000);
        args["max_bytes"] = json!(524289);
        assert_eq!(
            http.call("runtime", "query_filesystem", args).await["isError"],
            true
        );
    }
    let id = Uuid::new_v4();
    http.value("run_process",project(json!({"request_id":id,"purpose":"output limit","executable":"/usr/bin/head","args":["-c","70000","/dev/zero"],"cwd":dir.path(),"wait":false,"lifetime_seconds":5}))).await;
    let run = http.settle(id).await["result"].clone();
    let args = project(
        json!({"action":"output","process_id":run["run_id"],"stream":"stdout","limit":65536}),
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let out = http.value("observe_process", args.clone()).await;
            if out["output"]["capture_state"] == "eof" {
                assert_eq!(out["output"]["text"].as_str().unwrap().len(), 65536);
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut args = args;
    args["limit"] = json!(65537);
    assert_eq!(
        http.value("observe_process", args).await["output"]["text"]
            .as_str()
            .unwrap()
            .len(),
        65536
    );
    provider.abort();
}

#[tokio::test]
async fn projectless_process_wait_observes_one_child_and_recovers_receipt() {
    let (mut remote, auth, provider) = runtime_fixture().await;
    let dir = tempfile::tempdir().unwrap();
    remote.environment = Some(Arc::new(Environment::new(settings(dir.path())).unwrap()));
    let http = serve(remote, auth).await;
    let request = Uuid::new_v4();
    let input = json!({"request_id":request,"executable":"pwd","purpose":"test"});
    let first = http.value("run_process", input.clone()).await;
    assert_eq!(first["wait_status"], "completed");
    assert_eq!(first["process"]["exit_code"], 0, "{first}");
    assert_eq!(first["process"]["stdout"]["text"], "/\n");
    assert!(first["project_id"].is_null());
    assert!(first["result"]["lifetime_seconds"].is_null());
    let mut explicit = input.clone();
    explicit["wait"] = json!(true);
    assert_eq!(
        http.call("runtime", "run_process", explicit).await["isError"],
        true
    );
    let replay = http.value("run_process", input).await;
    assert_eq!(first["result"]["run_id"], replay["result"]["run_id"]);
    let saved = http
        .value("get_operation", json!({"request_id":request}))
        .await;
    assert_eq!(first["operation_id"], saved["operation_id"]);
    assert!(saved.get("process").is_none());
    provider.abort();
}

#[tokio::test]
async fn run_process_reports_search_path_and_accepts_null_cwd_and_large_args() {
    let (mut remote, auth, provider) = runtime_fixture().await;
    let dir = tempfile::tempdir().unwrap();
    remote.environment = Some(Arc::new(Environment::new(settings(dir.path())).unwrap()));
    let http = serve(remote, auth).await;
    let failure = http
        .call(
            "runtime",
            "run_process",
            json!({
                "request_id":Uuid::new_v4(),"executable":format!("lvk-missing-{}", Uuid::new_v4()),
                "purpose":"Check bare command discovery failure"
            }),
        )
        .await;
    let diagnostic = &failure["structuredContent"];
    assert_eq!(failure["isError"], true);
    assert_eq!(diagnostic["status"], "failed");
    assert_eq!(diagnostic["error"]["category"], "not_found");
    let path = match std::env::var_os("PATH") {
        Some(path) => format!("PATH={path:?}"),
        None => "PATH is unset".into(),
    };
    assert_eq!(
        diagnostic["result"]["message"],
        format!("Process could not be started ({path})")
    );

    let args = vec!["x".repeat(256); 300];
    let result = http
        .value(
            "run_process",
            json!({
                "request_id":Uuid::new_v4(),"executable":"/bin/true","args":args,
                "purpose":"Check OS argument handling and nullable cwd","cwd":null
            }),
        )
        .await;
    assert_eq!(result["result"]["cwd"], "/");
    assert_eq!(result["targets"]["target"]["argument_count"], 300);
    assert_eq!(result["process"]["exit_code"], 0);
    provider.abort();
}

#[tokio::test]
async fn run_process_deadline_before_startup_recovers_by_request_id() {
    let (mut remote, auth, provider) = runtime_fixture().await;
    let dir = tempfile::tempdir().unwrap();
    remote.environment = Some(Arc::new(Environment::new(settings(dir.path())).unwrap()));
    let connection = remote.pool.acquire().await.unwrap();
    let request_id = Uuid::new_v4();
    let input = json!({"request_id":request_id,"executable":"/bin/sh","args":[
        "-c","printf 'launch\n' >> launches; printf done"
    ],"purpose":"Verify startup after the response deadline","cwd":dir.path()});

    // Use the real MCP transport and dispatcher with an elapsed request timestamp
    // and a held DB connection, without a 30-second wall-clock sleep or a spawn hook.
    let svc_remote = remote.clone();
    let service: StreamableHttpService<Remote, LocalSessionManager> = StreamableHttpService::new(
        move || Ok(svc_remote.clone()),
        Default::default(),
        StreamableHttpServerConfig::default()
            .with_stateful_mode(false)
            .with_json_response(true),
    );
    let mut request = http::Request::post("/mcp")
        .header("host", "localhost")
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            json!({
                "jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":"run_process","arguments":input}
            })
            .to_string(),
        ))
        .unwrap();
    request.extensions_mut().insert(Principal {
        subject: remote.config.owner_subject.clone(),
        scopes: ["lvk:read", "lvk:runtime:read", "lvk:runtime:execute"]
            .map(str::to_owned)
            .into(),
    });
    request
        .extensions_mut()
        .insert(tokio::time::Instant::now() - Duration::from_secs(30));
    let response = service.handle(request).await;
    assert_eq!(response.status(), 200);
    let bytes = axum::body::to_bytes(axum::body::Body::new(response.into_body()), 65536)
        .await
        .unwrap();
    let reply: Value = serde_json::from_slice(&bytes).unwrap();
    let result = &reply["result"];
    let timeout = &result["structuredContent"];
    assert_eq!(result["isError"], true, "{reply}");
    assert_eq!(timeout["wait_status"], "timed_out");
    assert_eq!(timeout["error"]["outcome"], "unknown");
    assert_eq!(timeout["request_id"], json!(request_id));
    assert_eq!(timeout["recovery"], "get_operation");
    assert!(timeout.get("operation_id").is_none());
    drop(connection);

    let http = serve(remote, auth).await;
    let saved = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let result = http
                .call("runtime", "get_operation", json!({"request_id":request_id}))
                .await;
            if result["structuredContent"]["status"] == "succeeded" {
                break result["structuredContent"].clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let replay = http.value("run_process", input).await;
    assert_eq!(replay["operation_id"], saved["operation_id"]);
    assert_eq!(replay["result"]["run_id"], saved["result"]["run_id"]);
    assert_eq!(replay["process"]["stdout"]["text"], "done");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("launches")).unwrap(),
        "launch\n"
    );
    provider.abort();
}

#[tokio::test]
#[ignore = "measures the full 30 second deadline with an isolated child and MCP transport"]
async fn stop_process_deadline_reports_live_process_and_preserves_receipt() {
    let (mut remote, auth, provider) = runtime_fixture().await;
    let dir = tempfile::tempdir().unwrap();
    remote.environment = Some(Arc::new(Environment::new(settings(dir.path())).unwrap()));
    let http = serve(remote, auth).await;
    let run = http.value("run_process", json!({"request_id":Uuid::new_v4(),"purpose":"Measure the stop deadline", "executable":"/bin/sh", "args":["-c","trap '' TERM; printf ready; exec sleep 90"],"cwd":dir.path(),"wait":false,"lifetime_seconds":85})).await;
    let identity = run["result"]["identity"].as_str().unwrap();
    let id = run["result"]["run_id"].as_str().unwrap();
    let _cleanup = environment_process::TestProcessCleanup::new(identity).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let output = http
                .value(
                    "observe_process",
                    json!({"action":"output","process_id":id,"stream":"stdout"}),
                )
                .await;
            if output["output"]["text"] == "ready" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let request = Uuid::new_v4();
    let input =
        json!({"request_id":request,"purpose":"Observe termination after TERM","identity":id});
    let reply = tokio::time::timeout(
        Duration::from_secs(35),
        http.call("runtime", "stop_process", input.clone()),
    )
    .await
    .unwrap();
    assert_eq!(reply["isError"], true);
    assert_eq!(reply["structuredContent"]["wait_status"], "timed_out");
    assert_eq!(reply["structuredContent"]["read_back"], "observe_process");
    assert_eq!(
        http.value(
            "observe_process",
            json!({"action":"inspect","identity":identity})
        )
        .await["identity"],
        identity
    );
    let forced = http.value("stop_process", json!({"request_id":Uuid::new_v4(),"purpose":"Clean up the fixture process","identity":id,"force":true})).await;
    assert_eq!(forced["result"]["stopped"], true);
    let saved = http
        .call("runtime", "get_operation", json!({"request_id":request}))
        .await;
    let settled = &saved["structuredContent"];
    assert_eq!(settled["status"], "uncertain");
    assert!(settled.get("wait_status").is_none());
    assert_eq!(settled["result"]["confirmation"], "not_reached");
    assert_eq!(settled["result"]["stopped"], false);
    let replay = http.call("runtime", "stop_process", input).await;
    assert_eq!(replay["isError"], true);
    assert_eq!(
        replay["structuredContent"]["operation_id"],
        settled["operation_id"]
    );
    assert_eq!(replay["structuredContent"]["status"], "uncertain");
    assert_eq!(replay["structuredContent"]["result"], settled["result"]);
    provider.abort();
}
