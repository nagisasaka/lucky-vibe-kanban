//! Real model writes against disposable, migrated file databases. No instance
//! configuration, DBService::new, asset directory, or runtime data is accessed.
use std::time::Duration;

use db::{
    DBService,
    models::{
        execution_process::{
            CreateExecutionProcess, ExecutionProcess, ExecutionProcessRunReason,
            ExecutionProcessStatus,
        },
        scratch::{CreateScratch, Scratch, ScratchPayload, ScratchType, UpdateScratch},
        session::{CreateSession, Session},
        workspace::{CreateWorkspace, Workspace},
    },
    ui_changes::{self, UiChange},
};
use executors::actions::{
    ExecutorAction, ExecutorActionType,
    script::{ScriptContext, ScriptRequest, ScriptRequestLanguage},
};
use futures::{StreamExt, stream::BoxStream};
use serde_json::{Value, json};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};
use utils::log_msg::LogMsg;
use uuid::Uuid;

use super::EventService;

type UiStream = BoxStream<'static, Result<LogMsg, std::io::Error>>;

async fn fixture(mode: SqliteJournalMode) -> (tempfile::TempDir, SqlitePool, EventService) {
    let directory = tempfile::Builder::new()
        .prefix("lvk-497-commit-tests-")
        .tempdir()
        .unwrap();
    let root = directory.path().canonicalize().unwrap();
    let database = root.join("disposable.sqlite");
    assert!(root.is_absolute());
    assert!(!database.exists());
    eprintln!(
        "LOCAL-497 disposable isolated DB: {} ({mode:?})",
        database.display()
    );
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&database)
                .create_if_missing(true)
                .journal_mode(mode)
                .synchronous(SqliteSynchronous::Full)
                .busy_timeout(Duration::from_secs(5))
                .foreign_keys(true),
        )
        .await
        .unwrap();
    sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
    let journal: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        journal,
        match mode {
            SqliteJournalMode::Wal => "wal",
            SqliteJournalMode::Delete => "delete",
            _ => unreachable!(),
        }
    );
    let service = EventService::new(DBService { pool: pool.clone() })
        .await
        .unwrap();
    (directory, pool, service)
}

async fn next_patch(stream: &mut UiStream) -> Value {
    let message = tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("committed model change must reach UI")
        .expect("stream must remain open")
        .unwrap();
    let LogMsg::JsonPatch(patch) = message else {
        panic!("expected JSON patch")
    };
    serde_json::to_value(patch).unwrap()
}

async fn initial(stream: &mut UiStream, path: &str) -> Value {
    let patch = next_patch(stream).await;
    assert_eq!(patch[0]["op"], "replace");
    assert_eq!(patch[0]["path"], path);
    assert!(matches!(
        stream.next().await.unwrap().unwrap(),
        LogMsg::Ready
    ));
    patch[0]["value"].clone()
}

fn note(content: &str) -> ScratchPayload {
    serde_json::from_value(json!({"type":"WORKSPACE_NOTES","data":{"content":content}})).unwrap()
}

