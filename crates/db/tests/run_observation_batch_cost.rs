//! Opt-in measurement against an explicitly supplied, consistent isolated snapshot.
//! Run under the performance lock. Never point this at an active database: only
//! the snapshot's main file is copied, then all writes go to a fresh TempDir.
use std::{path::PathBuf, time::Instant};

use db::models::agent_runtime::AgentEventRecord;
use executors::runtime::{
    AgentEventEnvelope, AgentEventPayload, AgentRuntimeMessageRole, CanonicalMessage,
};
use serde_json::json;
use sqlite_test_init as _;
use sqlx::{
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
    types::Json,
};
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires LVK_OBSERVATION_BENCH_SNAPSHOT and exclusive performance lock"]
async fn observation_index_actual_host_batch_cost() {
    let source = PathBuf::from(
        std::env::var_os("LVK_OBSERVATION_BENCH_SNAPSHOT").expect("isolated snapshot required"),
    );
    assert_eq!(
        std::fs::metadata(format!("{}-wal", source.display()))
            .map(|m| m.len())
            .unwrap_or(0),
        0,
        "snapshot must be self-contained"
    );
    let mut reports = Vec::new();
    let mut workloads = std::collections::HashMap::new();
    // ABBA order, identical starting data and checkpoint phase per case.
    for indexed in [false, true, true, false] {
        for batch_size in [1, 32, 256] {
            let temp = tempfile::tempdir_in(source.parent().unwrap()).unwrap();
            let path = temp.path().join("batch.sqlite");
            std::fs::copy(&source, &path).unwrap();
            let mut permissions = std::fs::metadata(&path).unwrap().permissions();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                permissions.set_mode(0o600);
            }
            std::fs::set_permissions(&path, permissions).unwrap();
            let pool = SqlitePoolOptions::new()
                .max_connections(2)
                .connect_with(
                    SqliteConnectOptions::new()
                        .filename(&path)
                        .journal_mode(SqliteJournalMode::Wal)
                        .synchronous(SqliteSynchronous::Full)
                        .foreign_keys(true)
                        .busy_timeout(std::time::Duration::from_secs(5))
                        .pragma("cache_size", "-2000")
                        .pragma("wal_autocheckpoint", "1000"),
                )
                .await
                .unwrap();
            let migration_started = Instant::now();
            if indexed {
                // Use the supported entry point, including known historical
                // checksum variants. The batch.sqlite filename excludes
                // instance-owned retired-file cleanup.
                db::run_migrations(&pool).await.unwrap();
                db::run_migrations(&pool).await.unwrap();
            }
            let migration_ms = indexed.then(|| migration_started.elapsed().as_secs_f64() * 1000.0);
            let migration_wal_bytes = std::fs::metadata(format!("{}-wal", path.display()))
                .map(|m| m.len())
                .unwrap_or(0);
            let sqlite_version: String = sqlx::query_scalar("SELECT sqlite_version()")
                .fetch_one(&pool)
                .await
                .unwrap();
            sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
                .execute(&pool)
                .await
                .unwrap();
            let Json(template): Json<AgentEventEnvelope> = sqlx::query_scalar(
                "SELECT e.event_envelope FROM agent_run_state s JOIN agent_events e ON e.event_id=s.last_event_id JOIN agent_process_registry p ON p.run_attempt_id=e.run_attempt_id JOIN agent_runs r ON r.id=e.agent_run_id JOIN local_workspace_links l ON l.workspace_id=r.workspace_id ORDER BY e.rowid DESC LIMIT 1"
            ).fetch_one(&pool).await.unwrap();
            let host_baseline: i64 = sqlx::query_scalar(
                "SELECT last_host_event_sequence FROM agent_process_registry WHERE run_attempt_id=?"
            ).bind(template.run_attempt_id).fetch_one(&pool).await.unwrap();
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let reader = if std::env::var_os("LVK_OBSERVATION_BENCH_READER").is_some() {
                let reader_pool = pool.clone();
                let stop = stop.clone();
                let project: Uuid =
                    sqlx::query_scalar("SELECT l.project_id FROM agent_runs r JOIN local_workspace_links l ON l.workspace_id=r.workspace_id WHERE r.id=?")
                        .bind(template.agent_run_id)
                        .fetch_one(&pool)
                        .await
                        .unwrap();
                Some(tokio::spawn(async move {
                    let mut times = Vec::new();
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        let now = Instant::now();
                        let mut tx = reader_pool.begin().await.unwrap();
                        let baseline: i64 =
                            sqlx::query_scalar("SELECT COALESCE(MAX(rowid),0) FROM agent_events")
                                .fetch_one(&mut *tx)
                                .await
                                .unwrap();
                        sqlx::query(include_str!(
                            "../../server/src/routes/board_run_observations.sql"
                        ))
                        .bind(project)
                        .bind((baseline - 100).max(0))
                        .bind(project)
                        .fetch_all(&mut *tx)
                        .await
                        .unwrap();
                        tx.commit().await.unwrap();
                        times.push(now.elapsed().as_secs_f64() * 1000.0);
                        // A deliberately aggressive concurrent reader stress,
                        // not the UI's one-second polling cadence.
                        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                    }
                    times
                }))
            } else {
                None
            };
            let mut durations = Vec::new();
            let mut changes = db::models::agent_runtime::subscribe_agent_event_changes();
            // Reuse the exact same generated event identities and payloads
            // across ABBA copies, so index page splits see the same input.
            let workload = workloads.entry(batch_size).or_insert_with(|| {
                (0..33).map(|round| (0..batch_size).map(|n| {
                    let mut event = template.clone();
                    event.event_id = Uuid::new_v4();
                    event.native_refs.clear();
                    event.timestamp = chrono::Utc::now();
                    let ordinal = round * batch_size + n;
                    event.payload = if ordinal % 4 == 0 {
                        AgentEventPayload::ProviderExtension {
                            provider_namespace: "codex".into(),
                            provider_event: "agent_message_metadata".into(),
                            payload: json!({"message_id":Uuid::new_v4(),"native":{"item":{"phase":"commentary"}}}),
                        }
                    } else if ordinal % 32 == 1 {
                        AgentEventPayload::Message {
                            message: CanonicalMessage {
                                message_id: Uuid::new_v4(),
                                role: AgentRuntimeMessageRole::User,
                                content: "Synthetic benchmark input".into(),
                            },
                            final_output: false,
                        }
                    } else {
                        AgentEventPayload::Thinking { content: "x".repeat(4096) }
                    };
                    event
                }).collect::<Vec<_>>()).collect::<Vec<_>>()
            });
            for (round, events) in workload.iter().enumerate() {
                let now = Instant::now();
                let inserted = AgentEventRecord::append_and_project_host_batch(
                    &pool,
                    events,
                    &[],
                    &[],
                    template.run_attempt_id,
                    host_baseline as u64 + (round as u64 + 1) * batch_size as u64,
                    None,
                )
                .await
                .unwrap()
                .value;
                let elapsed = now.elapsed().as_secs_f64() * 1000.0;
                assert_eq!(inserted.len(), batch_size);
                assert_eq!(changes.try_recv().unwrap(), template.agent_run_id);
                if round >= 3 {
                    durations.push(elapsed);
                }
            }
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let mut reader_times = if let Some(reader) = reader {
                reader.await.unwrap()
            } else {
                Vec::new()
            };
            reader_times.sort_by(f64::total_cmp);
            durations.sort_by(f64::total_cmp);
            let violations = sqlx::query("PRAGMA foreign_key_check")
                .fetch_all(&pool)
                .await
                .unwrap();
            assert!(violations.is_empty());
            let wal_bytes = std::fs::metadata(format!("{}-wal", path.display()))
                .map(|m| m.len())
                .unwrap_or(0);
            reports.push(json!({"indexed":indexed,"batch_size":batch_size,"samples":30,
                "median_ms":durations[15],"p95_ms":durations[28],"min_ms":durations[0],"max_ms":durations[29],
                "db_bytes":std::fs::metadata(&path).unwrap().len(),"wal_bytes":wal_bytes,
                "sqlite_version":sqlite_version,"migration_ms":migration_ms,"migration_wal_bytes":migration_wal_bytes,
                "reader_count":reader_times.len(),"reader_median_ms":reader_times.get(reader_times.len()/2)}));
            pool.close().await;
        }
    }
    println!("{}", serde_json::to_string_pretty(&reports).unwrap());
}

