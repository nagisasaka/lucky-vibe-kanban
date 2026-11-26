use std::borrow::Cow;

use sqlx::{Row, SqlitePool, migrate::Migrator, sqlite::SqlitePoolOptions};

const PAIRS: [(&str, &str, &str); 5] = [
    (
        "agent_provider_sessions",
        "idx_agent_provider_sessions_session_id",
        "idx_agent_provider_sessions_session",
    ),
    (
        "agent_turns",
        "idx_agent_turns_agent_run_id",
        "sqlite_autoindex_agent_turns_2",
    ),
    (
        "execution_process_repo_states",
        "idx_eprs_process_repo",
        "sqlite_autoindex_execution_process_repo_states_2",
    ),
    (
        "workflow_attempts",
        "idx_workflow_attempts_workflow_id",
        "sqlite_autoindex_workflow_attempts_2",
    ),
    (
        "workspace_repos",
        "idx_workspace_repos_lookup",
        "sqlite_autoindex_workspace_repos_2",
    ),
];

async fn keys(pool: &SqlitePool, index: &str) -> Vec<(i64, String, i64, String)> {
    sqlx::query_as(
        "SELECT seqno, name, desc, coll FROM pragma_index_xinfo(?) WHERE key=1 ORDER BY seqno",
    )
    .bind(index)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn assert_retained(pool: &SqlitePool) {
    for (table, removed, retained) in PAIRS {
        let rows = sqlx::query("SELECT name, \"unique\", partial FROM pragma_index_list(?)")
            .bind(table)
            .fetch_all(pool)
            .await
            .unwrap();
        assert!(!rows.iter().any(|r| r.get::<String, _>("name") == removed));
        let row = rows
            .iter()
            .find(|r| r.get::<String, _>("name") == retained)
            .unwrap();
        assert_eq!(row.get::<i64, _>("unique"), 1);
        assert_eq!(row.get::<i64, _>("partial"), 0);
    }
    assert!(
        sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(pool)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("PRAGMA integrity_check")
            .fetch_one(pool)
            .await
            .unwrap(),
        "ok"
    );
}

#[tokio::test]
async fn fresh_database_retains_unique_indexes() {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    db::run_migrations(&pool).await.unwrap();
    assert_retained(&pool).await;
}

#[tokio::test]
async fn upgrade_preserves_keys_queries_and_writes() {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let all = sqlx::migrate!("./migrations");
    Migrator {
        migrations: Cow::Owned(
            all.iter()
                .filter(|m| m.version < 20261126020000)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
    .run(&pool)
    .await
    .unwrap();
    sqlx::query("PRAGMA foreign_keys=ON")
        .execute(&pool)
        .await
        .unwrap();
    for (table, removed, retained) in PAIRS {
        assert_eq!(
            keys(&pool, removed).await,
            keys(&pool, retained).await,
            "{table}"
        );
        let flags: (i64, i64) =
            sqlx::query_as("SELECT \"unique\", partial FROM pragma_index_list(?) WHERE name=?")
                .bind(table)
                .bind(removed)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(flags, (0, 0));
    }
    sqlx::raw_sql(FIXTURE).execute(&pool).await.unwrap();
    let queries = [
        "SELECT hex(id) FROM agent_provider_sessions WHERE session_id=X'03'",
        "SELECT hex(id) FROM agent_turns WHERE agent_run_id=X'10'",
        "SELECT hex(id) FROM execution_process_repo_states WHERE execution_process_id=X'08' AND repo_id=X'07'",
        "SELECT hex(id) FROM workflow_attempts WHERE workflow_id=X'0A'",
        "SELECT hex(id) FROM workspace_repos WHERE workspace_id=X'02' AND repo_id=X'07'",
    ];
    let mut before = Vec::new();
    for query in queries {
        before.push(
            sqlx::query_scalar::<_, String>(query)
                .fetch_all(&pool)
                .await
                .unwrap(),
        );
    }
    all.run(&pool).await.unwrap();
    all.run(&pool).await.unwrap();
    assert_retained(&pool).await;
    for ((query, expected), (_, _, retained)) in queries.into_iter().zip(before).zip(PAIRS) {
        assert_eq!(
            sqlx::query_scalar::<_, String>(query)
                .fetch_all(&pool)
                .await
                .unwrap(),
            expected
        );
        let plan = sqlx::query(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {query}")))
            .fetch_all(&pool)
            .await
            .unwrap();
        assert!(
            plan.iter()
                .any(|r| r.get::<String, _>("detail").contains(retained)),
            "{retained}"
        );
    }
    // Distinct primary keys isolate the retained UNIQUE constraints from PK checks.
    for statement in DUPLICATES {
        let error = sqlx::query(statement).execute(&pool).await.unwrap_err();
        assert!(
            error.as_database_error().unwrap().is_unique_violation(),
            "{error}"
        );
    }
    assert!(sqlx::query("INSERT INTO workspace_repos(id,workspace_id,repo_id,target_branch) VALUES(X'EE',X'FF',X'07','main')").execute(&pool).await.unwrap_err().as_database_error().unwrap().is_foreign_key_violation());
    sqlx::raw_sql("UPDATE workspace_repos SET target_branch='updated' WHERE id=X'09'; DELETE FROM execution_processes WHERE id=X'08'; DELETE FROM agent_runs WHERE id=X'10'; DELETE FROM sessions WHERE id=X'03'; DELETE FROM local_issues WHERE id=X'06'; DELETE FROM workspaces WHERE id=X'02';").execute(&pool).await.unwrap();
    for (table, _, _) in PAIRS {
        assert_eq!(
            sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
                "SELECT count(*) FROM {table}"
            )))
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
    }
    assert_retained(&pool).await;
    // Successful inserts must still work after the index removal, too.
    sqlx::raw_sql("DELETE FROM projects WHERE id=X'01'; DELETE FROM repos WHERE id=X'07'; DELETE FROM workflows WHERE id=X'0A';")
        .execute(&pool).await.unwrap();
    sqlx::raw_sql(FIXTURE).execute(&pool).await.unwrap();
    assert_retained(&pool).await;
}

const FIXTURE: &str = r#"
INSERT INTO projects(id,name) VALUES(X'01','fixture');
INSERT INTO workspaces(id,branch) VALUES(X'02','fixture');
INSERT INTO sessions(id,workspace_id) VALUES(X'03',X'02');
INSERT INTO local_project_statuses(id,project_id,name,color,sort_order) VALUES(X'05',X'01','Todo','blue',0);
INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) VALUES(X'06',X'01',1,'TEST-1',X'05','fixture',0);
INSERT INTO repos(id,path,name,display_name) VALUES(X'07','/fixture','fixture','fixture');
INSERT INTO execution_processes(id,session_id,run_reason) VALUES(X'08',X'03','setupscript');
INSERT INTO workspace_repos(id,workspace_id,repo_id,target_branch) VALUES(X'09',X'02',X'07','main');
INSERT INTO workflows(id,name,source,graph_json) VALUES(X'0A','fixture','system','{}');
INSERT INTO workflow_attempts(id,project_id,issue_id,workflow_id,name) VALUES(X'0B',X'01',X'06',X'0A','fixture');
INSERT INTO execution_process_repo_states(id,execution_process_id,repo_id) VALUES(X'0C',X'08',X'07');
INSERT INTO agent_provider_sessions(id,session_id,schema_version,provider_id,runtime_profile_id,provider_session_id,session_reference,observed_at) VALUES(X'0D',X'03',1,'codex','CODEX','fixture','{}','2026-11-26');
INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,status,request_envelope) VALUES(X'10',X'03',X'02',X'11','fixture',X'12',1,1,'CODEX','codex','shared_workspace','/fixture','succeeded','{}');
INSERT INTO agent_turns(id,agent_run_id,request_id,intent,input_message) VALUES(X'13',X'10',X'14','initial','fixture');
"#;

const DUPLICATES: [&str; 5] = [
    "INSERT INTO agent_provider_sessions(id,session_id,schema_version,provider_id,runtime_profile_id,provider_session_id,session_reference,observed_at) VALUES(X'EE',X'03',1,'claude','CLAUDE','different','{}','2026-11-26')",
    "INSERT INTO agent_turns(id,agent_run_id,request_id,turn_number,intent,input_message) VALUES(X'EE',X'10',X'EF',2,'follow_up','fixture')",
    "INSERT INTO execution_process_repo_states(id,execution_process_id,repo_id) VALUES(X'EE',X'08',X'07')",
    "INSERT INTO workflow_attempts(id,project_id,issue_id,workflow_id,name) VALUES(X'EE',X'01',X'06',X'0A','duplicate')",
    "INSERT INTO workspace_repos(id,workspace_id,repo_id,target_branch) VALUES(X'EE',X'02',X'07','other')",
];
