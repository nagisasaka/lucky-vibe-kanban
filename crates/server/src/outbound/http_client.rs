//! Validate all answers and pin this request to those addresses (including
//! retries). The original hostname is retained for Host and TLS verification.
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};

use anyhow::{Result, ensure};
use url::{Host, Url};

pub(super) const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, thiserror::Error)]
#[error("prohibited endpoint")]
pub(super) struct Prohibited;

fn permitted(ip: IpAddr, public_only: bool, https: bool) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v) => {
            let [a, b, c, _] = v.octets();
            if v.is_loopback() || v.is_private() || (a == 100 && (64..=127).contains(&b)) {
                return !public_only;
            }
            https
                && !v.is_link_local()
                && !v.is_documentation()
                && a != 0
                && a < 224
                && !matches!((a, b, c), (192, 0, 0) | (192, 88, 99) | (198, 18..=19, _))
                && v != Ipv4Addr::new(168, 63, 129, 16)
        }
        IpAddr::V6(v) => {
            if v.is_loopback() || v.is_unique_local() {
                return !public_only;
            }
            // Global unicast only. Exclude transition, documentation and
            // special-purpose prefixes (including Teredo and 6to4).
            let [a, b, ..] = v.segments();
            https
                && (0x2000..0x4000).contains(&a)
                && !(a == 0x2001 && (b <= 0x1ff || b == 0xdb8))
                && a != 0x2002
                && a & 0xfff0 != 0x3ff0
        }
    }
}

#[cfg(test)]
fn mock(url: &Url) -> bool {
    url.host_str() == Some("127.0.0.1") && url.path().starts_with("/mock-work")
}
#[cfg(not(test))]
fn mock(_: &Url) -> bool {
    false
}

fn parse(raw: &str, public_only: bool) -> Result<Url> {
    ensure!(
        raw.len() <= 8192
            && !raw.contains('\\')
            && !raw.chars().any(|c| c.is_control() || c.is_whitespace()),
        "invalid endpoint"
    );
    let url = Url::parse(raw).map_err(|_| anyhow::anyhow!("invalid endpoint"))?;
    let https = url.scheme() == "https";
    ensure!(
        (https || (url.scheme() == "http" && (!public_only || mock(&url))))
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
            && url.port() != Some(0)
            && raw
                .split_once("://")
                .is_some_and(|(_, rest)| !rest.starts_with('/')
                    && !rest.split(['/', '?']).next().unwrap_or("").contains('@')),
        "invalid endpoint"
    );
    let valid = match url.host() {
        Some(Host::Ipv4(v)) => permitted(v.into(), public_only, https) || mock(&url),
        Some(Host::Ipv6(v)) => permitted(v.into(), public_only, https),
        Some(Host::Domain(name)) => {
            !public_only
                || (name.contains('.')
                    && !name.trim_end_matches('.').ends_with(".localhost")
                    && name.trim_end_matches('.') != "localhost")
        }
        None => false,
    };
    ensure!(valid, "prohibited address");
    Ok(url)
}

pub(crate) fn validate(raw: &str, public_only: bool) -> Result<()> {
    parse(raw, public_only).map(drop)
}

pub(crate) async fn client(raw: &str, public_only: bool) -> Result<reqwest::Client> {
    let url = parse(raw, public_only).map_err(|_| Prohibited)?;
    let addresses = if let Some(Host::Domain(host)) = url.host() {
        tokio::time::timeout(
            TIMEOUT,
            tokio::net::lookup_host((host, url.port_or_known_default().unwrap())),
        )
        .await??
        .collect::<Vec<_>>()
    } else {
        vec![]
    };
    Ok(pinned_client(&url, public_only, &addresses)?.build()?)
}

fn pinned_client(
    url: &Url,
    public_only: bool,
    addresses: &[SocketAddr],
) -> Result<reqwest::ClientBuilder> {
    let mut builder = reqwest::Client::builder()
        .timeout(TIMEOUT)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never());
    if let Some(Host::Domain(host)) = url.host() {
        ensure!(
            addresses
                .iter()
                .all(|a| permitted(a.ip(), public_only, url.scheme() == "https")),
            Prohibited
        );
        ensure!(!addresses.is_empty(), "empty DNS response");
        builder = builder.resolve_to_addrs(host, addresses);
    }
    Ok(builder)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn address_policy() {
        for url in [
            "http://localhost:8123",
            "http://127.1",
            "http://10.7.1.1",
            "http://[::1]",
            "https://[::ffff:192.168.1.1]",
            "http://[fd00::1]",
        ] {
            assert!(client(url, false).await.is_ok(), "{url}");
            assert!(client(url, true).await.is_err(), "{url}");
        }
        for url in [
            "http://1.1.1.1",
            "https://169.254.169.254",
            "https://[::ffff:169.254.1.2]",
            "https://[fe80::1]",
            "https://[64:ff9b::a00:1]",
            "ftp://localhost",
            "https:///1.1.1.1",
            "https://1.1.1.1/embedded space",
            "https://a:b@1.1.1.1",
            "https://1.1.1.1/#token",
            "https://0.0.0.0",
            "https://1.1.1.1/\r\nx",
        ] {
            for public in [true, false] {
                assert!(client(url, public).await.is_err(), "{url}");
            }
        }
        for public in [true, false] {
            assert!(client("https://1.1.1.1:8443/path", public).await.is_ok());
            assert!(
                client("https://[2606:4700:4700::1111]", public)
                    .await
                    .is_ok()
            );
        }
    }

    #[tokio::test]
    async fn pinned_https_checks_all_answers_preserves_sni_and_refuses_redirects() -> Result<()> {
        use std::io::{BufRead, BufReader, Write};

        use rustls::{ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let host = "receiver.example";
        let url = parse(&format!("https://{host}:{}/notify", addr.port()), true)?;
        let public: SocketAddr = "1.1.1.1:443".parse()?;
        assert!(pinned_client(&url, true, &[public, addr]).is_err());
        assert!(pinned_client(&url, false, &[]).is_err());

        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec![host.to_owned()])?;
        let root = reqwest::Certificate::from_der(cert.der())?;
        let config = ServerConfig::builder_with_provider(
            rustls::crypto::aws_lc_rs::default_provider().into(),
        )
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into(),
        )?;
        let config = std::sync::Arc::new(config);
        for public_only in [true, false] {
            // Substitute only the network address and test trust root. Keep
            // the original URL and verify its hostname in a real TLS handshake.
            let client = pinned_client(&url, public_only, &[public])?
                .resolve(host, addr)
                .tls_certs_only([root.clone()])
                .build()?;
            let connection = ServerConnection::new(config.clone())?;
            let send = client.post(url.clone()).body("{}").send();
            let receive = async {
                let tcp = listener.accept().await?.0.into_std()?;
                tcp.set_nonblocking(false)?;
                tcp.set_read_timeout(Some(TIMEOUT))?;
                tokio::task::spawn_blocking(move || -> Result<()> {
                    let mut tls = StreamOwned::new(connection,tcp);
                    let mut line=String::new();
                    BufReader::new(&mut tls).read_line(&mut line)?;
                    assert_eq!(line,"POST /notify HTTP/1.1\r\n");
                    assert_eq!(tls.conn.server_name(),Some(host));
                    tls.write_all(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /other\r\nContent-Length: 0\r\n\r\n")?;
                    tls.flush()?;
                    Ok(())
                }).await?
            };
            let (response, received) =
                tokio::time::timeout(TIMEOUT, async { tokio::join!(send, receive) }).await?;
            received?;
            assert_eq!(response?.status(), 307);
        }
        Ok(())
    }
}
