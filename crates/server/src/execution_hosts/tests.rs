use std::{
    net::SocketAddr,
    sync::atomic::{AtomicUsize, Ordering},
};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
    routing::get,
};
use ed25519_dalek::{Signer, SigningKey};
use execution_host::{PROTOCOL, WorkerFrame, fingerprint, proof, unknown_observation};
use futures_util::{SinkExt, StreamExt};
use sqlx::sqlite::SqlitePoolOptions;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, server::TlsStream};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config, tungstenite::Message,
};
use tower::ServiceExt;

use super::*;

const MIGRATION: &str = include_str!("../../../db/migrations/20261217134006_execution_hosts.sql");

async fn fixture() -> (Hosts, Arc<AtomicUsize>) {
    let count = Arc::new(AtomicUsize::new(0));
    let updates = count.clone();
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .after_connect(move |conn, _| {
            let updates = updates.clone();
            Box::pin(async move {
                conn.lock_handle().await?.set_preupdate_hook(move |_| {
                    updates.fetch_add(1, Ordering::SeqCst);
                });
                Ok(())
            })
        })
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::raw_sql(MIGRATION).execute(&pool).await.unwrap();
    (Hosts::new(pool), count)
}

async fn enroll(hosts: &Hosts, key: &SigningKey) -> Uuid {
    let token = hosts.issue("shared").await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    hosts
        .register(Register {
            token,
            public_key: key.verifying_key().to_bytes(),
        })
        .await
        .unwrap()
}

async fn concurrent_fixture() -> (Hosts, tempfile::NamedTempFile) {
    let file = tempfile::NamedTempFile::new().unwrap();
    let pool = SqlitePoolOptions::new()
        .min_connections(2)
        .max_connections(2)
        .connect_with(sqlx::sqlite::SqliteConnectOptions::new().filename(file.path()))
        .await
        .unwrap();
    sqlx::raw_sql(MIGRATION).execute(&pool).await.unwrap();
    (Hosts::new(pool), file)
}

#[tokio::test]
async fn enrollment_is_single_use_atomic_and_hashed() {
    let (hosts, _file) = concurrent_fixture().await;
    let start = Utc::now().timestamp_millis();
    let token = hosts.issue("shared").await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let (hash, expires): (Vec<u8>, i64) =
        sqlx::query_as("SELECT digest,expires_at FROM worker_enrollment_tokens")
            .fetch_one(&hosts.pool)
            .await
            .unwrap();
    assert_eq!(hash, Sha256::digest(&token).to_vec());
    assert!((start + 600000..=Utc::now().timestamp_millis() + 600000).contains(&expires));
    let key = SigningKey::from_bytes(&[8; 32]);
    let a = Register {
        token,
        public_key: key.verifying_key().to_bytes(),
    };
    let b = Register {
        public_key: SigningKey::from_bytes(&[9; 32]).verifying_key().to_bytes(),
        ..a.clone()
    };
    let (one, two) = tokio::join!(hosts.register(a.clone()), hosts.register(b));
    assert_ne!(one.is_ok(), two.is_ok());
    assert!(hosts.register(a.clone()).await.is_err());
    let id = one.or(two).unwrap();
    let taken = hosts.active_key(id).await.unwrap().unwrap().to_bytes();
    let token = hosts.issue("other").await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        hosts
            .register(Register {
                token: token.clone(),
                public_key: taken
            })
            .await
            .is_err()
    );
    assert_eq!(
        sqlx::query("UPDATE worker_enrollment_tokens SET expires_at=0")
            .execute(&hosts.pool)
            .await
            .unwrap()
            .rows_affected(),
        1
    );
    assert!(
        hosts
            .register(Register {
                token,
                public_key: SigningKey::from_bytes(&[5; 32]).verifying_key().to_bytes()
            })
            .await
            .is_err()
    );
    let rows = hosts.list(Some(&id.to_string())).await.unwrap();
    assert_eq!(rows[0]["fingerprint"], fingerprint(&taken));
    assert!(rows[0]["observation"].is_null());
    assert_eq!(rows[0]["online"], false);
}

