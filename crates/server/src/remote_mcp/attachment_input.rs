//! Input acquisition only. Signed URLs and response bodies stay out of diagnostics.
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use api_types::issue_attachments_mcp::{HostFile, INLINE_LIMIT};
use base64::Engine;
use services::services::file::MAX_SIZE;
use utils::mcp_error::Category;

use super::errors::rejection_with_message;

fn invalid(message: &'static str) -> anyhow::Error {
    rejection_with_message(Category::Validation, message)
}

macro_rules! ensure {
    ($condition:expr, $message:literal) => {
        anyhow::ensure!($condition, invalid($message));
    };
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            !v.is_private()
                && !v.is_loopback()
                && !v.is_link_local()
                && !v.is_unspecified()
                && !v.is_broadcast()
                && !v.is_multicast()
                && !v.is_documentation()
                && v.octets()[0] != 0
                && v.octets()[0] < 224
                && !matches!(&v.octets()[..3], [192, 0, _] | [192, 88, 99])
                && !(v.octets()[0] == 198 && (18..=19).contains(&v.octets()[1]))
                && !(v.octets()[0] == 100 && (64..=127).contains(&v.octets()[1]))
        }
        IpAddr::V6(v) => {
            let [first, second, ..] = v.segments();
            // The global-unicast prefix excludes loopback, scoped, and mapped addresses.
            if first & 0xe000 != 0x2000 {
                return false;
            }
            match first {
                0x2002 | 0x3fff => false,
                0x2001 => second >= 0x0200 && second != 0x0db8,
                _ => true,
            }
        }
    }
}
fn host_url(raw: &str, allowed: &str) -> anyhow::Result<url::Url> {
    let url = url::Url::parse(raw)
        .map_err(|_| invalid("Invalid Host File URL (requires HTTPS on port 443)"))?;
    ensure!(
        url.scheme() == "https"
            && url.port_or_known_default() == Some(443)
            && raw.len() <= 16384
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "Invalid Host File URL (requires HTTPS on port 443)"
    );
    if !url
        .host_str()
        .is_some_and(|h| allowed.split(',').any(|a| a.trim() == h))
    {
        return Err(invalid(
            "Host File domain is not enabled. Ask the LVK operator to check the download host allowlist",
        ));
    }
    Ok(url)
}
pub(super) async fn download(file: &HostFile) -> anyhow::Result<Vec<u8>> {
    ensure!(
        !file.file_id.is_empty() && file.file_id.len() <= 256,
        "Invalid host file identity"
    );
    // Operator-owned, exact host allowlist; never accept caller-provided hosts.
    let allowed = std::env::var("LVK_ATTACHMENT_FILE_HOSTS")
        .unwrap_or_else(|_| "files.oaiusercontent.com".into());
    let url = host_url(&file.download_url, &allowed)?;
    let host = url
        .domain()
        .ok_or_else(|| invalid("Host File URL must use an allowed DNS name"))?;
    let addrs: Vec<SocketAddr> =
        tokio::time::timeout(Duration::from_secs(5), tokio::net::lookup_host((host, 443)))
            .await
            .map_err(|_| invalid("Host File DNS lookup timed out"))?
            .map_err(|_| invalid("Host File DNS lookup failed"))?
            .collect();
    ensure!(
        !addrs.is_empty() && addrs.iter().all(|a| public_ip(a.ip())),
        "Unsafe host file address"
    );
    let client = download_client()
        .resolve_to_addrs(host, &addrs)
        .build()
        .map_err(|_| invalid("Host File downloader unavailable"))?;
    fetch(&client, url).await
}

fn download_client() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
}

