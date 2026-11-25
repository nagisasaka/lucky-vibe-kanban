use db::{
    models::{
        execution_process::{ExecutionProcess, ExecutionProcessView},
        scratch::{Scratch, ScratchType},
        workspace::Workspace,
    },
    ui_changes::{self, UiChange},
};
use futures::StreamExt;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use utils::log_msg::LogMsg;
use uuid::Uuid;

use super::{EventService, patches::scratch_patch, types::EventError};

fn execution_processes_snapshot_map(
    processes: Vec<ExecutionProcess>,
) -> serde_json::Map<String, Value> {
    processes
        .into_iter()
        .map(|process| {
            let process_id = process.id;
            (
                process_id.to_string(),
                serde_json::to_value(ExecutionProcessView::from_process(process)).unwrap(),
            )
        })
        .collect()
}

// Only the three existing UI projections use this local stream state. Notifications
// carry no rows: each connection serially refreshes committed state and compares
// against exactly the snapshot it last sent, including deleted/cascaded identities.
enum Projection {
    ExecutionProcesses {
        session_id: Uuid,
        show_soft_deleted: bool,
    },
    Scratch {
        id: Uuid,
        scratch_type: ScratchType,
    },
    Workspaces {
        archived: Option<bool>,
        limit: Option<i64>,
    },
}

impl Projection {
    fn path(&self) -> &'static str {
        match self {
            Self::ExecutionProcesses { .. } => "/execution_processes",
            Self::Scratch { .. } => "/scratch",
            Self::Workspaces { .. } => "/workspaces",
        }
    }

    fn change(&self) -> UiChange {
        match self {
            Self::ExecutionProcesses { .. } => UiChange::ExecutionProcesses,
            Self::Scratch { .. } => UiChange::Scratch,
            Self::Workspaces { .. } => UiChange::Workspaces,
        }
    }

    async fn read(&self, pool: &SqlitePool) -> Result<Value, EventError> {
        match self {
            Self::ExecutionProcesses {
                session_id,
                show_soft_deleted,
            } => {
                let processes =
                    ExecutionProcess::find_by_session_id(pool, *session_id, *show_soft_deleted)
                        .await?;
                Ok(Value::Object(execution_processes_snapshot_map(processes)))
            }
            Self::Scratch { id, scratch_type } => {
                // A database/decoding failure is not a deletion. Close this stream
                // on failure so a later reconnect can recover without a false tombstone.
                let scratch = Scratch::find_by_id(pool, *id, scratch_type)
                    .await
                    .map_err(anyhow::Error::from)?;
                Ok(serde_json::to_value(scratch)?)
            }
            Self::Workspaces { archived, limit } => {
                let workspaces = Workspace::find_all_with_status(pool, *archived, *limit).await?;
                let map = workspaces
                    .into_iter()
                    .map(|ws| Ok((ws.id.to_string(), serde_json::to_value(ws)?)))
                    .collect::<Result<serde_json::Map<String, Value>, serde_json::Error>>()?;
                Ok(Value::Object(map))
            }
        }
    }

    fn patch(&self, previous: &Value, current: &Value) -> json_patch::Patch {
        match self {
            Self::Scratch { id, scratch_type } if current.is_null() => {
                scratch_patch::remove(*id, &scratch_type.to_string())
            }
            Self::Scratch { .. } => replace_snapshot(self.path(), current),
            _ => map_patch(self.path(), previous, current),
        }
    }
}

fn replace_snapshot(path: &str, snapshot: &Value) -> json_patch::Patch {
    serde_json::from_value(json!([{ "op": "replace", "path": path, "value": snapshot }]))
        .expect("UI snapshot patch is valid")
}

// Preserve the existing row-level add/replace/remove patch shape. Keys are UUIDs.
fn map_patch(path: &str, previous: &Value, current: &Value) -> json_patch::Patch {
    let previous = previous.as_object().expect("UI list snapshot is an object");
    let current = current.as_object().expect("UI list snapshot is an object");
    let mut operations = Vec::new();
    for key in previous.keys().filter(|key| !current.contains_key(*key)) {
        operations.push(json!({"op": "remove", "path": format!("{path}/{key}")}));
    }
    for (key, value) in current {
        if previous.get(key) == Some(value) {
            continue;
        }
        operations.push(json!({
            "op": if previous.contains_key(key) { "replace" } else { "add" },
            "path": format!("{path}/{key}"),
            "value": value,
        }));
    }
    serde_json::from_value(Value::Array(operations)).expect("UI row patch is valid")
}

