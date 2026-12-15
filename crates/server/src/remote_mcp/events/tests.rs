//! Real OAuth middleware and rmcp Streamable HTTP, with a local JWKS fixture
//! and a loopback substitute for Work's challenge and delivery endpoint.
use std::{
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use aws_lc_rs::hmac;
use axum::{
    Json,
    body::{Body, Bytes, to_bytes},
    http::{HeaderMap, Request, StatusCode},
    routing::post,
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use db::domain_events::{Detail, EVENT_NAMES, Event, Issue};
use rsa::{
    RsaPrivateKey,
    pkcs8::{EncodePrivateKey, LineEnding},
    traits::PublicKeyParts,
};
use server_access::Access;
use tokio::sync::mpsc;
use tower::ServiceExt;

use super::*;
use crate::{outbound::Job, routes::web_push::WebPushRuntime};

const KEY: [u8; 32] = [71; 32];

fn signed(key: &[u8], headers: &HeaderMap, body: &[u8]) -> bool {
    let mut message = format!(
        "{}.{}.",
        headers["webhook-id"].to_str().unwrap(),
        headers["webhook-timestamp"].to_str().unwrap()
    )
    .into_bytes();
    message.extend_from_slice(body);
    headers["webhook-signature"]
        .to_str()
        .unwrap()
        .split_whitespace()
        .any(|v| {
            let sig = STANDARD.decode(v.strip_prefix("v1,").unwrap()).unwrap();
            hmac::verify(&hmac::Key::new(hmac::HMAC_SHA256, key), &message, &sig).is_ok()
        })
}

struct Fixture {
    directory: tempfile::TempDir,
    access: Access,
    app: Router,
    project: Uuid,
    issues: [Uuid; 2],
    callback: String,
    messages: mpsc::UnboundedReceiver<(HeaderMap, Value)>,
    receiver: tokio::task::JoinHandle<()>,
    reader: String,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.receiver.abort()
    }
}

fn rsa() -> &'static RsaPrivateKey {
    static KEY_PAIR: OnceLock<RsaPrivateKey> = OnceLock::new();
    KEY_PAIR.get_or_init(|| RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048).unwrap())
}

fn token(access: &Access, subject: &str, client: &str, scope: &str, expires: i64) -> String {
    let pem = rsa().to_pkcs8_pem(LineEnding::LF).unwrap();
    let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
    header.kid = Some("test".into());
    let claims = json!({
        "iss":"https://fixture.auth0.com/", "sub":subject, "aud":access.resource(),
        "exp":expires, "scope":scope, "azp":client
    });
    let key = jsonwebtoken::EncodingKey::from_rsa_pem(pem.as_bytes()).unwrap();
    jsonwebtoken::encode(&header, &claims, &key).unwrap()
}

impl Fixture {
    async fn new() -> Self {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        Self::with_pool(pool).await
    }