#[tokio::test]
async fn committed_scratch_models_and_rollback_are_consistent_in_delete_and_wal() {
    for mode in [SqliteJournalMode::Delete, SqliteJournalMode::Wal] {
        let (directory, pool, service) = fixture(mode).await;
        let id = Uuid::new_v4();
        let mut stream = service
            .stream_scratch_raw(id, &ScratchType::WorkspaceNotes)
            .await
            .unwrap();
        assert!(initial(&mut stream, "/scratch").await.is_null());
        Scratch::create(
            &pool,
            id,
            &CreateScratch {
                payload: note("created"),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            next_patch(&mut stream).await[0]["value"]["payload"]["data"]["content"],
            "created"
        );
        Scratch::update(
            &pool,
            id,
            &ScratchType::WorkspaceNotes,
            &UpdateScratch {
                payload: note("committed"),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            next_patch(&mut stream).await[0]["value"]["payload"]["data"]["content"],
            "committed"
        );

        let changes = ui_changes::subscribe(&pool, UiChange::Scratch);
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        sqlx::query("UPDATE scratch SET payload=? WHERE id=?")
            .bind(serde_json::to_string(&note("uncommitted")).unwrap())
            .bind(id)
            .execute(&mut *tx)
            .await
            .unwrap();
        // The transaction owns a connection; this model read uses another pool connection.
        let observed = Scratch::find_by_id(&pool, id, &ScratchType::WorkspaceNotes)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::to_value(observed.payload).unwrap()["data"]["content"],
            "committed"
        );
        assert!(!changes.has_changed().unwrap());
        tx.rollback().await.unwrap();
        assert!(!changes.has_changed().unwrap());
        assert!(
            tokio::time::timeout(Duration::from_millis(30), stream.next())
                .await
                .is_err()
        );

        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        for content in ["intermediate", "committed"] {
            sqlx::query("UPDATE scratch SET payload=? WHERE id=?")
                .bind(serde_json::to_string(&note(content)).unwrap())
                .bind(id)
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        // The final content equals the last delivered snapshot, so there must
        // be no transient intermediate patch after this atomic batch.
        ui_changes::commit(tx, &pool, UiChange::Scratch)
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(30), stream.next())
                .await
                .is_err()
        );

        assert_eq!(
            Scratch::delete_if_unchanged(&pool, id, &ScratchType::WorkspaceNotes, &note("stale"))
                .await
                .unwrap(),
            0
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(30), stream.next())
                .await
                .is_err()
        );
        Scratch::delete(&pool, id, &ScratchType::WorkspaceNotes)
            .await
            .unwrap();
        assert_eq!(
            next_patch(&mut stream).await,
            json!([{"op":"replace","path":"/scratch","value":{"id":id,"payload":{"type":"WORKSPACE_NOTES"},"deleted":true}}])
        );
        drop(stream);
        drop(service);
        pool.close().await;
        drop(directory);
    }
}

fn process_data(session_id: Uuid) -> CreateExecutionProcess {
    CreateExecutionProcess {
        session_id,
        run_reason: ExecutionProcessRunReason::SetupScript,
        executor_action: ExecutorAction::new(
            ExecutorActionType::ScriptRequest(ScriptRequest {
                script: "echo isolated fixture".into(),
                language: ScriptRequestLanguage::Bash,
                context: ScriptContext::SetupScript,
                working_dir: None,
            }),
            None,
        ),
    }
}

