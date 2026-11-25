use db::DBService;

#[path = "events/patches.rs"]
pub mod patches;
#[path = "events/sse.rs"]
mod sse;
#[path = "events/streams.rs"]
mod streams;
#[path = "events/types.rs"]
pub mod types;

pub use patches::{execution_process_patch, scratch_patch, workspace_patch};
pub use types::EventError;

#[derive(Clone)]
pub struct EventService {
    db: DBService,
}

impl EventService {
    // Construction is independent of database size and starts no background work.
    pub async fn new(db: DBService) -> Result<Self, EventError> {
        Ok(Self { db })
    }

    /// Initial row patches, Ready, then committed differences for one SSE client.
    /// The HTTP adapter must prepend the reset event before exposing this stream.
    pub async fn stream_all_raw(
        &self,
    ) -> Result<
        futures::stream::BoxStream<'static, Result<utils::log_msg::LogMsg, std::io::Error>>,
        EventError,
    > {
        sse::stream(self.db.pool.clone()).await
    }
}

#[cfg(test)]
#[path = "events/commit_tests.rs"]
mod commit_tests;
