//! File logs remain readable after removal of the retired database log table.
use db::DBService;
use services::services::execution_process::{append_log_message, load_raw_log_messages};
use sqlite_test_init as _;
use utils::{execution_logs::process_log_file_path, log_msg::LogMsg};
use uuid::Uuid;

#[test]
fn file_logs_survive_retired_database_storage() {
    let instance = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "isolated_file_logs", "--nocapture"])
        .env("LVK_FILE_LOG_FIXTURE", "1")
        .env("LVK_INSTANCE_DIR", instance.path().canonicalize().unwrap())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn isolated_file_logs() {
    if std::env::var("LVK_FILE_LOG_FIXTURE").as_deref() != Ok("1") {
        return;
    }
    let db = DBService::new().await.unwrap();
    let retired: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_schema WHERE name='execution_process_logs'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(retired, 0);
    let workspace = Uuid::new_v4();
    let session = Uuid::new_v4();
    let process = Uuid::new_v4();
    sqlx::query("INSERT INTO workspaces(id,branch) VALUES(?,'file-log-test')")
        .bind(workspace)
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO sessions(id,workspace_id) VALUES(?,?)")
        .bind(session)
        .bind(workspace)
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO execution_processes(id,session_id) VALUES(?,?)")
        .bind(process)
        .bind(session)
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(load_raw_log_messages(&db.pool, process).await.is_none());
    let messages = [
        LogMsg::Stdout("current stdout\n日本語".into()),
        LogMsg::Stderr("current stderr".into()),
    ];
    for message in &messages {
        append_log_message(session, process, message).await.unwrap();
    }
    let restored = load_raw_log_messages(&db.pool, process).await.unwrap();
    assert_eq!(
        serde_json::to_value(restored).unwrap(),
        serde_json::to_value(messages).unwrap()
    );
    let path = process_log_file_path(session, process);
    assert!(path.starts_with(std::env::var("LVK_INSTANCE_DIR").unwrap()));
    tokio::fs::remove_file(path).await.unwrap();
    assert!(load_raw_log_messages(&db.pool, process).await.is_none());
    db.pool.close().await;
}