async fn projection_stream(
    pool: SqlitePool,
    projection: Projection,
) -> Result<futures::stream::BoxStream<'static, Result<LogMsg, std::io::Error>>, EventError> {
    // Subscribe first. Do not mark seen after reading: a commit during the
    // snapshot must leave another refresh pending, including the initial read.
    let changes = ui_changes::subscribe(&pool, projection.change());
    let previous = projection.read(&pool).await?;
    let initial = LogMsg::JsonPatch(replace_snapshot(projection.path(), &previous));
    let updates = futures::stream::unfold(
        Some((pool, projection, changes, previous)),
        |state| async move {
            let (pool, projection, mut changes, mut previous) = state?;
            loop {
                // changed() marks only the notification that precedes this read
                // as seen. Bursts coalesce; slow clients cannot lose a refresh.
                let changed = tokio::select! {
                    _ = pool.close_event() => return None,
                    changed = changes.changed() => changed,
                };
                if changed.is_err() {
                    return None;
                }
                let current = match projection.read(&pool).await {
                    Ok(current) => current,
                    Err(error) => {
                        return Some((Err(std::io::Error::other(error.to_string())), None));
                    }
                };
                if current == previous {
                    continue;
                }
                let patch = projection.patch(&previous, &current);
                previous = current;
                return Some((
                    Ok(LogMsg::JsonPatch(patch)),
                    Some((pool, projection, changes, previous)),
                ));
            }
        },
    );
    Ok(futures::stream::iter([Ok(initial), Ok(LogMsg::Ready)])
        .chain(updates)
        .boxed())
}

impl EventService {
    pub async fn stream_execution_processes_for_session_raw(
        &self,
        session_id: Uuid,
        show_soft_deleted: bool,
    ) -> Result<futures::stream::BoxStream<'static, Result<LogMsg, std::io::Error>>, EventError>
    {
        projection_stream(
            self.db.pool.clone(),
            Projection::ExecutionProcesses {
                session_id,
                show_soft_deleted,
            },
        )
        .await
    }

    pub async fn stream_scratch_raw(
        &self,
        scratch_id: Uuid,
        scratch_type: &ScratchType,
    ) -> Result<futures::stream::BoxStream<'static, Result<LogMsg, std::io::Error>>, EventError>
    {
        projection_stream(
            self.db.pool.clone(),
            Projection::Scratch {
                id: scratch_id,
                scratch_type: *scratch_type,
            },
        )
        .await
    }

