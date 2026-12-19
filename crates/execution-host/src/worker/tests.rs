use std::{os::unix::fs::PermissionsExt, sync::Arc};

use reqwest::Method;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream},
    net::TcpListener,
};
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::protocol::Role;

use super::*;

fn tls() -> (TlsAcceptor, String) {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let key = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![key.cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(key.signing_key.serialize_der()).into(),
        )
        .unwrap();
    (TlsAcceptor::from(Arc::new(config)), key.cert.pem())
}

#[test]
fn protected_identity_survives_restart_without_overwrite() {
    let root = tempfile::tempdir().unwrap();
    let identity = Identity {
        main: "https://localhost/".into(),
        ca: None,
        host_id: uuid::Uuid::new_v4(),
        key: [29; 32],
    };
    let storage = Storage::open(root.path()).unwrap();
    storage.check_new().unwrap();
    assert!(Storage::open(root.path()).is_err());
    storage.save(&identity).unwrap();
    assert!(storage.check_new().is_err());
    assert!(storage.save(&identity).is_err());
    drop(storage);
    let storage = Storage::open(root.path()).unwrap();
    let loaded = storage.load().unwrap();
    assert_eq!(loaded.host_id, identity.host_id);
    assert!(loaded.key == identity.key);
    let private = root.path().join("data/worker");
    let key = private.join("identity.json");
    assert_eq!(key.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(
        private.metadata().unwrap().permissions().mode() & 0o777,
        0o700
    );
    fs::set_permissions(key, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(storage.load().is_err());
    drop(storage);
    fs::set_permissions(private, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(Storage::open(root.path()).is_err());
}

#[tokio::test]
async fn only_latest_ack_is_used_for_new_https_requests() {
    let (acceptor, pem) = tls();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let main = Main::new(
        &format!("https://{}", listener.local_addr().unwrap()),
        Some(&pem),
    )
    .unwrap();
    let mut session = Session::new(&main, "initial".into(), uuid::Uuid::nil());
    let server = tokio::spawn(async move {
        for token in ["initial", "second", "third"] {
            let mut conn = BufReader::new(
                acceptor
                    .accept(listener.accept().await.unwrap().0)
                    .await
                    .unwrap(),
            );
            let mut auth = Vec::new();
            loop {
                let mut line = String::new();
                assert!(conn.read_line(&mut line).await.unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if line.to_ascii_lowercase().starts_with("authorization:") {
                    auth.push(line);
                }
            }
            assert_eq!(auth, [format!("authorization: Bearer {token}\r\n")]);
            conn.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
        }
    });
    for path in [
        "/api/worker/register",
        "/api/worker/connect",
        "/api/worker/../access",
        "/mcp",
        "/api/local",
        "https://other/api/worker/test",
    ] {
        assert!(session.request(Method::GET, path).is_err());
    }
    for (seq, token) in [(0, None), (100, Some("second")), (200, Some("third"))] {
        session.sent = seq;
        session.acknowledge(seq, token.map(str::to_string));
        session.acknowledge(seq, Some("duplicate".into()));
        session.acknowledge(seq.saturating_sub(1), Some("old".into()));
        session.acknowledge(seq + 1, Some("future".into()));
        let result = session
            .request(Method::GET, "/api/worker/test")
            .unwrap()
            .send()
            .await
            .unwrap();
        assert_eq!(result.status(), 204);
    }
    server.await.unwrap();
}

async fn heartbeat(socket: &mut WebSocketStream<DuplexStream>, expected: u64) {
    let Some(Ok(Message::Text(frame))) = socket.next().await else {
        panic!("Expected heartbeat")
    };
    let WorkerFrame::Heartbeat { seq, observation } = serde_json::from_str(&frame).unwrap() else {
        panic!("Expected heartbeat")
    };
    assert_eq!(seq, expected);
    assert_eq!(
        observation["system_visible"]["memory_total_bytes"]["status"],
        "unknown"
    );
}

#[tokio::test(start_paused = true)]
async fn missing_measurements_still_report_every_thirty_seconds_and_only_new_acks_renew() {
    let (_, pem) = tls();
    let main = Main::new("https://localhost", Some(&pem)).unwrap();
    let (worker, main_end) = tokio::io::duplex(16384);
    let worker = WebSocketStream::from_raw_socket(worker, Role::Client, None).await;
    let mut server = WebSocketStream::from_raw_socket(main_end, Role::Server, None).await;
    let task = tokio::spawn(async move {
        serve(
            worker,
            Session::new(&main, "initial".into(), uuid::Uuid::nil()),
            || async { bail!("probe failed") },
        )
        .await
    });
    let start = Instant::now();
    for seq in 1..=4 {
        heartbeat(&mut server, seq).await;
        assert_eq!(start.elapsed().as_secs(), (seq - 1) * 30);
        // ACK #2 at t=30. Duplicate and old numbers must not renew the deadline.
        let ack = [1, 2, 2, 1][seq as usize - 1];
        server
            .send(Message::text(
                serde_json::to_string(&MainFrame::Ack {
                    seq: ack,
                    bearer: None,
                })
                .unwrap(),
            ))
            .await
            .unwrap();
    }
    assert!(
        task.await
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("ACK timeout")
    );
    assert_eq!(start.elapsed().as_secs(), 120);
}

#[tokio::test]
async fn https_and_wss_both_check_trust_and_peer_name() {
    let (acceptor, pem) = tls();
    let (_, untrusted) = tls();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handshake = tokio::spawn(async move {
        for _ in 0..4 {
            let (socket, _) = listener.accept().await.unwrap();
            assert!(acceptor.accept(socket).await.is_err());
        }
    });
    for (name, ca) in [("127.0.0.1", &untrusted), ("localhost", &pem)] {
        let main = Main::new(&format!("https://{name}:{port}"), Some(ca)).unwrap();
        assert!(main.register("secret".into(), None).await.is_err());
        assert!(main.connect().await.is_err());
    }
    time::timeout(Duration::from_secs(5), handshake)
        .await
        .unwrap()
        .unwrap();
    for origin in [
        "http://localhost",
        "ws://example.com",
        "https://someone:secret@host",
    ] {
        assert!(Main::new(origin, Some(&pem)).is_err());
    }
}

#[tokio::test]
async fn reply_limit_counts_serialized_bytes_and_keeps_the_request_id() {
    let (client, server) = tokio::io::duplex(2 * MAX_CLI_REPLY_BYTES);
    let mut worker = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
    let mut main = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
    let id = uuid::Uuid::new_v4();
    let reply = |payload: &str| WorkerFrame::Reply {
        id,
        value: serde_json::json!({"model":payload}),
    };
    let mut payload = String::from("モデル\"");
    payload.push_str(
        &"a".repeat(MAX_CLI_REPLY_BYTES - serde_json::to_vec(&reply(&payload)).unwrap().len()),
    );
    for extra in ["", "b"] {
        payload.push_str(extra);
        send(&mut worker, reply(&payload)).await.unwrap();
        let text = main.next().await.unwrap().unwrap().into_text().unwrap();
        let WorkerFrame::Reply {
            id: received,
            value,
        } = serde_json::from_str(&text).unwrap()
        else {
            panic!("expected a reply");
        };
        assert_eq!(received, id);
        if extra.is_empty() {
            assert_eq!(text.len(), MAX_CLI_REPLY_BYTES);
            assert!(value["model"] == payload);
        } else {
            assert!(text.len() < MAX_CLI_REPLY_BYTES);
            assert_eq!(value["status"], "unavailable");
            assert!(value.get("model").is_none());
        }
    }
}

#[test]
fn upload_pins_single_regular_file_inside_workspace() -> Result<()> {
    use std::io::Read;
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("workspace");
    fs::create_dir_all(root.join(".lvk/local"))?;
    fs::write(root.join(".lvk/local/file"), b"before")?;
    let mut frozen = super::rpc::snapshot_upload(&root, "./.lvk/local/file")?;
    fs::write(root.join(".lvk/local/file"), b"after")?;
    let mut bytes = Vec::new();
    frozen.read_to_end(&mut bytes)?;
    assert_eq!(bytes, b"before");
    let outside = dir.path().join("private");
    fs::write(&outside, b"other")?;
    std::os::unix::fs::symlink(&outside, root.join("symlink"))?;
    fs::hard_link(&outside, root.join("hardlink"))?;
    for path in ["../private", "symlink", "hardlink", ".lvk/local"] {
        assert!(super::rpc::snapshot_upload(&root, path).is_err(), "{path}");
    }
    Ok(())
}
