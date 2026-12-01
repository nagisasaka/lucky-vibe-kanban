use std::{borrow::Cow, path::Path};

use sqlx::{
    AssertSqlSafe, SqlitePool,
    migrate::{Migrate, Migrator},
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};

const RETIREMENT: i64 = 20261126010000;

async fn open(path: &Path) -> SqlitePool {
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .foreign_keys(true)
                .journal_mode(SqliteJournalMode::Wal)
                .synchronous(SqliteSynchronous::Full),
        )
        .await
        .unwrap()
}

async fn previous_migrations(pool: &SqlitePool) {
    let all = sqlx::migrate!("./migrations");
    let previous = Migrator {
        migrations: Cow::Owned(
            all.iter()
                .filter(|m| m.version < RETIREMENT)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    };
    previous.run(pool).await.unwrap();
}

// The trigger only fires once the retirement DDL has run. Failing the receipt
// INSERT exercises the exact boundary that used to leave the DDL committed.
async fn install_receipt_failure(pool: &SqlitePool) {
    pool.acquire()
        .await
        .unwrap()
        .ensure_migrations_table("_sqlx_migrations")
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER fail_retirement_receipt BEFORE INSERT ON _sqlx_migrations
         WHEN NEW.version = 20261126010000
              AND NOT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'tasks')
         BEGIN SELECT RAISE(ABORT, 'injected failure at retirement receipt'); END",
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn fail_and_reopen(pool: SqlitePool, path: &Path) -> SqlitePool {
    let error = db::run_migrations(&pool).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("injected failure at retirement receipt"),
        "{error}"
    );
    pool.close().await;
    let reopened = open(path).await;
    assert_eq!(receipt_count(&reopened).await, 0);
    assert_healthy(&reopened).await;
    sqlx::query("DROP TRIGGER fail_retirement_receipt")
        .execute(&reopened)
        .await
        .unwrap();
    reopened
}