    pub async fn stream_workspaces_raw(
        &self,
        archived: Option<bool>,
        limit: Option<i64>,
    ) -> Result<futures::stream::BoxStream<'static, Result<LogMsg, std::io::Error>>, EventError>
    {
        projection_stream(
            self.db.pool.clone(),
            Projection::Workspaces { archived, limit },
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use db::models::execution_process::{
        ExecutionProcess, ExecutionProcessRunReason, ExecutionProcessStatus, ExecutorActionField,
    };
    use executors::actions::{
        ExecutorAction, ExecutorActionType,
        script::{ScriptContext, ScriptRequest, ScriptRequestLanguage},
    };
    use json_patch::PatchOperation;
    use uuid::Uuid;

    use super::{super::patches::execution_process_patch, execution_processes_snapshot_map};

    fn script_process(status: ExecutionProcessStatus) -> ExecutionProcess {
        let now = Utc::now();

        ExecutionProcess {
            id: Uuid::new_v4(),
            session_id: Uuid::new_v4(),
            run_reason: ExecutionProcessRunReason::SetupScript,
            executor_action: sqlx::types::Json(ExecutorActionField::ExecutorAction(
                ExecutorAction::new(
                    ExecutorActionType::ScriptRequest(ScriptRequest {
                        script: "echo test".to_string(),
                        language: ScriptRequestLanguage::Bash,
                        context: ScriptContext::SetupScript,
                        working_dir: None,
                    }),
                    None,
                ),
            )),
            status,
            exit_code: None,
            dropped: false,
            started_at: now,
            completed_at: None,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn execution_process_snapshot_matches_live_patch_projection() {
        let process = script_process(ExecutionProcessStatus::Running);
        let process_id = process.id.to_string();

        let snapshot = execution_processes_snapshot_map(vec![process.clone()]);
        let snapshot_value = snapshot
            .get(&process_id)
            .expect("snapshot should include execution process");
        let patch = execution_process_patch::add(&process);

        let PatchOperation::Add(op) = &patch.0[0] else {
            panic!("expected add operation");
        };

        assert_eq!(snapshot_value, &op.value);
        assert!(snapshot_value.get("agent_runtime_lifecycle").is_none());
        assert!(snapshot_value.get("agent_runtime_error").is_none());
    }

    #[test]
    fn list_patch_removes_only_previous_members_and_reconciles_filter_window() {
        let previous = serde_json::json!({"old": {"name": "old"}, "kept": {"name": "before"}});
        let current = serde_json::json!({"new": {"name": "new"}, "kept": {"name": "after"}});
        let patch = super::map_patch("/workspaces", &previous, &current);
        let mut document = serde_json::json!({"workspaces": previous, "other": true});
        json_patch::patch(&mut document, &patch).unwrap();
        assert_eq!(
            document,
            serde_json::json!({"workspaces": current, "other": true})
        );
        assert_eq!(patch.0.len(), 3);
    }

    #[tokio::test]
    async fn scratch_stream_coalesces_commits_preserves_tombstone_and_reconnects() {
        use db::{
            models::scratch::ScratchType,
            ui_changes::{UiChange, notify},
        };
        use futures::StreamExt;
        use utils::log_msg::LogMsg;

        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE scratch(id BLOB, scratch_type TEXT, payload TEXT, created_at TEXT NOT NULL DEFAULT '2026-11-25T00:00:00Z', updated_at TEXT NOT NULL DEFAULT '2026-11-25T00:00:00Z', PRIMARY KEY(id,scratch_type))")
            .execute(&pool).await.unwrap();
        let id = Uuid::new_v4();
        let projection = || super::Projection::Scratch {
            id,
            scratch_type: ScratchType::WorkspaceNotes,
        };
        let mut stream = super::projection_stream(pool.clone(), projection())
            .await
            .unwrap();
        let initial = stream.next().await.unwrap().unwrap();
        let LogMsg::JsonPatch(initial) = initial else {
            panic!("expected snapshot")
        };
        assert_eq!(
            serde_json::to_value(initial).unwrap()[0]["value"],
            serde_json::Value::Null
        );
        assert!(matches!(
            stream.next().await.unwrap().unwrap(),
            LogMsg::Ready
        ));

        let payload = serde_json::json!({"type":"WORKSPACE_NOTES", "data":{"content":"latest"}});
        sqlx::query("INSERT INTO scratch(id,scratch_type,payload) VALUES(?,'WORKSPACE_NOTES',?)")
            .bind(id)
            .bind(payload.to_string())
            .execute(&pool)
            .await
            .unwrap();
        for _ in 0..2000 {
            notify(&pool, UiChange::Scratch);
        }
        let next = tokio::time::timeout(std::time::Duration::from_secs(1), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let LogMsg::JsonPatch(next) = next else {
            panic!("expected update")
        };
        assert_eq!(
            serde_json::to_value(next).unwrap()[0]["value"]["payload"],
            payload
        );

        let mut tx = pool.begin().await.unwrap();
        sqlx::query("DELETE FROM scratch")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.rollback().await.unwrap();
        // Even a redundant invalidation must not turn a rollback into a deletion.
        notify(&pool, UiChange::Scratch);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), stream.next())
                .await
                .is_err()
        );
        sqlx::query("DELETE FROM scratch")
            .execute(&pool)
            .await
            .unwrap();
        notify(&pool, UiChange::Scratch);
        let next = tokio::time::timeout(std::time::Duration::from_secs(1), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let LogMsg::JsonPatch(next) = next else {
            panic!("expected deletion")
        };
        assert_eq!(
            serde_json::to_value(next).unwrap(),
            serde_json::json!([{
                "op":"replace", "path":"/scratch", "value":{"id":id,"payload":{"type":"WORKSPACE_NOTES"},"deleted":true}
            }])
        );
        let mut reconnected = super::projection_stream(pool.clone(), projection())
            .await
            .unwrap();
        let LogMsg::JsonPatch(next) = reconnected.next().await.unwrap().unwrap() else {
            panic!("expected snapshot")
        };
        assert!(serde_json::to_value(next).unwrap()[0]["value"].is_null());
        reconnected.next().await.unwrap().unwrap(); // Ready
        pool.close().await;
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), stream.next())
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), reconnected.next())
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn scratch_read_failure_ends_stream_without_false_deletion() {
        use db::{
            models::scratch::ScratchType,
            ui_changes::{UiChange, notify},
        };
        use futures::StreamExt;
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE scratch(id BLOB, scratch_type TEXT, payload TEXT, created_at TEXT, updated_at TEXT)")
            .execute(&pool).await.unwrap();
        let mut stream = super::projection_stream(
            pool.clone(),
            super::Projection::Scratch {
                id: Uuid::new_v4(),
                scratch_type: ScratchType::WorkspaceNotes,
            },
        )
        .await
        .unwrap();
        stream.next().await.unwrap().unwrap();
        stream.next().await.unwrap().unwrap();
        sqlx::query("DROP TABLE scratch")
            .execute(&pool)
            .await
            .unwrap();
        notify(&pool, UiChange::Scratch);
        assert!(stream.next().await.unwrap().is_err());
        assert!(stream.next().await.is_none());
        drop(stream);
        pool.close().await;
    }