#[tokio::test]
async fn workspace_process_models_filters_and_cascade_converge_in_delete_and_wal() {
    for mode in [SqliteJournalMode::Delete, SqliteJournalMode::Wal] {
        let (directory, pool, service) = fixture(mode).await;
        let mut workspaces = service
            .stream_workspaces_raw(Some(false), Some(1))
            .await
            .unwrap();
        assert_eq!(initial(&mut workspaces, "/workspaces").await, json!({}));
        let id = Uuid::new_v4();
        Workspace::create(
            &pool,
            &CreateWorkspace {
                branch: "fixture".into(),
                name: Some("fixture".into()),
            },
            id,
        )
        .await
        .unwrap();
        let added = next_patch(&mut workspaces).await;
        assert_eq!(added[0]["value"]["id"], id.to_string());
        let session_id = Uuid::new_v4();
        let mut session_changes = ui_changes::subscribe(&pool, UiChange::WorkspaceSessions(id));
        let unrelated_sessions =
            ui_changes::subscribe(&pool, UiChange::WorkspaceSessions(Uuid::new_v4()));
        let session = Session::create(
            &pool,
            &CreateSession {
                executor: None,
                name: None,
            },
            session_id,
            id,
        )
        .await
        .unwrap();
        assert!(session_changes.has_changed().unwrap());
        session_changes.borrow_and_update();
        assert_eq!(
            Session::find_by_id(&pool, session_id)
                .await
                .unwrap()
                .unwrap()
                .id,
            session_id
        );

        Session::update(&pool, &session, Some("Renamed fixture"))
            .await
            .unwrap();
        assert!(session_changes.has_changed().unwrap());
        session_changes.borrow_and_update();
        assert_eq!(
            Session::find_by_id(&pool, session_id)
                .await
                .unwrap()
                .unwrap()
                .name
                .as_deref(),
            Some("Renamed fixture")
        );

        Session::update_executor(&pool, &session, "CODEX")
            .await
            .unwrap();
        assert!(session_changes.has_changed().unwrap());
        session_changes.borrow_and_update();
        assert_eq!(
            Session::find_by_id(&pool, session_id)
                .await
                .unwrap()
                .unwrap()
                .executor
                .as_deref(),
            Some("CODEX")
        );
        let mut processes = service
            .stream_execution_processes_for_session_raw(session_id, false)
            .await
            .unwrap();
        let mut unrelated = service
            .stream_execution_processes_for_session_raw(Uuid::new_v4(), false)
            .await
            .unwrap();
        assert_eq!(
            initial(&mut processes, "/execution_processes").await,
            json!({})
        );
        initial(&mut unrelated, "/execution_processes").await;
        let process_id = Uuid::new_v4();
        ExecutionProcess::create(&pool, &process_data(session_id), process_id, &[])
            .await
            .unwrap();
        assert!(session_changes.has_changed().unwrap());
        session_changes.borrow_and_update();
        assert_eq!(
            next_patch(&mut processes).await[0]["value"]["status"],
            "running"
        );
        assert_eq!(
            next_patch(&mut workspaces).await[0]["value"]["is_running"],
            true
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(30), unrelated.next())
                .await
                .is_err()
        );
        ExecutionProcess::update_completion(
            &pool,
            process_id,
            ExecutionProcessStatus::Completed,
            Some(0),
        )
        .await
        .unwrap();
        assert!(!session_changes.has_changed().unwrap());
        assert_eq!(
            next_patch(&mut processes).await[0]["value"]["status"],
            "completed"
        );
        assert_eq!(
            next_patch(&mut workspaces).await[0]["value"]["is_running"],
            false
        );

        let changes = ui_changes::subscribe(&pool, UiChange::All);
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        sqlx::query("DELETE FROM workspaces WHERE id=?")
            .bind(id)
            .execute(&mut *tx)
            .await
            .unwrap();
        assert!(!changes.has_changed().unwrap());
        tx.rollback().await.unwrap();
        assert!(!changes.has_changed().unwrap());
        assert!(
            ExecutionProcess::find_by_id(&pool, process_id)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(30), processes.next())
                .await
                .is_err()
        );

        let mut including_dropped = service
            .stream_execution_processes_for_session_raw(session_id, true)
            .await
            .unwrap();
        initial(&mut including_dropped, "/execution_processes").await;
        ExecutionProcess::drop_at_and_after(&pool, session_id, process_id)
            .await
            .unwrap();
        assert!(session_changes.has_changed().unwrap());
        session_changes.borrow_and_update();
        assert_eq!(next_patch(&mut processes).await[0]["op"], "remove");
        assert_eq!(
            next_patch(&mut including_dropped).await[0]["value"]["dropped"],
            true
        );

        Workspace::set_archived(&pool, id, true).await.unwrap();
        assert_eq!(next_patch(&mut workspaces).await[0]["op"], "remove");
        Workspace::set_archived(&pool, id, false).await.unwrap();
        assert_eq!(next_patch(&mut workspaces).await[0]["op"], "add");
        Workspace::delete(&pool, id).await.unwrap();
        assert!(session_changes.has_changed().unwrap());
        assert!(!unrelated_sessions.has_changed().unwrap());
        let removed = next_patch(&mut including_dropped).await;
        assert_eq!(removed[0]["op"], "remove");
        assert_eq!(
            removed[0]["path"],
            format!("/execution_processes/{process_id}")
        );
        assert_eq!(
            next_patch(&mut workspaces).await[0]["path"],
            format!("/workspaces/{id}")
        );
        assert!(
            ExecutionProcess::find_by_id(&pool, process_id)
                .await
                .unwrap()
                .is_none()
        );
        drop((workspaces, processes, unrelated, including_dropped));
        drop(service);
        pool.close().await;
        drop(directory);
    }
}

#[derive(Default)]
struct Sample {
    latency_ms: Vec<f64>,
    succeeded: usize,
    busy: usize,
}

