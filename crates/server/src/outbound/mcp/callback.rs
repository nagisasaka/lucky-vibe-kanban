use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use aws_lc_rs::{constant_time, hmac};
use http::{HeaderMap, HeaderValue, header::CONTENT_TYPE};
use tokio::sync::{Mutex, OnceCell};

use super::*;

pub(super) fn headers(
    subscription: Uuid,
    id: Uuid,
    body: &[u8],
    key: &[u8],
    previous: Option<&[u8]>,
) -> HeaderMap {
    let timestamp = Utc::now().timestamp();
    let signature = |key: &[u8]| {
        let mut mac = hmac::Context::with_key(&hmac::Key::new(hmac::HMAC_SHA256, key));
        mac.update(format!("{id}.{timestamp}.").as_bytes());
        mac.update(body);
        format!("v1,{}", STANDARD.encode(mac.sign().as_ref()))
    };
    let mut signatures = signature(key);
    if let Some(old) = previous {
        signatures.push(' ');
        signatures.push_str(&signature(old));
    }
    let mut headers = HeaderMap::new();
    headers.insert("webhook-id", id.to_string().parse().unwrap());
    headers.insert("webhook-timestamp", HeaderValue::from(timestamp));
    headers.insert(
        "x-mcp-subscription-id",
        subscription.to_string().parse().unwrap(),
    );
    let mut value: HeaderValue = signatures.parse().unwrap();
    value.set_sensitive(true);
    headers.insert("webhook-signature", value);
    headers
}

fn endpoint_error(reason: &'static str) -> ErrorData {
    ErrorData::new(
        ErrorCode(-32015),
        "CallbackEndpointError",
        Some(json!({"reason":reason})),
    )
}

#[derive(Default)]
struct Cache {
    verified: HashMap<[u8; 32], Arc<OnceCell<Instant>>>,
    hosts: HashMap<String, (Instant, u32)>,
}

#[derive(Default)]
pub(crate) struct Verifier(Mutex<Cache>);

impl Verifier {
    pub(super) async fn verify(&self, sub: &Subscription<'_>, key: &[u8]) -> Result<(), ErrorData> {
        http_client::validate(sub.url, true).map_err(|_| endpoint_error("challenge_failed"))?;
        let slot = {
            let mut cache = self.0.lock().await;
            cache.verified.retain(|_, v| {
                v.get().map_or_else(
                    || Arc::strong_count(v) > 1,
                    |t| t.elapsed() < Duration::from_secs(300),
                )
            });
            if cache.verified.len() >= 4096 && !cache.verified.contains_key(&sub.callback_id) {
                return Err(endpoint_error("rate_limited"));
            }
            cache.verified.entry(sub.callback_id).or_default().clone()
        };
        // One in-flight check per owner + URL, without holding a global lock
        // during DNS, TLS or the callback. A failed check never activates a row.
        slot.get_or_try_init(|| async {
            let url = url::Url::parse(sub.url).map_err(|_| endpoint_error("challenge_failed"))?;
            let host = url
                .host_str()
                .ok_or_else(|| endpoint_error("challenge_failed"))?;
            {
                let mut cache = self.0.lock().await;
                cache
                    .hosts
                    .retain(|_, (start, _)| start.elapsed() < Duration::from_secs(60));
                if cache.hosts.len() >= 1024 && !cache.hosts.contains_key(host) {
                    return Err(endpoint_error("rate_limited"));
                }
                let (_, count) = cache
                    .hosts
                    .entry(host.to_string())
                    .or_insert((Instant::now(), 0));
                // A client may allocate a distinct callback per event/filter.
                if *count >= 120 {
                    return Err(endpoint_error("rate_limited"));
                }
                *count += 1;
            }
            tokio::time::timeout(http_client::TIMEOUT, challenge(sub, key))
                .await
                .map_err(|_| endpoint_error("timeout"))??;
            Ok::<Instant, ErrorData>(Instant::now())
        })
        .await?;
        Ok(())
    }
}

async fn challenge(sub: &Subscription<'_>, key: &[u8]) -> Result<(), ErrorData> {
    let client = http_client::client(sub.url, true)
        .await
        .map_err(|_| endpoint_error("connection_refused"))?;
    let challenge = Uuid::new_v4().to_string();
    let body = json!({"type":"verification","challenge":challenge}).to_string();
    let signed = headers(sub.id, Uuid::new_v4(), body.as_bytes(), key, None);
    let mut response = client
        .post(sub.url)
        .headers(signed)
        .header(CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .map_err(|e| {
            endpoint_error(if e.is_timeout() {
                "timeout"
            } else {
                "connection_refused"
            })
        })?;
    if !response.status().is_success() {
        return Err(endpoint_error(match response.status().as_u16() {
            400..=499 => "http_4xx",
            500..=599 => "http_5xx",
            _ => "challenge_failed",
        }));
    }
    let failed = || endpoint_error("challenge_failed");
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| failed())? {
        if bytes.len() + chunk.len() > 8192 {
            return Err(failed());
        }
        bytes.extend_from_slice(&chunk);
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| failed())?;
    let reply = value["challenge"].as_str().ok_or_else(failed)?;
    constant_time::verify_slices_are_equal(challenge.as_bytes(), reply.as_bytes())
        .map_err(|_| failed())
}
