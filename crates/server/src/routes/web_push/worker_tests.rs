use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::Instant,
};
use tower::ServiceExt;

use super::*;

fn event(kind: DomainEventKind) -> DomainEvent {
    DomainEvent {
        run_id: Uuid::from_u128(1),
        attempt_id: Uuid::from_u128(2),
        workspace_id: Uuid::from_u128(3),
        session_id: Uuid::from_u128(4),
        occurred_at: Utc::now(),
        kind,
    }
}

#[test]
fn replay_keeps_logical_identity_and_question_sources_are_distinct() {
    let mut started = event(DomainEventKind::Started);
    let id = logical_id(&started);
    started.attempt_id = Uuid::from_u128(5);
    assert_eq!(logical_id(&started), id);
    let mut question = event(DomainEventKind::NonBlockingQuestion("same-id".into()));
    assert_ne!(
        logical_id(&question),
        logical_id(&event(DomainEventKind::QuestionBatch("same-id".into())))
    );
    assert_ne!(
        logical_id(&question),
        logical_id(&event(DomainEventKind::BlockingQuestion("same-id".into())))
    );
    let question_id = logical_id(&question);
    question.attempt_id = Uuid::new_v4();
    assert_ne!(question_id, logical_id(&question));
    assert_ne!(
        logical_id(&event(DomainEventKind::Finished(AgentRunStatus::Succeeded))),
        logical_id(&event(DomainEventKind::Finished(AgentRunStatus::Failed))),
    );
}

