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