async fn receipt_count(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations WHERE version = ?")
        .bind(RETIREMENT)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn assert_healthy(pool: &SqlitePool) {
    let enabled: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(enabled, 1);
    assert!(
        sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(pool)
            .await
            .unwrap()
            .is_empty()
    );
    let integrity: String = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(integrity, "ok");
}

async fn rows(pool: &SqlitePool) -> Vec<(String, Vec<String>)> {
    fn identifier(name: &str) -> String {
        format!("\"{}\"", name.replace('"', "\"\""))
    }

    let mut snapshot = Vec::new();
    for (kind, table, _) in schema(pool).await {
        if kind != "table" {
            continue;
        }
        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info(?) ORDER BY cid")
                .bind(&table)
                .fetch_all(pool)
                .await
                .unwrap();
        let quoted_values = columns
            .iter()
            .map(|name| format!("quote({})", identifier(name)))
            .collect::<Vec<_>>()
            .join(", ");
        let statement = format!(
            "SELECT json_array({quoted_values}) AS row FROM {} ORDER BY row",
            identifier(&table),
        );
        // Identifiers are quoted and come from this synthetic fixture's schema.
        let values = sqlx::query_scalar(AssertSqlSafe(statement))
            .fetch_all(pool)
            .await
            .unwrap();
        snapshot.push((table, values));
    }
    snapshot
}

async fn schema(pool: &SqlitePool) -> Vec<(String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT type,name,sql FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%' ORDER BY type,name",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn retires_populated_upstream_structures_preserving_current_data() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("previous.sqlite");
    let pool = open(&path).await;
    previous_migrations(&pool).await;
    sqlx::raw_sql(r#"
        INSERT INTO projects(id,name,key) VALUES(X'01','Current project','TEST');
        INSERT INTO local_project_statuses(id,project_id,name,color,sort_order)
            VALUES(X'02',X'01','Todo','blue',0);
        INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order)
            VALUES(X'03',X'01',1,'TEST-1',X'02','Current issue',0);
        INSERT INTO workspaces(id,task_id,branch) VALUES(X'04',X'05','current-branch');
        INSERT INTO tasks(id,project_id,title,parent_workspace_id)
            VALUES(X'05',X'01','Retired Task',X'04');
        INSERT INTO local_workspace_links(workspace_id,project_id,issue_id)
            VALUES(X'04',X'01',X'03');
        INSERT INTO attachments(id,file_path,original_name,hash)
            VALUES(X'06','fixture/current.txt','current.txt','current-hash');
        INSERT INTO issue_attachments(issue_id,attachment_id) VALUES(X'03',X'06');
        INSERT INTO task_attachments(id,task_id,attachment_id) VALUES(X'07',X'05',X'06');
        INSERT INTO sessions(id,workspace_id) VALUES(X'08',X'04');
        INSERT INTO execution_processes(id,session_id,run_reason) VALUES(X'09',X'08','setupscript');
        INSERT INTO execution_process_logs(execution_id,logs,byte_size) VALUES(X'09','retired',7);
        INSERT INTO migration_state(id,entity_type,local_id) VALUES('legacy','task','legacy');
        INSERT INTO access_sessions(hash,kind,csrf,expires,touched,revision)
            VALUES('current','web','csrf',4102444800,4102444800,1);
        INSERT INTO access_preview_grants(hash,browser_hash,origin,session_hash,expires)
            VALUES('old-grant','old-browser','https://retired.test','current',4102444800);
        INSERT INTO access_preview_sessions(hash,origin,session_hash,expires)
            VALUES('old-preview','https://retired.test','current',4102444800);
        INSERT INTO scratch(id,scratch_type,payload) VALUES(X'0A','PREVIEW_SETTINGS','{"type":"PREVIEW_SETTINGS","data":{"url":"old"}}');
        INSERT INTO scratch(id,scratch_type,payload) VALUES(X'0B','WORKSPACE_NOTES','{"type":"WORKSPACE_NOTES","data":{"content":"keep"}}');
        INSERT INTO workflows(id,source,project_id,name,graph_json)
            VALUES(X'10','project',X'01','Current preset','{"version":1,"nodes":[],"edges":[]}');
        INSERT INTO orchestration_runs(id,request_id,idempotency_key,correlation_id,source_definition_id,
            source_definition_version,plan_schema_version,plan_snapshot,product_kind,status)
            VALUES(X'11',X'12','current-preset',X'13',X'10','1',1,'{}','workflow','succeeded');
        INSERT INTO orchestration_runs(id,request_id,idempotency_key,correlation_id,source_definition_id,
            source_definition_version,plan_schema_version,plan_snapshot,product_kind,status)
            VALUES(X'20',X'21','retired-arena',X'22',X'0C','1',1,'{}','arena','succeeded');
        INSERT INTO orchestration_node_executions(id,orchestration_run_id,node_key,stable_order,status)
            VALUES(X'23',X'20','retired',0,'succeeded');
        INSERT INTO workflow_attempts(id,project_id,issue_id,workflow_id,workspace_id,name,status)
            VALUES(X'14',X'01',X'03',X'10',X'04','Current attempt','succeeded');
        INSERT INTO workflow_runs(id,workflow_id,issue_id,workspace_id,input_text,output_text,status,
            attempt_id,orchestration_run_id,graph_snapshot)
            VALUES(X'15',X'10',X'03',X'04','input','retained output','succeeded',X'14',X'11','{"version":1,"nodes":[],"edges":[]}');
        UPDATE workflow_attempts SET latest_run_id=X'15' WHERE id=X'14';
        INSERT INTO orchestration_node_executions(id,orchestration_run_id,node_key,stable_order,status)
            VALUES(X'16',X'11','agent',0,'succeeded');
        INSERT INTO node_executions(id,run_id,node_id,node_type,status,session_id,
            orchestration_node_execution_id,execution_process_id,output_text,source_snapshot,source_base)
            VALUES(X'17',X'15','agent','agent','succeeded',X'08',X'16',X'09','node output','head-sha','base-sha');
        INSERT INTO arena_groups(id,issue_id,project_id,prompt,base_branch)
            VALUES(X'0C',X'03',X'01','retired','main');
        UPDATE workspaces SET arena_group_id=X'0C' WHERE id=X'04';
        INSERT INTO arena_events(id,arena_group_id,kind,prompt,source_workspace_id)
            VALUES(X'0D',X'0C','workspace','retired',X'04');
    "#).execute(&pool).await.unwrap();

    let before_schema = schema(&pool).await;
    let before_rows = rows(&pool).await;
    install_receipt_failure(&pool).await;
    let pool = fail_and_reopen(pool, &path).await;
    assert_eq!(schema(&pool).await, before_schema);
    assert_eq!(rows(&pool).await, before_rows);

    db::run_migrations(&pool).await.unwrap();
    db::run_migrations(&pool).await.unwrap();
    for table in [
        "tasks",
        "task_attachments",
        "migration_state",
        "execution_process_logs",
        "access_preview_grants",
        "access_preview_sessions",
        "arena_groups",
        "arena_events",
        "scheduled_tasks",
    ] {
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE name=?")
            .bind(table)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0, "retired table {table}");
    }
    let history: (String, String, String, String, String) = sqlx::query_as(
        "SELECT a.status,r.output_text,n.output_text,n.source_snapshot,o.product_kind FROM workflow_attempts a JOIN workflow_runs r ON r.id=a.latest_run_id JOIN node_executions n ON n.run_id=r.id JOIN orchestration_runs o ON o.id=r.orchestration_run_id JOIN orchestration_node_executions onx ON onx.id=n.orchestration_node_execution_id AND onx.orchestration_run_id=o.id")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(
        history,
        (
            "succeeded".into(),
            "retained output".into(),
            "node output".into(),
            "head-sha".into(),
            "workflow".into()
        )
    );
    let retired_orchestration: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM orchestration_runs WHERE id=X'20')
              + (SELECT count(*) FROM orchestration_node_executions WHERE id=X'23')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(retired_orchestration, 0);
    // The attempt table keeps its one-attempt-per-workflow key.
    assert!(sqlx::query("INSERT INTO workflow_attempts(id,project_id,issue_id,workflow_id,name) VALUES(X'18',X'01',X'03',X'10','duplicate')")
        .execute(&pool).await.is_err());
    assert!(
        sqlx::query("UPDATE workflow_attempts SET status='awaiting_arena'")
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("UPDATE workflow_runs SET status='awaiting_arena'")
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("UPDATE node_executions SET status='awaiting_arena'")
            .execute(&pool)
            .await
            .is_err()
    );
    let branch: String = sqlx::query_scalar("SELECT branch FROM workspaces WHERE id=X'04'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(branch, "current-branch");
    let attachments: i64 = sqlx::query_scalar("SELECT count(*) FROM attachments")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        attachments, 0,
        "later Issue ownership migration retires legacy metadata"
    );
    let issue: String = sqlx::query_scalar("SELECT title FROM local_issues WHERE id=X'03'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(issue, "Current issue");
    let session: String =
        sqlx::query_scalar("SELECT kind FROM access_sessions WHERE hash='current'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(session, "web");
    let scratch: Vec<String> = sqlx::query_scalar("SELECT scratch_type FROM scratch")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(scratch, ["WORKSPACE_NOTES"]);
    let junctions: i64 = sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE name IN ('issue_attachments','project_attachments','workspace_attachments')")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(junctions, 0);
    assert_healthy(&pool).await;
    assert_eq!(receipt_count(&pool).await, 1);
    let fresh = open(&temp.path().join("fresh.sqlite")).await;
    db::run_migrations(&fresh).await.unwrap();
    assert_healthy(&fresh).await;
    assert_eq!(receipt_count(&fresh).await, 1);
    assert_eq!(schema(&pool).await, schema(&fresh).await);
}

#[tokio::test]
async fn fresh_initialization_can_resume_after_retirement_receipt_failure() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("fresh.sqlite");
    let fresh = open(&path).await;
    install_receipt_failure(&fresh).await;
    let fresh = fail_and_reopen(fresh, &path).await;

    // Earlier migrations commit independently. Only the retirement must be absent.
    let previous = open(&temp.path().join("previous.sqlite")).await;
    previous_migrations(&previous).await;
    assert_eq!(schema(&fresh).await, schema(&previous).await);
    let history = |pool: SqlitePool| async move {
        sqlx::query_as::<_, (i64, Vec<u8>)>(
            "SELECT version, checksum FROM _sqlx_migrations WHERE success ORDER BY version",
        )
        .fetch_all(&pool)
        .await
        .unwrap()
    };
    let before = history(fresh.clone()).await;
    let expected_versions: Vec<_> = history(previous)
        .await
        .into_iter()
        .map(|(v, _)| v)
        .collect();
    // The production runner selects the compatible Project-key checksum on
    // fresh databases, while the historical fixture uses the original SQL.
    assert_eq!(
        before.iter().map(|(v, _)| *v).collect::<Vec<_>>(),
        expected_versions
    );

    db::run_migrations(&fresh).await.unwrap();
    assert_eq!(receipt_count(&fresh).await, 1);
    assert_healthy(&fresh).await;

    let clean = open(&temp.path().join("clean.sqlite")).await;
    db::run_migrations(&clean).await.unwrap();
    assert_eq!(schema(&fresh).await, schema(&clean).await);
    let after = history(fresh).await;
    assert!(
        after.starts_with(&before),
        "an earlier receipt changed on retry"
    );
    assert!(
        after == history(clean).await,
        "fresh and resumed receipts differ"
    );
}
