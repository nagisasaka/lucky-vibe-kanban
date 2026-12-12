use std::borrow::Cow;

use sqlite_test_init as _;
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};

const REMOVAL_VERSION: i64 = 20261202000000;

async fn isolated_pool() -> SqlitePool {
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap()
}

async fn assert_retired_schema(pool: &SqlitePool) {
    let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(foreign_keys, 1);
    assert!(
        sqlx::query("PRAGMA foreign_key_check")
            .fetch_optional(pool)
            .await
            .unwrap()
            .is_none()
    );
    let remaining: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_schema
         WHERE name GLOB 'project_todo*' OR sql LIKE '%project_todo%'",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert!(remaining.is_empty(), "{remaining:?}");
}

#[tokio::test]
async fn fresh_database_has_no_project_todo_schema() {
    let pool = isolated_pool().await;
    db::run_migrations(&pool).await.unwrap();
    assert_retired_schema(&pool).await;
}

#[tokio::test]
async fn upgrade_removes_project_todos_and_receipts_but_preserves_other_data_after_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let options = SqliteConnectOptions::new()
        .filename(directory.path().join("upgrade.sqlite"))
        .create_if_missing(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options.clone())
        .await
        .unwrap();
    let mut legacy = sqlx::migrate!("./migrations");
    legacy.migrations = Cow::Owned(
        legacy
            .iter()
            .filter(|migration| migration.version < REMOVAL_VERSION)
            .cloned()
            .collect(),
    );
    legacy.run(&pool).await.unwrap();

    sqlx::raw_sql(
        "INSERT INTO projects(id,name,key) VALUES(x'01','Fixture','FIX');
         INSERT INTO local_project_statuses (id,project_id,kind,name,color,sort_order)
             VALUES(x'02',x'01','todo','TODO','blue',0);
         INSERT INTO local_issues
             (id,project_id,status_id,issue_number,simple_id,title,description,priority,sort_order)
             VALUES(x'03',x'01',x'02',1,'FIX-1','Investigation','Issue body','low',0);
         INSERT INTO workspaces(id,branch) VALUES(x'04','fixture');
         INSERT INTO sessions(id,workspace_id) VALUES(x'05',x'04');
         INSERT INTO local_workspace_links(workspace_id,project_id,issue_id)
             VALUES(x'04',x'01',x'03');
         INSERT INTO agent_runs
             (id,session_id,workspace_id,request_id,idempotency_key,correlation_id,schema_version,
              payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,status,
              request_envelope,execution_mode)
             VALUES(x'06',x'05',x'04',x'07','run',x'08',1,1,'fixture','codex','shared_workspace',
                    '/fixture','succeeded','{\"input\":{}}','review');
         INSERT INTO agent_turns(id,agent_run_id,request_id,intent,input_message)
             VALUES(x'09',x'06',x'0a','review','{}');
         INSERT INTO project_todo_counters(project_id,last_number) VALUES(x'01',1);
         INSERT INTO project_todos(id,project_id,issue_id,number,body,category,completed,creation_source)
             VALUES(x'0b',x'01',x'03',1,'Migrated note','Ideas',1,'mcp');",
    )
    .execute(&pool)
    .await
    .unwrap();

    for (id, operation, result) in [
        (
            1u8,
            "create_todo",
            Some(r#"{"todo":{"body":"Old create note"}}"#),
        ),
        (
            2,
            "update_todo",
            Some(r#"{"todo":{"body":"Old update note"}}"#),
        ),
        (
            3,
            "delete_todo",
            Some(r#"{"todo_id":"TODO-1","deleted":true}"#),
        ),
        (4, "create_issue", Some(r#"{"issue_id":"FIX-1"}"#)),
        (5, "write_design_note", None),
        (
            6,
            "create_todo_other",
            Some(r#"{"body":"Unrelated receipt"}"#),
        ),
    ] {
        sqlx::query(
            "INSERT INTO remote_mcp_operations
                (id,principal,request_id,project_id,operation,input_hash,targets,process_instance,
                 status,result,created_at,updated_at)
             VALUES(?,'fixture',?,x'01',?,'hash','{}',x'0c',?,?,
                    '2026-11-29T01:02:03Z','2026-11-29T04:05:06Z')",
        )
        .bind(vec![id])
        .bind(vec![id])
        .bind(operation)
        .bind(if result.is_some() {
            "succeeded"
        } else {
            "accepted"
        })
        .bind(result)
        .execute(&pool)
        .await
        .unwrap();
    }
    let all_receipts =
        "SELECT json_array(hex(id),principal,hex(request_id),hex(project_id),operation,
                                          input_hash,targets,hex(process_instance),status,result,
                                          created_at,updated_at)
                        FROM remote_mcp_operations ORDER BY id";
    let before_receipts: Vec<String> = sqlx::query_scalar(all_receipts)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(before_receipts.len(), 6);

    let linked_history = "SELECT p.name, i.simple_id, i.description, s.kind,
                                r.status, r.execution_mode, json_extract(r.request_envelope,'$.input')
                         FROM local_issues i
                         JOIN projects p ON p.id=i.project_id
                         JOIN local_project_statuses s ON s.id=i.status_id
                         JOIN local_workspace_links l ON l.issue_id=i.id AND l.project_id=p.id
                         JOIN agent_runs r ON r.workspace_id=l.workspace_id
                         JOIN agent_turns t ON t.agent_run_id=r.id";
    type History = (String, String, String, String, String, String, String);
    let before: History = sqlx::query_as(linked_history)
        .fetch_one(&pool)
        .await
        .unwrap();

    db::run_migrations(&pool).await.unwrap();
    let after_receipts: Vec<String> = sqlx::query_scalar(all_receipts)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(after_receipts, before_receipts[3..]);
    pool.close().await;

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options.create_if_missing(false))
        .await
        .unwrap();
    db::run_migrations(&pool).await.unwrap();
    assert_retired_schema(&pool).await;
    let reopened_receipts: Vec<String> = sqlx::query_scalar(all_receipts)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(reopened_receipts, after_receipts);
    let after: History = sqlx::query_as(linked_history)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(before, after);
    let issue_count: i64 = sqlx::query_scalar("SELECT count(*) FROM local_issues")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(issue_count, 1);
}
