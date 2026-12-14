use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use db::domain_events::{Detail, Issue};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::*;

struct Fixture {
    _data: tempfile::TempDir,
    access: Access,
    pool: SqlitePool,
    service: Router,
    cookie: String,
    csrf: String,
    project: Uuid,
}

impl Fixture {
    async fn new() -> Self {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql(include_str!(
            "../../../../db/migrations/20261215000100_webhook_destinations.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("CREATE TABLE projects(id BLOB PRIMARY KEY,name TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects VALUES(?,'Example')")
            .bind(project)
            .execute(&pool)
            .await
            .unwrap();
        let data = tempfile::tempdir().unwrap();
        let access = server_access::test_support::access(
            pool.clone(),
            data.path().into(),
            json!({"keys":[]}),
        )
        .await;
        let cookie = server_access::test_support::web_session(&access).await;
        let service = access.layer(
            Router::new()
                .nest("/api", router(pool.clone(), access.clone()))
                .merge(server_access::router(access.clone())),
        );
        let mut f = Self {
            _data: data,
            access,
            pool,
            service,
            cookie,
            project,
            csrf: String::new(),
        };
        let status = f
            .call("GET", "/api/access/status", Value::Null, StatusCode::OK)
            .await;
        f.csrf = status["csrf"].as_str().unwrap().to_owned();
        f
    }

    async fn authorize(&self) {
        sqlx::query("UPDATE access_members SET role='admin'")
            .execute(&self.pool)
            .await
            .unwrap();
    }

    async fn call(&self, method: &str, path: &str, body: Value, status: StatusCode) -> Value {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "203.0.113.7:8443")
            .header("cookie", &self.cookie)
            .header("x-lvk-csrf", &self.csrf)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let r = self.service.clone().oneshot(request).await.unwrap();
        assert_eq!(r.status(), status, "{method} {path}");
        let bytes = to_bytes(r.into_body(), 10000).await.unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("sensitive"));
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    fn event(&self) -> Event {
        Event::for_issue(
            Issue {
                project_id: self.project,
                issue_id: Uuid::new_v4(),
                status_id: Uuid::new_v4(),
                simple_id: "LOCAL-1".into(),
                title: "Public title".into(),
                status: "todo".into(),
                archived: false,
            },
            Detail::IssueCreated,
        )
    }

    async fn pending_job(&self, id: Uuid) -> Job {
        let event = self.event();
        let target = targets(&self.pool, &event)
            .await
            .unwrap()
            .into_iter()
            .find(|t| t.id == id)
            .unwrap();
        Job {
            delivery_id: Uuid::new_v4(),
            event,
            target,
        }
    }

    async fn prepare(&self, job: &Job) -> Option<Post> {
        prepare(&self.pool, &self.access, job).await.unwrap()
    }
}

const LIST: &str = "/api/webhooks";

fn input() -> Value {
    json!({"name":"Example","enabled":true,"project_ids":null,"events":["issue.created"],
        "url":"http://127.0.0.1:8080/sensitive?key=sensitive",
        "auth":{"mode":"replace","name":"Authorization","value":"Bearer sensitive"}})
}

#[tokio::test]
async fn requires_browser_admin_and_csrf_and_validates_without_echoing_credentials() {
    let mut f = Fixture::new().await;
    for method in ["GET", "POST", "PUT", "DELETE"] {
        let path = if matches!(method, "PUT" | "DELETE") {
            format!("{LIST}/{}", Uuid::new_v4())
        } else {
            LIST.into()
        };
        f.call(method, &path, input(), StatusCode::FORBIDDEN).await;
    }
    f.authorize().await;
    let csrf = std::mem::take(&mut f.csrf);
    f.call("POST", LIST, input(), StatusCode::FORBIDDEN).await;
    f.csrf = csrf;
    let mut invalid = input();
    invalid.as_object_mut().unwrap().remove("project_ids");
    f.call("POST", LIST, invalid, StatusCode::BAD_REQUEST).await;
    for (key, value) in [
        ("url", json!("http://8.8.8.8/sensitive")),
        ("url", json!("https://user:sensitive@127.0.0.1")),
        ("url", json!("http://127.0.0.1/#sensitive")),
        ("url", Value::Null),
        ("events", json!([])),
        ("events", json!(["issue.bad"])),
        ("project_ids", json!([])),
        ("project_ids", json!([Uuid::new_v4()])),
        ("auth", json!({"mode":"sensitive"})),
        (
            "auth",
            json!({"mode":"replace","name":"X-Token","value":"sensitive\r\nHost: test"}),
        ),
    ] {
        let mut invalid = input();
        invalid[key] = value;
        f.call("POST", LIST, invalid, StatusCode::BAD_REQUEST).await;
    }
    for name in [
        "hOst",
        "content-length",
        "Transfer-Encoding",
        "Connection",
        "Content-Type",
        "Proxy-Authorization",
        "bad header",
    ] {
        let mut invalid = input();
        invalid["auth"]["name"] = name.into();
        f.call("POST", LIST, invalid, StatusCode::BAD_REQUEST).await;
    }
    let result = f.call("GET", LIST, Value::Null, StatusCode::OK).await;
    assert_eq!(result["destinations"], json!([]));
    assert_eq!(result["events"], json!(EVENT_NAMES));
}

#[tokio::test]
async fn encrypted_destinations_filter_independently_and_only_material_edits_cancel_jobs() {
    let f = Fixture::new().await;
    f.authorize().await;
    let created = f.call("POST", LIST, input(), StatusCode::OK).await;
    assert_eq!(created["origin"], "http://127.0.0.1:8080");
    assert_eq!(created["has_auth"], true);
    let id = serde_json::from_value::<Uuid>(created["id"].clone()).unwrap();
    let path = format!("{LIST}/{id}");
    let mut second = input();
    second["project_ids"] = json!([f.project]);
    second["auth"] = json!({"mode":"remove"});
    let other = f.call("POST", LIST, second, StatusCode::OK).await;
    let other_id = serde_json::from_value(other["id"].clone()).unwrap();
    let result = f.call("GET", LIST, Value::Null, StatusCode::OK).await;
    assert_eq!(result["destinations"].as_array().unwrap().len(), 2);
    let sealed: Vec<u8> = sqlx::query_scalar("SELECT sealed FROM webhook_destinations WHERE id=?")
        .bind(id)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert!(!String::from_utf8_lossy(&sealed).contains("sensitive"));
    assert!(Secrets::load(&f.access, other_id, &sealed).await.is_none());
    assert!(f.access.open_outbound("mcp", id, &sealed).await.is_none());

    let unrelated = Event::new(Uuid::new_v4(), Detail::IssueCreated);
    let matches = targets(&f.pool, &unrelated).await.unwrap();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].id, id);
    let archived = Event::new(f.project, Detail::IssueArchived);
    assert!(targets(&f.pool, &archived).await.unwrap().is_empty());
    let job = f.pending_job(id).await;
    let other_job = f.pending_job(other_id).await;
    assert!(f.prepare(&other_job).await.unwrap().headers.is_empty());
    assert!(!serde_json::to_string(&job).unwrap().contains("sensitive"));
    let mut edit = input();
    edit["revision"] = created["revision"].clone();
    edit["name"] = "Renamed".into();
    edit["url"] = Value::Null;
    edit["auth"] = json!({"mode":"keep"});
    let renamed = f.call("PUT", &path, edit.clone(), StatusCode::OK).await;
    f.call("PUT", &path, edit.clone(), StatusCode::CONFLICT)
        .await;
    let post = f.prepare(&job).await.unwrap();
    assert_eq!(post.url, input()["url"]);
    assert_eq!(post.headers["authorization"], "Bearer sensitive");
    assert!(post.headers["authorization"].is_sensitive());
    assert_eq!(post.body, serde_json::to_vec(&job.event).unwrap());
    edit["revision"] = renamed["revision"].clone();
    edit["url"] = "http://127.0.0.1/new".into();
    f.call("PUT", &path, edit.clone(), StatusCode::BAD_REQUEST)
        .await;
    edit["url"] = Value::Null;
    for (key, value) in [
        (
            "auth",
            json!({"mode":"replace","name":"X-API-Key","value":"sensitive"}),
        ),
        ("auth", json!({"mode":"remove"})),
        ("url", json!("http://127.0.0.1/new")),
        ("project_ids", json!([f.project])),
        ("events", json!(["issue.created", "issue.archived"])),
        ("enabled", json!(false)),
    ] {
        let current = f.pending_job(id).await;
        edit[key] = value;
        let saved = f.call("PUT", &path, edit.clone(), StatusCode::OK).await;
        edit["revision"] = saved["revision"].clone();
        assert!(f.prepare(&current).await.is_none(), "{key}");
        assert!(f.prepare(&other_job).await.is_some());
    }
    assert_eq!(targets(&f.pool, &job.event).await.unwrap().len(), 1);
    edit["enabled"] = true.into();
    f.call("PUT", &path, edit, StatusCode::OK).await;
    assert!(f.prepare(&job).await.is_none());
    let before_delete = f.pending_job(id).await;
    f.call("DELETE", &path, Value::Null, StatusCode::NO_CONTENT)
        .await;
    assert!(f.prepare(&before_delete).await.is_none());
    assert!(f.prepare(&other_job).await.is_some());
}
