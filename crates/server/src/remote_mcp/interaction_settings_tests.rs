use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::*;
use crate::remote_mcp::{self, runtime_write_tests};

const PRIVATE: [&str; 3] = [
    "get_auto_merge_context",
    "prepare_wiki",
    "publish_auto_merge",
];

#[test]
fn bundled_instructions_match_the_general_catalog() {
    assert_eq!(STANDARD.len(), 37);
    for (timing, count) in [(Before, 30), (After, 24)] {
        assert_eq!(
            STANDARD
                .values()
                .filter(|v| v.contains_key(&timing))
                .count(),
            count
        );
    }
    for (name, pair) in STANDARD.iter() {
        assert!(!pair.is_empty() && pair.values().all(|s| !s.is_empty()));
        if name == "self_restart" && !cfg!(all(target_os = "linux", feature = "developer-runtime"))
        {
            assert!(!CATALOG.iter().any(|t| t.name == *name));
            continue;
        }
        assert!(CATALOG.iter().any(|t| t.name == *name), "{name}");
    }
    let view = Settings::default().view();
    assert_eq!(view.entries.len(), CATALOG.len() * 2);
    assert!(
        view.entries
            .iter()
            .all(|e| e.content.is_none() && !PRIVATE.contains(&e.function.as_str()))
    );
    let common = standard("get_run", After);
    let evaluation = standard("get_run_result", After);
    assert_eq!(common.len(), 287);
    assert_eq!(evaluation.len(), 7541);
    assert!(evaluation.starts_with(common));
    for name in ["get_run", "get_run_result"] {
        assert!(standard(name, Before).is_empty());
    }
    assert!(standard("write_design_note", Before).contains("For autonomous recording, use append"));
    assert!(!standard("get_auto_merge", After).is_empty());
    let mut tools = CATALOG.clone();
    let before = serde_json::to_vec(&tools).unwrap().len();
    for tool in &mut tools {
        Settings::default().add_pre(tool);
    }
    let after = serde_json::to_vec(&tools).unwrap().len();
    println!("Serialized catalog {before} bytes, with Pre {after} bytes");
    assert!(after > before && after < utils::mcp_connection::STDIO_RESPONSE_LIMIT);
    assert!(CATALOG.iter().all(|t| {
        !t.description
            .as_deref()
            .unwrap()
            .contains("Pre-call Instructions")
    }));
}

async fn request(
    app: &Router,
    method: &str,
    cookie: &str,
    csrf: &str,
    body: Value,
) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri("/api/interaction-settings")
                .header("host", "203.0.113.7:8443")
                .header("cookie", cookie)
                .header("x-lvk-csrf", csrf)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