    async fn with_pool(pool: sqlx::SqlitePool) -> Self {
        let directory = tempfile::tempdir().unwrap();
        db::run_migrations(&pool).await.unwrap();
        let key = rsa();
        let jwks = json!({"keys":[{
            "kty":"RSA", "kid":"test", "use":"sig", "alg":"RS256",
            "n":URL_SAFE_NO_PAD.encode(key.n().to_bytes_be()),
            "e":URL_SAFE_NO_PAD.encode(key.e().to_bytes_be())
        }]});
        let access = server_access::test_support::migrated_access(
            pool.clone(),
            directory.path().into(),
            jwks,
        )
        .await;
        let project = Uuid::new_v4();
        let issues = [Uuid::new_v4(), Uuid::new_v4()];
        let status = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'Fixture','FIX')")
            .bind(project)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO local_project_statuses(id,project_id,name,color,sort_order)
             VALUES(?,?,'Todo','blue',0)",
        )
        .bind(status)
        .bind(project)
        .execute(&pool)
        .await
        .unwrap();
        for (index, id) in issues.iter().enumerate() {
            sqlx::query(
                "INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order)
                 VALUES(?,?,?,?,?,'Private title',0)",
            )
                .bind(id).bind(project).bind(index as i64+1).bind(format!("FIX-{}",index+1)).bind(status).execute(&pool).await.unwrap();
        }
        let (tx, messages) = mpsc::unbounded_channel();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let callback = format!(
            "http://{}/mock-work?credential=callback-private",
            listener.local_addr().unwrap()
        );
        let plain = tx.clone();
        let mock = Router::new()
            .route(
                "/webhook",
                post(
                    move |headers: HeaderMap, Json(value): Json<Value>| async move {
                        assert!(!headers.contains_key("webhook-signature"));
                        plain.send((headers, value)).unwrap();
                        StatusCode::NO_CONTENT
                    },
                ),
            )
            .route(
                "/mock-work",
                post(move |headers: HeaderMap, body: Bytes| {
                    let tx = tx.clone();
                    async move {
                        let value: Value = serde_json::from_slice(&body).unwrap();
                        assert!(signed(&KEY, &headers, &body));
                        assert!(!signed(&KEY, &headers, b"changed"));
                        assert_eq!(headers["content-type"], "application/json");
                        assert_eq!(headers.get_all("content-type").iter().count(), 1);
                        assert!(!headers.contains_key("authorization"));
                        assert!(!headers.contains_key("cookie"));
                        let answer = json!({"challenge":value["challenge"]});
                        tx.send((headers, value)).unwrap();
                        Json(answer)
                    }
                }),
            )
            .route(
                "/mock-work-invalid",
                post(|| async { Json(json!({"challenge":"wrong"})) }),
            );
        let receiver = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let app = access.layer(access_router(pool, None, None, access.clone(), None));
        let reader = token(
            &access,
            "member",
            "work",
            "lvk:read",
            server_access::now() + 300,
        );
        Self {
            directory,
            access,
            app,
            project,
            issues,
            callback,
            messages,
            receiver,
            reader,
        }
    }

    async fn start(&self) -> WebPushRuntime {
        let runtime = WebPushRuntime::start(
            self.access.pool().clone(),
            self.access.clone(),
            self.directory.path().to_owned(),
            tokio_util::sync::CancellationToken::new(),
        )
        .await;
        assert!(db::domain_events::enabled(self.access.pool()));
        runtime
    }

    // Same signed subject and client as the read-only subscription, with
    // separate action scopes. Execution itself is simulated by the fixture.
    async fn actor(&self) -> server_access::Principal {
        let access_token = token(
            &self.access,
            "member",
            "work",
            "lvk:read lvk:write lvk:merge lvk:runtime:read lvk:runtime:execute",
            server_access::now() + 300,
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            "authorization",
            format!("Bearer {access_token}").parse().unwrap(),
        );
        self.access.authenticate_mcp(&headers).await.unwrap()
    }

    async fn rpc(
        &self,
        path: &str,
        token: &str,
        method: &str,
        params: Value,
        status: StatusCode,
    ) -> Value {
        let mut builder = Request::post(path)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream");
        if path == native_issue::PATH {
            builder = builder.header("host", "127.0.0.1").header(
                "x-lvk-internal-token",
                server_access::test_support::internal_token(&self.access),
            )
        } else {
            builder = builder
                .header("host", "203.0.113.7:8443")
                .header("authorization", format!("Bearer {token}"))
        }
        let request = builder
            .body(Body::from(
                json!({"jsonrpc":"2.0","id":"test","method":method,"params":params}).to_string(),
            ))
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let actual = response.status();
        let body = to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(
            actual,
            status,
            "{method}: {}",
            String::from_utf8_lossy(&body)
        );
        if !actual.is_success() {
            return Value::Null;
        }
        let result: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(result["id"], "test", "{result}");
        result
    }

    async fn read(&self, method: &str, params: Value) -> Value {
        self.rpc("/mcp", &self.reader, method, params, StatusCode::OK)
            .await
    }
    fn params(&self, name: &str, issue: Option<Uuid>) -> Value {
        let mut params = json!({
            "name":name, "arguments":{"project_id":self.project}, "cursor":null,
            "delivery":{"mode":"webhook", "url":self.callback, "secret":format!("whsec_{}",STANDARD.encode(KEY))}
        });
        if let Some(id) = issue {
            params["arguments"]["issue_id"] = json!(id);
        }
        params
    }
    async fn subscribe(&self, params: &Value) -> Value {
        let response = self.read("events/subscribe", params.clone()).await;
        assert_eq!(response["result"]["truncated"], false, "{response}");
        assert!(response["result"]["cursor"].is_null());
        response["result"].clone()
    }
    async fn remove(&self, params: &Value, token: &str) {
        let mut params = params.clone();
        params["delivery"].as_object_mut().unwrap().remove("secret");
        let response = self
            .rpc("/mcp", token, "events/unsubscribe", params, StatusCode::OK)
            .await;
        assert_eq!(response["result"], json!({}), "{response}");
    }
    async fn issue(&self, index: usize) -> Issue {
        db::domain_events::issue(
            &mut self.access.pool().acquire().await.unwrap(),
            self.issues[index],
        )
        .await
        .unwrap()
        .unwrap()
    }
    async fn jobs(&self, event: Event) -> Vec<Job> {
        mcp::targets(self.access.pool(), &event)
            .await
            .unwrap()
            .into_iter()
            .map(|target| Job {
                delivery_id: Uuid::new_v4(),
                target,
                event: event.clone(),
            })
            .collect()
    }
    async fn prepare(&self, job: &Job) -> Option<crate::outbound::Post> {
        mcp::prepare(self.access.pool(), &self.access, job)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn external_only_discovery_verification_and_scopes() {
    let mut f = Fixture::new().await;
    for path in ["/mcp", "/mcp/stdio", native_issue::PATH] {
        let request = json!({
            "protocolVersion":"2025-03-26", "clientInfo":{"name":"fixture","version":"1"},
            "capabilities":{}
        });
        let init = f
            .rpc(path, &f.reader, "initialize", request, StatusCode::OK)
            .await;
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26", "{init}");
        let caps = &init["result"]["capabilities"];
        assert!(caps["tools"].is_object());
        assert_eq!(caps["events"].is_object(), path == "/mcp");
        assert_eq!(
            init["result"]["instructions"]
                .as_str()
                .unwrap()
                .contains("active MCP Events subscription"),
            path == "/mcp"
        );
        let list = f
            .rpc(path, &f.reader, "events/list", json!({}), StatusCode::OK)
            .await;
        if path != "/mcp" {
            assert_eq!(list["error"]["code"], -32601);
            continue;
        }
        let events = list["result"]["events"].as_array().unwrap();
        assert_eq!(events.len(), 19);
        for (event, name) in events.iter().zip(EVENT_NAMES) {
            assert_eq!(event["name"], name);
            assert_eq!(event["delivery"], json!(["webhook"]));
            assert_eq!(event["inputSchema"]["required"], json!(["project_id"]));
            assert_eq!(
                event["payloadSchema"]["properties"]["event_type"]["const"],
                name
            );
            assert!(!event["payloadSchema"].to_string().contains("title"));
            let result = f.subscribe(&f.params(name, None)).await;
            assert!(result["id"].is_string());
        }
    }
    let (headers, verification) = f.messages.try_recv().unwrap();
    assert!(headers.contains_key("x-mcp-subscription-id"));
    assert_eq!(verification["type"], "verification");
    assert!(
        f.messages.try_recv().is_err(),
        "verification must be cached across names"
    );
    f.rpc(
        "/mcp",
        &f.reader,
        "tools/call",
        json!({"name":"decide_approval","arguments":{}}),
        StatusCode::FORBIDDEN,
    )
    .await;
    let wrong_scope = token(
        &f.access,
        "member",
        "work",
        "lvk:write",
        server_access::now() + 300,
    );
    f.rpc(
        "/mcp",
        &wrong_scope,
        "events/list",
        json!({}),
        StatusCode::FORBIDDEN,
    )
    .await;
    for args in [
        json!({}),
        json!({"project_id":f.project,"issue_id":[f.issues[0]]}),
        json!({"project_id":f.project,"workspace_id":Uuid::new_v4()}),
        json!({"project_id":Uuid::new_v4()}),
        json!({"project_id":f.project,"issue_id":Uuid::new_v4()}),
    ] {
        let mut params = f.params("approval.requested", None);
        params["arguments"] = args;
        assert!(f.read("events/subscribe", params).await["error"].is_object());
    }
    let mut bad = f.params("issue.created", None);
    for endpoint in [
        "https://127.0.0.1/private".to_string(),
        f.callback.replace("/mock-work?", "/mock-work-invalid?"),
    ] {
        bad["delivery"]["url"] = json!(endpoint);
        let result = f.read("events/subscribe", bad.clone()).await;
        assert_eq!(result["error"]["code"], -32015, "{result}");
        assert!(result["error"]["data"]["reason"].is_string());
        assert!(!result.to_string().contains("callback-private"));
    }
    for len in [0, 23, 65] {
        let mut bad = f.params("issue.created", None);
        bad["delivery"]["secret"] = json!(format!("whsec_{}", STANDARD.encode(vec![0; len])));
        assert_eq!(
            f.read("events/subscribe", bad).await["error"]["code"],
            -32602
        );
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM mcp_event_subscriptions")
        .fetch_one(f.access.pool())
        .await
        .unwrap();
    assert_eq!(count, 19);
}

#[tokio::test]
async fn ttl_refresh_rotation_and_natural_token_expiry() {
    let f = Fixture::new().await;
    let mut request = f.params("issue.created", None);
    let mut id = Value::Null;
    for (value, ttl_ms) in [
        (None, 86_400_000),
        (Some(json!(30000)), 30_000),
        (Some(json!(604800000)), 604_800_000),
        (Some(json!(1e12)), 604_800_000),
        (Some(Value::Null), 604_800_000),
    ] {
        if let Some(ttl) = value {
            request["ttlMs"] = ttl;
        }
        let before = chrono::Utc::now();
        let result = f.subscribe(&request).await;
        let granted = result["refreshBefore"]
            .as_str()
            .unwrap()
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap();
        let expected = chrono::TimeDelta::milliseconds(ttl_ms);
        assert!(granted >= before + expected && granted <= chrono::Utc::now() + expected);
        if !id.is_null() {
            assert_eq!(result["id"], id);
        }
        id = result["id"].clone();
    }
    for invalid in [json!(0), json!(-1), json!("forever"), json!([])] {
        request["ttlMs"] = invalid;
        assert_eq!(
            f.read("events/subscribe", request.clone()).await["error"]["code"],
            -32602
        );
    }
    request["ttlMs"] = json!(20000);
    let exp = server_access::now() + 3;
    let short_token = token(&f.access, "member", "work", "lvk:read", exp);
    let renewed = f
        .rpc(
            "/mcp",
            &short_token,
            "events/subscribe",
            request.clone(),
            StatusCode::OK,
        )
        .await;
    assert_eq!(renewed["result"]["id"], id, "{renewed}");
    let event = Event::for_issue(f.issue(0).await, Detail::IssueCreated);
    let jobs = f.jobs(event.clone()).await;
    assert_eq!(jobs.len(), 1);
    let job = &jobs[0];
    let post = f.prepare(job).await.unwrap();
    assert!(signed(&KEY, &post.headers, &post.body));
    while server_access::now() < exp {
        tokio::time::sleep(Duration::from_millis(100)).await
    }
    f.rpc(
        "/mcp",
        &short_token,
        "events/subscribe",
        request.clone(),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let retry = f.prepare(job).await.unwrap();
    assert_eq!(post.body, retry.body);
    assert_eq!(post.headers["webhook-id"], retry.headers["webhook-id"]);
    assert_ne!(
        post.headers["webhook-timestamp"],
        retry.headers["webhook-timestamp"]
    );
    assert_ne!(
        post.headers["webhook-signature"],
        retry.headers["webhook-signature"]
    );
    assert!(signed(&KEY, &retry.headers, &retry.body));
    let rotated = [37; 24];
    request["delivery"]["secret"] = json!(format!("whsec_{}", STANDARD.encode(rotated)));
    assert_eq!(f.subscribe(&request).await["id"], id);
    let dual = f.prepare(job).await.unwrap();
    for key in [KEY.as_slice(), rotated.as_slice()] {
        assert!(signed(key, &dual.headers, &dual.body));
    }
    sqlx::query("UPDATE mcp_event_subscriptions SET rotate_until_ns=0")
        .execute(f.access.pool())
        .await
        .unwrap();
    mcp::cleanup(f.access.pool()).await.unwrap();
    let new = f.prepare(job).await.unwrap();
    assert!(!signed(&KEY, &new.headers, &new.body));
    assert!(signed(&rotated, &new.headers, &new.body));
    request["ttlMs"] = json!(5);
    f.subscribe(&request).await;
    tokio::time::sleep(Duration::from_millis(12)).await;
    assert!(f.prepare(job).await.is_none());
    assert!(f.jobs(event.clone()).await.is_empty());
    request["ttlMs"] = Value::Null;
    f.subscribe(&request).await;
    assert!(f.prepare(job).await.is_none(), "expired job revived");
    let fresh = f.jobs(event).await.pop().unwrap();
    assert!(f.prepare(&fresh).await.is_some());
    f.remove(&f.params("issue.created", None), &f.reader).await;
    assert!(f.prepare(&fresh).await.is_none());
}

#[tokio::test]
async fn independent_filters_ownership_and_access_revalidation() {
    let f = Fixture::new().await;
    let params = |issue| f.params("auto_merge.failed", issue);
    let project = f.subscribe(&params(None)).await;
    let a = f.subscribe(&params(Some(f.issues[0]))).await;
    let b = f.subscribe(&params(Some(f.issues[1]))).await;
    let mut canonical = params(Some(f.issues[0]));
    canonical["arguments"] =
        json!({"issue_id":f.issues[0].to_string().to_uppercase(),"project_id":f.project});
    assert_eq!(f.subscribe(&canonical).await["id"], a["id"]);
    assert_ne!(a["id"], b["id"]);
    assert_ne!(project["id"], b["id"]);
    let db = f.access.pool();
    let sibling = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO access_members(id,issuer,subject,display_name,state,role,created_at)
         VALUES(?,'https://fixture.auth0.com/','other','Other','active','member',1)",
    )
    .bind(sibling.to_string())
    .execute(db)
    .await
    .unwrap();
    let other = token(
        &f.access,
        "other",
        "work",
        "lvk:read",
        server_access::now() + 300,
    );
    let other_client = token(
        &f.access,
        "member",
        "other-client",
        "lvk:read",
        server_access::now() + 300,
    );
    for unauthorized in [other, other_client] {
        let foreign = f
            .rpc(
                "/mcp",
                &unauthorized,
                "events/subscribe",
                canonical.clone(),
                StatusCode::OK,
            )
            .await;
        assert!(foreign["result"]["id"].is_string(), "{foreign}");
        assert_ne!(foreign["result"]["id"], a["id"]);
        f.remove(&canonical, &unauthorized).await;
    }
    let mut hidden = f.issue(0).await;
    hidden.issue_id = Uuid::new_v4();
    hidden.simple_id = "OTHER-13".to_string();
    let auto_id = Uuid::new_v4();
    let event = Event::new(
        f.project,
        Detail::AutoMergeFailed {
            auto_merge_id: auto_id,
            status: "recovery_required".into(),
            published: Some(true),
            needs_reconciliation: true,
            source_issues: vec![f.issue(0).await, f.issue(1).await, hidden.clone()],
        },
    );
    let jobs = f.jobs(event.clone()).await;
    assert_eq!(jobs.len(), 3);
    for job in &jobs {
        let post = f.prepare(job).await.unwrap();
        let data: Value = serde_json::from_slice(&post.body).unwrap();
        let data = &data["data"];
        assert_eq!(data["auto_merge_id"], json!(auto_id));
        assert_eq!(data["source_issues"].as_array().unwrap().len(), 2);
        assert!(!data.to_string().contains("title"));
        assert!(!data.to_string().contains("OTHER-13"));
        assert!(!data.to_string().contains(&hidden.issue_id.to_string()));
        assert_eq!(data["event_id"], json!(event.event_id));
    }
    for _ in 0..2 {
        f.remove(&canonical, &f.reader).await
    }
    let remaining = f.jobs(event.clone()).await;
    assert_eq!(remaining.len(), 2);
    for job in &jobs {
        assert_eq!(
            f.prepare(job).await.is_some(),
            json!(job.target.id) != a["id"]
        );
    }
    f.subscribe(&canonical).await;
    let old = jobs.iter().find(|j| json!(j.target.id) == a["id"]).unwrap();
    assert!(f.prepare(old).await.is_none());
    sqlx::query("DELETE FROM local_issues WHERE id=?")
        .bind(f.issues[1])
        .execute(db)
        .await
        .unwrap();
    let remaining = f.jobs(event.clone()).await;
    assert_eq!(remaining.len(), 2);
    for job in &remaining {
        let post = f.prepare(job).await.unwrap();
        assert!(
            !String::from_utf8(post.body)
                .unwrap()
                .contains(&f.issues[1].to_string())
        );
    }
    sqlx::query("UPDATE access_members SET state='disabled' WHERE subject='member'")
        .execute(db)
        .await
        .unwrap();
    assert!(f.prepare(&remaining[0]).await.is_none());
    sqlx::query("UPDATE access_members SET state='active' WHERE subject='member'")
        .execute(db)
        .await
        .unwrap();
    assert!(f.jobs(event.clone()).await.is_empty());
    f.subscribe(&canonical).await;
    let job = f.jobs(event).await.pop().unwrap();
    sqlx::query("UPDATE access_settings SET revision=revision+1")
        .execute(db)
        .await
        .unwrap();
    assert!(f.prepare(&job).await.is_none());
}

#[tokio::test]
async fn self_comment_reaches_mock_work_once_then_read_back() {
    let mut f = Fixture::new().await;
    let pool = f.access.pool().clone();
    let runtime = f.start().await;
    let sub = f
        .subscribe(&f.params("issue.comment_added", Some(f.issues[0])))
        .await;
    f.subscribe(&f.params("issue.comment_added", Some(f.issues[1])))
        .await;
    f.subscribe(&f.params("issue.updated", None)).await;
    let (challenge, verification) = f.messages.try_recv().unwrap();
    assert_eq!(verification["type"], "verification");
    assert_eq!(
        challenge["x-mcp-subscription-id"],
        sub["id"].as_str().unwrap()
    );

    let writer = token(
        &f.access,
        "member",
        "work",
        "lvk:read lvk:write",
        server_access::now() + 300,
    );
    let request = json!({"name":"create_issue_comment","arguments":{
        "project_id":f.project,"issue_id":f.issues[0],"request_id":Uuid::new_v4(),"message":"Already recorded"
    }});
    let mut comment = Value::Null;
    // Deliberate replay of the same write request ID, before the simulated
    // receiver handles the notification.
    for _ in 0..2 {
        let response = f
            .rpc(
                "/mcp",
                &writer,
                "tools/call",
                request.clone(),
                StatusCode::OK,
            )
            .await;
        let receipt = &response["result"]["structuredContent"];
        assert_eq!(receipt["status"], "succeeded", "{response}");
        if !comment.is_null() {
            assert_eq!(comment, receipt["result"]["comment_id"])
        }
        comment = receipt["result"]["comment_id"].clone();
        assert!(comment.is_string());
    }
    let (headers, notice) = tokio::time::timeout(Duration::from_secs(15), f.messages.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(headers["webhook-id"], notice["eventId"].as_str().unwrap());
    assert_eq!(
        headers["x-mcp-subscription-id"],
        sub["id"].as_str().unwrap()
    );
    assert_eq!(notice["name"], "issue.comment_added");
    assert_eq!(notice["data"]["comment_id"], comment);
    assert!(!notice.to_string().contains("Already recorded"));
    assert!(!notice.to_string().contains("Private title"));
    let response=f.read("tools/call",json!({"name":"get_issue_comment","arguments":{
        "project_id":notice["data"]["project_id"],"issue_id":notice["data"]["issue"]["issue_id"],"comment_id":notice["data"]["comment_id"]
    }})).await;
    assert_eq!(
        response["result"]["structuredContent"]["message_page"], "Already recorded",
        "{response}"
    );
    // No further write is needed. Watch another worker poll for duplicate or
    // off-filter jobs. This is a simulated consumer, not an actual Work task.
    assert!(
        tokio::time::timeout(Duration::from_millis(1500), f.messages.recv())
            .await
            .is_err()
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM local_issue_comments")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    runtime.join().await;
}

#[tokio::test]
async fn trace_and_audit_exclude_callback_credentials() {
    let f = Fixture::new().await;
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let writer = bytes.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || Trace(writer.clone()))
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    tracing::trace!("capturing event registration");
    let params = f.params("run.succeeded", None);
    f.subscribe(&params).await;
    let unsupported = f.read("events/unknown", params.clone()).await;
    assert_eq!(unsupported["error"]["code"], -32601);
    let row: Vec<u8> = sqlx::query_scalar("SELECT encrypted FROM mcp_event_subscriptions")
        .fetch_one(f.access.pool())
        .await
        .unwrap();
    f.remove(&params, &f.reader).await;
    let audit: Vec<String> =
        sqlx::query_scalar("SELECT action || ifnull(target,'') FROM access_audit")
            .fetch_all(f.access.pool())
            .await
            .unwrap();
    let trace = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
    assert!(trace.contains("capturing event registration"));
    for text in [
        trace,
        String::from_utf8_lossy(&row).into_owned(),
        audit.join(" "),
    ] {
        for secret in [
            "callback-private",
            "whsec_",
            &STANDARD.encode(KEY),
            &f.reader,
        ] {
            assert!(
                !text.contains(secret),
                "callback or authorization credential disclosed"
            );
        }
    }
}
struct Trace(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for Trace {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// Insert a synthetic executor request through the canonical append/reducer
// path. Only the executor and Work are fixtures. The subscription, Apalis,
// webhooks, OAuth checks and subsequent MCP reads all traverse the server.
#[tokio::test]
async fn mock_work_reads_question_and_completed_run_from_signed_events() {
    use executors::runtime::{AgentEventPayload, AgentRunStatus};
    let mut f = Fixture::new().await;
    let pool = f.access.pool().clone();
    let actor = f.actor().await;
    let (_, _, _, target, issue) = server_access::ACTOR
        .scope(
            actor.clone(),
            runtime_write_tests::fixture_with_pool(pool.clone()),
        )
        .await;
    let mut attempt = server_access::ACTOR
        .scope(
            actor.clone(),
            runtime_write_tests::plan_attempt(&pool, &target),
        )
        .await;
    let runtime = f.start().await;
    for name in ["question.requested", "run.succeeded"] {
        let mut params = f.params(name, Some(issue));
        params["arguments"]["project_id"] = json!(target.project_id);
        f.subscribe(&params).await;
    }
    let (_, verification) = f.messages.try_recv().unwrap();
    assert_eq!(verification["type"], "verification");
    let events = [
        AgentEventPayload::InputRequested {
            input_id: "question".into(),
            prompt: "Which colour?".into(),
            provider_metadata: None,
        },
        AgentEventPayload::InputResolved {
            input_id: "question".into(),
            answered: true,
        },
        AgentEventPayload::ProviderExtension {
            provider_namespace: "codex".into(),
            provider_event: "plan".into(),
            payload: json!({"content":"Private saved PLAN"}),
        },
        AgentEventPayload::LifecycleChanged {
            status: AgentRunStatus::Succeeded,
        },
    ];
    for (index, payload) in events.into_iter().enumerate() {
        server_access::ACTOR
            .scope(actor.clone(), attempt.append(payload))
            .await;
        if matches!(index, 1 | 2) {
            continue;
        }
        let (_, notice) = tokio::time::timeout(Duration::from_secs(15), f.messages.recv())
            .await
            .unwrap()
            .unwrap();
        let data = &notice["data"];
        assert_eq!(data["run_id"], json!(target.agent_run_id));
        assert_eq!(data["run_attempt_id"], json!(attempt.id));
        assert_eq!(data["execution_mode"], "plan");
        assert!(!data.to_string().contains("Which colour?"));
        assert!(!data.to_string().contains("Private saved PLAN"));
        if index == 0 {
            assert_eq!(notice["name"], "question.requested");
            let detail=f.read("tools/call",json!({"name":"get_question","arguments":{
                "run_id":data["run_id"],"kind":data["kind"],"question_id":data["question_ids"][0]
            }})).await;
            assert_eq!(
                detail["result"]["structuredContent"]["question_id"], "question",
                "{detail}"
            );
            assert!(
                detail["result"]["structuredContent"]["content"]
                    .to_string()
                    .contains("Which colour?")
            );
        } else {
            assert_eq!(notice["name"], "run.succeeded");
            let detail = f
                .read(
                    "tools/call",
                    json!({"name":"get_run","arguments":{"run_id":data["run_id"]}}),
                )
                .await;
            assert_eq!(
                detail["result"]["structuredContent"]["status"], "succeeded",
                "{detail}"
            );
            let result = f
                .read(
                    "tools/call",
                    json!({"name":"get_run_result","arguments":{"run_id":data["run_id"]}}),
                )
                .await;
            assert_eq!(
                result["result"]["structuredContent"]["section"], "plan",
                "{result}"
            );
            assert_eq!(
                result["result"]["structuredContent"]["content"], "Private saved PLAN",
                "{result}"
            );
        }
    }
    runtime.join().await;
}

#[tokio::test]
async fn transport_checks_apply_before_dispatch_and_only_json_is_augmented() {
    let mut f = Fixture::new().await;
    for (accept, content_type, status) in [
        (
            "text/event-stream",
            "application/json",
            StatusCode::NOT_ACCEPTABLE,
        ),
        (
            "application/json",
            "application/json",
            StatusCode::NOT_ACCEPTABLE,
        ),
        (
            "application/json, text/event-stream",
            "text/plain",
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
    ] {
        let request = Request::post("/mcp")
            .header("accept", accept)
            .header("content-type", content_type)
            .header("host", "203.0.113.7:8443")
            .header("authorization", format!("Bearer {}", f.reader))
            .body(Body::from(
                json!({"jsonrpc":"2.0","id":"test","method":"events/subscribe",
              "params":f.params("issue.created",None)})
                .to_string(),
            ))
            .unwrap();
        let response = f.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), status);
    }
    assert!(f.messages.try_recv().is_err());

    // Never parse or buffer a streaming response on the discovery path.
    let body = json!({"result":{"capabilities":{}}}).to_string();
    for mime in ["text/event-stream", "text/plain"] {
        let response = Response::builder()
            .header("content-type", mime)
            .body(Body::from(body.clone()))
            .unwrap();
        let unchanged = advertise(response).await;
        assert_eq!(to_bytes(unchanged.into_body(), 1024).await.unwrap(), body);
    }
}

#[tokio::test]
async fn mock_work_reads_auto_merge_status_after_own_outcome_without_restarting() {
    use db::models::integration::{
        IntegrationPayload, IntegrationRun, IntegrationSelection, IntegrationSource,
    };
    let mut f = Fixture::new().await;
    let pool = f.access.pool().clone();
    let runtime = f.start().await;
    for name in ["auto_merge.failed", "auto_merge.succeeded"] {
        for issue in f.issues {
            f.subscribe(&f.params(name, Some(issue))).await;
        }
    }
    let (_, verification) = f.messages.try_recv().unwrap();
    assert_eq!(verification["type"], "verification");

    // Persist the adopted source separately from the generated management Issue.
    // No Git operation is involved in these simulated publication receipts.
    let repo = Uuid::new_v4();
    sqlx::query("INSERT INTO repos(id,path,name,display_name) VALUES(?,'/fixture/no-checkout','mock-work','Test repo')")
        .bind(repo).execute(&pool).await.unwrap();
    let source = IntegrationSource {
        selection: IntegrationSelection {
            card_id: f.issues[0],
            workspace_id: Uuid::new_v4(),
            expected_commit: "a".repeat(40),
        },
        branch: "fixture".into(),
        commit: "a".repeat(40),
        title: "private source".into(),
        description: None,
        issue_snapshot: None,
        retry_context: None,
        status_id: f.issue(0).await.status_id,
        requirements_revision: 1,
        event_ids: vec![],
        related_workspaces: vec![],
        done_result: None,
    };
    let actor = f.actor().await;
    for (status, published, event_name, reported) in [
        ("blocked", false, "auto_merge.failed", json!(false)),
        ("recovery_required", false, "auto_merge.failed", Value::Null),
        ("recovery_required", true, "auto_merge.failed", json!(true)),
        ("succeeded", true, "auto_merge.succeeded", json!(true)),
    ] {
        let id = Uuid::new_v4();
        let payload = IntegrationPayload {
            card_id: Some(f.issues[1]),
            sources: vec![source.clone()],
            ..Default::default()
        };
        sqlx::query("INSERT INTO integration_runs(id,request_key,project_id,repository_id,storage_identity,target_ref,status,payload) VALUES(?,?,?,?, '/private/storage','refs/heads/main','queued',?)")
            .bind(id).bind(id.to_string()).bind(f.project).bind(repo).bind(sqlx::types::Json(payload)).execute(&pool).await.unwrap();
        let mut run = IntegrationRun::find(&pool, id).await.unwrap();
        run.status = status.into();
        run.payload.published = published;
        server_access::ACTOR
            .scope(actor.clone(), async {
                run.save(&pool).await.unwrap();
                run.save(&pool).await.unwrap();
            })
            .await;

        let (_, notice) = tokio::time::timeout(Duration::from_secs(15), f.messages.recv())
            .await
            .unwrap()
            .unwrap();
        let data = &notice["data"];
        assert_eq!(notice["name"], event_name);
        assert_eq!(data["auto_merge_id"], json!(id));
        assert_eq!(data["status"], status);
        assert_eq!(data["published"], reported);
        assert_eq!(data["needs_reconciliation"], status == "recovery_required");
        assert_eq!(data["source_issues"][0]["issue_id"], json!(f.issues[0]));
        assert!(!notice.to_string().contains(&f.issues[1].to_string()));
        assert!(!notice.to_string().contains("private source"));
        let reply = f
            .read(
                "tools/call",
                json!({"name":"get_auto_merge","arguments":{
                    "auto_merge_id":data["auto_merge_id"], "section":"sources"
                }}),
            )
            .await;
        let read = &reply["result"]["structuredContent"];
        assert_eq!(read["status"], status, "{reply}");
        assert_eq!(read["published"], published);
        assert_eq!(
            read["items"][0]["issue_id"],
            data["source_issues"][0]["issue_id"]
        );
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(1500), f.messages.recv())
            .await
            .is_err()
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM integration_runs")
            .fetch_one(&pool)
            .await
            .unwrap(),
        4
    );
    runtime.join().await;
}

#[tokio::test]
async fn disconnected_answer_caller_cannot_strand_a_claim_or_change_either_notification() {
    use db::models::{agent_runtime::AgentRunCommandRecord as Command, session::Session};
    use executors::runtime::{
        AGENT_RUN_COMMAND_SCHEMA_VERSION, AgentEventPayload as Payload,
        AgentRunPortCommandEnvelope, AgentRunStatus,
    };
    use services::services::queued_message::QueuedMessageService;

    use crate::routes::sessions::questions::{AnswerAgentQuestion, answer_with_dispatch};

    for delivered in [true, false] {
        let mut f = Fixture::new().await;
        let db = f.access.pool().clone();
        let actor = f.actor().await;
        let (_, _, _, target, issue) = server_access::ACTOR
            .scope(
                actor.clone(),
                runtime_write_tests::fixture_with_pool(db.clone()),
            )
            .await;
        let mut attempt = runtime_write_tests::plan_attempt(&db, &target).await;
        let names = ["question.answered", "question.expired"];
        let destination = Uuid::new_v4();
        let sealed = f
            .access
            .seal_outbound(
                "webhook",
                destination,
                &json!({
                    "url":f.callback.replace("/mock-work","/webhook"),"header":null
                }),
            )
            .await
            .unwrap();
        sqlx::query("INSERT INTO webhook_destinations(id,revision,generation,name,enabled,events,origin,has_auth,sealed)
            VALUES(?,?,1,'test',1,?,'http://localhost',0,?)")
            .bind(destination).bind(Uuid::new_v4()).bind(json!(names).to_string()).bind(sealed).execute(&db).await.unwrap();
        for name in names {
            let mut params = f.params(name, Some(issue));
            params["arguments"]["project_id"] = json!(target.project_id);
            f.subscribe(&params).await;
        }
        assert_eq!(f.messages.try_recv().unwrap().1["type"], "verification");
        let runtime = f.start().await;
        attempt.append(Payload::ProviderExtension {
            provider_namespace:"codex".into(), provider_event:"async_questions".into(),
            payload: json!({"schema_version":1,"message_id":"msg","questions":[{"title":"Private?"}]}),
        }).await;
        let id = Uuid::new_v4();
        let question_id = format!("{}:msg:0", attempt.id);
        let session = Session::find_by_id(&db, target.session_id)
            .await
            .unwrap()
            .unwrap();
        let queue = QueuedMessageService::new();
        let (claimed, ready) = tokio::sync::oneshot::channel();
        let (release, wait) = tokio::sync::oneshot::channel();
        let pool = db.clone();
        let user = actor.user_id;
        let mut caller = Box::pin(server_access::ACTOR.scope(
            actor,
            answer_with_dispatch(
                &db,
                &queue,
                session,
                AnswerAgentQuestion {
                    request_id: id,
                    question_id: question_id.clone(),
                    answer: "Private!".into(),
                    retry_unconfirmed: false,
                },
                "fixture",
                move |run, key, command| async move {
                    assert_eq!(server_access::ACTOR.with(|p| p.user_id), user);
                    Command::enqueue(
                        &pool,
                        &AgentRunPortCommandEnvelope {
                            schema_version: AGENT_RUN_COMMAND_SCHEMA_VERSION,
                            command_id: id,
                            agent_run_id: run,
                            idempotency_key: key.idempotency_key,
                            correlation_id: id,
                            created_at: key.created_at,
                            command,
                        },
                    )
                    .await
                    .unwrap();
                    Command::claim(&pool, id).await.unwrap().unwrap();
                    claimed.send(()).unwrap();
                    wait.await.unwrap();
                    if delivered {
                        assert!(Command::mark_delivered(&pool, id).await.unwrap());
                        Ok(json!({"accepted":true}))
                    } else {
                        assert!(Command::mark_failed(&pool, id, "rejected").await.unwrap());
                        Err(crate::error::ApiError::BadGateway("rejected".into()))
                    }
                },
            ),
        ));
        tokio::select! {
            result=&mut caller=>panic!("caller ended before claim: {result:?}"),
            result=ready=>result.unwrap(),
        }
        drop(caller);
        attempt
            .append(Payload::LifecycleChanged {
                status: AgentRunStatus::Succeeded,
            })
            .await;
        release.send(()).unwrap();
        let _guard = tokio::time::timeout(
            Duration::from_secs(5),
            queue.lock_session(target.session_id),
        )
        .await
        .unwrap();
        let (status,saved):(String,bool)=sqlx::query_as("SELECT c.delivery_status,a.result IS NOT NULL FROM agent_run_commands c JOIN agent_question_answers a ON a.request_id=c.command_id WHERE c.command_id=?").bind(id).fetch_one(&db).await.unwrap();
        assert_eq!(status, if delivered { "delivered" } else { "failed" });
        assert_eq!(saved, delivered);
        let mut pair = Vec::new();
        let mut signed = 0;
        for _ in 0..2 {
            let (headers, value) = tokio::time::timeout(Duration::from_secs(15), f.messages.recv())
                .await
                .unwrap()
                .unwrap();
            let data = if headers.contains_key("webhook-signature") {
                signed += 1;
                assert!(value["data"]["issue"].get("title").is_none());
                value["data"].clone()
            } else {
                let mut plain = value;
                assert_eq!(
                    plain["issue"].as_object_mut().unwrap().remove("title"),
                    Some(json!("agreed"))
                );
                plain
            };
            assert_eq!(data["question_ids"], json!([question_id]));
            assert_eq!(
                data["event_type"],
                if delivered { names[0] } else { names[1] }
            );
            assert!(!data.to_string().contains("Private"));
            pair.push(data);
        }
        assert_eq!(signed, 1);
        assert_eq!(pair[0], pair[1]);
        runtime.join().await;
        assert!(f.messages.try_recv().is_err());
        let jobs = sqlx::SqlitePool::connect(&format!(
            "sqlite:{}",
            f.directory
                .path()
                .join(crate::outbound::worker::JOBS_FILE)
                .display()
        ))
        .await
        .unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM Jobs")
            .fetch_one(&jobs)
            .await
            .unwrap();
        assert_eq!(count, 2);
    }
}

// Keep the production five-second busy timeout. The old per-question history
// scan held the WAL writer longer than that even with no subscriptions.
#[tokio::test]
async fn async_expiry_allows_another_workspace_to_persist_a_command() {
    use db::models::agent_runtime::AgentRunCommandRecord;
    use executors::runtime::{
        AGENT_RUN_COMMAND_SCHEMA_VERSION, AgentEventPayload as Payload, AgentRunPortCommand,
        AgentRunPortCommandEnvelope, AgentRunStatus, AgentRuntimeMessageRole, CanonicalMessage,
    };
    use sqlx::sqlite::{
        SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous,
    };

    for subscribed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(dir.path().join("history.sqlite"))
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full)
            .busy_timeout(Duration::from_secs(5));
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await
            .unwrap();
        let other = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        let f = Fixture::with_pool(db.clone()).await;
        let (_, _, _, target, issue) = server_access::ACTOR
            .scope(
                f.actor().await,
                runtime_write_tests::fixture_with_pool(db.clone()),
            )
            .await;
        let mut attempt = runtime_write_tests::plan_attempt(&db, &target).await;
        if subscribed {
            let mut params = f.params("question.expired", Some(issue));
            params["arguments"]["project_id"] = json!(target.project_id);
            f.subscribe(&params).await;
        }

        let message = Uuid::new_v4();
        let questions = vec![json!({"title":"Choose"}); 360];
        attempt
            .append(Payload::ProviderExtension {
                provider_namespace: "codex".into(),
                provider_event: "async_questions".into(),
                payload: json!({"schema_version":1,"message_id":message,"questions":questions}),
            })
            .await;
        for _ in 0..360 {
            attempt
                .append(Payload::Message {
                    message: CanonicalMessage {
                        role: AgentRuntimeMessageRole::User,
                        message_id: Uuid::new_v4(),
                        content: "u".repeat(30_000),
                    },
                    final_output: false,
                })
                .await;
        }

        let (workspace, session, run) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO workspaces(id,branch) VALUES(?,'other')")
            .bind(workspace)
            .execute(&other)
            .await
            .unwrap();
        sqlx::query("INSERT INTO sessions(id,workspace_id) VALUES(?,?)")
            .bind(session)
            .bind(workspace)
            .execute(&other)
            .await
            .unwrap();
        runtime_write_tests::insert_run(&other, session, workspace, run).await;
        let command = AgentRunPortCommandEnvelope {
            schema_version: AGENT_RUN_COMMAND_SCHEMA_VERSION,
            command_id: Uuid::new_v4(),
            agent_run_id: run,
            correlation_id: Uuid::new_v4(),
            idempotency_key: "other-command".into(),
            created_at: chrono::Utc::now(),
            command: AgentRunPortCommand::Steer {
                content: "continue".into(),
            },
        };
        // Capture committed facts without involving queue or HTTP workers.
        let (_guard, mut facts) = crate::outbound::observe(&db);
        let start = std::time::Instant::now();
        let (terminal, (offset, elapsed, result)) = tokio::join!(
            async {
                attempt
                    .append(Payload::LifecycleChanged {
                        status: AgentRunStatus::Succeeded,
                    })
                    .await;
                start.elapsed()
            },
            async {
                tokio::time::sleep(Duration::from_millis(12)).await;
                let write = std::time::Instant::now();
                let result = AgentRunCommandRecord::enqueue(&other, &command).await;
                (write.duration_since(start), write.elapsed(), result)
            }
        );
        eprintln!(
            "subscribed={subscribed} terminal={terminal:?} command_start={offset:?} enqueue={elapsed:?}"
        );
        assert!(result.unwrap().1);
        let saved: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM agent_run_commands WHERE command_id=? AND agent_run_id=?",
        )
        .bind(command.command_id)
        .bind(run)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(saved, 1);

        let mut ids = (0..360)
            .map(|i| format!("{}:{message}:{i}", attempt.id))
            .collect::<std::collections::HashSet<_>>();
        let mut sample = None;
        while let Ok(event) = facts.try_recv() {
            if let Detail::QuestionExpired { question_ids, .. } = &event.detail {
                assert_eq!(question_ids.len(), 1);
                assert!(ids.remove(&question_ids[0]));
                sample = Some(event);
            }
        }
        assert!(ids.is_empty());
        let jobs = f.jobs(sample.unwrap()).await;
        assert_eq!(jobs.len(), usize::from(subscribed));
        if subscribed {
            assert!(f.prepare(&jobs[0]).await.is_some());
        }
    }
}

#[tokio::test]
async fn workspace_membership_is_rechecked_between_endpoint_lookup_and_signing() {
    let f = Fixture::new().await;
    let db = f.access.pool();
    let workspace_id = Uuid::new_v4();
    sqlx::query("INSERT INTO workspaces(id,branch) VALUES(?,'test')")
        .bind(workspace_id)
        .execute(db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)",
    )
    .bind(workspace_id)
    .bind(f.project)
    .bind(f.issues[0])
    .execute(db)
    .await
    .unwrap();
    for filter in [None, Some(f.issues[0]), Some(f.issues[1])] {
        f.subscribe(&f.params("workspace.created", filter)).await;
    }
    let event = db::domain_events::workspace_scope(&mut db.acquire().await.unwrap(), workspace_id)
        .await
        .unwrap()
        .unwrap()
        .event(Detail::WorkspaceCreated { workspace_id });
    let jobs = f.jobs(event).await;
    assert_eq!(jobs.len(), 2);
    for job in &jobs {
        assert!(f.prepare(job).await.is_some());
        assert!(mcp::endpoint(db, &f.access, job).await.unwrap().is_some());
    }

    // Change just the Issue while a worker could be resolving DNS. Even
    // project-wide subscribers must not receive the stale association.
    sqlx::query("UPDATE local_workspace_links SET issue_id=? WHERE workspace_id=?")
        .bind(f.issues[1])
        .bind(workspace_id)
        .execute(db)
        .await
        .unwrap();
    for job in &jobs {
        assert!(f.prepare(job).await.is_none());
        assert!(mcp::endpoint(db, &f.access, job).await.unwrap().is_none());
    }
    sqlx::query("DELETE FROM workspaces WHERE id=?")
        .bind(workspace_id)
        .execute(db)
        .await
        .unwrap();
    for job in &jobs {
        assert!(f.prepare(job).await.is_none());
    }
}