async fn fixture() -> (tempfile::TempDir, Arc<PushService>, Job) {
    let data = tempfile::tempdir().unwrap();
    let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
    sqlx::raw_sql(
        "CREATE TABLE web_push_settings(singleton INTEGER PRIMARY KEY, subject TEXT);
         CREATE TABLE web_push_managed_key(singleton INTEGER PRIMARY KEY, public_key TEXT);
         CREATE TABLE web_push_subscriptions(id BLOB PRIMARY KEY, owner BLOB, project_id BLOB,
            endpoint_hash TEXT, sealed BLOB, event_mask INTEGER, created_at INTEGER DEFAULT(unixepoch()));
         CREATE TABLE agent_runs(id BLOB PRIMARY KEY, workspace_id BLOB, session_id BLOB, status TEXT);
         CREATE TABLE agent_run_attempts(id BLOB PRIMARY KEY, agent_run_id BLOB, attempt_number INTEGER);
         CREATE TABLE agent_process_registry(run_attempt_id BLOB PRIMARY KEY, process_started_at TEXT);
         CREATE TABLE local_workspace_links(workspace_id BLOB PRIMARY KEY, project_id BLOB, issue_id BLOB);
         CREATE TABLE local_issues(id BLOB PRIMARY KEY, project_id BLOB, simple_id TEXT, title TEXT);",
    ).execute(&pool).await.unwrap();
    let access = server_access::test_support::access(
        pool.clone(),
        data.path().to_owned(),
        serde_json::json!({"keys":[]}),
    )
    .await;
    let service = Arc::new(PushService {
        access: access.clone(),
        pool: pool.clone(),
        data_dir: data.path().into(),
        key: tokio::sync::OnceCell::new(),
        available: true.into(),
    });
    let cookie = server_access::test_support::web_session(&access).await;
    let public_key = service.key().await.ok().unwrap().public_key.clone();
    let request_access = access.clone();
    let app = access.layer(Router::new().route(
        "/api/fixture",
        axum::routing::get(move || {
            let access = request_access.clone();
            let key = public_key.clone();
            async move {
                let owner = server_access::ACTOR.with(|principal| principal.user_id);
                let sealed = access
                    .seal_push_registration(serde_json::json!({
                        "lvk_locale": "en",
                        "endpoint":"https://fcm.googleapis.com/wp/local-test",
                        "keys":{"p256dh":key, "auth":URL_SAFE_NO_PAD.encode([7; 16])}
                    }))
                    .unwrap();
                axum::Json((owner, sealed))
            }
        }),
    ));
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/fixture")
                .header("host", "203.0.113.7:8443")
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (owner, sealed): (Uuid, Vec<u8>) =
        serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
    let source = event(DomainEventKind::Started);
    let job = Job {
        subscription_id: Uuid::new_v4(),
        owner,
        project_id: Uuid::new_v4(),
        issue_id: Uuid::new_v4(),
        logical_id: logical_id(&source),
        workspace_id: source.workspace_id,
        run_id: source.run_id,
        attempt_id: source.attempt_id,
        session_id: source.session_id,
        occurred_at: source.occurred_at,
        kind: source.kind,
    };
    sqlx::query("INSERT INTO web_push_subscriptions(id,owner,project_id,endpoint_hash,sealed,event_mask) VALUES(?,?,?,'fixture',?,127)")
        .bind(job.subscription_id).bind(owner).bind(job.project_id).bind(sealed)
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO agent_runs VALUES(?,?,?,'succeeded')")
        .bind(job.run_id)
        .bind(job.workspace_id)
        .bind(job.session_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO agent_run_attempts VALUES(?,?,1)")
        .bind(job.attempt_id)
        .bind(job.run_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO local_workspace_links VALUES(?,?,?)")
        .bind(job.workspace_id)
        .bind(job.project_id)
        .bind(job.issue_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO local_issues VALUES(?,?,'TEST-1','Original title')")
        .bind(job.issue_id)
        .bind(job.project_id)
        .execute(&pool)
        .await
        .unwrap();
    (data, service, job)
}

#[tokio::test]
async fn snapshot_and_delivery_checks_use_current_link_consent_and_attempt() {
    let (data, service, mut job) = fixture().await;
    let mut queue = open_storage(&data.path().join("jobs.sqlite"))
        .await
        .unwrap();
    // The event committed before publishing. A new consent is selected at publish,
    // and deletion before delivery stops it.
    publish(event(DomainEventKind::Started), &service, queue.clone())
        .await
        .unwrap();
    assert_eq!(
        target(&service.pool, &job, 32)
            .await
            .unwrap()
            .unwrap()
            .simple_id,
        "TEST-1"
    );
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM Jobs WHERE job_type='web_push_v1'")
        .fetch_one(queue.pool())
        .await
        .unwrap();
    assert_eq!(n, 1);
    sqlx::query("UPDATE web_push_subscriptions SET event_mask=0")
        .execute(&service.pool)
        .await
        .unwrap();
    assert!(target(&service.pool, &job, 32).await.unwrap().is_none());
    sqlx::query("UPDATE web_push_subscriptions SET event_mask=127")
        .execute(&service.pool)
        .await
        .unwrap();
    assert!(target(&service.pool, &job, 32).await.unwrap().is_some());
    job.kind = DomainEventKind::Finished(AgentRunStatus::Succeeded);
    assert!(actionable(&service.pool, &job).await.unwrap());
    sqlx::query("INSERT INTO agent_run_attempts VALUES(?,?,2)")
        .bind(Uuid::new_v4())
        .bind(job.run_id)
        .execute(&service.pool)
        .await
        .unwrap();
    assert!(!actionable(&service.pool, &job).await.unwrap());
    sqlx::query("UPDATE local_workspace_links SET issue_id=?")
        .bind(Uuid::new_v4())
        .execute(&service.pool)
        .await
        .unwrap();
    assert!(target(&service.pool, &job, 4).await.unwrap().is_none());

    // Multiple typed storages share the database without claiming each other's jobs.
    let mut another =
        SqliteStorage::new(queue.pool()).with_config(Config::default().queue("test_other"));
    another.push("different kind".to_owned()).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM Jobs WHERE job_type='test_other'")
            .fetch_one(queue.pool())
            .await
            .unwrap(),
        1
    );
    // Pending work is left alone by normal maintenance.
    queue.vacuum().await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM Jobs")
            .fetch_one(queue.pool())
            .await
            .unwrap(),
        2
    );
    let shutdown = CancellationToken::new();
    let stop = shutdown.clone();
    let (notifications, mut observed) = tokio::sync::mpsc::unbounded_channel();
    let worker = Monitor::new().register(move |_| {
        let notifications = notifications.clone();
        WorkerBuilder::new(format!("second-queue-{}", Uuid::new_v4()))
            .backend(another.clone())
            .build(move |job: String| {
                let notifications = notifications.clone();
                async move { notifications.send(job).unwrap() }
            })
    });
    let processing = tokio::spawn(worker.run_with_signal(async move {
        stop.cancelled().await;
        Ok(())
    }));
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), observed.recv())
            .await
            .unwrap()
            .as_deref(),
        Some("different kind")
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM Jobs WHERE job_type='web_push_v1' AND status='Pending'"
        )
        .fetch_one(queue.pool())
        .await
        .unwrap(),
        1
    );
    shutdown.cancel();
    tokio::time::timeout(SHUTDOWN_TIMEOUT, processing)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn production_worker_retries_at_15_and_30_seconds_and_prunes_terminal_jobs() {
    let (data, service, mut job) = fixture().await;
    let path = data.path().join("jobs.sqlite");
    let mut producer = open_storage(&path).await.unwrap();
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = reqwest::Client::builder()
        .proxy(
            reqwest::Proxy::all(format!("http://{}", proxy_listener.local_addr().unwrap()))
                .unwrap(),
        )
        .timeout(HTTP_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    // The production HTTP path makes a CONNECT attempt against a local fixture.
    // Each connection fails before TLS, without reaching a real Push service.
    let (send_observation, mut observed) = tokio::sync::mpsc::unbounded_channel();
    let proxy = tokio::spawn(async move {
        loop {
            let (mut stream, _) = proxy_listener.accept().await.unwrap();
            let mut buffer = [0u8; 2048];
            let count = stream.read(&mut buffer).await.unwrap();
            assert!(buffer[..count].starts_with(b"CONNECT fcm.googleapis.com:443 HTTP/1.1"));
            send_observation.send(Instant::now()).unwrap();
            stream
                .write_all(
                    b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
        }
    });
    let shutdown = CancellationToken::new();
    job.occurred_at -= EXPIRY;
    producer
        .push_task(
            TaskBuilder::new(job.clone())
                .max_attempts(MAX_ATTEMPTS)
                .build(),
        )
        .await
        .unwrap();
    job.occurred_at = Utc::now();
    producer
        .push_task(TaskBuilder::new(job).max_attempts(MAX_ATTEMPTS).build())
        .await
        .unwrap();
    drop(producer);
    // Reopen before processing, proving queued work survives loss of producer state.
    let mut storage = open_storage(&path).await.unwrap();
    let worker = tokio::spawn(run(service, storage.clone(), client, shutdown.clone()));
    let first = tokio::time::timeout(Duration::from_secs(10), observed.recv())
        .await
        .unwrap()
        .unwrap();
    let second = tokio::time::timeout(Duration::from_secs(23), observed.recv())
        .await
        .unwrap()
        .unwrap();
    let third = tokio::time::timeout(Duration::from_secs(38), observed.recv())
        .await
        .unwrap()
        .unwrap();
    assert!((Duration::from_secs(15)..Duration::from_secs(23)).contains(&(second - first)));
    assert!((Duration::from_secs(30)..Duration::from_secs(38)).contains(&(third - second)));
    let acknowledged = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let terminal: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM Jobs WHERE status='Done' OR (status='Failed' AND attempts=3)",
            )
            .fetch_one(storage.pool())
            .await
            .unwrap();
            if terminal == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await;
    if acknowledged.is_err() {
        let states: Vec<(String, i64)> = sqlx::query_as("SELECT status,attempts FROM Jobs")
            .fetch_all(storage.pool())
            .await
            .unwrap();
        panic!("expected terminal acknowledgements, observed {states:?}");
    }
    shutdown.cancel();
    tokio::time::timeout(SHUTDOWN_TIMEOUT, worker)
        .await
        .unwrap()
        .unwrap();
    storage.vacuum().await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM Jobs")
            .fetch_one(storage.pool())
            .await
            .unwrap(),
        0
    );
    assert!(observed.try_recv().is_err());
    proxy.abort();
}

