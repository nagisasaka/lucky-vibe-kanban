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
    target: &str,
    legacy: Option<&Path>,
    response: &str,
) -> Option<String> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_vibe-kanban-mcp"));
    command
        .env_clear()
        .env("HOME", fixture)
        .env("APPDATA", fixture)
        .env("XDG_DATA_HOME", fixture)
        .env("LVK_REQUIRE_ISOLATED_INSTANCE", "1")
        .env(BACKEND_URL_ENV, backend)
        .env(TOKEN_FILE_ENV, fixture.join("managed.token"))
        .env("VIBE_BACKEND_URL", target)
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

const UNAUTHORIZED: &str = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n";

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
        observed_token(
            path,
            &managed,
            &managed_url,
            &managed_url,
            Some(&legacy),
            &redirect
        )
        .await
        .as_deref(),
        Some("managed-fixture-token")
    );
    assert!(
        timeout(Duration::from_millis(100), other.accept())
            .await
            .is_err()
    );
    assert_eq!(
        observed_token(path, &other, &managed_url, &other_url, None, UNAUTHORIZED).await,
        None
    );
    assert_eq!(
        observed_token(
            path,
            &other,
            &managed_url,
            &other_url,
            Some(&legacy),
            UNAUTHORIZED
        )
        .await
        .as_deref(),
        Some("legacy-fixture-token")
    );
    #[cfg(target_os = "linux")]
    {
        // Still a private test listener, but outside the app's approved host list.
        let unapproved = TcpListener::bind("127.0.0.2:0").await.unwrap();
        let url = format!("http://{}", unapproved.local_addr().unwrap());
        assert_eq!(
            observed_token(path, &unapproved, &url, &url, Some(&legacy), UNAUTHORIZED).await,
            None
        );
    }
    assert!(!path.join("lucky-vibe-kanban").exists());
}

#[tokio::test]
async fn stdio_pins_localhost_to_the_ipv6_managed_listener() {
    let fixture = tempfile::tempdir().unwrap();
    std::fs::write(fixture.path().join("managed.token"), "ipv6-fixture-token").unwrap();
    let listener = match TcpListener::bind("[::1]:0").await {
        Ok(listener) => listener,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::Unsupported
            ) =>
        {
            eprintln!("IPv6 loopback unavailable: {error}");
            return;
        }
        Err(error) => panic!("IPv6 loopback bind: {error}"),
    };
    let addr = listener.local_addr().unwrap();
    let ipv6 = format!("http://{addr}");
    let localhost = format!("http://localhost:{}", addr.port());
    assert_eq!(
        observed_token(
            fixture.path(),
            &listener,
            &ipv6,
            &localhost,
            None,
            UNAUTHORIZED
        )
        .await
        .as_deref(),
        Some("ipv6-fixture-token")
    );
}
