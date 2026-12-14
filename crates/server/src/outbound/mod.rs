pub mod admin;
mod http_client;
pub(crate) mod mcp;
mod schema;
pub(crate) mod worker;
use db::domain_events::Event;
pub(crate) use schema::payload_schema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Target {
    pub id: Uuid,
    pub generation: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Job {
    pub target: Target,
    pub delivery_id: Uuid,
    pub event: Event,
}

pub(crate) struct Post {
    pub url: String,
    pub headers: http::HeaderMap,
    pub body: Vec<u8>,
}

#[cfg(test)]
pub(crate) fn observe(
    pool: &sqlx::SqlitePool,
) -> (
    std::sync::Arc<db::domain_events::Registration>,
    tokio::sync::mpsc::UnboundedReceiver<Event>,
) {
    let (send, recv) = tokio::sync::mpsc::unbounded_channel();
    let guard = db::domain_events::register(
        pool,
        std::sync::Arc::new(move |batch| {
            for event in batch {
                send.send(event).unwrap();
            }
            Box::pin(async {})
        }),
    );
    (guard, recv)
}
