//! Isolated, real SQLite + Apalis + HTTP. Only the callback and OAuth provider
//! are fixtures. Domain tests separately exercise the authoritative writers.
use std::collections::{BTreeMap, BTreeSet};

use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use db::domain_events::{self, Detail, EVENT_NAMES, Issue, Run};
use serde_json::{Value, json};
use tokio::{
    sync::mpsc,
    time::{Instant, sleep, timeout},
};

use super::*;
use crate::{outbound::payload_schema, routes::web_push::WebPushRuntime};

struct Fixture {
    dir: tempfile::TempDir,
    pool: SqlitePool,
    access: Access,
    issue: Issue,
    workspace: Uuid,
    url: String,
    messages: mpsc::UnboundedReceiver<(HeaderMap, Value)>,
    listener: tokio::task::JoinHandle<()>,
    response: tokio::sync::watch::Sender<StatusCode>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.listener.abort();
    }
}

impl Fixture {
    async fn new(status: StatusCode, delay: Duration) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        db::run_migrations(&pool).await.unwrap();
        let access = server_access::test_support::migrated_access(
            pool.clone(),
            dir.path().into(),
            json!({"keys":[]}),
        )
        .await;
        let project = Uuid::new_v4();
        let issue_id = Uuid::new_v4();
        let workspace = Uuid::new_v4();
        let column = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'Events','EVT')")
            .bind(project)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order) VALUES(?,?,'Todo','blue',0)").bind(column).bind(project).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,description,sort_order) VALUES(?,?,1,'EVT-1',?,'private-title','private-body',0)").bind(issue_id).bind(project).bind(column).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO workspaces(id,branch) VALUES(?,'fixture')")
            .bind(workspace)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO local_workspace_links(workspace_id,issue_id,project_id) VALUES(?,?,?)",
        )
        .bind(workspace)
        .bind(issue_id)
        .bind(project)
        .execute(&pool)
        .await
        .unwrap();
        let issue = domain_events::issue(&mut pool.acquire().await.unwrap(), issue_id)
            .await
            .unwrap()
            .unwrap();
        let (tx, messages) = mpsc::unbounded_channel();
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/mock-work?secret=endpoint-token",
            socket.local_addr().unwrap()
        );
        let (response, status) = tokio::sync::watch::channel(status);
        let app = Router::new().route(
            "/mock-work",
            post(
                move |headers: HeaderMap, Json(value): Json<Value>| async move {
                    tx.send((headers, value)).unwrap();
                    sleep(delay).await;
                    *status.borrow()
                },
            ),
        );
        let listener = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        Self {
            dir,
            pool,
            access,
            issue,
            workspace,
            url,
            messages,
            listener,
            response,
        }
    }

    async fn subscribe(&self, name: &str) -> Uuid {
        mcp::subscribe_fixture(
            &self.access,
            name,
            self.issue.project_id,
            Some(self.issue.issue_id),
            &self.url,
            &[8; 32],
        )
        .await
    }

    async fn webhook(&self, name: &str, auth: bool) -> Uuid {
        let id = Uuid::new_v4();
        let data = json!({"url":self.url,"header":auth.then_some(["x-fixture",name])});
        let sealed = self
            .access
            .seal_outbound("webhook", id, &data)
            .await
            .unwrap();
        sqlx::query("INSERT INTO webhook_destinations(id,revision,generation,name,enabled,events,origin,has_auth,sealed)
            VALUES(?,?,1,'test',1,?,'http://localhost',?,?)")
            .bind(id).bind(Uuid::new_v4()).bind(json!([name]).to_string()).bind(auth).bind(sealed).execute(&self.pool).await.unwrap();
        id
    }

    async fn start(&self) -> (WebPushRuntime, SqlitePool) {
        let runtime = WebPushRuntime::start(
            self.pool.clone(),
            self.access.clone(),
            self.dir.path().into(),
            CancellationToken::new(),
        )
        .await;
        assert!(domain_events::enabled(&self.pool));
        let jobs = SqlitePool::connect(&format!(
            "sqlite:{}",
            self.dir.path().join(JOBS_FILE).display()
        ))
        .await
        .unwrap();
        (runtime, jobs)
    }

    async fn next(&mut self) -> (HeaderMap, Value) {
        timeout(Duration::from_secs(20), self.messages.recv())
            .await
            .unwrap()
            .unwrap()
    }

    fn events(&self) -> Vec<Event> {
        use Detail::*;
        let workspace_id = self.workspace;
        let session_id = Uuid::new_v4();
        let run = Run {
            workspace_id,
            session_id,
            run_id: Uuid::new_v4(),
            run_attempt_id: Uuid::new_v4(),
            execution_mode: "plan".into(),
            run_status: "running".into(),
        };
        let mut events = [
            IssueCreated,
            IssueUpdated {
                changed_fields: vec!["priority".into()],
            },
            IssueStatusChanged {
                previous_status_id: Uuid::new_v4(),
            },
            IssueArchived,
            IssueCommentAdded {
                comment_id: Uuid::new_v4(),
            },
            WorkspaceCreated { workspace_id },
            WorkspaceArchived { workspace_id },
            SessionCreated {
                workspace_id,
                session_id,
            },
            RunStarted { run: run.clone() },
            RunSucceeded {
                run: Run {
                    run_status: "succeeded".into(),
                    ..run.clone()
                },
            },
            RunFailed {
                run: Run {
                    run_status: "crashed".into(),
                    ..run.clone()
                },
            },
            RunCancelled {
                run: Run {
                    run_status: "cancelled".into(),
                    ..run.clone()
                },
            },
            QuestionRequested {
                source: domain_events::QuestionSource::Batch("private-batch".into()),
                run: run.clone(),
                kind: "async_specification".into(),
                question_ids: vec!["q1".into(), "q2".into()],
            },
            QuestionAnswered {
                run: run.clone(),
                kind: "async_specification".into(),
                question_ids: vec!["q1".into()],
            },
            QuestionExpired {
                run: run.clone(),
                kind: "async_specification".into(),
                question_ids: vec!["q2".into()],
            },
            ApprovalRequested {
                run: run.clone(),
                kind: "approval".into(),
                approval_id: "a".into(),
            },
            ApprovalResolved {
                run,
                kind: "approval".into(),
                approval_id: "a".into(),
                approved: false,
            },
        ]
        .into_iter()
        .map(|detail| Event::for_issue(self.issue.clone(), detail))
        .collect::<Vec<_>>();
        let auto_merge_id = Uuid::new_v4();
        for detail in [
            AutoMergeSucceeded {
                auto_merge_id,
                status: "succeeded".into(),
                published: Some(true),
                needs_reconciliation: false,
                source_issues: vec![self.issue.clone()],
            },
            AutoMergeFailed {
                auto_merge_id,
                status: "recovery_required".into(),
                published: None,
                needs_reconciliation: true,
                source_issues: vec![self.issue.clone()],
            },
        ] {
            events.push(Event::new(self.issue.project_id, detail));
        }
        events
    }
}