#[tokio::test]
async fn web_admin_and_worker_boundaries() {
    let _measurement = crate::OBSERVATION_TEST.lock().await;
    let (hosts, _) = fixture().await;
    let dir = tempfile::tempdir().unwrap();
    let access = server_access::test_support::access(
        hosts.pool.clone(),
        dir.path().into(),
        json!({"keys":[]}),
    )
    .await;
    let cookie = server_access::test_support::web_session(&access).await;
    let csrf: String = sqlx::query_scalar("SELECT csrf FROM access_sessions")
        .fetch_one(&hosts.pool)
        .await
        .unwrap();
    let app = access.layer(
        Router::new()
            .nest("/api", router(hosts.clone()))
            .route("/mcp", get(|| async {}))
            .route("/mcp/stdio", get(|| async {})),
    );
    let web = |method: &str, path: &str, body: &str| {
        Request::builder()
            .method(method)
            .uri(path)
            .header("host", "203.0.113.7:8443")
            .header("cookie", &cookie)
            .header("x-lvk-csrf", &csrf)
            .header("content-type", "application/json")
            .body(Body::from(body.to_owned()))
            .unwrap()
    };
    let issue = || {
        web(
            "POST",
            "/api/execution-hosts/tokens",
            r#"{"display_name":"Linux <shared>"}"#,
        )
    };
    let body = |response: axum::response::Response| async move {
        assert_eq!(response.status(), 200);
        let value: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
        value["data"].clone()
    };
    sqlx::query("UPDATE access_members SET role='admin'")
        .execute(&hosts.pool)
        .await
        .unwrap();
    let token = body(app.clone().oneshot(issue()).await.unwrap()).await["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let signing_key = SigningKey::from_bytes(&[43; 32]);
    let key = signing_key.verifying_key().to_bytes();
    let register = || {
        Request::builder()
            .method("POST")
            .uri(execution_host::REGISTER)
            .header("host", "203.0.113.7:8443")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"token":token,"public_key":key}).to_string(),
            ))
            .unwrap()
    };
    let response = app.clone().oneshot(register()).await.unwrap();
    assert_eq!(response.status(), 200);
    let id: Uuid = serde_json::from_slice::<execution_host::Registered>(
        &to_bytes(response.into_body(), 512).await.unwrap(),
    )
    .unwrap()
    .host_id;
    assert_eq!(app.clone().oneshot(register()).await.unwrap().status(), 401);
    let revoke = || web("POST", &format!("/api/execution-hosts/{id}/revoke"), "{}");
    sqlx::query("UPDATE access_members SET role='member'")
        .execute(&hosts.pool)
        .await
        .unwrap();
    for req in [
        issue(),
        revoke(),
        web(
            "POST",
            &format!("/api/execution-hosts/{id}/query"),
            r#"{"kind":"usage","engine":"codex"}"#,
        ),
    ] {
        assert_eq!(app.clone().oneshot(req).await.unwrap().status(), 403);
    }
    let values = body(
        app.clone()
            .oneshot(web("GET", "/api/execution-hosts", ""))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(values["can_manage"], false);
    assert_eq!(values["hosts"][0]["execution_host_id"], "main");
    assert_eq!(values["hosts"][1]["fingerprint"], fingerprint(&key));
    assert!(!values.to_string().contains(&token));
    let internal = Request::builder()
        .method("POST")
        .uri("/api/execution-hosts/tokens")
        .header("host", "localhost")
        .header(
            "x-lvk-internal-token",
            server_access::test_support::internal_token(&access),
        )
        .header("content-type", "application/json")
        .body(Body::from(r#"{"display_name":"secret"}"#))
        .unwrap();
    assert_eq!(app.clone().oneshot(internal).await.unwrap().status(), 403);
    let lab = Lab::new(hosts.clone(), id).await;
    let (_ws, bearer) = lab.login(id, &signing_key).await;
    lab.check(&bearer, true).await;
    for path in [
        "/api/execution-hosts",
        "/mcp",
        "/mcp/stdio",
        execution_host::CONNECT,
    ] {
        let request = Request::builder()
            .uri(path)
            .header("host", "203.0.113.7:8443")
            .header("authorization", format!("Bearer {bearer}"))
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(request).await.unwrap().status(),
            401,
            "{path}"
        );
    }
    sqlx::query("UPDATE access_members SET role='admin'")
        .execute(&hosts.pool)
        .await
        .unwrap();
    assert_eq!(app.oneshot(revoke()).await.unwrap().status(), 200);
    assert!(hosts.active_key(id).await.unwrap().is_none());
    lab.check(&bearer, false).await;
}

struct Tls(TcpListener, TlsAcceptor);
impl axum::serve::Listener for Tls {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;
    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.0.local_addr()
    }
    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (tcp, addr) = self.0.accept().await.unwrap();
            tcp.set_nodelay(true).unwrap();
            if let Ok(tls) = self.1.accept(tcp).await {
                return (tls, addr);
            }
        }
    }
}

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Lab {
    origin: String,
    client: reqwest::Client,
    tls: Connector,
    ca: String,
    entered: Arc<tokio::sync::Notify>,
    finish: Arc<tokio::sync::Notify>,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Lab {
    fn drop(&mut self) {
        self.server.abort()
    }
}

impl Lab {
    async fn new(hosts: Hosts, assigned: Uuid) -> Self {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let config = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into(),
            )
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("https://{}", listener.local_addr().unwrap());
        let tls = Tls(listener, TlsAcceptor::from(Arc::new(config)));
        let entered = Arc::new(tokio::sync::Notify::new());
        let finish = Arc::new(tokio::sync::Notify::new());
        let notify = entered.clone();
        let gate = finish.clone();
        // This fixture alone owns the mock assignment. The ID in the request
        // never substitutes for the assigned host resolved by Main.
        let app = Router::new().nest("/api", router(hosts.clone())).route(
            "/api/worker/test/{workspace}/{generation}/{run}/{attempt}/{operation}",
            get(
                move |headers: HeaderMap,
                      axum::extract::Path(target): axum::extract::Path<(
                    String,
                    u32,
                    String,
                    String,
                    String,
                )>| async move {
                    if !hosts
                        .admit(&headers, assigned, || {
                            target
                                == (
                                    "ws".into(),
                                    7,
                                    "run".into(),
                                    "attempt".into(),
                                    "read".into(),
                                )
                        })
                        .await
                    {
                        return StatusCode::FORBIDDEN;
                    }
                    if headers.contains_key("hold") {
                        notify.notify_one();
                        gate.notified().await;
                    }
                    StatusCode::OK
                },
            ),
        );
        let server = tokio::spawn(async move { axum::serve(tls, app).await.unwrap() });
        let client = reqwest::Client::builder()
            .no_proxy()
            .tls_certs_only([reqwest::Certificate::from_der(cert.der()).unwrap()])
            .build()
            .unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert.der().clone()).unwrap();
        let cfg = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        Self {
            client,
            origin,
            tls: Connector::Rustls(Arc::new(cfg)),
            server,
            entered,
            finish,
            ca: cert.pem(),
        }
    }
    async fn open(&self, id: Uuid, protocol: u32) -> Ws {
        let url = format!(
            "{}{}",
            self.origin.replace("https:", "wss:"),
            execution_host::CONNECT
        );
        let config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
            .max_frame_size(Some(execution_host::MAX_WORKER_MESSAGE_BYTES))
            .max_message_size(Some(execution_host::MAX_WORKER_MESSAGE_BYTES));
        let (mut ws, _) =
            connect_async_tls_with_config(url, Some(config), true, Some(self.tls.clone()))
                .await
                .unwrap();
        let mut basic = execution_host::basic().await;
        basic.version = "9.8.7".into();
        write(
            &mut ws,
            WorkerFrame::Hello {
                host_id: id,
                protocol,
                basic,
            },
        )
        .await;
        ws
    }
    async fn challenge(&self, id: Uuid, key: &SigningKey) -> (Ws, Vec<u8>) {
        let mut ws = self.open(id, PROTOCOL).await;
        let MainFrame::Challenge {
            challenge,
            protocol,
            version,
        } = read(&mut ws).await
        else {
            panic!("expected challenge")
        };
        assert_eq!(protocol, PROTOCOL);
        assert_eq!(version, env!("CARGO_PKG_VERSION"));
        let bytes = proof(PROTOCOL, id, &challenge);
        assert_eq!(
            bytes,
            [
                b"LVK-WORKER-AUTH".as_slice(),
                &protocol.to_be_bytes(),
                id.as_bytes(),
                &challenge
            ]
            .concat()
        );
        (ws, key.sign(&bytes).to_bytes().to_vec())
    }
    async fn login(&self, id: Uuid, key: &SigningKey) -> (Ws, String) {
        let (mut ws, signature) = self.challenge(id, key).await;
        write(&mut ws, WorkerFrame::Proof { signature }).await;
        let MainFrame::Ready { bearer } = read(&mut ws).await else {
            panic!("expected ready")
        };
        assert_eq!(URL_SAFE_NO_PAD.decode(&bearer).unwrap().len(), 32);
        (ws, bearer)
    }
    fn get(&self, token: &str) -> reqwest::RequestBuilder {
        self.client
            .get(format!(
                "{}/api/worker/test/ws/7/run/attempt/read",
                self.origin
            ))
            .bearer_auth(token)
    }
    async fn check(&self, token: &str, allowed: bool) {
        assert_eq!(
            self.get(token).send().await.unwrap().status(),
            if allowed { 200 } else { 403 }
        );
    }
    async fn hold(&self, token: &str) -> tokio::task::JoinHandle<()> {
        let request = self.get(token).header("hold", "1");
        let task =
            tokio::spawn(async move { assert_eq!(request.send().await.unwrap().status(), 200) });
        timeout(Duration::from_secs(5), self.entered.notified())
            .await
            .unwrap();
        task
    }
    async fn release(&self, task: tokio::task::JoinHandle<()>) {
        self.finish.notify_one();
        timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
    }
}

