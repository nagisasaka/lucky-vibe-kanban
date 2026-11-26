use std::borrow::Cow;

use sqlx::{SqlitePool, migrate::Migrator, sqlite::SqlitePoolOptions};

async fn pool() -> SqlitePool {
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap()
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
    let pool = pool().await;
    let all = sqlx::migrate!("./migrations");
    let previous = Migrator {
        migrations: Cow::Owned(
            all.iter()
                .filter(|m| m.version < 20261126010000)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    };
    previous.run(&pool).await.unwrap();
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
        "SELECT a.status,r.output_text,n.output_text,n.source_snapshot,o.product_kind FROM workflow_attempts a JOIN workflow_runs r ON r.id=a.latest_run_id JOIN node_executions n ON n.run_id=r.id JOIN orchestration_runs o ON o.id=r.orchestration_run_id")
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
    // Rebuilding the attempt table must retain its one-attempt-per-workflow key.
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
    let attachment: (String, String) = sqlx::query_as("SELECT a.original_name,i.title FROM attachments a JOIN issue_attachments ia ON ia.attachment_id=a.id JOIN local_issues i ON i.id=ia.issue_id")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(attachment, ("current.txt".into(), "Current issue".into()));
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
    assert!(
        sqlx::query("INSERT INTO issue_attachments(issue_id,attachment_id) VALUES(X'03',X'FF')")
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&pool)
            .await
            .unwrap()
            .is_empty()
    );
    let integrity: String = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(integrity, "ok");
    let fresh = self::pool().await;
    db::run_migrations(&fresh).await.unwrap();
    assert_eq!(schema(&pool).await, schema(&fresh).await);
}