#[tokio::test]
async fn a_queue_setup_failure_leaves_the_primary_pool_usable() {
    for (blocked, ready) in [
        (vec!["jobs.sqlite"], false),
        (vec![outbound::JOBS_FILE], true),
        (vec!["jobs.sqlite", outbound::JOBS_FILE], false),
    ] {
        let (data, service, _) = fixture().await;
        for name in &blocked {
            std::fs::create_dir(data.path().join(name)).unwrap();
        }
        let runtime = WebPushRuntime::start(
            service.pool.clone(),
            service.access.clone(),
            data.path().into(),
            CancellationToken::new(),
        )
        .await;
        assert_eq!(runtime.service.ready(), ready);
        assert_eq!(domain_events::enabled(&service.pool), blocked.len() < 2);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM agent_runs")
                .fetch_one(&service.pool)
                .await
                .unwrap(),
            1
        );
        runtime.join().await;
        assert!(!domain_events::enabled(&service.pool));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn killed_worker_probe() {
    let Some(path) = std::env::var_os("LVK_TEST_WEB_PUSH_KILLED_WORKER_DB") else {
        return;
    };
    let provider = std::env::var("LVK_TEST_WEB_PUSH_KILLED_WORKER_PROVIDER").unwrap();
    let storage = recovery_test_queue(Path::new(&path)).await;
    WorkerBuilder::new(format!("killed-{}", Uuid::new_v4()))
        .backend(storage.poll_with_interval(QUEUE_POLL_INTERVAL))
        .build(move |job: Job| {
            let provider = provider.clone();
            async move {
                let response = reqwest::Client::builder()
                    .no_proxy()
                    .build()
                    .unwrap()
                    .post(provider)
                    .body(URL_SAFE_NO_PAD.encode(&job.logical_id[..24]))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(response.status(), reqwest::StatusCode::CREATED);
                std::future::pending::<()>().await
            }
        })
        .run()
        .await
        .unwrap();
}

#[cfg(unix)]
async fn recovery_test_queue(path: &Path) -> SqliteStorage<Job> {
    open_storage(path).await.unwrap().with_config(
        Config::default()
            .queue("web_push_v1")
            .batch_size(1)
            .heartbeat_interval(Duration::from_secs(1)),
    )
}

#[cfg(unix)]
#[tokio::test]
async fn forced_process_exit_recovers_the_same_persisted_job() {
    let (data, _, job) = fixture().await;
    let path = data.path().join("jobs.sqlite");
    let mut storage = recovery_test_queue(&path).await;
    let tag = job.logical_id;
    storage
        .push_task(TaskBuilder::new(job).max_attempts(MAX_ATTEMPTS).build())
        .await
        .unwrap();
    let provider = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (sent, accepted) = tokio::sync::oneshot::channel();
    let sent = Arc::new(std::sync::Mutex::new(Some(sent)));
    let address = provider.local_addr().unwrap();
    let provider = tokio::spawn(async move {
        axum::serve(
            provider,
            Router::new().route(
                "/",
                axum::routing::post(move |topic: String| async move {
                    sent.lock().unwrap().take().unwrap().send(topic).unwrap();
                    axum::http::StatusCode::CREATED
                }),
            ),
        )
        .await
        .unwrap();
    });
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "routes::web_push::worker::tests::killed_worker_probe",
        ])
        .env("LVK_TEST_WEB_PUSH_KILLED_WORKER_DB", &path)
        .env(
            "LVK_TEST_WEB_PUSH_KILLED_WORKER_PROVIDER",
            format!("http://{address}/"),
        )
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(10), accepted)
            .await
            .unwrap()
            .unwrap(),
        URL_SAFE_NO_PAD.encode(&tag[..24])
    );
    // The handler may reach the provider before Apalis flushes its Lock event.
    // Both states retain the persisted claim for orphan recovery.
    let claimed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM Jobs WHERE status IN ('Queued','Running') AND lock_by LIKE 'killed-%')",
    )
    .fetch_one(storage.pool())
    .await
    .unwrap();
    assert!(claimed);
    child.kill().await.unwrap();
    provider.abort();
    drop(storage);

    let storage = recovery_test_queue(&path).await;
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let stop = CancellationToken::new();
    let stopped = stop.clone();
    let monitor = Monitor::new().register(move |_| {
        let sender = sender.clone();
        WorkerBuilder::new(format!("recovered-{}", Uuid::new_v4()))
            .backend(storage.clone().poll_with_interval(QUEUE_POLL_INTERVAL))
            .build(move |job: Job, attempt: Attempt| {
                let sender = sender.clone();
                async move { sender.send((job.logical_id, attempt.current())).unwrap() }
            })
    });
    let result = tokio::spawn(monitor.run_with_signal(async move {
        stopped.cancelled().await;
        Ok(())
    }));
    let (delivered_tag, attempt) = tokio::time::timeout(Duration::from_secs(12), receiver.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(delivered_tag, tag);
    assert_eq!(attempt, 2);
    stop.cancel();
    tokio::time::timeout(SHUTDOWN_TIMEOUT, result)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn backoff_releases_the_four_http_slots_but_preserves_the_eight_job_limit() {
    let (data, service, job) = fixture().await;
    let mut queue = open_storage(&data.path().join("jobs.sqlite"))
        .await
        .unwrap();
    queue
        .push_all(futures_util::stream::iter(
            (0..9)
                .map(|_| {
                    TaskBuilder::new(job.clone())
                        .max_attempts(MAX_ATTEMPTS)
                        .build()
                })
                .collect::<Vec<_>>(),
        ))
        .await
        .unwrap();

    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://{}", proxy.local_addr().unwrap())).unwrap())
        .timeout(HTTP_TIMEOUT)
        .build()
        .unwrap();
    let stop = CancellationToken::new();
    let task = tokio::spawn(run(service, queue, client, stop.clone()));

    for _ in 0..2 {
        let mut connections = Vec::new();
        for _ in 0..4 {
            let (stream, _) = tokio::time::timeout(Duration::from_secs(5), proxy.accept())
                .await
                .unwrap()
                .unwrap();
            connections.push(stream);
        }
        // While these four attempts are open, other admitted jobs cannot send.
        assert!(
            tokio::time::timeout(Duration::from_millis(250), proxy.accept())
                .await
                .is_err()
        );
        for mut connection in connections {
            connection
                .write_all(
                    b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
        }
    }
    // All eight jobs are now in backoff. The ninth job still cannot use the free HTTP slots.
    assert!(
        tokio::time::timeout(Duration::from_millis(250), proxy.accept())
            .await
            .is_err()
    );
    stop.cancel();
    // The monitor can use its full shutdown timeout while a job is backing off.
    tokio::time::timeout(SHUTDOWN_TIMEOUT + Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn language_change_during_preparation_is_retryable() {
    let (_data, service, job) = fixture().await;
    let (_, bit) = event_kind(&job.kind);
    let original = target(&service.pool, &job, bit)
        .await
        .unwrap()
        .unwrap()
        .sealed;
    let access = service.access.clone();
    let cookie = server_access::test_support::web_session(&access).await;
    let pool = service.pool.clone();
    let route_service = service.clone();
    let id = job.subscription_id;
    let app = access.layer(Router::new().route(
        "/api/fixture",
        axum::routing::get(move || async move {
            super::super::update_locale(
                axum::extract::State(pool),
                axum::Extension(route_service),
                axum::extract::Path(id),
                axum::Json(super::super::LocalePreference {
                    locale: "ja".into(),
                }),
            )
            .await
        }),
    ));
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/fixture")
                .header("host", "203.0.113.7:8443")
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::NO_CONTENT);
    assert!(matches!(
        registration_is_current(&job, &service, bit, &original).await,
        Err(DeliveryError::RegistrationChanged)
    ));
    send_if_current(&job, &service, async |_| Ok(201))
        .await
        .unwrap();
}

#[tokio::test]
async fn cancelling_native_questions_are_no_longer_actionable_for_push() {
    let (_data, service, mut job) = fixture().await;
    let pool = &service.pool;
    sqlx::raw_sql(
        "ALTER TABLE agent_run_attempts ADD COLUMN status TEXT DEFAULT 'awaiting_input';
         UPDATE agent_runs SET status='awaiting_input';
         CREATE TABLE agent_run_state(agent_run_id BLOB,last_run_attempt_number INTEGER);
         INSERT INTO agent_run_state SELECT id,1 FROM agent_runs;
         CREATE TABLE agent_events(agent_run_id BLOB,run_attempt_id BLOB,run_attempt_number INTEGER,
            sequence INTEGER,created_at TEXT,event_envelope TEXT);
         CREATE TABLE agent_run_commands(agent_run_id BLOB,created_at TEXT,command_envelope TEXT,command_id BLOB,delivery_status TEXT,delivery_attempts INTEGER,target_event_id BLOB,failure_kind TEXT);",
    )
    .execute(pool)
    .await
    .unwrap();
    let envelope = serde_json::json!({
        "agent_run_id":job.run_id, "run_attempt_id":job.attempt_id,
        "payload":{"type":"input_requested","data":{"input_id":"question"}}
    });
    sqlx::query("INSERT INTO agent_events VALUES(?,?,1,1,'now',?)")
        .bind(job.run_id)
        .bind(job.attempt_id)
        .bind(envelope.to_string())
        .execute(pool)
        .await
        .unwrap();
    job.kind = DomainEventKind::BlockingQuestion("question".into());
    assert!(actionable(pool, &job).await.unwrap());
    sqlx::raw_sql("UPDATE agent_runs SET status='cancelling'; UPDATE agent_run_attempts SET status='cancelling';")
        .execute(pool).await.unwrap();
    for kind in [
        DomainEventKind::BlockingQuestion("question".into()),
        DomainEventKind::NonBlockingQuestion("question".into()),
    ] {
        job.kind = kind;
        assert!(!actionable(pool, &job).await.unwrap());
        send_if_current(&job, &service, async |_| {
            panic!("unanswerable question reached Push transport")
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn send_sets_provider_headers_and_cannot_delete_a_renewed_registration() {
    let (_data, service, job) = fixture().await;
    let topic = URL_SAFE_NO_PAD.encode(&job.logical_id[..24]);
    send_if_current(&job, &service, async |message| {
        let request = web_push::request_builder::build_request::<reqwest::Body>(message);
        let headers = request.headers();
        assert_eq!(headers["ttl"], "1800");
        assert_eq!(headers["urgency"], "normal");
        assert_eq!(headers["content-encoding"], "aes128gcm");
        assert_eq!(headers["topic"], topic.as_str());
        assert!(
            headers["authorization"]
                .to_str()
                .unwrap()
                .starts_with("vapid ")
        );
        Ok(201)
    })
    .await
    .unwrap();
    assert!(matches!(
        send_if_current(&job, &service, async |_| Ok(429)).await,
        Err(DeliveryError::Http(429))
    ));
    let original: Vec<u8> =
        sqlx::query_scalar("SELECT sealed FROM web_push_subscriptions WHERE id=?")
            .bind(job.subscription_id)
            .fetch_one(&service.pool)
            .await
            .unwrap();
    let renewed = [99u8, 22u8];
    send_if_current(&job, &service, async |_| {
        sqlx::query("UPDATE web_push_subscriptions SET sealed=? WHERE id=?")
            .bind(renewed.as_slice())
            .bind(job.subscription_id)
            .execute(&service.pool)
            .await
            .unwrap();
        Ok(410)
    })
    .await
    .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, Vec<u8>>("SELECT sealed FROM web_push_subscriptions WHERE id=?")
            .bind(job.subscription_id)
            .fetch_one(&service.pool)
            .await
            .unwrap(),
        renewed
    );
    sqlx::query("UPDATE web_push_subscriptions SET sealed=? WHERE id=?")
        .bind(original)
        .bind(job.subscription_id)
        .execute(&service.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE access_members SET state='disabled'")
        .execute(&service.pool)
        .await
        .unwrap();
    send_if_current(&job, &service, async |_| {
        panic!("revoked members cannot receive Push")
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn malformed_payload_is_terminal_without_using_transport() {
    let (data, service, job) = fixture().await;
    sqlx::query("UPDATE local_issues SET simple_id=?")
        .bind("x".repeat(4000))
        .execute(&service.pool)
        .await
        .unwrap();
    let mut queue = open_storage(&data.path().join("jobs.sqlite"))
        .await
        .unwrap();
    queue
        .push_task(TaskBuilder::new(job).max_attempts(MAX_ATTEMPTS).build())
        .await
        .unwrap();
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://{}", proxy.local_addr().unwrap())).unwrap())
        .build()
        .unwrap();
    let stop = CancellationToken::new();
    let task = tokio::spawn(run(service, queue.clone(), client, stop.clone()));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM Jobs WHERE status='Killed' AND attempts=1)",
            )
            .fetch_one(queue.pool())
            .await
            .unwrap()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(250), proxy.accept())
            .await
            .is_err()
    );
    stop.cancel();
    tokio::time::timeout(SHUTDOWN_TIMEOUT, task)
        .await
        .unwrap()
        .unwrap();
    queue.vacuum().await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM Jobs")
            .fetch_one(queue.pool())
            .await
            .unwrap(),
        0
    );
}

async fn pending_count<T: 'static>(storage: &SqliteStorage<T>) -> usize {
    storage
        .list_tasks(&Filter {
            status: Some(Status::Pending),
            page: 1,
            page_size: None,
        })
        .await
        .unwrap()
        .len()
}

#[tokio::test]
async fn outbound_write_contention_and_valid_push() {
    use db::domain_events::{self, Detail, Event, Run};
    for busy in [false, true] {
        let (data, service, job) = fixture().await;
        sqlx::raw_sql(
            r#"CREATE TABLE webhook_destinations(id BLOB, generation INTEGER, enabled INTEGER, events TEXT, project_ids TEXT);
               INSERT INTO webhook_destinations VALUES(randomblob(16),1,1,'["run.succeeded"]',NULL);
               CREATE TABLE mcp_event_subscriptions(id BLOB,generation INTEGER,issue_id BLOB,project_id BLOB,event_name TEXT,expires_ns INTEGER);"#,
        ).execute(&service.pool).await.unwrap();
        let push = open_storage(&data.path().join("jobs.sqlite"))
            .await
            .unwrap();
        let jobs = open_jobs(&data.path().join(outbound::JOBS_FILE))
            .await
            .unwrap();
        // Start the runtime's actual producer, without any network workers.
        let tasks = TaskTracker::new();
        let _guard = domain_events::register(
            &service.pool,
            publisher(
                service.clone(),
                Some(push.clone()),
                Some(jobs.clone()),
                tasks.clone(),
            ),
        );
        let event = event(DomainEventKind::Finished(AgentRunStatus::Succeeded));
        let fact = Event::new(
            job.project_id,
            Detail::RunSucceeded {
                run: Run {
                    workspace_id: event.workspace_id,
                    session_id: event.session_id,
                    run_id: event.run_id,
                    run_attempt_id: event.attempt_id,
                    execution_mode: "plan".into(),
                    run_status: "succeeded".into(),
                },
            },
        );
        let blocker = if busy {
            Some(jobs.begin_with("BEGIN IMMEDIATE").await.unwrap())
        } else {
            None
        };
        let t = Instant::now();
        domain_events::publish(&service.pool, vec![fact]);
        let returned = t.elapsed();
        // The current-thread executor has not polled the producers yet.
        assert_eq!(tasks.len(), 2);
        tasks.close();
        let enqueue_push = async {
            loop {
                if pending_count(&push).await == 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        tokio::time::timeout(Duration::from_millis(900), enqueue_push)
            .await
            .unwrap();
        let persisted = t.elapsed();
        if busy {
            assert!(
                !tasks.is_empty(),
                "outbound producer should still be waiting on SQLite"
            );
        }
        tokio::time::timeout(Duration::from_secs(2), tasks.wait())
            .await
            .unwrap();
        let settled = t.elapsed();
        drop(blocker);
        // Acquire the writer after cancellation to include SQLx rollback.
        jobs.begin_with("BEGIN IMMEDIATE")
            .await
            .unwrap()
            .rollback()
            .await
            .unwrap();
        let storage = SqliteStorage::<crate::outbound::Job>::new(&jobs)
            .with_config(Config::default().queue("webhook_v1"));
        let count = pending_count(&storage).await;
        eprintln!(
            "busy={busy} publish_return_us={} push_visible_us={} all_settled_us={} webhook_jobs={count}",
            returned.as_micros(),
            persisted.as_micros(),
            settled.as_micros()
        );
        assert_eq!(count, if busy { 0 } else { 1 });
    }
}

#[tokio::test]
async fn saturated_outbound_batches_do_not_consume_push_slots() {
    use db::domain_events::{Detail, Event, Run};
    let (data, service, job) = fixture().await;
    let push = open_storage(&data.path().join("jobs.sqlite"))
        .await
        .unwrap();
    let jobs = open_jobs(&data.path().join(outbound::JOBS_FILE))
        .await
        .unwrap();
    let tasks = TaskTracker::new();
    let send = publisher(service, Some(push.clone()), Some(jobs), tasks.clone());
    // No await: all producer slots are occupied before the next submission.
    for _ in 0..=ADMISSION_BATCHES {
        send(vec![Event::new(job.project_id, Detail::IssueCreated)]);
    }
    assert_eq!(tasks.len(), ADMISSION_BATCHES);
    send(vec![Event::new(
        job.project_id,
        Detail::RunStarted {
            run: Run {
                workspace_id: job.workspace_id,
                session_id: job.session_id,
                run_id: job.run_id,
                run_attempt_id: job.attempt_id,
                execution_mode: "plan".into(),
                run_status: "running".into(),
            },
        },
    )]);
    assert_eq!(tasks.len(), ADMISSION_BATCHES + 1);
    tasks.close();
    tasks.wait().await;
    assert_eq!(pending_count(&push).await, 1);
}
