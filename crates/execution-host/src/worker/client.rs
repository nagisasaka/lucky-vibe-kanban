//! Both transports verify the same origin and trust roots, including any
//! explicitly configured private CA. Credentials are never sent on redirects.
use std::{sync::Arc, time::Duration};

use anyhow::{Result, ensure};
use ed25519_dalek::SigningKey;
use execution_host::{CONNECT, REGISTER, Register, Registered};
use rand::{RngCore, rngs::OsRng};
use reqwest::{Client, Method, RequestBuilder, Url};
use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, pem::PemObject},
};
use tokio::net::TcpStream;
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config,
    tungstenite::protocol::WebSocketConfig,
};

use super::identity::Identity;

pub(super) type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Clone)]
pub(super) struct Main {
    origin: Url,
    http: Client,
    tls: Arc<ClientConfig>,
}

impl Main {
    pub fn new(origin: &str, ca: Option<&str>) -> Result<Self> {
        let origin = Url::parse(origin)?;
        ensure!(
            origin.scheme() == "https"
                && origin.path() == "/"
                && origin.username().is_empty()
                && origin.password().is_none()
                && origin.query().is_none()
                && origin.fragment().is_none(),
            "Main must be an HTTPS origin"
        );
        let mut roots = RootCertStore::empty();
        if let Some(pem) = ca {
            for cert in CertificateDer::pem_slice_iter(pem.as_bytes()) {
                roots.add(cert?)?;
            }
        } else {
            roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        }
        ensure!(!roots.is_empty(), "No trusted TLS roots");
        let tls = ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let http = Client::builder()
            .tls_backend_preconfigured(tls.clone())
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            origin,
            http,
            tls: Arc::new(tls),
        })
    }

    pub async fn register(&self, token: String, ca: Option<String>) -> Result<Identity> {
        let mut key = [0u8; 32];
        OsRng.fill_bytes(&mut key);
        let public_key = SigningKey::from_bytes(&key).verifying_key().to_bytes();
        let response = self
            .http
            .post(self.origin.join(REGISTER)?)
            .timeout(Duration::from_secs(20))
            .json(&Register { token, public_key })
            .send()
            .await?;
        ensure!(
            response.status().is_success(),
            "Registration rejected ({})",
            response.status()
        );
        let registered: Registered = response
            .json()
            .await
            .map_err(|_| anyhow::anyhow!("Invalid registration response"))?;
        Ok(Identity {
            main: self.origin.to_string(),
            ca,
            key,
            host_id: registered.host_id,
        })
    }

    pub async fn connect(&self) -> Result<Socket> {
        let mut url = self.origin.join(CONNECT)?;
        url.set_scheme("wss").expect("https to wss");
        let config = WebSocketConfig::default()
            .max_message_size(Some(execution_host::MAX_WORKER_MESSAGE_BYTES))
            .max_frame_size(Some(execution_host::MAX_WORKER_MESSAGE_BYTES));
        let (socket, _) = connect_async_tls_with_config(
            url.as_str(),
            Some(config),
            true,
            Some(Connector::Rustls(self.tls.clone())),
        )
        .await?;
        Ok(socket)
    }

    pub fn request(&self, method: Method, path: &str, bearer: &str) -> Result<RequestBuilder> {
        let url = self.origin.join(path)?;
        ensure!(
            url.origin() == self.origin.origin()
                && url.path().starts_with("/api/worker/")
                && !matches!(url.path(), REGISTER | CONNECT),
            "Expected a dedicated Worker HTTPS endpoint"
        );
        Ok(self.http.request(method, url).bearer_auth(bearer))
    }
}
