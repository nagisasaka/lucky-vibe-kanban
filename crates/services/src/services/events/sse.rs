//! Connection-owned snapshots for the global SSE endpoint. The HTTP boundary
//! sends a reset before these initial row patches and Ready. There is no history
//! replay or background publisher: slow clients coalesce commit wakeups and each
//! reconnect reads authoritative state, including scratches deleted while away.
use std::collections::BTreeMap;

use db::{
    models::{
        execution_process::{ExecutionProcess, ExecutionProcessView},
        scratch::{Scratch, ScratchPayload},
        workspace::Workspace,
    },
    ui_changes::{self, UiChange},
};
use futures::StreamExt;
use serde_json::{Value, json};
use sqlx::{Row, SqlitePool};
use tokio::sync::watch;
use utils::log_msg::LogMsg;
use uuid::Uuid;

use super::{EventError, scratch_patch};

struct Projection {
    kind: UiChange,
    rx: watch::Receiver<()>,
    rows: BTreeMap<String, Value>,
}
impl Projection {
    fn new(pool: &SqlitePool, kind: UiChange) -> Self {
        Self {
            kind,
            rx: ui_changes::subscribe(pool, kind),
            rows: BTreeMap::new(),
        }
    }
    async fn refresh(&mut self, pool: &SqlitePool) -> Result<Vec<LogMsg>, EventError> {
        // Mark seen before the read: commits during the read remain pending.
        self.rx.borrow_and_update();
        let rows: BTreeMap<String, Value> = match self.kind {
            UiChange::Workspaces => Workspace::find_all_with_status(pool, None, None)
                .await?
                .into_iter()
                .map(|w| Ok((w.id.to_string(), serde_json::to_value(w)?)))
                .collect::<Result<_, serde_json::Error>>()?,
            UiChange::ExecutionProcesses => {
                sqlx::query_as::<_, ExecutionProcess>("SELECT * FROM execution_processes")
                    .fetch_all(pool)
                    .await?
                    .into_iter()
                    .map(|p| {
                        Ok((
                            p.id.to_string(),
                            serde_json::to_value(ExecutionProcessView::from_process(p))?,
                        ))
                    })
                    .collect::<Result<_, serde_json::Error>>()?
            }
            UiChange::Scratch => {
                // find_all intentionally skips malformed payloads. Here that would
                // fabricate deletions; decode strictly before publishing anything.
                let mut rows = BTreeMap::new();
                for row in
                    sqlx::query("SELECT id,scratch_type,payload,created_at,updated_at FROM scratch")
                        .fetch_all(pool)
                        .await?
                {
                    let id: Uuid = row.try_get("id")?;
                    let kind: String = row.try_get("scratch_type")?;
                    let payload: ScratchPayload =
                        serde_json::from_str(row.try_get::<&str, _>("payload")?)?;
                    if payload.scratch_type().to_string() != kind {
                        return Err(
                            anyhow::anyhow!("scratch payload type mismatch for {id}").into()
                        );
                    }
                    let scratch = Scratch {
                        id,
                        payload,
                        created_at: row.try_get("created_at")?,
                        updated_at: row.try_get("updated_at")?,
                    };
                    rows.insert(format!("{id}/{kind}"), serde_json::to_value(scratch)?);
                }
                rows
            }
            UiChange::All | UiChange::IssueSearch | UiChange::WorkspaceSessions(_) => {
                unreachable!("SSE subscribes to individual UI projections")
            }
        };
        let mut messages = Vec::new();
        if matches!(self.kind, UiChange::Scratch) {
            for (key, value) in &rows {
                if self.rows.get(key) != Some(value) {
                    let scratch: Scratch = serde_json::from_value(value.clone())?;
                    messages.push(LogMsg::JsonPatch(if self.rows.contains_key(key) {
                        scratch_patch::replace(&scratch)
                    } else {
                        scratch_patch::add(&scratch)
                    }));
                }
            }
            for key in self.rows.keys().filter(|key| !rows.contains_key(*key)) {
                let (id, kind) = key.split_once('/').expect("scratch identity");
                messages.push(LogMsg::JsonPatch(scratch_patch::remove(
                    Uuid::parse_str(id).expect("stored UUID"),
                    kind,
                )));
            }
        } else {
            let path = if matches!(self.kind, UiChange::Workspaces) {
                "workspaces"
            } else {
                "execution_processes"
            };
            // Keep the legacy row-level paths and operation shape: SSE
            // consumers need not understand nested field diffs.
            let mut operations = Vec::new();
            for (key, value) in &rows {
                if self.rows.get(key) != Some(value) {
                    operations.push(json!({
                        "op": if self.rows.contains_key(key) { "replace" } else { "add" },
                        "path": format!("/{path}/{key}"), "value": value
                    }));
                }
            }
            for key in self.rows.keys().filter(|key| !rows.contains_key(*key)) {
                operations.push(json!({"op": "remove", "path": format!("/{path}/{key}")}));
            }
            if !operations.is_empty() {
                messages.push(LogMsg::JsonPatch(serde_json::from_value(Value::Array(
                    operations,
                ))?));
            }
        }
        self.rows = rows;
        Ok(messages)
    }
}

pub(super) async fn stream(
    pool: SqlitePool,
) -> Result<futures::stream::BoxStream<'static, Result<LogMsg, std::io::Error>>, EventError> {
    let mut workspaces = Projection::new(&pool, UiChange::Workspaces);
    let mut processes = Projection::new(&pool, UiChange::ExecutionProcesses);
    let mut scratch = Projection::new(&pool, UiChange::Scratch);
    // Subscribe to every projection before reading any snapshot. Each projection
    // retains exactly its emitted baseline, so a deletion racing the snapshot
    // produces at most one remove, and never a remove for an unseen row.
    let mut initial = workspaces.refresh(&pool).await?;
    initial.extend(processes.refresh(&pool).await?);
    initial.extend(scratch.refresh(&pool).await?);
    initial.push(LogMsg::Ready);
    let updates = futures::stream::unfold(
        Some((pool, workspaces, processes, scratch)),
        |state| async move {
            let (pool, mut workspaces, mut processes, mut scratch) = state?;
            loop {
                let result = tokio::select! {
                    _ = pool.close_event() => return None,
                    changed = workspaces.rx.changed() => {
                        if changed.is_err() { return None; }
                        workspaces.refresh(&pool).await
                    }
                    changed = processes.rx.changed() => {
                        if changed.is_err() { return None; }
                        processes.refresh(&pool).await
                    }
                    changed = scratch.rx.changed() => {
                        if changed.is_err() { return None; }
                        scratch.refresh(&pool).await
                    }
                };
                match result {
                    Ok(messages) if messages.is_empty() => continue,
                    Ok(messages) => {
                        return Some((
                            futures::stream::iter(messages.into_iter().map(Ok)).boxed(),
                            Some((pool, workspaces, processes, scratch)),
                        ));
                    }
                    Err(error) => {
                        return Some((
                            futures::stream::iter([Err(std::io::Error::other(error.to_string()))])
                                .boxed(),
                            None,
                        ));
                    }
                }
            }
        },
    )
    .flatten();
    Ok(futures::stream::iter(initial.into_iter().map(Ok))
        .chain(updates)
        .boxed())
}
