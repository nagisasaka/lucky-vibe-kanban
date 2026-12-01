use std::borrow::Cow;

use sqlx::{SqlitePool, sqlite::SqlitePoolOptions};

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
async fn upgrade_removes_project_todos_and_preserves_linked_issue_and_run_history() {
    let pool = isolated_pool().await;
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
                    '/fixture','succeeded','{}','review');
         INSERT INTO agent_turns(id,agent_run_id,request_id,intent,input_message)
             VALUES(x'09',x'06',x'0a','review','{}');
         INSERT INTO project_todo_counters(project_id,last_number) VALUES(x'01',1);
         INSERT INTO project_todos(id,project_id,issue_id,number,body,category,completed,creation_source)
             VALUES(x'0b',x'01',x'03',1,'Migrated note','Ideas',1,'mcp');",
    )
    .execute(&pool)
    .await
    .unwrap();

    let linked_history = "SELECT p.name, i.simple_id, i.description, s.kind,
                                r.status, r.execution_mode, t.input_message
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
    db::run_migrations(&pool).await.unwrap();
    assert_retired_schema(&pool).await;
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