impl Sample {
    fn record<T>(
        &mut self,
        started: std::time::Instant,
        result: Result<T, impl std::fmt::Display>,
    ) -> Option<T> {
        self.latency_ms
            .push(started.elapsed().as_secs_f64() * 1000.0);
        match result {
            Ok(value) => {
                self.succeeded += 1;
                Some(value)
            }
            Err(error) => {
                let error = error.to_string();
                assert!(
                    error.contains("locked") || error.contains("busy"),
                    "unexpected workload error: {error}"
                );
                self.busy += 1;
                None
            }
        }
    }

    fn report(&mut self) -> Value {
        self.latency_ms.sort_by(f64::total_cmp);
        let percentile = |p: f64| {
            self.latency_ms[((self.latency_ms.len() as f64 * p).ceil() as usize).saturating_sub(1)]
        };
        json!({"operations":self.latency_ms.len(),"succeeded":self.succeeded,"busy_locked":self.busy,
            "p50_ms":percentile(0.50),"p95_ms":percentile(0.95),"p99_ms":percentile(0.99)})
    }
}

async fn converge(stream: &mut UiStream, document: &mut Value, expected: &Value) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while document != expected {
        let message = tokio::time::timeout_at(deadline, stream.next())
            .await
            .expect("UI must converge to final committed DB snapshot")
            .unwrap()
            .unwrap();
        let LogMsg::JsonPatch(patch) = message else {
            panic!("expected patch")
        };
        json_patch::patch(document, &patch).unwrap();
    }
}