async fn fetch(client: &reqwest::Client, url: url::Url) -> anyhow::Result<Vec<u8>> {
    // Never log reqwest errors: they may contain a signed URL.
    let mut response = client
        .get(url.clone())
        .send()
        .await
        .map_err(|_| invalid("Host File download failed"))?;
    ensure!(
        response.status().is_success() && response.url() == &url,
        "Host File download rejected (expired URL, download status, or redirect)"
    );
    ensure!(
        response.content_length().is_none_or(|n| n <= MAX_SIZE),
        "Host File exceeds 20 MiB"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| invalid("Host File download failed"))?
    {
        ensure!(
            bytes.len() + chunk.len() <= MAX_SIZE as usize,
            "Host File exceeds 20 MiB"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
pub(super) fn decode_inline(encoded: &str) -> anyhow::Result<Vec<u8>> {
    ensure!(
        encoded.len() <= INLINE_LIMIT.div_ceil(3) * 4,
        "Inline attachment exceeds 2 MiB decoded"
    );
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| invalid("Invalid standard base64"))?;
    ensure!(
        bytes.len() <= INLINE_LIMIT,
        "Inline attachment exceeds 2 MiB decoded"
    );
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use axum::{Router, body::Body, http::StatusCode, response::Redirect, routing::get};
    use base64::engine::general_purpose::STANDARD;

    use super::*;

    #[test]
    fn attachment_host_and_address_policy() {
        let allowed = "files.example, second.example";
        assert!(host_url("https://files.example:443/a?secret=1", allowed).is_ok());
        for url in [
            "http://files.example/a",
            "https://files.example:8443/a",
            "https://files.example.evil.example/a",
            "https://sub.files.example/a",
            "https://files.example./a",
            "https://user:secret@files.example/a",
            "https://127.0.0.1/a",
            "https://files.example/a#secret",
        ] {
            let err = host_url(url, allowed).unwrap_err();
            assert!(!err.to_string().contains("secret"));
        }
        for ip in [
            "127.0.0.1",
            "169.254.169.254",
            "10.0.0.1",
            "100.64.0.1",
            "0.0.0.0",
            "192.88.99.1",
            "198.19.1.1",
            "224.0.0.1",
            "::1",
            "::ffff:10.0.0.1",
            "fe80::1",
            "fc00::1",
            "2001:db8::1",
            "3fff::1",
            "2002:7f00:1::1",
        ] {
            assert!(!public_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["93.184.215.14", "2606:4700::1111"] {
            assert!(public_ip(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn attachment_inline_is_bounded_by_actual_decoded_size() {
        let fixture = vec![0; INLINE_LIMIT];
        assert_eq!(decode_inline(&STANDARD.encode(&fixture)).unwrap(), fixture);
        assert!(decode_inline(&STANDARD.encode(vec![0; INLINE_LIMIT + 1])).is_err());
        assert!(decode_inline("+not base64").is_err());
    }

    #[tokio::test]
    async fn attachment_host_fetch_rejects_redirect_expiry_and_oversized_streams()
    -> anyhow::Result<()> {
        // Only the bounded transfer is tested over loopback. Production
        // admission rejects loopback and requires an allowlisted HTTPS name.
        let app = Router::new()
            .route("/ok", get(|| async { "fixture" }))
            .route("/redirect", get(|| async { Redirect::temporary("/ok") }))
            .route("/expired", get(|| async { StatusCode::FORBIDDEN }))
            .route(
                "/overflow",
                get(|| async {
                    let blocks = (0..21).map(|_| {
                        Ok::<_, std::io::Error>(axum::body::Bytes::from(vec![0; 1024 * 1024]))
                    });
                    Body::from_stream(futures_util::stream::iter(blocks))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        let listener_task = tokio::spawn(async move { axum::serve(listener, app).await });
        let client = download_client().build()?;
        let url = |part: &str| format!("{base}{part}?signed=secret").parse().unwrap();
        let result = async {
            assert_eq!(fetch(&client, url("/ok")).await?, b"fixture");
            for (path, message) in [
                ("/redirect", "rejected"),
                ("/expired", "rejected"),
                ("/overflow", "exceeds 20 MiB"),
            ] {
                let error = fetch(&client, url(path)).await.unwrap_err().to_string();
                assert!(error.contains(message), "{error}");
                assert!(!error.contains("secret"));
            }
            anyhow::Ok(())
        }
        .await;
        listener_task.abort();
        result
    }
}
