//! Real Worker subprocess + isolated TLS Main fixture. No service credentials.
#![cfg(target_os = "linux")]

use std::{fs, path::Path, process::Stdio, sync::Arc, time::Duration};

use ed25519_dalek::{Signature, VerifyingKey};
use execution_host::{
    MainFrame, PROTOCOL, REGISTER, Register, Registered, WorkerFrame, fingerprint,
};
use futures_util::{SinkExt, StreamExt};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    process::Command,
    time::timeout,
};
use tokio_rustls::{TlsAcceptor, server::TlsStream};
use tokio_tungstenite::{WebSocketStream, accept_async, tungstenite::Message};
use uuid::Uuid;

type Socket = WebSocketStream<TlsStream<TcpStream>>;

async fn register(stream: TlsStream<TcpStream>, id: Uuid) -> [u8; 32] {
    let mut conn = BufReader::new(stream);
    let mut first = String::new();
    conn.read_line(&mut first).await.unwrap();
    assert!(first.starts_with(&format!("POST {REGISTER} ")));
    let mut length = 0;
    loop {
        let mut line = String::new();
        assert!(conn.read_line(&mut line).await.unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    conn.read_exact(&mut body).await.unwrap();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value.as_object().unwrap().len(), 2);
    let request: Register = serde_json::from_slice(&body).unwrap();
    assert_eq!(request.token, "token-private");
    let reply = serde_json::to_string(&Registered { host_id: id }).unwrap();
    conn.write_all(
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    conn.flush().await.unwrap();
    request.public_key
}

async fn send(ws: &mut Socket, message: MainFrame) {
    ws.send(Message::text(serde_json::to_string(&message).unwrap()))
        .await
        .unwrap();
}

async fn recv(ws: &mut Socket) -> WorkerFrame {
    let Some(Ok(Message::Text(json))) = ws.next().await else {
        panic!("expected Worker frame")
    };
    serde_json::from_str(&json).unwrap()
}

async fn authenticated(ws: &mut Socket, id: Uuid, key: &[u8; 32], challenge: [u8; 32]) {
    let WorkerFrame::Hello {
        host_id,
        protocol,
        basic,
    } = recv(ws).await
    else {
        panic!()
    };
    assert_eq!(host_id, id);
    assert_eq!(protocol, PROTOCOL);
    assert_eq!(basic.os, "linux");
    assert_eq!(basic.version, env!("CARGO_PKG_VERSION"));
    send(
        ws,
        MainFrame::Challenge {
            protocol,
            version: "999.0".into(),
            challenge,
        },
    )
    .await;
    let WorkerFrame::Proof { signature } = recv(ws).await else {
        panic!()
    };
    // Independent serialization of the four fixed-width fields.
    let signed = [
        b"LVK-WORKER-AUTH".as_slice(),
        &protocol.to_be_bytes(),
        id.as_bytes(),
        &challenge,
    ]
    .concat();
    VerifyingKey::from_bytes(key)
        .unwrap()
        .verify_strict(&signed, &Signature::from_slice(&signature).unwrap())
        .unwrap();
    send(
        ws,
        MainFrame::Ready {
            bearer: "bearer-private".into(),
        },
    )
    .await;
    let WorkerFrame::Heartbeat { seq, observation } = recv(ws).await else {
        panic!()
    };
    assert_eq!(seq, 1);
    assert!(observation["timestamp"].is_string());
    assert_eq!(observation["disks"][0]["target"], "worktree_base");
    send(ws, MainFrame::Ack { seq, bearer: None }).await;
}

#[tokio::test]
async fn registration_reconnect_and_stopped_binary_replacement() {
    timeout(Duration::from_secs(60), exercise()).await.unwrap();
}

async fn exercise() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
        )
        .unwrap();
    let tls = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("https://{}", listener.local_addr().unwrap());
    let accept = || async {
        tls.accept(listener.accept().await.unwrap().0)
            .await
            .unwrap()
    };
    let root = tempfile::tempdir().unwrap();
    let ca = root.path().join("ca.pem");
    fs::write(&ca, cert.cert.pem()).unwrap();
    let executable = Path::new(env!("CARGO_BIN_EXE_lvk-worker"));
    let installed = root.path().join("lvk-worker");
    // Simulate replacing the stopped installation. The replacement is the same
    // build, with a distinct inode. Main advertises a different product version.
    std::os::unix::fs::symlink(executable, &installed).unwrap();
    let worker = || {
        let mut command = Command::new(&installed);
        command
            .env("LVK_INSTANCE_DIR", root.path())
            .env("LVK_REQUIRE_ISOLATED_INSTANCE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    };
    let id = Uuid::new_v4();
    let mut child = worker()
        .args(["register", &origin, "--ca"])
        .arg(&ca)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"token-private\n")
        .await
        .unwrap();
    let key = register(accept().await, id).await;
    let output = child.wait_with_output().await.unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    assert!(String::from_utf8_lossy(&output.stdout).contains(&fingerprint(&key)));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("token-private"));
    fs::remove_file(&ca).unwrap();

    let private = root.path().join("data/worker/identity.json");
    let original_key = fs::read(&private).unwrap();
    assert!(!String::from_utf8_lossy(&original_key).contains("token-private"));
    let work = root.path().join("runtime/worktrees/sentinel");
    fs::write(&work, "keep").unwrap();
    let mut child = worker().arg("run").spawn().unwrap();
    for challenge in [1, 2] {
        let mut ws = accept_async(accept().await).await.unwrap();
        authenticated(&mut ws, id, &key, [challenge; 32]).await;
        ws.close(None).await.unwrap();
    }
    child.kill().await.unwrap();
    let output = child.wait_with_output().await.unwrap();
    for stream in [output.stdout, output.stderr] {
        assert!(!String::from_utf8_lossy(&stream).contains("bearer-private"));
    }

    fs::remove_file(&installed).unwrap();
    fs::copy(executable, &installed).unwrap();
    let child = worker().arg("run").spawn().unwrap();
    let mut ws = accept_async(accept().await).await.unwrap();
    authenticated(&mut ws, id, &key, [3; 32]).await;
    assert!(original_key == fs::read(private).unwrap());
    assert_eq!(fs::read_to_string(work).unwrap(), "keep");
    ws.close(None).await.unwrap();
    let mut ws = accept_async(accept().await).await.unwrap();
    assert!(matches!(recv(&mut ws).await, WorkerFrame::Hello { .. }));
    send(
        &mut ws,
        MainFrame::Challenge {
            challenge: [4; 32],
            protocol: PROTOCOL + 1,
            version: "999.1".into(),
        },
    )
    .await;
    let output = child.wait_with_output().await.unwrap();
    assert!(!output.status.success());
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(
        message.contains("999.1")
            && message.contains(env!("CARGO_PKG_VERSION"))
            && message.contains("Update required")
    );
}
