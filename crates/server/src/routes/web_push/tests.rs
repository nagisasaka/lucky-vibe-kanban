use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use tower::ServiceExt;

use super::*;

#[test]
fn endpoint_allowlist_and_locale_tags() {
    for endpoint in [
        "https://fcm.googleapis.com/fcm/send/token",
        "https://fcm.googleapis.com/wp/token",
        "https://updates.push.services.mozilla.com/wpush/v2/token",
        "https://web.push.apple.com/token",
        "https://wns2.notify.windows.com/w/token",
    ] {
        assert!(valid_endpoint(endpoint), "{endpoint}");
    }
    for endpoint in [
        "http://fcm.googleapis.com/fcm/send/x",
        "https://127.0.0.1/fcm/send/x",
        "https://fcm.googleapis.com.evil.example/fcm/send/x",
        "https://user@fcm.googleapis.com/fcm/send/x",
        "https://fcm.googleapis.com:444/fcm/send/x",
        "https://fcm.googleapis.com/fcm/send/x#y",
        "https://fcm.googleapis.com/other",
    ] {
        assert!(!valid_endpoint(endpoint), "{endpoint}");
    }
    for locale in ["en", "ja", "zh-Hans", "pt-BR", "qaa-x-test"] {
        assert!(valid_locale(locale));
    }
    for locale in ["", "ja_", "ja--JP", "ja 日", "-ja", "ja-", "overlongtag"] {
        assert!(!valid_locale(locale));
    }
}