    /// Fix two boundaries without a production test hook: the first read waits
    /// for the only pool connection, and a second commit occurs after that read
    /// finishes but before its initial snapshot/Ready messages are consumed.
    /// This does not claim to pause SQLite in the middle of a SELECT statement.
    #[tokio::test]
    async fn initial_snapshot_connection_wait_and_pre_ready_commits_are_not_lost() {
        use db::{
            models::scratch::ScratchType,
            ui_changes::{self, UiChange},
        };
        use futures::StreamExt;
        use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
        use utils::log_msg::LogMsg;

        for mode in [SqliteJournalMode::Delete, SqliteJournalMode::Wal] {
            let directory = tempfile::Builder::new()
                .prefix("lvk-497-snapshot-boundary-")
                .tempdir()
                .unwrap();
            let path = directory
                .path()
                .canonicalize()
                .unwrap()
                .join("disposable.sqlite");
            assert!(!path.exists());
            eprintln!(
                "LOCAL-497 disposable snapshot-boundary DB: {} ({mode:?})",
                path.display()
            );
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(
                    SqliteConnectOptions::new()
                        .filename(&path)
                        .create_if_missing(true)
                        .journal_mode(mode),
                )
                .await
                .unwrap();
            sqlx::raw_sql(include_str!(
                "../../../../db/migrations/20251120000001_refactor_to_scratch.sql"
            ))
            .execute(&pool)
            .await
            .unwrap();
            let id = Uuid::new_v4();
            let payload = |content: &str| {
                serde_json::json!({"type":"WORKSPACE_NOTES","data":{"content":content}}).to_string()
            };
            let mut held = pool.begin().await.unwrap();
            let opening = super::projection_stream(
                pool.clone(),
                super::Projection::Scratch {
                    id,
                    scratch_type: ScratchType::WorkspaceNotes,
                },
            );
            futures::pin_mut!(opening);
            // subscribe is synchronous and comes before the first await. The
            // initial read must now wait: this transaction owns the sole connection.
            assert!(futures::poll!(opening.as_mut()).is_pending());
            sqlx::query(
                "INSERT INTO scratch(id,scratch_type,payload) VALUES(?,'WORKSPACE_NOTES',?)",
            )
            .bind(id)
            .bind(payload("first committed"))
            .execute(&mut *held)
            .await
            .unwrap();
            ui_changes::commit(held, &pool, UiChange::Scratch)
                .await
                .unwrap();
            let mut stream = opening.await.unwrap();

            // The snapshot has completed but has not been sent. Fix the
            // snapshot-to-first-delivery boundary and require a later refresh.
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("UPDATE scratch SET payload=? WHERE id=?")
                .bind(payload("second committed"))
                .bind(id)
                .execute(&mut *tx)
                .await
                .unwrap();
            ui_changes::commit(tx, &pool, UiChange::Scratch)
                .await
                .unwrap();
            let LogMsg::JsonPatch(initial) = stream.next().await.unwrap().unwrap() else {
                panic!("expected initial snapshot")
            };
            assert_eq!(
                serde_json::to_value(initial).unwrap()[0]["value"]["payload"]["data"]["content"],
                "first committed"
            );
            assert!(matches!(
                stream.next().await.unwrap().unwrap(),
                LogMsg::Ready
            ));
            let next = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let LogMsg::JsonPatch(update) = next else {
                panic!("expected pending committed update")
            };
            assert_eq!(
                serde_json::to_value(update).unwrap()[0]["value"]["payload"]["data"]["content"],
                "second committed"
            );
            drop(stream);
            pool.close().await;
            drop(directory);
        }
    }
}
