//! Main ↔ Linux Worker protocol. Independent of agent-process-host.
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};
use executors::host_query::Query;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

mod resource_observation;
pub use resource_observation::{observation, unknown_observation};

pub const PROTOCOL: u32 = 1;
pub const MAX_WORKER_MESSAGE_BYTES: usize = 1024 * 1024;
pub const IDLE: Duration = Duration::from_secs(90);
pub const INTERVAL: Duration = Duration::from_secs(30);
pub const REGISTER: &str = "/api/worker/register";
pub const CONNECT: &str = "/api/worker/connect";

/// Domain and all fields are fixed width. UUID is its canonical 16 bytes.
pub fn proof(protocol: u32, id: Uuid, challenge: &[u8; 32]) -> Vec<u8> {
    [
        b"LVK-WORKER-AUTH".as_slice(),
        &protocol.to_be_bytes(),
        id.as_bytes(),
        challenge,
    ]
    .concat()
}

pub fn fingerprint(key: &[u8; 32]) -> String {
    format!("SHA256:{}", STANDARD_NO_PAD.encode(Sha256::digest(key)))
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Register {
    pub token: String,
    pub public_key: [u8; 32],
}

#[derive(Serialize, Deserialize)]
pub struct Registered {
    pub host_id: Uuid,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Basic {
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub version: String,
}

pub async fn basic() -> Basic {
    Basic {
        hostname: tokio::fs::read_to_string("/proc/sys/kernel/hostname")
            .await
            .unwrap_or_default()
            .trim()
            .to_owned(),
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        version: env!("CARGO_PKG_VERSION").into(),
    }
}

// Never derive Debug on frames carrying authorization credentials.
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkerFrame {
    Hello {
        host_id: Uuid,
        protocol: u32,
        basic: Basic,
    },
    Proof {
        signature: Vec<u8>,
    },
    Heartbeat {
        seq: u64,
        observation: Value,
    },
    Reply {
        id: Uuid,
        value: Value,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MainFrame {
    Challenge {
        challenge: [u8; 32],
        protocol: u32,
        version: String,
    },
    Rejected {
        reason: String,
    },
    Ready {
        bearer: String,
    },
    Ack {
        seq: u64,
        bearer: Option<String>,
    },
    Query {
        id: Uuid,
        query: Query,
    },
}