async fn wait_status(db: &SqlitePool, status: &str, n: i64) {
    timeout(Duration::from_secs(20), async {
        loop {
            let count: i64 = sqlx::query_scalar("SELECT count(*) FROM Jobs WHERE status=?")
                .bind(status)
                .fetch_one(db)
                .await
                .unwrap();
            if n == count {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("expected {n} jobs in {status}"));
}

#[tokio::test]
async fn all_19_independent_subscriptions_share_one_fact_and_redact_titles() {
    let mut f = Fixture::new(StatusCode::ACCEPTED, Duration::ZERO).await;
    let events = f.events();
    let mut expected = BTreeMap::new();
    for (name, event) in EVENT_NAMES.into_iter().zip(&events) {
        assert_eq!(name, event.name());
        f.webhook(name, true).await;
        expected.insert(name, (event, f.subscribe(name).await));
    }
    assert_eq!(expected.len(), 19);
    let (runtime, jobs) = f.start().await;
    domain_events::publish(&f.pool, events.clone());
    let mut checked = BTreeSet::new();
    for _ in 0..38 {
        let (headers, body) = f.next().await;
        let text = body.to_string();
        assert!(
            !text.contains("private-body")
                && !text.contains("endpoint-token")
                && !text.contains("private-batch")
        );
        let signed = headers.contains_key("webhook-id");
        let data = if signed { &body["data"] } else { &body };
        let name = data["event_type"].as_str().unwrap();
        assert!(checked.insert((name.to_owned(), signed)));
        let (event, subscription) = expected[name];
        assert_eq!(data["event_id"], json!(event.event_id));
        if signed {
            assert_eq!(body["name"], name);
            assert_eq!(body["eventId"], headers["webhook-id"].to_str().unwrap());
            assert_eq!(headers["x-mcp-subscription-id"], subscription.to_string());
            assert!(headers.contains_key("webhook-signature"));
            assert!(!text.contains("private-title") && !headers.contains_key("x-fixture"));
            assert_eq!(data, &event.mcp_payload());
            let schema = payload_schema(name);
            assert!(
                schema["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|k| data.get(k.as_str().unwrap()).is_some())
            );
            assert!(
                data.as_object()
                    .unwrap()
                    .keys()
                    .all(|k| schema["properties"].get(k).is_some())
            );
        } else {
            assert_eq!(headers["x-fixture"], name);
            assert_eq!(body, json!(event));
            assert!(text.contains("private-title"));
        }
    }
    wait_status(&jobs, "Done", 38).await;
    let admitted: Vec<(String, i64)> =
        sqlx::query_as("SELECT job_type,count(*) FROM Jobs GROUP BY job_type ORDER BY job_type")
            .fetch_all(&jobs)
            .await
            .unwrap();
    assert_eq!(
        admitted,
        [("mcp_events_v1".into(), 19), ("webhook_v1".into(), 19)]
    );
    let rows: Vec<Vec<u8>> = sqlx::query_scalar("SELECT job FROM Jobs")
        .fetch_all(&jobs)
        .await
        .unwrap();
    assert_eq!(rows.len(), 38);
    assert!(
        rows.iter()
            .all(|job| !String::from_utf8_lossy(job).contains("endpoint-token"))
    );
    runtime.join().await;
}

// Isolate log assertions from other tests changing tracing callsite interest
// while workers restart. Only the child installs a global subscriber.
async fn log_probe(name: &str) -> bool {
    const PROBE: &str = "LVK_OUTBOUND_LOG_TEST";
    if std::env::var_os(PROBE).is_some() {
        return true;
    }
    let child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg(format!("outbound::worker::tests::{name}"))
        .env(PROBE, "1")
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    let stdout = String::from_utf8_lossy(&child.stdout);
    assert!(
        child.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&child.stderr)
    );
    false
}

fn warning_log(f: &Fixture) -> std::path::PathBuf {
    let log = f.dir.path().join("failures.log");
    let subscriber = tracing_subscriber::fmt()
        .with_writer(std::fs::File::create(&log).unwrap())
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();
    log
}

#[tokio::test]
async fn persisted_http_failures_survive_restart_and_stop_at_six() {
    if !log_probe("persisted_http_failures_survive_restart_and_stop_at_six").await {
        return;
    }
    let mut f = Fixture::new(StatusCode::SERVICE_UNAVAILABLE, Duration::ZERO).await;
    let log = warning_log(&f);
    let event = Event::for_issue(f.issue.clone(), Detail::IssueCreated);
    f.webhook(event.name(), false).await;
    f.subscribe(event.name()).await;
    let mut previous: Option<(http::HeaderValue, http::HeaderValue, http::HeaderValue)> = None;
    let mut first = None;
    for attempt in 1..=6 {
        let (runtime, jobs) = f.start().await;
        if attempt == 1 {
            domain_events::publish(&f.pool, vec![event.clone()]);
        }
        for _ in 0..2 {
            let (headers, body) = f.next().await;
            if let Some(id) = headers.get("webhook-id") {
                let stamp = headers["webhook-timestamp"].to_owned();
                let signature = headers["webhook-signature"].to_owned();
                if let Some((old_id, old_stamp, old_signature)) = previous {
                    assert_eq!(id, &old_id);
                    assert_ne!(stamp, old_stamp);
                    assert_ne!(signature, old_signature);
                }
                previous = Some((id.to_owned(), stamp, signature));
                assert_eq!(body["data"]["event_id"], json!(event.event_id));
            } else {
                assert!(!headers.contains_key("x-fixture"));
                assert_eq!(body["event_id"], json!(event.event_id));
            }
        }
        wait_status(&jobs, if attempt == 6 { "Done" } else { "Failed" }, 2).await;
        runtime.join().await;
        let warnings = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            warnings
                .matches("Outbound delivery permanently failed")
                .count(),
            if attempt == 6 { 2 } else { 0 }
        );
        assert!(!warnings.contains("endpoint-token") && !warnings.contains("private-title"));
        let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
            "SELECT CAST(json_extract(metadata,'$.sends') AS INTEGER),
                    CAST(json_extract(metadata,'$.first') AS INTEGER), run_at-done_at
             FROM Jobs ORDER BY id",
        )
        .fetch_all(&jobs)
        .await
        .unwrap();
        assert_eq!(rows.len(), 2);
        let base = 10 * 4_i64.pow(attempt - 1);
        for (count, _, delay) in &rows {
            assert_eq!(*count, attempt as i64);
            assert!((base * 4 / 5 - 5..=base * 6 / 5).contains(delay));
        }
        let starts = [rows[0].1, rows[1].1];
        assert_eq!(*first.get_or_insert(starts), starts);
        if attempt < 6 {
            // Advance only scheduled time, preserving both persisted budgets.
            sqlx::query("UPDATE Jobs SET run_at=unixepoch()-1")
                .execute(&jobs)
                .await
                .unwrap();
            sleep(Duration::from_millis(1010)).await;
        } else {
            Channel::Mcp.storage(&jobs).vacuum().await.unwrap();
            wait_status(&jobs, "Done", 0).await;
        }
        jobs.close().await;
    }
}

#[tokio::test]
async fn timeout_and_deadline_do_not_block_commit_or_start_an_overdue_request() {
    let mut f = Fixture::new(StatusCode::OK, Duration::from_secs(60)).await;
    f.webhook("issue.created", false).await;
    f.subscribe("issue.created").await;
    let (runtime, jobs) = f.start().await;
    let start = Instant::now();
    domain_events::publish(
        &f.pool,
        vec![Event::for_issue(f.issue.clone(), Detail::IssueCreated)],
    );
    assert!(start.elapsed() < Duration::from_secs(2));
    f.next().await;
    f.next().await;
    // Use the existing Push queue and worker. The no-longer-subscribed
    // notification must finish while the outbound HTTP calls are still stuck.
    let push_jobs = SqlitePool::connect(&format!(
        "sqlite:{}",
        f.dir.path().join("jobs.sqlite").display()
    ))
    .await
    .unwrap();
    let mut push =
        SqliteStorage::new(&push_jobs).with_config(Config::default().queue("web_push_v1"));
    push.push(
        json!({"subscription_id":Uuid::new_v4(),"owner":Uuid::new_v4(),
            "project_id":f.issue.project_id,"issue_id":f.issue.issue_id,"run_id":Uuid::new_v4(),
            "attempt_id":Uuid::new_v4(),"workspace_id":f.workspace,"session_id":Uuid::new_v4(),
            "occurred_at":Utc::now(),"kind":"Started","logical_id":vec![0_u8;32]
        }),
    )
    .await
    .unwrap();
    timeout(Duration::from_secs(5), wait_status(&push_jobs, "Done", 1))
        .await
        .unwrap();
    wait_status(&jobs, "Failed", 2).await;
    let elapsed = start.elapsed();
    assert!(elapsed >= Duration::from_secs(10) && elapsed < Duration::from_secs(18));
    runtime.join().await;
    sqlx::query("UPDATE Jobs SET run_at=0,metadata=json_set(metadata,'$.first',CAST(unixepoch()-3600 AS TEXT))").execute(&jobs).await.unwrap();
    let (runtime, _) = f.start().await;
    wait_status(&jobs, "Done", 2).await;
    assert!(f.messages.try_recv().is_err());
    runtime.join().await;
}

#[tokio::test]
async fn mcp_preflight_failures_are_distinct_from_stale_grants() {
    if !log_probe("mcp_preflight_failures_are_distinct_from_stale_grants").await {
        return;
    }
    let mut f = Fixture::new(StatusCode::OK, Duration::ZERO).await;
    let log = warning_log(&f);
    let (runtime, jobs) = f.start().await;
    runtime.join().await;
    let mut events: Vec<_> = f
        .events()
        .into_iter()
        .filter(|e| e.name().starts_with("issue."))
        .collect();
    for event in &events {
        f.subscribe(event.name()).await;
    }
    f.subscribe("session.created").await;
    events.push(Event::for_issue(
        f.issue.clone(),
        Detail::SessionCreated {
            workspace_id: Uuid::new_v4(),
            session_id: Uuid::new_v4(),
        },
    ));

    // Measure the complete signed JSON envelope and pad a public ID with ASCII
    // to hit exactly 256 KiB and one byte over it. Keep timestamp width fixed.
    let subscription = f.subscribe("question.answered").await;
    let question = f
        .events()
        .into_iter()
        .find(|e| e.name() == "question.answered")
        .unwrap();
    let job = Job {
        target: mcp::targets(&f.pool, &question)
            .await
            .unwrap()
            .pop()
            .unwrap(),
        delivery_id: Uuid::new_v4(),
        event: question.clone(),
    };
    let post = mcp::prepare(&f.pool, &f.access, &job)
        .await
        .unwrap()
        .unwrap();
    let mut padded = question.clone();
    let Detail::QuestionAnswered { question_ids, .. } = &mut padded.detail else {
        unreachable!()
    };
    question_ids[0].push_str(&"x".repeat(256 * 1024 - post.body.len()));
    let mut oversized = padded.clone();
    oversized.event_id = Uuid::new_v4();
    let Detail::QuestionAnswered { question_ids, .. } = &mut oversized.detail else {
        unreachable!()
    };
    question_ids[0].push('x');
    let accepted = padded.event_id;
    events.extend([oversized, padded]);
    Channel::Mcp.enqueue(&f.pool, &jobs, &events).await;

    // After registration: corrupt one ciphertext, one signing key (even with
    // a usable old key), then revoke, expire and replace three other grants.
    let id = f.subscribe("issue.updated").await;
    let bad = f
        .access
        .seal_outbound(
            "mcp",
            id,
            &json!({"url":f.url,"resource":f.access.resource(),"key":"secret-key-canary"}),
        )
        .await
        .unwrap();
    sqlx::query("UPDATE mcp_event_subscriptions SET encrypted=?,previous_key=encrypted,rotate_until_ns=? WHERE id=?")
        .bind(bad).bind(i64::MAX).bind(id).execute(&f.pool).await.unwrap();
    sqlx::raw_sql(
        "UPDATE mcp_event_subscriptions SET encrypted=zeroblob(40) WHERE event_name='issue.created';
         DELETE FROM mcp_event_subscriptions WHERE event_name='issue.archived';
         UPDATE mcp_event_subscriptions SET expires_ns=0 WHERE event_name='issue.status_changed';
         UPDATE mcp_event_subscriptions SET generation=~generation WHERE event_name='issue.comment_added';"
    ).execute(&f.pool).await.unwrap();
    let (runtime, _) = f.start().await;
    wait_status(&jobs, "Done", 8).await;
    let (_, body) = f.next().await;
    assert_eq!(body["data"]["event_id"], json!(accepted));
    assert_eq!(serde_json::to_vec(&body).unwrap().len(), 256 * 1024);
    assert!(f.messages.try_recv().is_err());
    let attempts: Vec<i64> = sqlx::query_scalar("SELECT attempts FROM Jobs")
        .fetch_all(&jobs)
        .await
        .unwrap();
    assert_eq!(attempts, [1; 8]);

    // Key store outage is retryable. Restore the same key before advancing
    // only the schedule of this job. No replacement subscription is needed.
    let key = f.dir.path().join("access.key");
    let saved = f.dir.path().join("offline.key");
    std::fs::rename(&key, &saved).unwrap();
    let mut next = question;
    next.event_id = Uuid::new_v4();
    let next_id = next.event_id;
    Channel::Mcp.enqueue(&f.pool, &jobs, &[next]).await;
    wait_status(&jobs, "Failed", 1).await;
    assert!(f.messages.try_recv().is_err());
    std::fs::rename(saved, key).unwrap();
    sqlx::query("UPDATE Jobs SET run_at=0 WHERE status='Failed'")
        .execute(&jobs)
        .await
        .unwrap();
    let (headers, body) = f.next().await;
    assert_eq!(headers["x-mcp-subscription-id"], subscription.to_string());
    assert_eq!(body["data"]["event_id"], json!(next_id));
    wait_status(&jobs, "Done", 9).await;
    runtime.join().await;
    let warnings = std::fs::read_to_string(log).unwrap();
    assert_eq!(
        warnings
            .matches("Outbound delivery permanently failed")
            .count(),
        3
    );
    for reason in [
        "invalid_credential",
        "invalid_signing_key",
        "payload_too_large",
    ] {
        let line = warnings.lines().find(|line| line.contains(reason)).unwrap();
        assert!(line.contains("delivery_id=") && line.contains("mcp_events_v1"));
    }
    for private in [
        "private-title",
        "endpoint-token",
        "secret-key-canary",
        "xxxxxxxxxx",
    ] {
        assert!(!warnings.contains(private));
    }
    Channel::Mcp.storage(&jobs).vacuum().await.unwrap();
    wait_status(&jobs, "Done", 0).await;
}

#[tokio::test]
async fn permanent_mcp_errors_stop_only_the_rejected_delivery() {
    for status in [
        StatusCode::GONE,
        StatusCode::PAYLOAD_TOO_LARGE,
        StatusCode::UNAUTHORIZED,
    ] {
        let mut f = Fixture::new(status, Duration::ZERO).await;
        let subscription = f.subscribe("issue.comment_added").await;
        let (runtime, jobs) = f.start().await;
        for n in 1..=2 {
            let comment_id = Uuid::new_v4();
            let event = Event::for_issue(f.issue.clone(), Detail::IssueCommentAdded { comment_id });
            let event_id = event.event_id;
            domain_events::publish(&f.pool, vec![event]);
            let (headers, body) = f.next().await;
            assert_eq!(headers["x-mcp-subscription-id"], subscription.to_string());
            assert!(headers.contains_key("webhook-signature"));
            assert_eq!(body["data"]["event_id"], json!(event_id));
            assert_eq!(body["data"]["comment_id"], json!(comment_id));
            wait_status(&jobs, "Done", n).await;
            f.response.send(StatusCode::NO_CONTENT).unwrap();
        }
        let attempts: Vec<i64> = sqlx::query_scalar("SELECT attempts FROM Jobs")
            .fetch_all(&jobs)
            .await
            .unwrap();
        assert_eq!(attempts, [1, 1]);
        assert!(f.messages.try_recv().is_err());
        runtime.join().await;
    }
}

#[tokio::test]
async fn generic_webhook_still_schedules_retry_for_gone() {
    let mut f = Fixture::new(StatusCode::GONE, Duration::ZERO).await;
    f.webhook("issue.created", false).await;
    let (runtime, jobs) = f.start().await;
    domain_events::publish(
        &f.pool,
        vec![Event::for_issue(f.issue.clone(), Detail::IssueCreated)],
    );
    let (_, first) = f.next().await;
    wait_status(&jobs, "Failed", 1).await;
    let retry: bool = sqlx::query_scalar(
        "SELECT attempts=1 AND run_at>done_at AND json_extract(metadata,'$.terminal') IS NULL FROM Jobs"
    ).fetch_one(&jobs).await.unwrap();
    assert!(retry);
    f.response.send(StatusCode::NO_CONTENT).unwrap();
    sqlx::query("UPDATE Jobs SET run_at=0")
        .execute(&jobs)
        .await
        .unwrap();
    let (_, second) = f.next().await;
    assert_eq!(first, second);
    wait_status(&jobs, "Done", 1).await;
    runtime.join().await;
}

#[tokio::test]
async fn obsolete_jobs_never_revive_after_material_edits_or_expiry() {
    let mut f = Fixture::new(StatusCode::OK, Duration::ZERO).await;
    let first = f.webhook("issue.created", false).await;
    let second = f.webhook("issue.created", true).await;
    let third = f.webhook("issue.created", false).await;
    let subscription = f.subscribe("issue.created").await;
    let (runtime, jobs) = f.start().await;
    runtime.join().await;
    let event = Event::for_issue(f.issue.clone(), Detail::IssueCreated);
    for channel in [Channel::Webhook, Channel::Mcp] {
        channel
            .enqueue(&f.pool, &jobs, std::slice::from_ref(&event))
            .await;
    }
    wait_status(&jobs, "Pending", 4).await;
    sqlx::query("UPDATE webhook_destinations SET generation=generation+1 WHERE id=?")
        .bind(first)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE webhook_destinations SET name='retained' WHERE id=?")
        .bind(second)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM webhook_destinations WHERE id=?")
        .bind(third)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE mcp_event_subscriptions SET expires_ns=0 WHERE id=?")
        .bind(subscription)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(subscription, f.subscribe("issue.created").await);
    let (runtime, _) = f.start().await;
    wait_status(&jobs, "Done", 4).await;
    let (headers, body) = f.next().await;
    assert_eq!(headers["x-fixture"], "issue.created");
    assert_eq!(body, json!(event));
    assert!(f.messages.try_recv().is_err());
    runtime.join().await;
}

#[cfg(unix)]
fn recovery_worker(service: Service) -> tokio::task::JoinHandle<()> {
    let storage = Channel::Webhook.storage(&service.jobs).with_config(
        Config::default()
            .queue(Channel::Webhook.queue())
            .batch_size(1)
            .heartbeat_interval(Duration::from_secs(1)),
    );
    tokio::spawn(async move {
        WorkerBuilder::new(format!("restart-{}", Uuid::new_v4()))
            .backend(storage.poll_with_interval(Duration::from_millis(200)))
            .data(service)
            .build(deliver)
            .run()
            .await
            .unwrap();
    })
}

// Run the real delivery handler in a separate process with an isolated
// destination. The parent kills it after receiving POST and before sending ACK.
#[cfg(unix)]
#[tokio::test]
async fn crash_probe() {
    let Ok(path) = std::env::var("LVK_OUTBOUND_TEST_QUEUE") else {
        return;
    };
    let jobs = SqlitePool::connect(&path).await.unwrap();
    let mut f = Fixture::new(StatusCode::OK, Duration::ZERO).await;
    f.url = std::env::var("LVK_OUTBOUND_TEST_URL").unwrap();
    let id: Uuid = std::env::var("LVK_OUTBOUND_TEST_ID")
        .unwrap()
        .parse()
        .unwrap();
    let data = json!({"url":f.url,"header":null});
    let sealed = f.access.seal_outbound("webhook", id, &data).await.unwrap();
    sqlx::query("INSERT INTO webhook_destinations(id,revision,generation,name,enabled,events,origin,has_auth,sealed)
        VALUES(?,?,1,'test',1,'[\"issue.created\"]','http://localhost',0,?)")
        .bind(id).bind(Uuid::new_v4()).bind(sealed).execute(&f.pool).await.unwrap();
    recovery_worker(Service {
        db: f.pool.clone(),
        jobs,
        access: f.access.clone(),
        channel: Channel::Webhook,
        stop: CancellationToken::new(),
    })
    .await
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn killed_in_flight_attempt_consumes_a_slot_and_apalis_recovers_the_job() {
    let mut f = Fixture::new(StatusCode::OK, Duration::from_secs(60)).await;
    let id = f.webhook("issue.created", false).await;
    let (runtime, jobs) = f.start().await;
    runtime.join().await;
    let event = Event::for_issue(f.issue.clone(), Detail::IssueCreated);
    Channel::Webhook
        .enqueue(&f.pool, &jobs, std::slice::from_ref(&event))
        .await;
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "outbound::worker::tests::crash_probe"])
        .env(
            "LVK_OUTBOUND_TEST_QUEUE",
            format!("sqlite:{}", f.dir.path().join(JOBS_FILE).display()),
        )
        .env("LVK_OUTBOUND_TEST_ID", id.to_string())
        .env("LVK_OUTBOUND_TEST_URL", &f.url)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let (_, body) = f.next().await;
    assert_eq!(body, json!(event));
    child.kill().await.unwrap();
    let before: (String, String) = sqlx::query_as(
        "SELECT json_extract(metadata,'$.sends'),json_extract(metadata,'$.first') FROM Jobs",
    )
    .fetch_one(&jobs)
    .await
    .unwrap();
    assert_eq!(before.0, "1");
    let worker = recovery_worker(Service {
        db: f.pool.clone(),
        jobs: jobs.clone(),
        access: f.access.clone(),
        channel: Channel::Webhook,
        stop: CancellationToken::new(),
    });
    assert_eq!(f.next().await.1, body);
    let after: (String, String) = sqlx::query_as(
        "SELECT json_extract(metadata,'$.sends'),json_extract(metadata,'$.first') FROM Jobs",
    )
    .fetch_one(&jobs)
    .await
    .unwrap();
    assert_eq!(after, ("2".into(), before.1));
    worker.abort();
}

#[tokio::test]
async fn session_commit_reaches_both_channels_and_survives_a_broken_queue() {
    use db::models::session::{CreateSession, Session};
    let mut f = Fixture::new(StatusCode::NO_CONTENT, Duration::ZERO).await;
    f.webhook("session.created", false).await;
    f.subscribe("session.created").await;
    let (runtime, jobs) = f.start().await;
    let input = CreateSession {
        name: Some("not-public".into()),
        executor: None,
    };
    let id = Uuid::new_v4();
    Session::create(&f.pool, &input, id, f.workspace)
        .await
        .unwrap();
    assert!(
        Session::create(&f.pool, &input, id, f.workspace)
            .await
            .is_err()
    );
    let (_, mut plain) = f.next().await;
    let (_, mut signed) = f.next().await;
    if plain.get("data").is_some() {
        std::mem::swap(&mut plain, &mut signed);
    }
    assert_eq!(plain["session_id"], json!(id));
    assert_eq!(plain["event_type"], "session.created");
    assert_eq!(
        plain["issue"].as_object_mut().unwrap().remove("title"),
        Some(json!("private-title"))
    );
    assert_eq!(plain, signed["data"]);
    assert!(!plain.to_string().contains("not-public"));
    wait_status(&jobs, "Done", 2).await;
    sqlx::query("CREATE TRIGGER reject_job BEFORE INSERT ON Jobs BEGIN SELECT RAISE(ABORT,'fixture failure'); END;").execute(&jobs).await.unwrap();
    let other = Uuid::new_v4();
    Session::create(&f.pool, &input, other, f.workspace)
        .await
        .unwrap();
    assert!(Session::find_by_id(&f.pool, other).await.unwrap().is_some());
    // Join drains outstanding producer tasks, including failed admissions.
    runtime.join().await;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM Jobs")
        .fetch_one(&jobs)
        .await
        .unwrap();
    assert_eq!(count, 2);
}
