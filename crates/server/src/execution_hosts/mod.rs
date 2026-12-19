//! One Main instance owns the live connection for each registered Worker.
//! Only enrollment and revocation touch persistent state.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::http::{HeaderMap, header};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Utc;
use ed25519_dalek::VerifyingKey;
use execution_host::{Basic, IDLE, MainFrame, Register};
use executors::host_query::Query;
use rand::{RngCore, rngs::OsRng};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use subtle::ConstantTimeEq;
use tokio::{
    sync::{Mutex as AsyncMutex, mpsc, oneshot},
    time::{Instant, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

mod rpc;
mod socket;
mod web;
pub(crate) use web::router;
#[cfg(test)]
mod tests;

fn random_token() -> String {
    let mut bytes = [0; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

#[derive(Clone)]
pub(crate) struct Hosts {
    pub(crate) pool: SqlitePool,
    slots: Arc<Slots>,
    app: Arc<std::sync::OnceLock<(Option<crate::DeploymentImpl>, axum::Router)>>,
}

#[derive(Default)]
struct Slots {
    hosts: Mutex<HashMap<Uuid, Slot>>,
}

type Slot = Arc<AsyncMutex<Host>>;

#[derive(Default)]
struct Host {
    latest_connection: u64,
    live: Option<Connection>,
    basic: Option<Basic>,
    observation: Option<Value>,
    observed_on: Option<u64>,
}

struct Connection {
    id: u64,
    last_seq: u64,
    accepted: u64,
    expires: Instant,
    current: String,
    previous: Option<String>,
    outgoing: mpsc::Sender<MainFrame>,
    waiting: HashMap<Uuid, oneshot::Sender<Value>>,
    calls: HashMap<Uuid, rpc::Pending>,
    closed: CancellationToken,
}

impl Drop for Connection {
    fn drop(&mut self) {
        // Drop all pending queries and both tokens. Already admitted HTTPS
        // handlers never retain a reference to this connection.
        self.closed.cancel();
    }
}

impl Host {
    fn live(&mut self) -> Option<&mut Connection> {
        if self
            .live
            .as_ref()
            .is_some_and(|c| Instant::now() >= c.expires || c.closed.is_cancelled())
        {
            self.live = None;
        }
        self.live.as_mut()
    }

    fn disconnect(&mut self, id: u64) {
        if self.live.as_ref().is_some_and(|c| c.id == id) {
            self.live = None;
        }
    }

    fn heartbeat(&mut self, id: u64, seq: u64, observation: Value) -> Option<MainFrame> {
        let c = self.live().filter(|c| c.id == id)?;
        if seq <= c.last_seq {
            return Some(MainFrame::Ack { seq, bearer: None });
        }
        c.last_seq = seq;
        c.expires = Instant::now() + IDLE;
        c.accepted += 1;
        let bearer = c.accepted.is_multiple_of(100).then(|| {
            c.previous = Some(std::mem::replace(&mut c.current, random_token()));
            c.current.clone()
        });
        self.observation = Some(observation);
        self.observed_on = Some(id);
        Some(MainFrame::Ack { seq, bearer })
    }

    fn reply(&mut self, connection: u64, request: Uuid, value: Value) {
        if let Some(c) = self.live().filter(|c| c.id == connection)
            && let Some(tx) = c.waiting.remove(&request)
        {
            let _ = tx.send(value);
        }
    }
}

impl Hosts {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        let slots = Arc::new(Slots::default());
        services::services::remote_workspace::transport::register(&pool, slots.clone());
        Self {
            pool,
            slots,
            app: Default::default(),
        }
    }

    pub(crate) fn attach(&self, deployment: Option<crate::DeploymentImpl>, router: axum::Router) {
        let _ = self.app.set((deployment, router));
    }

    fn existing(&self, id: Uuid) -> Option<Slot> {
        self.slots.hosts.lock().unwrap().get(&id).cloned()
    }

    // Allocate only for known registrations, never for unauthenticated IDs.
    fn slot(&self, id: Uuid) -> Slot {
        self.slots
            .hosts
            .lock()
            .unwrap()
            .entry(id)
            .or_default()
            .clone()
    }

    async fn issue(&self, name: &str) -> anyhow::Result<Value> {
        let token = random_token();
        let expires = Utc::now() + chrono::Duration::minutes(10);
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM worker_enrollment_tokens WHERE expires_at <= ?")
            .bind(Utc::now().timestamp_millis())
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO worker_enrollment_tokens(digest,display_name,expires_at) VALUES(?,?,?)",
        )
        .bind(Sha256::digest(&token).to_vec())
        .bind(name)
        .bind(expires.timestamp_millis())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(json!({"token":token,"expires_at":expires}))
    }

    async fn register(&self, request: Register) -> anyhow::Result<Uuid> {
        let key = VerifyingKey::from_bytes(&request.public_key)?;
        anyhow::ensure!(!key.is_weak(), "Invalid enrollment key");
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let name: String = sqlx::query_scalar("DELETE FROM worker_enrollment_tokens WHERE digest=? AND expires_at > ? RETURNING display_name")
            .bind(Sha256::digest(request.token).to_vec()).bind(Utc::now().timestamp_millis())
            .fetch_one(&mut *tx).await?;
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO execution_hosts(id,display_name,public_key,registered_at) VALUES(?,?,?,?)",
        )
        .bind(id)
        .bind(name)
        .bind(request.public_key.to_vec())
        .bind(Utc::now())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    async fn active_key(&self, id: Uuid) -> anyhow::Result<Option<VerifyingKey>> {
        let bytes = sqlx::query_scalar::<_, Vec<u8>>(
            "SELECT public_key FROM execution_hosts WHERE id=? AND revoked_at IS NULL",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        bytes
            .map(|v| Ok(VerifyingKey::try_from(v.as_slice())?))
            .transpose()
    }

    async fn revoke(&self, id: Uuid) -> anyhow::Result<bool> {
        if self.active_key(id).await?.is_none() {
            return Ok(false);
        }
        let slot = self.slot(id);
        // Complete the DB write + invalidation even if the browser leaves.
        let pool = self.pool.clone();
        tokio::spawn(async move {
            let mut state = slot.lock().await;
            let changed = sqlx::query(
                "UPDATE execution_hosts SET revoked_at=? WHERE id=? AND revoked_at IS NULL",
            )
            .bind(Utc::now())
            .bind(id)
            .execute(&pool)
            .await?
            .rows_affected()
                == 1;
            state.live = None;
            if changed {
                tracing::info!(host_id=%id, "Worker registration revoked");
            }
            Ok(changed)
        })
        .await?
    }

    #[cfg(test)]
    async fn admit(
        &self,
        headers: &HeaderMap,
        assigned_worker: Uuid,
        permitted: impl FnOnce() -> bool,
    ) -> bool {
        let Some(slot) = self.existing(assigned_worker) else {
            return false;
        };
        slot.lock()
            .await
            .live()
            .is_some_and(|c| c.authorizes(headers))
            && permitted()
    }

    pub(crate) async fn query_worker(&self, id: Uuid, query: Query) -> Option<Value> {
        let slot = self.existing(id)?;
        let request = Uuid::new_v4();
        let (tx, rx) = oneshot::channel();
        let connection = {
            let mut state = slot.lock().await;
            let c = state.live()?;
            c.waiting.retain(|_, tx| !tx.is_closed());
            if c.waiting.len() >= 16 {
                return None;
            }
            c.outgoing
                .try_send(MainFrame::Query { id: request, query })
                .ok()?;
            c.waiting.insert(request, tx);
            c.id
        };
        let result = timeout(Duration::from_secs(60), rx).await;
        let mut state = slot.lock().await;
        let c = state.live().filter(|c| c.id == connection)?;
        c.waiting.remove(&request);
        result.ok()?.ok()
    }
}

impl Connection {
    fn authorizes(&self, headers: &HeaderMap) -> bool {
        let mut values = headers.get_all(header::AUTHORIZATION).iter();
        let Some(token) = values
            .next()
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
        else {
            return false;
        };
        if values.next().is_some() {
            return false;
        }
        let matches = |v: &str| bool::from(v.as_bytes().ct_eq(token.as_bytes()));
        matches(&self.current) || self.previous.as_deref().is_some_and(matches)
    }
}