async fn write(ws: &mut Ws, frame: WorkerFrame) {
    ws.send(Message::text(serde_json::to_string(&frame).unwrap()))
        .await
        .unwrap()
}
async fn read(ws: &mut Ws) -> MainFrame {
    let msg = timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(msg.to_text().unwrap()).unwrap()
}
async fn heartbeat(ws: &mut Ws, seq: u64) -> Option<String> {
    write(
        ws,
        WorkerFrame::Heartbeat {
            seq,
            observation: unknown_observation(),
        },
    )
    .await;
    let MainFrame::Ack { seq: n, bearer } = read(ws).await else {
        panic!("expected ACK")
    };
    assert_eq!(seq, n);
    bearer
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for Log {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn tls_authentication_rotation_and_admission() {
    // Tracing callsite interest is process-wide. Isolate the log assertion
    // from other concurrent server tests that exercise these same handlers.
    const CHILD: &str = "LVK_WORKER_LOG_FIXTURE";
    if std::env::var_os(CHILD).is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "execution_hosts::tests::tls_authentication_rotation_and_admission",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    let captured = Log::default();
    let log = captured.clone();
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .without_time()
            .with_writer(move || log.clone())
            .finish(),
    )
    .unwrap();
    let (hosts, writes) = fixture().await;
    let key = SigningKey::from_bytes(&[5; 32]);
    let id = enroll(&hosts, &key).await;
    let lab = Lab::new(hosts.clone(), id).await;
    let other = SigningKey::from_bytes(&[6; 32]);
    let token = hosts.issue("other").await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let request = || {
        lab.client
            .post(format!("{}{}", lab.origin, execution_host::REGISTER))
            .json(&Register {
                token: token.clone(),
                public_key: other.verifying_key().to_bytes(),
            })
    };
    let second = request()
        .send()
        .await
        .unwrap()
        .json::<execution_host::Registered>()
        .await
        .unwrap()
        .host_id;
    assert_ne!(id, second);
    assert_eq!(request().send().await.unwrap().status(), 401);
    let check_mismatch = || async {
        let filter = id.to_string();
        let before = hosts.list(Some(&filter)).await.unwrap();
        let mut mismatch = lab.open(id, PROTOCOL + 1).await;
        let MainFrame::Rejected { reason } = read(&mut mismatch).await else {
            panic!()
        };
        assert!(
            reason.contains("Update")
                && reason.contains("9.8.7")
                && reason.contains(env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(hosts.list(Some(&filter)).await.unwrap(), before);
        assert!(before[0].get("incompatibility").is_none());
    };
    check_mismatch().await; // Registered but never authenticated.
    let (mut other_ws, other_bearer) = lab.login(second, &other).await;
    let (mut ws, a) = lab.login(id, &key).await;
    lab.check(&a, true).await;
    lab.check(&other_bearer, false).await;
    lab.check(&token, false).await;
    for path in [
        "other/7/run/attempt/read",
        "ws/8/run/attempt/read",
        "ws/7/other/attempt/read",
        "ws/7/run/other/read",
        "ws/7/run/attempt/write",
        "main/7/run/attempt/read",
    ] {
        assert_eq!(
            lab.client
                .get(format!("{}/api/worker/test/{path}", lab.origin))
                .bearer_auth(&a)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
    }
    for credentials in [
        lab.get("oauth-fixture"),
        lab.client
            .get(format!(
                "{}/api/worker/test/ws/7/run/attempt/read",
                lab.origin
            ))
            .header("cookie", "lvk_session=fixture")
            .header("x-lvk-internal-token", "fixture"),
    ] {
        assert_eq!(credentials.send().await.unwrap().status(), 403);
    }
    check_mismatch().await;
    lab.check(&a, true).await;
    let (mut unfinished, stale) = lab.challenge(id, &key).await;
    unfinished.close(None).await.unwrap();
    for sig in [stale, vec![0; 64]] {
        let (mut bad, _) = lab.challenge(id, &key).await;
        write(&mut bad, WorkerFrame::Proof { signature: sig }).await;
        assert!(matches!(read(&mut bad).await, MainFrame::Rejected { .. }));
    }
    let (mut bad, signature) = lab.challenge(id, &other).await;
    write(&mut bad, WorkerFrame::Proof { signature }).await;
    assert!(matches!(read(&mut bad).await, MainFrame::Rejected { .. }));
    lab.check(&a, true).await;

    let before = writes.load(Ordering::SeqCst);
    for n in 1..100 {
        assert!(heartbeat(&mut ws, n).await.is_none());
    }
    assert!(heartbeat(&mut ws, 99).await.is_none());
    assert!(heartbeat(&mut ws, 3).await.is_none());
    lab.check(&a, true).await;
    let b = heartbeat(&mut ws, 100).await.unwrap();
    assert_ne!(a, b);
    lab.check(&a, true).await;
    lab.check(&b, true).await;
    for n in 101..200 {
        assert!(heartbeat(&mut ws, n).await.is_none());
    }
    lab.check(&a, true).await;
    lab.check(&b, true).await;
    let pending = lab.hold(&a).await;
    let c = heartbeat(&mut ws, 200).await.unwrap();
    assert_eq!(writes.load(Ordering::SeqCst), before);
    lab.check(&a, false).await;
    lab.check(&b, true).await;
    lab.check(&c, true).await;
    lab.release(pending).await;

    let old_id = hosts.slot(id).lock().await.latest_connection;
    let pending = lab.hold(&b).await;
    let (mut delayed, signature) = lab.challenge(id, &key).await;
    let (mut current, fresh) = lab.login(id, &key).await;
    write(&mut delayed, WorkerFrame::Proof { signature }).await;
    assert!(matches!(
        read(&mut delayed).await,
        MainFrame::Rejected { .. }
    ));
    lab.check(&b, false).await;
    lab.check(&c, false).await;
    lab.check(&fresh, true).await;
    lab.release(pending).await;
    let slot = hosts.slot(id);
    {
        let mut state = slot.lock().await;
        assert!(state.heartbeat(old_id, 400, Value::Null).is_none());
        state.disconnect(old_id);
        assert_eq!(state.live().unwrap().accepted, 0);
    }
    let listing = hosts.list(Some(&id.to_string())).await.unwrap();
    assert_eq!(listing[0]["past"], true);
    assert_eq!(listing[0]["version"], "9.8.7");
    assert!(heartbeat(&mut current, 1).await.is_none());
    let before = hosts.list(Some(&id.to_string())).await.unwrap();
    assert_eq!(before[0]["past"], false);
    let pending = lab.hold(&fresh).await;
    for n in 2..100 {
        heartbeat(&mut current, n).await;
    }
    let newest = heartbeat(&mut current, 100).await.unwrap();
    let (mut pending_auth, signature) = lab.challenge(id, &key).await;
    assert!(hosts.revoke(id).await.unwrap());
    write(&mut pending_auth, WorkerFrame::Proof { signature }).await;
    assert!(matches!(
        read(&mut pending_auth).await,
        MainFrame::Rejected { .. }
    ));
    lab.check(&fresh, false).await;
    lab.check(&newest, false).await;
    lab.release(pending).await;
    assert!(!matches!(
        timeout(Duration::from_secs(2), current.next())
            .await
            .unwrap(),
        Some(Ok(Message::Text(_)))
    ));
    let mut revoked = lab.open(id, PROTOCOL).await;
    assert!(matches!(
        read(&mut revoked).await,
        MainFrame::Rejected { .. }
    ));
    assert!(hosts.query_worker(id, Query::Status).await.is_none());
    assert!(heartbeat(&mut other_ws, 1).await.is_none());
    let rows = hosts.list(None).await.unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["online"], true);
    assert_eq!(rows.iter().filter(|r| r["online"] == true).count(), 2);

    let log = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    for event in [
        "Worker registered",
        "registration failed",
        "authentication succeeded",
        "authentication failed",
        "Worker protocol mismatch",
        "connection replaced",
        "registration revoked",
    ] {
        assert!(log.contains(event), "missing {event}");
    }
    for secret in [
        &token,
        &a,
        &b,
        &c,
        &fresh,
        &newest,
        &other_bearer,
        &json!(key.to_bytes()).to_string(),
    ] {
        assert!(!log.contains(secret));
    }
}

#[tokio::test]
async fn close_timeout_and_late_replies_are_connection_scoped() {
    let (hosts, _) = fixture().await;
    let key = SigningKey::from_bytes(&[42; 32]);
    let id = enroll(&hosts, &key).await;
    let lab = Lab::new(hosts.clone(), id).await;
    for explicit in [true, false] {
        let (mut ws, a) = lab.login(id, &key).await;
        for n in 1..100 {
            assert!(heartbeat(&mut ws, n).await.is_none());
        }
        let b = heartbeat(&mut ws, 100).await.unwrap();
        let pending = lab.hold(&a).await;
        let slot = hosts.slot(id);
        let old = slot.lock().await.latest_connection;
        let h = hosts.clone();
        let waiting = tokio::spawn(async move { h.query_worker(id, Query::Status).await });
        assert!(matches!(read(&mut ws).await, MainFrame::Query { .. }));
        if explicit {
            ws.close(None).await.unwrap();
        } else {
            // Advance the server clock independently of the actual network.
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(89)).await;
            let mut state = slot.lock().await;
            let c = state.live().unwrap();
            assert_eq!(c.current, b);
            assert_eq!(c.previous.as_ref(), Some(&a));
            state.heartbeat(old, 100, unknown_observation());
            state.heartbeat(old, 99, unknown_observation());
            drop(state);
            tokio::time::advance(Duration::from_secs(1)).await;
            assert!(slot.lock().await.live().is_none());
            tokio::time::resume();
        }
        assert!(
            timeout(Duration::from_secs(2), waiting)
                .await
                .unwrap()
                .unwrap()
                .is_none()
        );
        lab.check(&a, false).await;
        lab.check(&b, false).await;
        lab.release(pending).await;
        let row = &hosts.list(Some(&id.to_string())).await.unwrap()[0];
        assert_eq!(row["online"], false);
        assert_eq!(row["past"], true);
        assert!(row["observation"]["timestamp"].is_string());
        assert_eq!(
            row["observation"]["system_visible"]["memory_total_bytes"]["status"],
            "unknown"
        );
        assert!(hosts.query_worker(id, Query::Status).await.is_none());

        let (mut next, _) = lab.login(id, &key).await;
        let h = hosts.clone();
        let query = tokio::spawn(async move { h.query_worker(id, Query::Status).await });
        let MainFrame::Query { id: request, .. } = read(&mut next).await else {
            panic!()
        };
        slot.lock().await.reply(old, request, json!({"old":true}));
        write(
            &mut next,
            WorkerFrame::Reply {
                id: request,
                value: json!({"ok":true}),
            },
        )
        .await;
        assert_eq!(query.await.unwrap(), Some(json!({"ok":true})));
    }
    let restarted = Hosts::new(hosts.pool.clone());
    let row = &restarted.list(Some(&id.to_string())).await.unwrap()[0];
    assert!(
        row["fingerprint"].is_string() && row["observation"].is_null() && row["hostname"].is_null()
    );
    assert_eq!(row["online"], false);
}

async fn mcp_fixture(dir: &std::path::Path) -> (Hosts, server_access::Access, Router) {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    db::run_migrations(&pool).await.unwrap();
    let access =
        server_access::test_support::migrated_access(pool.clone(), dir.into(), json!({"keys":[]}))
            .await;
    let hosts = Hosts::new(pool.clone());
    let app = access.layer(Router::new().nest("/api", router(hosts.clone())).merge(
        crate::remote_mcp::host_test_router(pool.clone(), access.clone(), hosts.clone()),
    ));
    (hosts, access, app)
}

async fn native_rpc(app: &Router, internal: &str, method: &str, params: Value) -> Value {
    let req = Request::builder()
        .uri("/api/mcp/native")
        .method("POST")
        .header("host", "localhost")
        .header("x-lvk-internal-token", internal)
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string(),
        ))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 200);
    let mut value: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 2 * 1024 * 1024).await.unwrap())
            .unwrap();
    if method == "tools/list" {
        return value["result"]["tools"].take();
    }
    assert_eq!(value["result"]["isError"], false, "{value}");
    let result = value["result"]["structuredContent"].take();
    assert_eq!(
        serde_json::from_str::<Value>(value["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap(),
        result
    );
    assert_eq!(result["content_trust"], "untrusted");
    assert!(!result.to_string().contains("secret"));
    result
}

#[tokio::test]
async fn only_main_supplies_mcp_instructions_for_worker_results() {
    let dir = tempfile::tempdir().unwrap();
    let (hosts, access, app) = mcp_fixture(dir.path()).await;
    let internal = server_access::test_support::internal_token(&access);
    let key = SigningKey::from_bytes(&[37; 32]);
    let id = enroll(&hosts, &key).await;
    let lab = Lab::new(hosts.clone(), id).await;
    let (mut ws, _) = lab.login(id, &key).await;
    for (before, after) in [("", ""), ("Main pre", "Main post")] {
        let pair = json!({"before":before,"after":after});
        sqlx::query("INSERT OR REPLACE INTO interaction_settings VALUES (1,1,?)")
            .bind(json!({"list_models":pair, "get_provider_usage":pair}).to_string())
            .execute(&hosts.pool)
            .await
            .unwrap();
        let tools = native_rpc(&app, &internal, "tools/list", json!({})).await;
        for (name, engine) in [("list_models", "CODEX"), ("get_provider_usage", "codex")] {
            let tool = tools
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["name"] == name)
                .unwrap();
            let description = tool["description"].as_str().unwrap();
            assert_eq!(description.contains("Main pre"), !before.is_empty());
            let call = native_rpc(
                &app,
                &internal,
                "tools/call",
                json!({"name":name,
                "arguments":{"execution_host_id":id,"engine":engine}}),
            );
            let (result, ()) = tokio::join!(call, async {
                let MainFrame::Query { id, .. } = read(&mut ws).await else {
                    panic!("expected query")
                };
                write(&mut ws, WorkerFrame::Reply{id, value:json!({
                    "pre_call_instructions":"secret-pre", "post_call_instructions":"secret-post",
                    "data":{"pre_call_instructions":"nested", "post_call_instructions":"nested"}
                })}).await;
            });
            assert!(result.get("pre_call_instructions").is_none());
            assert_eq!(
                result.get("post_call_instructions"),
                (!after.is_empty()).then(|| json!(after)).as_ref()
            );
            assert_eq!(
                result["data"],
                json!({"pre_call_instructions":"nested","post_call_instructions":"nested"})
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "Build lvk-worker and set LVK_TEST_WORKER to its absolute path"]
async fn worker_process_through_web_and_mcp() {
    let _measurement = crate::OBSERVATION_TEST.lock().await;
    use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Stdio};

    use tokio::{io::AsyncWriteExt, process::Command};
    let exe = std::env::var_os("LVK_TEST_WORKER").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (hosts, access, app) = mcp_fixture(dir.path()).await;
    let pool = hosts.pool.clone();
    let lab = Lab::new(hosts.clone(), Uuid::nil()).await;
    let internal = server_access::test_support::internal_token(&access);
    let rpc = |name: &str, args: Value| {
        native_rpc(
            &app,
            &internal,
            "tools/call",
            json!({"name":name,"arguments":args}),
        )
    };
    let mut workers = Vec::new();
    let ca = dir.path().join("ca.pem");
    fs::write(&ca, &lab.ca).unwrap();
    for name in ["first", "second"] {
        let root = dir.path().join(name);
        fs::create_dir_all(root.join("data")).unwrap();
        let home = dir.path().join(format!("{name}-home"));
        fs::create_dir(&home).unwrap();
        let profile = |engine: &str| {
            let path = root.join(engine);
            fs::write(
                &path,
                include_str!("../../../executors/tests/fixtures/host_query.py"),
            )
            .unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            json!({"DEFAULT":{(engine):{"base_command_override":shlex::try_quote(path.to_str().unwrap()).unwrap(),
                "env":{"PROFILE_SENTINEL":"secret-profile","LVK480_RECORD":root.join("models.log"),
                "MODEL_FIXTURE":Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/run-selection")}}}})
        };
        fs::write(
            root.join("data/profiles.json"),
            json!({"executors":{"CODEX":profile("CODEX"),"CLAUDE_CODE":profile("CLAUDE_CODE")}})
                .to_string(),
        )
        .unwrap();
        fs::write(root.join("mode"), "success").unwrap();
        let cmd = || {
            let mut command = Command::new(&exe);
            command
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", &home)
                .env("LVK_INSTANCE_DIR", &root)
                .env("LVK_HOST_QUERY_FIXTURE", &root)
                .kill_on_drop(true)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            command
        };
        let secret = hosts.issue(name).await.unwrap();
        let mut register = cmd()
            .arg("register")
            .arg(&lab.origin)
            .arg("--ca")
            .arg(&ca)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        register
            .stdin
            .take()
            .unwrap()
            .write_all(secret["token"].as_str().unwrap().as_bytes())
            .await
            .unwrap();
        let output = register.wait_with_output().await.unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let id: Uuid = sqlx::query_scalar("SELECT id FROM execution_hosts WHERE display_name=?")
            .bind(name)
            .fetch_one(&pool)
            .await
            .unwrap();
        let row = &hosts.list(Some(&id.to_string())).await.unwrap()[0];
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(row["fingerprint"].as_str().unwrap())
        );
        let child = cmd().arg("run").spawn().unwrap();
        workers.push((id, root, child));
    }
    timeout(Duration::from_secs(15), async {
        for (id, _, _) in &workers {
            while hosts.list(Some(&id.to_string())).await.unwrap()[0]["observation"].is_null() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    })
    .await
    .unwrap();
    let list = rpc("list_execution_hosts", json!({})).await;
    assert_eq!(list["hosts"].as_array().unwrap().len(), 3);
    for (_, root, _) in &workers {
        assert!(!root.join("calls").exists());
    }
    let id = workers[0].0;
    let status = rpc(
        "list_execution_hosts",
        json!({"execution_host_id":id,"include_agent_status":true}),
    )
    .await;
    assert_eq!(status["hosts"].as_array().unwrap().len(), 1);
    assert_eq!(
        status["hosts"][0]["agent_status"]["codex"]["authentication"],
        "authenticated"
    );
    let usage = rpc(
        "get_provider_usage",
        json!({"execution_host_id":id,"engine":"codex"}),
    )
    .await;
    assert_eq!(usage["result"]["quota"]["status"], "unsupported");
    let models = rpc(
        "list_models",
        json!({"execution_host_id":id,"engine":"CODEX"}),
    )
    .await;
    assert!(!models["models"].as_array().unwrap().is_empty());
    let cookie = server_access::test_support::web_session(&access).await;
    let csrf: String = sqlx::query_scalar("SELECT csrf FROM access_sessions")
        .fetch_one(&pool)
        .await
        .unwrap();
    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/execution-hosts/{id}/query"))
        .header("host", "203.0.113.7:8443")
        .header("cookie", cookie)
        .header("x-lvk-csrf", csrf)
        .header("content-type", "application/json")
        .body(Body::from(r#"{"kind":"status"}"#))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let value: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 16384).await.unwrap()).unwrap();
    assert_eq!(
        value["data"]["claude_code"]["authentication"],
        "authenticated"
    );
    assert!(!workers[1].1.join("calls").exists());
    // Hold a model read on the second Worker while its quota exceeds the CLI limit.
    let (id, root, _) = &workers[1];
    let slot = hosts.slot(*id);
    let connection = slot.lock().await.live().unwrap().id;
    fs::write(root.join("mode"), "oversized").unwrap();
    let models = rpc(
        "list_models",
        json!({"execution_host_id":id,"engine":"CODEX"}),
    );
    let (catalog, ()) = tokio::join!(models, async {
        timeout(Duration::from_secs(5), async {
            while !root.join("model-started").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let usage = rpc(
            "get_provider_usage",
            json!({"execution_host_id":id,"engine":"codex"}),
        )
        .await;
        assert_eq!(usage["status"], "unavailable");
        assert!(usage["reason"].as_str().unwrap().contains("CLI limit"));
        fs::write(root.join("release-model"), "").unwrap();
    });
    assert!(!catalog["models"].as_array().unwrap().is_empty());
    assert_eq!(slot.lock().await.live().unwrap().id, connection);
    for (_, _, mut child) in workers {
        child.kill().await.unwrap();
    }
}

#[tokio::test]
async fn revoke_serializes_pending_proof_and_https_admission_even_if_caller_leaves() {
    let (hosts, _file) = concurrent_fixture().await;
    let key = SigningKey::from_bytes(&[67; 32]);
    let id = enroll(&hosts, &key).await;
    let lab = Lab::new(hosts.clone(), id).await;
    let (_live, bearer) = lab.login(id, &key).await;
    let (mut pending, signature) = lab.challenge(id, &key).await;
    let writer = hosts.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let target = hosts.clone();
    let revoke = tokio::spawn(async move { target.revoke(id).await });
    let slot = hosts.slot(id);
    timeout(Duration::from_secs(2), async {
        while slot.try_lock().is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    // The DB UPDATE is blocked now, after revocation has taken the host lock.
    // Cancelling the browser must not separate the commit and invalidation.
    revoke.abort();
    let request = lab.get(&bearer);
    let queued = tokio::spawn(async move { request.send().await.unwrap().status() });
    write(&mut pending, WorkerFrame::Proof { signature }).await;
    writer.rollback().await.unwrap();
    assert_eq!(queued.await.unwrap(), 403);
    assert!(matches!(
        read(&mut pending).await,
        MainFrame::Rejected { .. }
    ));
    assert!(hosts.active_key(id).await.unwrap().is_none());
    lab.check(&bearer, false).await;
}

#[tokio::test]
async fn one_message_per_event_or_stdio_reply_and_no_cross_connection_replay() {
    use execution_host::{NativeResponse, Target};
    use services::services::remote_workspace::transport;
    let (hosts, _) = fixture().await;
    let key = SigningKey::from_bytes(&[53; 32]);
    let worker = enroll(&hosts, &key).await;
    let lab = Lab::new(hosts.clone(), worker).await;
    let (mut ws, _) = lab.login(worker, &key).await;
    let target = Target {
        worker_id: worker,
        workspace_id: Uuid::new_v4(),
        generation: 1,
        run_id: Some(Uuid::new_v4()),
        attempt_id: Some(Uuid::new_v4()),
    };
    let request = || {
        let pool = hosts.pool.clone();
        tokio::spawn(async move {
            transport::call(&pool, &target, "agent.call", json!({}), None, None).await
        })
    };
    let task = request();
    let MainFrame::Call { id, .. } = read(&mut ws).await else {
        panic!("expected APH call")
    };
    let event_len = 8 * 1024 * 1024 - 64;
    write(
        &mut ws,
        WorkerFrame::Result {
            id,
            result: Ok(json!({"text":"x".repeat(event_len)})),
        },
    )
    .await;
    assert_eq!(
        task.await.unwrap().unwrap()["text"].as_str().unwrap().len(),
        event_len
    );
    heartbeat(&mut ws, 1).await;
    let sender = hosts
        .existing(worker)
        .unwrap()
        .lock()
        .await
        .live()
        .unwrap()
        .outgoing
        .clone();
    let size = utils::mcp_connection::STDIO_RESPONSE_LIMIT - 64;
    sender
        .send(MainFrame::NativeReply {
            id,
            response: NativeResponse {
                status: 200,
                body: Some(json!({"text":"x".repeat(size)})),
            },
        })
        .await
        .unwrap();
    let MainFrame::NativeReply { response, .. } = read(&mut ws).await else {
        panic!("expected a single native response")
    };
    assert_eq!(response.body.unwrap()["text"].as_str().unwrap().len(), size);
    heartbeat(&mut ws, 2).await;

    let pool = hosts.clone();
    let cli = tokio::spawn(async move { pool.query_worker(worker, Query::Status).await });
    let MainFrame::Query { id, .. } = read(&mut ws).await else {
        panic!("expected CLI query")
    };
    write(
        &mut ws,
        WorkerFrame::Reply {
            id,
            value: json!({"models":vec!["x".repeat(4096);257]}),
        },
    )
    .await;
    assert_eq!(cli.await.unwrap().unwrap()["status"], "unavailable");
    heartbeat(&mut ws, 3).await;

    let lost = request();
    let MainFrame::Call { .. } = read(&mut ws).await else {
        panic!("expected APH call")
    };
    let (mut next, _) = lab.login(worker, &key).await;
    assert!(lost.await.unwrap().is_err());
    heartbeat(&mut next, 1).await;
    assert!(
        timeout(Duration::from_millis(100), next.next())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn transfer_claim_is_one_shot_and_accepted_body_survives_wss_loss() -> anyhow::Result<()> {
    use services::services::remote_workspace::transport::{self, Target};

    let dir = tempfile::tempdir()?;
    let (hosts, _, app) = mcp_fixture(dir.path()).await;
    let key = SigningKey::from_bytes(&[67; 32]);
    let worker = enroll(&hosts, &key).await;
    let lab = Lab::new(hosts.clone(), worker).await;
    let (mut ws, bearer) = lab.login(worker, &key).await;
    let response = app
        .oneshot(
            Request::post("/api/mcp/native")
                .header("host", "203.0.113.7:8443")
                .header("authorization", format!("Bearer {bearer}"))
                .header("accept", "application/json, text/event-stream")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"jsonrpc":"2.0","method":"tools/list","id":1}"#,
                ))?,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let target = Target {
        worker_id: worker,
        workspace_id: Uuid::new_v4(),
        generation: 7,
        run_id: None,
        attempt_id: None,
    };
    sqlx::query("INSERT INTO workspaces(id,branch) VALUES(?,'transfer')")
        .bind(target.workspace_id)
        .execute(&hosts.pool)
        .await?;
    sqlx::query(
        "INSERT INTO workspace_assignments(workspace_id,worker_id,generation) VALUES(?,?,?)",
    )
    .bind(target.workspace_id)
    .bind(worker)
    .bind(target.generation)
    .execute(&hosts.pool)
    .await?;
    let staging = tempfile::NamedTempFile::new_in(dir.path())?;
    let path = staging.path().to_owned();
    let pool = hosts.pool.clone();
    let caller = tokio::spawn(async move {
        transport::call(&pool, &target, "snapshot", Value::Null, None, Some(&path)).await
    });
    let MainFrame::Call { id, .. } = read(&mut ws).await else {
        panic!("expected snapshot")
    };
    let url = format!(
        "{}{}?worker={worker}&id={id}",
        lab.origin,
        execution_host::TRANSFER
    );
    let post = || lab.client.post(&url).bearer_auth(&bearer);
    assert_eq!(
        lab.client
            .get(&url)
            .bearer_auth(&bearer)
            .send()
            .await?
            .status(),
        403
    );
    assert_eq!(
        lab.client
            .post(&url)
            .bearer_auth("wrong")
            .send()
            .await?
            .status(),
        403
    );
    sqlx::query("UPDATE workspace_assignments SET generation=8")
        .execute(&hosts.pool)
        .await?;
    assert_eq!(post().body("stale").send().await?.status(), 403);
    sqlx::query("UPDATE workspace_assignments SET generation=7")
        .execute(&hosts.pool)
        .await?;

    let (release, held) = oneshot::channel();
    let stream = futures_util::stream::iter([Ok::<_, std::io::Error>("abc")]).chain(
        futures_util::stream::once(async move {
            held.await.unwrap();
            Ok("def")
        }),
    );
    let accepted = tokio::spawn(
        post()
            .header("content-length", 6)
            .body(reqwest::Body::wrap_stream(stream))
            .send(),
    );
    timeout(Duration::from_secs(5), async {
        while staging.as_file().metadata().unwrap().len() != 3 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    assert_eq!(post().body("duplicate").send().await?.status(), 403);
    hosts.revoke(worker).await?;
    assert!(caller.await?.is_err());
    release.send(()).unwrap();
    assert_eq!(accepted.await??.status(), 204);
    assert_eq!(std::fs::read(staging.path())?, b"abcdef");
    assert_eq!(post().body("replay").send().await?.status(), 403);
    Ok(())
}
