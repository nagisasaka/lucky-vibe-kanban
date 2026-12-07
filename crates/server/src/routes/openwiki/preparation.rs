//! Track the lifetimes of host preparation and the existing Sync subscription.
use std::{
    collections::HashSet,
    sync::{LazyLock, Mutex},
};

use db::models::workspace::Workspace;
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::error::ApiError;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Operation {
    Preparation(Uuid),
    SyncSubscription(Uuid),
}

static ACTIVE: LazyLock<Mutex<HashSet<Operation>>> = LazyLock::new(Mutex::default);

pub(crate) struct Guard(Operation);

impl Drop for Guard {
    fn drop(&mut self) {
        ACTIVE.lock().unwrap().remove(&self.0);
    }
}

pub(crate) fn is_active(id: Uuid) -> bool {
    ACTIVE.lock().unwrap().contains(&Operation::Preparation(id))
}

pub(super) fn is_sync_subscribed(run_id: Uuid) -> bool {
    ACTIVE
        .lock()
        .unwrap()
        .contains(&Operation::SyncSubscription(run_id))
}

pub(super) fn subscribe_sync(run_id: Uuid) -> Option<Guard> {
    let operation = Operation::SyncSubscription(run_id);
    ACTIVE
        .lock()
        .unwrap()
        .insert(operation)
        .then(|| Guard(operation))
}

pub(crate) async fn begin(pool: &SqlitePool, id: Uuid) -> Result<Guard, ApiError> {
    // Admission and archive share this barrier. If archive won before we could
    // reserve, do not regenerate or start using its deleted worktree.
    let _lifecycle = services::services::workspace_lifecycle::lock(id).await;
    let workspace = Workspace::find_by_id(pool, id)
        .await?
        .ok_or_else(|| ApiError::BadRequest("Workspace missing".into()))?;
    let operation = Operation::Preparation(id);
    if workspace.archived || !ACTIVE.lock().unwrap().insert(operation) {
        return Err(ApiError::Conflict(
            "Workspace cannot start maintenance preparation".into(),
        ));
    }
    Ok(Guard(operation))
}