#[tokio::test]
async fn observation_indexes_apply_on_fresh_database() {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    db::run_migrations(&pool).await.unwrap();
    db::run_migrations(&pool).await.unwrap();
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_master WHERE type='index' AND name='idx_agent_events_observation_metadata'"
    ).fetch_one(&pool).await.unwrap();
    assert_eq!(count, 1);
    let plan: Vec<(i64, i64, i64, String)> = sqlx::query_as(concat!(
        "EXPLAIN QUERY PLAN ",
        include_str!("../src/models/question_commands.sql"),
        ", question_runs AS (SELECT id,status FROM agent_runs WHERE session_id=?) ",
        include_str!("../../server/src/routes/sessions/active_question_attempts.sql"),
        include_str!("../src/models/pending_async_questions.sql"),
        "SELECT id FROM pending_async_questions WHERE title IS NOT NULL",
    ))
    .bind(Uuid::nil())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(
        plan.iter()
            .any(|(_, _, _, detail)| detail.contains("idx_agent_events_attempt_user_messages")),
        "{plan:?}"
    );
    // Also prepare the real query against the complete fresh schema, including
    // its explicit dependency on the pre-existing Session lookup index.
    assert!(
        sqlx::query(include_str!(
            "../../server/src/routes/board_run_observations.sql"
        ))
        .bind(Uuid::nil())
        .bind(0_i64)
        .bind(Uuid::nil())
        .fetch_all(&pool)
        .await
        .unwrap()
        .is_empty()
    );
    assert!(
        sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&pool)
            .await
            .unwrap()
            .is_empty()
    );
    pool.close().await;
}