#[tokio::test]
async fn subject_authorization_and_existing_registration() {
    let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
    sqlx::raw_sql(
        "CREATE TABLE web_push_settings(singleton INTEGER PRIMARY KEY, subject TEXT);
         CREATE TABLE web_push_managed_key(singleton INTEGER PRIMARY KEY, public_key TEXT);
         CREATE TABLE projects(id BLOB PRIMARY KEY, name TEXT);
         CREATE TABLE web_push_subscriptions(
            id BLOB PRIMARY KEY, owner BLOB, project_id BLOB, endpoint_hash TEXT, sealed BLOB,
            event_mask INTEGER DEFAULT 127, created_at INTEGER DEFAULT(unixepoch()), UNIQUE(endpoint_hash,project_id)
         );",
    ).execute(&pool).await.unwrap();
    let data = tempfile::tempdir().unwrap();
    let access = server_access::test_support::access(
        pool.clone(),
        data.path().to_owned(),
        json!({"keys":[]}),
    )
    .await;
    let service = Arc::new(PushService {
        access: access.clone(),
        pool: pool.clone(),
        data_dir: data.path().into(),
        key: tokio::sync::OnceCell::new(),
        available: true.into(),
    });
    let app = access.layer(
        Router::new()
            .nest(
                "/api",
                subscription_router(service.clone()).with_state(pool.clone()),
            )
            .merge(server_access::router(access.clone())),
    );
    let cookie = server_access::test_support::web_session(&access).await;
    let request = |method: &str, path: &str, csrf: Option<&str>, body: Value| {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "203.0.113.7:8443")
            .header("cookie", &cookie)
            .header("content-type", "application/json");
        if let Some(csrf) = csrf {
            request = request.header("x-lvk-csrf", csrf);
        }
        request.body(Body::from(body.to_string())).unwrap()
    };
    let response = app
        .clone()
        .oneshot(request("GET", "/api/access/status", None, Value::Null))
        .await
        .unwrap();
    let access_status: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 10000).await.unwrap()).unwrap();
    let csrf = access_status["csrf"].as_str().unwrap();

    let call = |method: &'static str, path: &'static str, csrf: Option<&str>, value: Value| {
        app.clone().oneshot(request(method, path, csrf, value))
    };
    let response = call("GET", "/api/web-push", None, Value::Null)
        .await
        .unwrap();
    let status: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 10000).await.unwrap()).unwrap();
    assert!(status.get("vapid_subject").is_none());
    let original_key = status["public_key"].as_str().unwrap();
    const SUBJECT: &str = "/api/web-push/vapid-subject";
    assert_eq!(
        call(
            "PUT",
            SUBJECT,
            Some(csrf),
            json!({"subject":"mailto:example@example.org"})
        )
        .await
        .unwrap()
        .status(),
        StatusCode::FORBIDDEN
    );

    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects VALUES(?,'Example')")
        .bind(project)
        .execute(&pool)
        .await
        .unwrap();
    let mut point = [0; 65];
    point[0] = 4;
    let response = call("POST", "/api/web-push", Some(csrf), json!({
        "project_id": project, "locale": "ja",
        "subscription": {"endpoint": "https://fcm.googleapis.com/wp/fixture",
            "keys":{"p256dh":URL_SAFE_NO_PAD.encode(point),"auth":URL_SAFE_NO_PAD.encode([0;16])}}
    })).await.unwrap();
    assert!(response.status().is_success());
    let registration: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 10000).await.unwrap()).unwrap();
    let id = registration["id"].as_str().unwrap();
    let foreign_id = Uuid::new_v4();
    let foreign_endpoint = "https://fcm.googleapis.com/wp/foreign-fixture";
    let foreign_hash = format!("{:x}", Sha256::digest(foreign_endpoint.as_bytes()));
    sqlx::query("INSERT INTO web_push_subscriptions(id,owner,project_id,endpoint_hash,sealed) VALUES(?,?,?,?,X'00')")
        .bind(foreign_id).bind(Uuid::new_v4()).bind(project).bind(&foreign_hash)
        .execute(&pool).await.unwrap();
    assert_eq!(call("POST", "/api/web-push", Some(csrf), json!({
        "project_id": project, "locale": "ja",
        "subscription": {"endpoint": foreign_endpoint,
            "keys":{"p256dh":URL_SAFE_NO_PAD.encode(point),"auth":URL_SAFE_NO_PAD.encode([0;16])}}
    })).await.unwrap().status(), StatusCode::CONFLICT);
    let foreign_events = format!("/api/web-push/{foreign_id}/events");
    assert_eq!(
        app.clone()
            .oneshot(request(
                "POST",
                &foreign_events,
                Some(csrf),
                json!({"event_mask":0})
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );

    sqlx::query("UPDATE access_members SET role='admin'")
        .execute(&pool)
        .await
        .unwrap();
    let response = call("GET", "/api/web-push", None, Value::Null)
        .await
        .unwrap();
    let admin_status: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 10000).await.unwrap()).unwrap();
    assert_eq!(admin_status.get("vapid_subject"), Some(&Value::Null));
    assert_eq!(
        call(
            "PUT",
            SUBJECT,
            None,
            json!({"subject":"mailto:example@example.org"})
        )
        .await
        .unwrap()
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            "PUT",
            SUBJECT,
            Some(csrf),
            json!({"subject":"http://example.org"})
        )
        .await
        .unwrap()
        .status(),
        StatusCode::BAD_REQUEST
    );
    for desired in [
        Some("mailto:example@example.org"),
        Some("https://example.org/contact"),
        None,
    ] {
        assert_eq!(
            call("PUT", SUBJECT, Some(csrf), json!({"subject":desired}))
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(service.saved_subject().await.unwrap().as_deref(), desired);
        let response = call("GET", "/api/web-push", None, Value::Null)
            .await
            .unwrap();
        let status: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 10000).await.unwrap()).unwrap();
        assert_eq!(status["vapid_subject"], json!(desired));
        assert_eq!(status["public_key"], original_key);
        assert_eq!(status["registrations"].as_array().unwrap().len(), 1);
        assert_eq!(status["registrations"][0]["id"], id);
    }
    let response = app
        .clone()
        .oneshot(request(
            "POST",
            &format!("/api/web-push/{id}/locale"),
            Some(csrf),
            json!({"locale":"pt-BR"}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let (owner, sealed): (Uuid, Vec<u8>) =
        sqlx::query_as("SELECT owner,sealed FROM web_push_subscriptions WHERE id=?")
            .bind(Uuid::parse_str(id).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    let registration = access.open_push_registration(&sealed, owner).await.unwrap();
    assert_eq!(registration["lvk_locale"], "pt-BR");
}

#[tokio::test]
async fn migration_discards_deliveries_and_preserves_consent_and_archive_trigger() {
    let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
    sqlx::raw_sql(
        "CREATE TABLE projects(id BLOB PRIMARY KEY);
         CREATE TABLE agent_runs(id BLOB PRIMARY KEY, status TEXT, provider_id TEXT, workspace_id BLOB);
         CREATE TABLE agent_events(event_id BLOB, agent_run_id BLOB, run_attempt_id BLOB, sequence INTEGER, event_envelope TEXT, created_at TEXT);
         CREATE TABLE agent_run_attempts(id BLOB, agent_run_id BLOB, attempt_number INTEGER, finished_at TEXT);
         CREATE TABLE local_workspace_links(workspace_id BLOB, project_id BLOB, issue_id BLOB, created_at TEXT, updated_at TEXT);
         CREATE TABLE local_issues(id BLOB, archive_link_revision INTEGER);
         CREATE TABLE generated_issue_workspaces(workspace_id BLOB, issue_id BLOB, eligibility_revision INTEGER, attempt_result TEXT);
         CREATE TABLE agent_process_registry(run_attempt_id BLOB, process_started_at TEXT);",
    ).execute(&pool).await.unwrap();

    for migration in [
        include_str!("../../../../db/migrations/20261018180000_web_push.sql"),
        include_str!("../../../../db/migrations/20261031180000_web_push_event_preferences.sql"),
        include_str!("../../../../db/migrations/20261202020001_web_push_current_events.sql"),
        include_str!("../../../../db/migrations/20261202030000_web_push_isolate_registration.sql"),
    ] {
        sqlx::raw_sql(migration).execute(&pool).await.unwrap();
    }
    let project = Uuid::new_v4();
    let owner = Uuid::new_v4();
    let subscription = Uuid::new_v4();
    let run = Uuid::new_v4();
    let workspace = Uuid::new_v4();
    let issue = Uuid::new_v4();
    sqlx::query("INSERT INTO projects VALUES(?)")
        .bind(project)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO agent_runs VALUES(?,'running','codex',?)")
        .bind(run)
        .bind(workspace)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO local_issues VALUES(?,0)")
        .bind(issue)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)",
    )
    .bind(workspace)
    .bind(project)
    .bind(issue)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO web_push_subscriptions(id,owner,project_id,endpoint_hash,sealed,created_at,event_mask) VALUES(?,?,?,'endpoint',X'FEDC',4321,66)")
        .bind(subscription).bind(owner).bind(project).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO web_push_managed_key VALUES(1,'same-key')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO web_push_deliveries(subscription_id,event_key,agent_run_id,kind) VALUES(?,'pending',?,'started')")
        .bind(subscription).bind(run).execute(&pool).await.unwrap();

    sqlx::raw_sql(include_str!(
        "../../../../db/migrations/20261204000000_web_push_apalis.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let record: (Uuid, Uuid, Uuid, String, Vec<u8>, i64, i64) = sqlx::query_as(
        "SELECT id,owner,project_id,endpoint_hash,sealed,created_at,event_mask FROM web_push_subscriptions"
    ).fetch_one(&pool).await.unwrap();
    assert_eq!(
        record,
        (
            subscription,
            owner,
            project,
            "endpoint".into(),
            vec![0xfe, 0xdc],
            4321,
            66
        )
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT public_key FROM web_push_managed_key")
            .fetch_one(&pool)
            .await
            .unwrap(),
        "same-key"
    );
    assert_eq!(sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM sqlite_schema WHERE name IN ('web_push_deliveries', 'web_push_projection', 'web_push_current_project_boundaries', 'agent_runtime_current_tick_sources')"
    ).fetch_one(&pool).await.unwrap(), 0);
    assert!(
        sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&pool)
            .await
            .unwrap()
            .is_empty()
    );
    sqlx::query("UPDATE local_workspace_links SET updated_at=datetime('now')")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT archive_link_revision FROM local_issues")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
}