/// A small mixed product-model workload, not an Issue reorder benchmark or a
/// production performance claim. Ratios are observations, never pass criteria.
#[tokio::test]
async fn small_mixed_model_workload_delete_wal_reports_and_ui_convergence() {
    for mode in [SqliteJournalMode::Delete, SqliteJournalMode::Wal] {
        let (directory, pool, service) = fixture(mode).await;
        let workspace_id = Uuid::new_v4();
        Workspace::create(
            &pool,
            &CreateWorkspace {
                branch: "load-fixture".into(),
                name: Some("load fixture".into()),
            },
            workspace_id,
        )
        .await
        .unwrap();
        let session_id = Uuid::new_v4();
        Session::create(
            &pool,
            &CreateSession {
                executor: None,
                name: None,
            },
            session_id,
            workspace_id,
        )
        .await
        .unwrap();
        let scratch_id = Uuid::new_v4();
        let mut workspaces = service.stream_workspaces_raw(None, None).await.unwrap();
        let mut processes = service
            .stream_execution_processes_for_session_raw(session_id, true)
            .await
            .unwrap();
        let mut scratch = service
            .stream_scratch_raw(scratch_id, &ScratchType::WorkspaceNotes)
            .await
            .unwrap();
        let mut workspace_document =
            json!({"workspaces":initial(&mut workspaces, "/workspaces").await});
        let mut process_document =
            json!({"execution_processes":initial(&mut processes, "/execution_processes").await});
        let mut scratch_document = json!({"scratch":initial(&mut scratch, "/scratch").await});
        let started = std::time::Instant::now();
        let writer_pool = pool.clone();
        let metadata = tokio::spawn(async move {
            let mut sample = Sample::default();
            for n in 0..12 {
                let start = std::time::Instant::now();
                let _ = sample.record(
                    start,
                    Workspace::update(
                        &writer_pool,
                        workspace_id,
                        None,
                        Some(n % 2 == 0),
                        Some(&format!("load-{n}")),
                    )
                    .await,
                );
                tokio::task::yield_now().await;
            }
            sample
        });
        let writer_pool = pool.clone();
        let runtime = tokio::spawn(async move {
            let mut sample = Sample::default();
            for n in 0..12 {
                let process_id = Uuid::new_v4();
                let start = std::time::Instant::now();
                if sample
                    .record(
                        start,
                        ExecutionProcess::create(
                            &writer_pool,
                            &process_data(session_id),
                            process_id,
                            &[],
                        )
                        .await,
                    )
                    .is_some()
                {
                    let start = std::time::Instant::now();
                    let _ = sample.record(
                        start,
                        ExecutionProcess::update_completion(
                            &writer_pool,
                            process_id,
                            ExecutionProcessStatus::Completed,
                            Some(0),
                        )
                        .await,
                    );
                }
                let start = std::time::Instant::now();
                let _ = sample.record(
                    start,
                    Scratch::update(
                        &writer_pool,
                        scratch_id,
                        &ScratchType::WorkspaceNotes,
                        &UpdateScratch {
                            payload: note(&format!("load-{n}")),
                        },
                    )
                    .await,
                );
            }
            sample
        });
        let reader_pool = pool.clone();
        let reader = tokio::spawn(async move {
            let mut sample = Sample::default();
            for _ in 0..20 {
                let start = std::time::Instant::now();
                let result = async {
                    Workspace::find_all_with_status(&reader_pool, None, None).await?;
                    ExecutionProcess::find_by_session_id(&reader_pool, session_id, true).await?;
                    let mut tx = reader_pool.begin().await?;
                    let _: i64 = sqlx::query_scalar("SELECT count(*) FROM workspaces w LEFT JOIN sessions s ON s.workspace_id=w.id LEFT JOIN execution_processes e ON e.session_id=s.id")
                        .fetch_one(&mut *tx).await?;
                    // Intentionally pin a short read snapshot while writers run.
                    tokio::time::sleep(Duration::from_millis(2)).await;
                    tx.commit().await?;
                    Ok::<_, sqlx::Error>(())
                }.await;
                let _ = sample.record(start, result);
            }
            sample
        });
        let (mut metadata, mut runtime, mut reader) = (
            metadata.await.unwrap(),
            runtime.await.unwrap(),
            reader.await.unwrap(),
        );
        let elapsed = started.elapsed().as_secs_f64();
        assert!(metadata.succeeded > 0 && runtime.succeeded > 0 && reader.succeeded > 0);
        let rows = Workspace::find_all_with_status(&pool, None, None)
            .await
            .unwrap();
        let expected_workspaces: serde_json::Map<String, Value> = rows
            .into_iter()
            .map(|w| (w.id.to_string(), serde_json::to_value(w).unwrap()))
            .collect();
        let rows = ExecutionProcess::find_by_session_id(&pool, session_id, true)
            .await
            .unwrap();
        let expected_processes: serde_json::Map<String, Value> = rows
            .into_iter()
            .map(|p| {
                (
                    p.id.to_string(),
                    serde_json::to_value(
                        db::models::execution_process::ExecutionProcessView::from_process(p),
                    )
                    .unwrap(),
                )
            })
            .collect();
        let expected_scratch = Scratch::find_by_id(&pool, scratch_id, &ScratchType::WorkspaceNotes)
            .await
            .unwrap();
        converge(
            &mut workspaces,
            &mut workspace_document,
            &json!({"workspaces":expected_workspaces}),
        )
        .await;
        converge(
            &mut processes,
            &mut process_document,
            &json!({"execution_processes":expected_processes}),
        )
        .await;
        converge(
            &mut scratch,
            &mut scratch_document,
            &json!({"scratch":expected_scratch}),
        )
        .await;
        let wal_bytes = std::fs::metadata(directory.path().join("disposable.sqlite-wal"))
            .map_or(0, |m| m.len());
        eprintln!(
            "LOCAL-497 bounded workload mode={mode:?}: {}",
            json!({
                "elapsed_seconds":elapsed,"write_operations_per_second":(metadata.succeeded + runtime.succeeded) as f64 / elapsed,
                "metadata_writer":metadata.report(),"runtime_scratch_writer":runtime.report(),"reader_transactions":reader.report(),
                "wal_bytes":wal_bytes,"final_db_and_ws_snapshots_equal":true,
                "limits":"12 metadata updates + 12 process create/completion/scratch cycles; 20 reader cycles, 2ms held reads; excludes Issue reorder, FTS and embedding workloads"
            })
        );
        let integrity: String = sqlx::query_scalar("PRAGMA integrity_check")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(integrity, "ok");
        drop((workspaces, processes, scratch));
        drop(service);
        pool.close().await;
        drop(directory);
    }
}

