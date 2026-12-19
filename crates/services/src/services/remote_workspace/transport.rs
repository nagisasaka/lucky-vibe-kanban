//! The Main server owns live WSS connections. Like domain event publishers,
//! a transport is scoped to one database pool and lives only with its owner.
use std::{
    path::Path,
    sync::{Arc, LazyLock, Mutex, Weak},
};

use anyhow::{Result, anyhow};
pub use execution_host::Target;
use serde_json::Value;
use sqlx::{SqlitePool, sqlite::SqliteConnectOptions};
use uuid::Uuid;

#[async_trait::async_trait]
pub trait Transport: Send + Sync {
    async fn online(&self, worker: Uuid) -> bool;
    async fn call(
        &self,
        target: &Target,
        method: &str,
        input: Value,
        download: Option<&Path>,
        upload: Option<&Path>,
    ) -> Result<Value>;
}

struct Registration {
    pool: Weak<SqliteConnectOptions>,
    transport: Weak<dyn Transport>,
}

static TRANSPORTS: LazyLock<Mutex<Vec<Registration>>> = LazyLock::new(Mutex::default);

pub fn register(pool: &SqlitePool, transport: Arc<dyn Transport>) {
    let pool = Arc::downgrade(&pool.connect_options());
    let mut entries = TRANSPORTS.lock().unwrap();
    entries.retain(|entry| entry.transport.strong_count() > 0 && !entry.pool.ptr_eq(&pool));
    entries.push(Registration {
        pool,
        transport: Arc::downgrade(&transport),
    });
}

fn transport(pool: &SqlitePool) -> Option<Arc<dyn Transport>> {
    let pool = Arc::downgrade(&pool.connect_options());
    TRANSPORTS
        .lock()
        .unwrap()
        .iter()
        .find(|entry| entry.pool.ptr_eq(&pool))?
        .transport
        .upgrade()
}

pub async fn online(pool: &SqlitePool, worker: Uuid) -> bool {
    let Some(transport) = transport(pool) else {
        return false;
    };
    transport.online(worker).await
}

/// Both file paths are Main-local. Worker gets only a one-use request ID.
pub async fn call(
    pool: &SqlitePool,
    target: &Target,
    method: &str,
    input: Value,
    download: Option<&Path>,
    upload: Option<&Path>,
) -> Result<Value> {
    transport(pool)
        .ok_or_else(|| anyhow!("Worker transport unavailable"))?
        .call(target, method, input, download, upload)
        .await
}