#[tokio::test]
async fn administrator_only_atomic_edits_reload_and_next_response() {
    let (remote, auth, provider) = remote_mcp::tests::fixture().await;
    let dir = tempfile::tempdir().unwrap();
    let pool = remote.pool.clone();
    let access =
        server_access::test_support::access(pool.clone(), dir.path().into(), json!({"keys":[]}))
            .await;
    let app = access.layer(router(pool.clone()));
    let cookie = server_access::test_support::web_session(&access).await;
    let csrf: String = sqlx::query_scalar("SELECT csrf FROM access_sessions LIMIT 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    let read = || request(&app, "GET", &cookie, &csrf, Value::Null);
    let put = |body| request(&app, "PUT", &cookie, &csrf, body);
    let custom = "記録,\r\n\"new\"\n\0end";
    let pre = json!({"function":"list_projects","timing":"before","content":custom});
    let patch = json!({"revision":0,"changes":[pre,
        {"function":"list_projects","timing":"after","content":custom},
        {"function":"create_issue","timing":"before","content":""},
        {"function":"get_issue","timing":"after","content":""}
    ]});
    assert_eq!(
        request(&app, "GET", "", "", Value::Null).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(read().await.0, StatusCode::FORBIDDEN);
    assert_eq!(put(patch.clone()).await.0, StatusCode::FORBIDDEN);
    sqlx::query("UPDATE access_members SET role='admin'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        request(&app, "PUT", &cookie, "wrong", patch.clone())
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let internal = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/interaction-settings")
                .header("host", "127.0.0.1")
                .header(
                    "x-lvk-internal-token",
                    server_access::test_support::internal_token(&access),
                )
                .header("content-type", "application/json")
                .body(Body::from(patch.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(internal.status(), StatusCode::FORBIDDEN);
    let (status, original) = read().await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(original["revision"], 0);
    assert!(
        original["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["content"].is_null())
    );

    for function in PRIVATE.into_iter().chain(["unknown"]) {
        let input = json!({"revision":0,"changes":[pre,{"function":function,"timing":"after","content":"bad"}]});
        assert_eq!(put(input).await.0, StatusCode::BAD_REQUEST);
    }
    for changes in [
        json!([]),
        json!([pre, pre]),
        json!([{"function":"get_run","timing":"after"}]),
        json!([{"function":"get_run","timing":"invalid","content":""}]),
        json!([{"function":"get_run","timing":"after","content":null,"project_id":"other"}]),
    ] {
        assert!(
            put(json!({"revision":0,"changes":changes}))
                .await
                .0
                .is_client_error()
        );
    }
    let oversized = json!({"revision":0,"changes":[{"function":"get_run","timing":"before","content":"x".repeat(1024*1024)}]});
    assert_eq!(put(oversized).await.0, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(read().await.1, original);

    let http = remote_mcp::environment_tests::serve(remote, auth).await;
    let list = || http.rpc("valid", "tools/list", json!({}));
    let call = || http.call("valid", "list_projects", json!({"limit":1}));
    let initial = call().await;
    assert_eq!(initial["content"].as_array().unwrap().len(), 1);
    let original_catalog = list().await.1;
    let (ok, stale) = tokio::join!(put(patch.clone()), put(patch));
    let (ok, stale) = if ok.0 == StatusCode::OK {
        (ok, stale)
    } else {
        (stale, ok)
    };
    assert_eq!(ok.0, StatusCode::OK);
    assert_eq!(stale.0, StatusCode::CONFLICT);
    let result = call().await;
    assert_eq!(
        result["content"][1]["text"],
        format!("Post-call Instructions\n{custom}")
    );
    assert_eq!(
        result["structuredContent"]["post_call_instructions"],
        custom
    );
    assert_eq!(
        result["structuredContent"]["items"],
        initial["structuredContent"]["items"]
    );
    assert_eq!(read().await.1, ok.1);
    let audit: Vec<String> = sqlx::query_scalar("SELECT target FROM access_audit WHERE action='interaction-settings-save' AND outcome='success'")
        .fetch_all(&pool).await.unwrap();
    assert_eq!(audit, ["1"]);
    let catalog = list().await.1;
    let description = |catalog: &Value, name: &str| {
        catalog["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap()["description"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(
        description(&catalog, "list_projects"),
        format!(
            "{}\r\n\r\nPre-call Instructions\r\n{}",
            description(&original_catalog, "list_projects"),
            custom.replace("\r\n", "\n").replace('\n', "\r\n")
        )
    );
    assert!(description(&original_catalog, "create_issue").contains("Pre-call Instructions"));
    assert!(!description(&catalog, "create_issue").contains("Pre-call Instructions"));
    let mut disabled = CallToolResult::structured(json!({"offset":0}));
    add_post(&pool, "get_issue", &mut disabled).await;
    assert_eq!(disabled.content.len(), 1);
    assert_eq!(disabled.structured_content, Some(json!({"offset":0})));
    let reset = json!({"revision":1,"changes":[
        {"function":"list_projects","timing":"after","content":null},
        {"function":"create_issue","timing":"before","content":null}
    ]});
    assert_eq!(put(reset).await.0, StatusCode::OK);
    assert_eq!(call().await["content"].as_array().unwrap().len(), 1);
    assert_eq!(
        description(&list().await.1, "create_issue"),
        description(&original_catalog, "create_issue")
    );
    let stored: String = sqlx::query_scalar("SELECT settings FROM interaction_settings")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&stored).unwrap(),
        json!({"list_projects":{"before":custom},"get_issue":{"after":""}})
    );
    provider.abort();
}

#[tokio::test]
async fn explicit_choices_survive_reopen_and_new_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(dir.path().join("settings.sqlite"))
        .create_if_missing(true);
    let pool = SqlitePool::connect_with(options.clone()).await.unwrap();
    db::run_migrations(&pool).await.unwrap();
    sqlx::query("INSERT INTO interaction_settings VALUES (1,4,?)")
        .bind(json!({"get_run":{"after":""},"get_issue":{"after":"saved"}}).to_string())
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let pool = SqlitePool::connect_with(options).await.unwrap();
    db::run_migrations(&pool).await.unwrap();
    let reloaded = load(&pool).await.unwrap();
    assert_eq!(reloaded.revision, 4);
    for (name, expected) in [
        ("get_run", ""),
        ("get_issue", "saved"),
        ("get_run_result", "new standard"),
    ] {
        assert_eq!(
            reloaded.content(name, After).unwrap_or("new standard"),
            expected
        );
    }
}

#[tokio::test]
async fn run_result_post_only_on_successful_first_pages() {
    let (_, auth, provider) = remote_mcp::tests::fixture().await;
    let (remote, _, _, target, _) = runtime_write_tests::fixture().await;
    let pool = remote.pool.clone();
    runtime_write_tests::emit_questions(&pool, &target).await;
    let http = remote_mcp::environment_tests::serve(remote, auth).await;
    let run = target.agent_run_id;
    let result = |args| http.call("valid", "get_run_result", args);
    for status in ["running", "failed", "cancelled", "succeeded"] {
        sqlx::query("UPDATE agent_runs SET status=? WHERE id=?")
            .bind(status)
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        for offset in [None, Some(0)] {
            let mut args = json!({"run_id":run});
            if let Some(offset) = offset {
                args["offset"] = json!(offset);
            }
            let first = result(args).await;
            assert_eq!(first["structuredContent"]["status"], status, "{first}");
            assert_eq!(first["structuredContent"]["content"], "");
            assert_eq!(
                first["structuredContent"]["post_call_instructions"],
                standard("get_run_result", After)
            );
            assert_eq!(
                first["content"][1]["text"],
                format!(
                    "Post-call Instructions\n{}",
                    standard("get_run_result", After)
                )
            );
        }
    }
    sqlx::query("UPDATE agent_run_state SET state_json=json_set(state_json,'$.terminal_output',json_object('content','abc')) WHERE agent_run_id=?").bind(run).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO interaction_settings VALUES(1,1,?)")
        .bind(json!({"get_run_result":{"after":"review this"}}).to_string())
        .execute(&pool)
        .await
        .unwrap();
    let first = result(json!({"run_id":run,"limit":1})).await;
    assert_eq!(
        first["content"][1]["text"],
        "Post-call Instructions\nreview this"
    );
    let page = &first["structuredContent"];
    let next = result(
        json!({"run_id":run,"offset":page["next_offset"],"expected_revision":page["revision"]}),
    )
    .await;
    assert_eq!(next["structuredContent"]["content"], "bc");
    assert!(
        next["structuredContent"]
            .get("post_call_instructions")
            .is_none()
    );
    assert_eq!(next["content"].as_array().unwrap().len(), 1);
    for args in [
        json!({"run_id":run,"offset":1}),
        json!({"run_id":run,"limit":0}),
    ] {
        let error = result(args).await;
        assert_eq!(error["isError"], true);
        assert!(
            error["structuredContent"]
                .get("post_call_instructions")
                .is_none()
        );
        assert_eq!(error["content"].as_array().unwrap().len(), 1);
    }
    provider.abort();
}

#[tokio::test]
async fn supplemental_text_preserves_receipts_and_binary_content() {
    let (remote, _, provider) = remote_mcp::tests::fixture().await;
    let overrides = json!({
        "get_issue_attachment":{"after":"read"},
        "get_issue":{"after":"also on later pages"}
    });
    sqlx::query("INSERT INTO interaction_settings VALUES(1,1,?)")
        .bind(overrides.to_string())
        .execute(&remote.pool)
        .await
        .unwrap();
    for (name, status) in [
        ("get_issue_attachment", "succeeded"),
        ("start_workspace", "accepted"),
        ("get_issue", "running"),
    ] {
        let mut result =
            CallToolResult::structured(json!({"status":status,"request_id":"key","offset":8}));
        result.is_error = Some(false);
        result.content.push(Content::image("AA==", "image/png"));
        let original = serde_json::to_value(&result).unwrap();
        add_post(&remote.pool, name, &mut result).await;
        assert_eq!(result.content.len(), 3);
        let text = result.content.pop().unwrap();
        let post = result
            .structured_content
            .as_mut()
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("post_call_instructions")
            .unwrap();
        assert_eq!(
            serde_json::to_value(text).unwrap()["text"],
            format!("Post-call Instructions\n{}", post.as_str().unwrap())
        );
        assert_eq!(serde_json::to_value(&result).unwrap(), original);
        result.is_error = Some(true);
        add_post(&remote.pool, name, &mut result).await;
        assert_eq!(result.content.len(), 2);
    }
    provider.abort();
}

#[tokio::test]
async fn storage_failure_does_not_reinstate_defaults_or_change_the_receipt() {
    let (remote, _, provider) = remote_mcp::tests::fixture().await;
    sqlx::query("DROP TABLE interaction_settings")
        .execute(&remote.pool)
        .await
        .unwrap();
    assert!(current(&remote.pool).await.is_none());
    let mut result = CallToolResult::structured(json!({"status":"accepted","request_id":"one"}));
    let original = serde_json::to_value(&result).unwrap();
    add_post(&remote.pool, "start_workspace", &mut result).await;
    assert_eq!(serde_json::to_value(&result).unwrap(), original);
    provider.abort();
}
