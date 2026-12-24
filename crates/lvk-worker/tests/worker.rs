//! Real Worker subprocess + isolated TLS Main fixture. No service credentials.
#![cfg(target_os = "linux")]

use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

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

fn executable() -> PathBuf {
    std::env::var_os("LVK_TEST_WORKER")
        .map(PathBuf::from)
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_lvk-worker").into())
}

fn isolated(exe: &Path, home: &Path) -> Command {
    let mut command = Command::new(exe);
    command
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

#[tokio::test]
async fn no_implicit_access_to_main_or_worker_state() {
    let home = tempfile::tempdir().unwrap();
    let main = home.path().join(".local/share/lucky-vibe-kanban");
    let worker = home.path().join(".local/share/lvk-worker");
    let command = || isolated(&executable(), home.path());
    for arg in ["--help", "--version"] {
        assert!(command().arg(arg).output().await.unwrap().status.success());
    }
    for args in [
        vec!["__aph", "extra"],
        vec!["__mcp", "extra"],
        vec!["run", "extra"],
        vec!["unknown"],
    ] {
        assert!(
            !command()
                .args(args)
                .output()
                .await
                .unwrap()
                .status
                .success()
        );
    }
    let output = command()
        .env("LVK_REQUIRE_ISOLATED_INSTANCE", "1")
        .arg("run")
        .output()
        .await
        .unwrap();
    assert!(!output.status.success());
    assert!(!main.exists() && !worker.exists());

    fs::create_dir_all(&main).unwrap();
    let alias = home.path().join("alias");
    std::os::unix::fs::symlink(&main, &alias).unwrap();
    for bad in [
        Path::new("relative"),
        &main,
        &alias,
        &main.join("sub"),
        main.parent().unwrap(),
    ] {
        let output = command()
            .env("LVK_INSTANCE_DIR", bad)
            .arg("run")
            .output()
            .await
            .unwrap();
        assert!(!output.status.success());
        assert!(!home.path().join(bad).join("data").exists());
    }
    assert!(!worker.exists());
}

#[tokio::test]
async fn registration_reconnect_and_stopped_binary_replacement() {
    let home = tempfile::tempdir().unwrap();
    let default = home.path().join(".local/share/lvk-worker");
    let custom = home.path().join("other instance");
    timeout(
        Duration::from_secs(60),
        exercise(home.path(), &default, false),
    )
    .await
    .unwrap();
    let key = fs::read(default.join("data/worker/identity.json")).unwrap();
    timeout(
        Duration::from_secs(60),
        exercise(home.path(), &custom, true),
    )
    .await
    .unwrap();
    assert!(key == fs::read(default.join("data/worker/identity.json")).unwrap());
    assert!(key != fs::read(custom.join("data/worker/identity.json")).unwrap());
    assert!(!home.path().join(".local/share/lucky-vibe-kanban").exists());
}

async fn exercise(home: &Path, root: &Path, explicit: bool) {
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
    let ca = home.join("ca.pem");
    fs::write(&ca, cert.cert.pem()).unwrap();
    let bin = tempfile::tempdir().unwrap();
    let installed = bin.path().join("lvk-worker");
    fs::copy(executable(), &installed).unwrap();
    let worker = || {
        let mut command = isolated(&installed, home);
        if explicit {
            command.env("LVK_INSTANCE_DIR", root);
        }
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

    let private = root.join("data/worker/identity.json");
    let original_key = fs::read(&private).unwrap();
    assert!(!String::from_utf8_lossy(&original_key).contains("token-private"));
    let work = root.join("runtime/worktrees/sentinel");
    fs::write(&work, "keep").unwrap();
    let child = worker().arg("run").spawn().unwrap();
    for challenge in [1, 2] {
        let mut ws = accept_async(accept().await).await.unwrap();
        authenticated(&mut ws, id, &key, [challenge; 32]).await;
        if challenge == 1 {
            let duplicate = worker().arg("run").output().await.unwrap();
            assert!(!duplicate.status.success());
            assert!(String::from_utf8_lossy(&duplicate.stderr).contains("Another Worker"));
        }
        ws.close(None).await.unwrap();
    }
    let signal = if explicit { "-INT" } else { "-TERM" };
    assert!(
        Command::new("kill")
            .arg(signal)
            .arg(child.id().unwrap().to_string())
            .status()
            .await
            .unwrap()
            .success()
    );
    let output = child.wait_with_output().await.unwrap();
    assert!(output.status.success());
    for stream in [output.stdout, output.stderr] {
        assert!(!String::from_utf8_lossy(&stream).contains("bearer-private"));
    }

    let replacement = bin.path().join("new");
    fs::copy(executable(), &replacement).unwrap();
    fs::rename(replacement, &installed).unwrap();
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