/// RETURNING rows do not prove a commit. A SHARED reader permits the write
/// but prevents its DELETE-mode commit. The model drains RETURNING and owns an
/// explicit commit; error invalidations must refresh without publishing success.
#[tokio::test]
async fn returning_models_report_busy_commit_without_success_notification() {
    let (directory, pool, service) = fixture(SqliteJournalMode::Delete).await;
    // Short timeout only on the four disposable fixture connections. Hold all
    // four simultaneously so every connection used by a model is configured.
    let mut connections = Vec::new();
    for _ in 0..4 {
        connections.push(pool.acquire().await.unwrap());
    }
    for connection in &mut connections {
        sqlx::query("PRAGMA busy_timeout=25")
            .execute(&mut **connection)
            .await
            .unwrap();
    }
    drop(connections);
    let existing_id = Uuid::new_v4();
    Scratch::create(
        &pool,
        existing_id,
        &CreateScratch {
            payload: note("before"),
        },
    )
    .await
    .unwrap();
    let inserted_id = Uuid::new_v4();
    let mut workspace_stream = service.stream_workspaces_raw(None, None).await.unwrap();
    let mut existing_stream = service
        .stream_scratch_raw(existing_id, &ScratchType::WorkspaceNotes)
        .await
        .unwrap();
    let mut inserted_stream = service
        .stream_scratch_raw(inserted_id, &ScratchType::WorkspaceNotes)
        .await
        .unwrap();
    initial(&mut workspace_stream, "/workspaces").await;
    initial(&mut existing_stream, "/scratch").await;
    initial(&mut inserted_stream, "/scratch").await;
    let mut reader = pool.begin().await.unwrap();
    let _: i64 = sqlx::query_scalar("SELECT count(*) FROM scratch")
        .fetch_one(&mut *reader)
        .await
        .unwrap();

    let workspace_id = Uuid::new_v4();
    let workspace_error = Workspace::create(
        &pool,
        &CreateWorkspace {
            branch: "blocked-commit".into(),
            name: Some("must roll back".into()),
        },
        workspace_id,
    )
    .await
    .expect_err("RETURNING row must not hide commit busy");
    assert!(
        workspace_error.to_string().contains("locked"),
        "{workspace_error}"
    );

    let insert_error = Scratch::create(
        &pool,
        inserted_id,
        &CreateScratch {
            payload: note("must roll back"),
        },
    )
    .await
    .expect_err("INSERT RETURNING must observe commit busy");
    assert!(
        insert_error.to_string().contains("locked"),
        "{insert_error}"
    );

    let update_error = Scratch::update(
        &pool,
        existing_id,
        &ScratchType::WorkspaceNotes,
        &UpdateScratch {
            payload: note("must roll back"),
        },
    )
    .await
    .expect_err("UPSERT RETURNING must observe commit busy");
    assert!(
        update_error.to_string().contains("locked"),
        "{update_error}"
    );
    reader.commit().await.unwrap();

    // Check from newly acquired connections after releasing the lock, not from
    // the reader's old snapshot. Failed statements must leave no persisted row.
    assert!(
        Workspace::find_by_id(&pool, workspace_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        Scratch::find_by_id(&pool, inserted_id, &ScratchType::WorkspaceNotes)
            .await
            .unwrap()
            .is_none()
    );
    let retained = Scratch::find_by_id(&pool, existing_id, &ScratchType::WorkspaceNotes)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::to_value(retained.payload).unwrap()["data"]["content"],
        "before"
    );
    // Error invalidations are permitted; none may fabricate a successful row
    // change or tombstone. All three snapshots remain equal after re-reading.
    for stream in [
        &mut workspace_stream,
        &mut existing_stream,
        &mut inserted_stream,
    ] {
        assert!(
            tokio::time::timeout(Duration::from_millis(30), stream.next())
                .await
                .is_err()
        );
    }
    drop((workspace_stream, existing_stream, inserted_stream));
    eprintln!(
        "LOCAL-497 DELETE RETURNING: workspace INSERT, scratch INSERT and UPSERT each rejected at busy commit; no false UI change; independent post-reader checks show rolled-back data"
    );
    drop(service);
    pool.close().await;
    drop(directory);
}

#[path = "sse_tests.rs"]
mod sse_tests;
