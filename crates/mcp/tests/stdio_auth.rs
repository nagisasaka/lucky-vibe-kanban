use std::{path::Path, process::Stdio, time::Duration};

use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    process::Command,
    time::timeout,
};
use utils::mcp_connection::{BACKEND_URL_ENV, INTERNAL_TOKEN_FILE, TOKEN_FILE_ENV};

const HEADER: &str = "x-lvk-internal-token";

async fn observed_token(
    fixture: &Path,
    listener: &TcpListener,
    backend: &str,
    legacy: Option<&Path>,
    response: &str,
) -> Option<String> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lvk-auto-merge-mcp"));
    command
        .env_clear()
        .env("HOME", fixture)
        .env("APPDATA", fixture)
        .env("XDG_DATA_HOME", fixture)
        .env("LVK_REQUIRE_ISOLATED_INSTANCE", "1")
        .env("VK_AGENT_RUN_ID", uuid::Uuid::new_v4().to_string())
        .env(BACKEND_URL_ENV, backend)
        .env(TOKEN_FILE_ENV, fixture.join("managed.token"))
        .current_dir(fixture)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(root) = legacy {
        command.env("LVK_INSTANCE_DIR", root);
    }
    let run = async {
        let mut child = command.spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        input
            .write_all(concat!(
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"stdio-auth-test","version":"1"}}}"#,
                "\n"
            ).as_bytes())
            .await
            .unwrap();
        let mut reply = String::new();
        output.read_line(&mut reply).await.unwrap();
        let reply: serde_json::Value = serde_json::from_str(&reply).unwrap();
        assert!(reply.get("result").is_some(), "{reply}");
        drop(input);
        child.wait_with_output().await
    };
    let (output, token) = timeout(Duration::from_secs(10), async {
        tokio::join!(run, async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            let request = String::from_utf8(request).unwrap();
            assert!(request.starts_with("GET /api/containers/attempt-context?"));
            stream.write_all(response.as_bytes()).await.unwrap();
            request.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case(HEADER)
                    .then(|| value.trim().to_owned())
            })
        })
    })
    .await
    .expect("stdio fixture timed out");
    let output = output.unwrap();
    assert!(output.status.success(), "{output:?}");
    token
}

#[tokio::test]
async fn stdio_sends_the_managed_token_only_to_its_endpoint_and_refuses_redirects() {
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path();
    std::fs::write(path.join("managed.token"), "managed-fixture-token").unwrap();
    let legacy = path.join("legacy");
    std::fs::create_dir_all(legacy.join("data")).unwrap();
    std::fs::write(
        legacy.join("data").join(INTERNAL_TOKEN_FILE),
        "legacy-fixture-token",
    )
    .unwrap();

    let managed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let managed_url = format!("http://{}", managed.local_addr().unwrap());
    let other_url = format!("http://{}", other.local_addr().unwrap());
    let redirect = format!(
        "HTTP/1.1 302 Found\r\nLocation: {other_url}/redirect\r\nContent-Length: 0\r\n\r\n"
    );

    assert_eq!(
        observed_token(path, &managed, &managed_url, Some(&legacy), &redirect)
            .await
            .as_deref(),
        Some("managed-fixture-token")
    );
    assert!(
        timeout(Duration::from_millis(100), other.accept())
            .await
            .is_err()
    );
    assert!(!path.join("lucky-vibe-kanban").exists());
}

#[tokio::test]
async fn stdio_cancel_closes_only_the_pending_repository_post() {
    exercise_repository_cancellation(2).await;
}

#[tokio::test]
async fn stdio_processes_cancellation_with_all_post_slots_occupied() {
    exercise_repository_cancellation(32).await;
}

async fn exercise_repository_cancellation(in_flight: u64) {
    use serde_json::{Value, json};
    use tokio::net::TcpStream;

    async fn request(socket: &mut TcpStream) -> Value {
        let mut header = Vec::new();
        while !header.ends_with(b"\r\n\r\n") {
            header.push(socket.read_u8().await.unwrap());
        }
        let header = String::from_utf8(header).unwrap();
        assert!(header.starts_with("POST /api/mcp/native"));
        let length = header
            .lines()
            .find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().unwrap())
            })
            .unwrap();
        let mut body = vec![0; length];
        socket.read_exact(&mut body).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    async fn respond(socket: &mut TcpStream, body: Value) {
        let body = body.to_string();
        socket.write_all(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len(),
        ).as_bytes()).await.unwrap();
    }

    let fixture = tempfile::tempdir().unwrap();
    let token = fixture.path().join("managed.token");
    std::fs::write(&token, "managed-fixture-token").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_lvk-mcp"))
        .env_clear()
        .env(
            BACKEND_URL_ENV,
            format!("http://{}", listener.local_addr().unwrap()),
        )
        .env(TOKEN_FILE_ENV, token)
        .current_dir(fixture.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();

    timeout(Duration::from_secs(10), async {
        input.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n").await.unwrap();
        let (mut initialize, _) = listener.accept().await.unwrap();
        assert_eq!(request(&mut initialize).await["method"], "initialize");
        respond(&mut initialize, json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26"}})).await;
        drop(initialize);
        output.next_line().await.unwrap().unwrap();

        for id in 2..in_flight + 2 {
            let name = if id == 2 { "query_repository" } else { "get_issue" };
            let request = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":{}}});
            input.write_all(format!("{request}\n").as_bytes()).await.unwrap();
        }
        let mut query = None;
        let mut other_calls = std::collections::BTreeMap::new();
        for _ in 0..in_flight {
            let (mut socket, _) = listener.accept().await.unwrap();
            let message = request(&mut socket).await;
            let id = message["id"].as_u64().unwrap();
            if id == 2 {
                assert_eq!(message["params"]["name"], "query_repository");
                assert!(query.replace(socket).is_none());
            } else {
                assert_eq!(message["params"]["name"], "get_issue");
                assert!(other_calls.insert(id, socket).is_none());
            }
        }

        if in_flight == 32 {
            input.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":100,\"method\":\"tools/call\",\"params\":{\"name\":\"get_issue\",\"arguments\":{}}}\n").await.unwrap();
            let rejected: Value = serde_json::from_str(&output.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(rejected["id"], 100);
            assert_eq!(rejected["error"]["data"]["error"]["category"], "busy");
            assert_eq!(rejected["error"]["data"]["error"]["outcome"], "failed");
            assert!(timeout(Duration::from_millis(100), listener.accept()).await.is_err());
        }

        input.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":2}}\n").await.unwrap();
        let mut byte = [0];
        assert_eq!(query.unwrap().read(&mut byte).await.unwrap(), 0);
        for (id, mut socket) in other_calls {
            respond(&mut socket, json!({"jsonrpc":"2.0","id":id,"result":{}})).await;
        }
        let mut matched = Vec::new();
        for _ in 0..in_flight - 1 {
            let reply: Value = serde_json::from_str(&output.next_line().await.unwrap().unwrap()).unwrap();
            assert!(reply.get("result").is_some(), "{reply}");
            matched.push(reply["id"].as_u64().unwrap());
        }
        matched.sort_unstable();
        assert_eq!(matched, (3..in_flight + 2).collect::<Vec<_>>());
        drop(input);
        assert!(child.wait().await.unwrap().success());
    }).await.expect("stdio disconnect fixture timed out");
}
