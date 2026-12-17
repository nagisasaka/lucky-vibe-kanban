use std::borrow::Cow;

use sqlite_test_init as _;
use sqlx::{Row, sqlite::SqlitePoolOptions};

async fn before(version: i64) -> sqlx::SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let mut old = sqlx::migrate!("./migrations");
    old.migrations = Cow::Owned(
        old.iter()
            .filter(|m| m.version < version)
            .cloned()
            .collect(),
    );
    old.run(&pool).await.unwrap();
    pool
}

#[tokio::test]
async fn cutover_fails_closed_then_preserves_history_and_startup_guards() {
    let pool = before(20261212000000).await;
    sqlx::raw_sql(r#"
        INSERT INTO workspaces(id,branch) VALUES(X'01','fixture');
        INSERT INTO sessions(id,workspace_id) VALUES(X'02',X'01');
        INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,
            schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,status,request_envelope)
            VALUES(X'03',X'02',X'01',X'04','run',X'05',1,1,'CODEX','codex','shared_workspace','/fixture',
                   'succeeded','{"input":{"content":"original"}}');
        INSERT INTO agent_turns(id,agent_run_id,request_id,intent,input_message)
            VALUES(X'06',X'03',X'04','initial','{"content":"original"}');
        INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,attempt_number,mode,
            transport,schema_version,payload_version,capability_snapshot,request_envelope)
            VALUES(X'07',X'03',X'06',X'08','attempt',1,'launch','stdio_cli',1,1,'{}','{}');
        INSERT INTO agent_process_registry(rowid,id,run_attempt_id,workspace_diff_pending,starting_write_attempts)
            VALUES(818,X'09',X'07',1,2);
        INSERT INTO agent_events(rowid,event_id,session_id,agent_run_id,turn_id,run_attempt_id,run_attempt_number,
            sequence,correlation_id,schema_version,payload_version,event_envelope)
            VALUES(717,X'10',X'02',X'03',X'06',X'07',1,1,X'05',1,1,'{"extra":true}');
        INSERT INTO agent_run_usage_snapshots(run_attempt_id,agent_run_id,session_id,run_attempt_number,
            native_sequence,input_tokens,output_tokens,event_json,updated_at)
            VALUES(X'07',X'03',X'02',1,88,10,20,'{"payload":{"type":"token_usage_snapshot","data":{"input_tokens":10,"output_tokens":20}}}',datetime('now'));
    "#).execute(&pool).await.unwrap();

    // Each unsafe case must fail before discarding either copy or any evidence.
    for (change, guard) in [
        (
            "UPDATE agent_turns SET input_message='{}'",
            "turn_inputs_match",
        ),
        (
            "UPDATE agent_run_usage_snapshots SET cached_input_tokens=0",
            "usage_matches",
        ),
        (
            r#"UPDATE agent_events SET event_envelope='{"payload":{"type":"token_usage"}}'"#,
            "no_old_usage",
        ),
        (
            "UPDATE agent_process_registry SET lease_owner='pending', lease_expires_at='later'",
            "unused_registry_columns",
        ),
        (
            "UPDATE agent_process_registry SET host_endpoint='endpoint', host_token='fixture',host_protocol_version=1",
            "current_hosts",
        ),
        (
            "UPDATE agent_process_registry SET kanban_start_at_upgrade='projected'; UPDATE agent_runs SET status='running'",
            "settled_kanban_starts",
        ),
        (
            r#"UPDATE agent_run_attempts SET request_envelope='{"executor_config":{"profile":"codex"}}'"#,
            "current_settings",
        ),
        (
            "INSERT INTO agent_question_answers(question_id,session_id,request_id,actor,answer) VALUES('q',X'02',X'20','member','answer')",
            "identifiable_answers",
        ),
        (
            "INSERT INTO agent_run_state(agent_run_id,state_schema_version,reducer_version,last_run_attempt_id,
                last_run_attempt_number,last_event_sequence,projection_status,state_json)
                VALUES(X'03',1,1,X'07',2,1,'projection_degraded','{}');
             INSERT INTO agent_projection_failures(id,agent_run_id,run_attempt_id,host_event_sequence,error_kind,reason)
                VALUES(X'11',X'03',X'07',1,'non_retryable_projection',
                    'idempotency key retry was reused with different agent event identity or payload')",
            "no_retry_start_collision",
        ),
    ] {
        let mut tx = pool.begin().await.unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(change))
            .execute(&mut *tx)
            .await
            .unwrap();
        let error = sqlx::raw_sql(include_str!(
            "../migrations/20261212000000_converge_agent_runtime.sql"
        ))
        .execute(&mut *tx)
        .await
        .unwrap_err();
        assert!(error.to_string().contains(guard), "{error}");
        tx.rollback().await.unwrap();
    }
    db::run_migrations(&pool).await.unwrap();
    db::run_migrations(&pool).await.unwrap();
    let kept: (i64, String, i64, i64, i64, i64, Option<String>) = sqlx::query_as(
        "SELECT e.rowid, e.event_envelope, u.native_sequence, p.rowid, p.workspace_diff_pending, p.starting_write_attempts, r.execution_mode
         FROM agent_events e JOIN agent_run_usage_snapshots u USING(run_attempt_id)
         JOIN agent_process_registry p USING(run_attempt_id) JOIN agent_runs r ON r.id=e.agent_run_id"
    ).fetch_one(&pool).await.unwrap();
    assert_eq!(kept, (717, r#"{"extra":true}"#.into(), 88, 818, 1, 2, None));
    let plan = sqlx::query("EXPLAIN QUERY PLAN SELECT id FROM agent_run_attempts WHERE agent_run_id=X'03' ORDER BY attempt_number DESC LIMIT 1").fetch_all(&pool).await.unwrap();
    assert!(plan.iter().any(|r| {
        r.get::<String, _>("detail")
            .contains("sqlite_autoindex_agent_run_attempts")
    }));
    sqlx::query("UPDATE agent_run_attempts SET status='cancelled'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT registry_status FROM agent_process_registry")
            .fetch_one(&pool)
            .await
            .unwrap(),
        "not_started"
    );
    assert!(
        sqlx::query("UPDATE agent_process_registry SET last_host_event_sequence=1")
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
    assert_eq!(
        sqlx::query_scalar::<_, String>("PRAGMA integrity_check")
            .fetch_one(&pool)
            .await
            .unwrap(),
        "ok"
    );
}

#[tokio::test]
async fn release_migration_preserves_existing_statuses_and_host_evidence() {
    let pool = before(20261216000000).await;
    sqlx::raw_sql(r#"
        INSERT INTO workspaces(id,branch) VALUES(X'01','fixture');
        INSERT INTO sessions(id,workspace_id) VALUES(X'02',X'01');
        INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,
            schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,status,request_envelope)
            VALUES(X'03',X'02',X'01',X'04','run',X'05',1,1,'CODEX','codex','shared_workspace','/fixture','crashed','{}');
        INSERT INTO agent_turns(id,agent_run_id,request_id,intent) VALUES(X'06',X'03',X'04','initial');
        INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,attempt_number,mode,
            transport,schema_version,payload_version,capability_snapshot,request_envelope,status)
            SELECT randomblob(16),X'03',X'06',randomblob(16),'try-'||value,value,'launch','stdio_cli',1,1,'{}','{}','crashed'
            FROM json_each('[1,2,3]');
        INSERT INTO agent_process_registry(rowid,id,run_attempt_id,registry_status,pid,process_started_at,
            observed_exited_at,exit_code,host_endpoint,host_token,host_pid,host_instance_id,host_protocol_version,
            last_host_event_sequence,launch_requested)
            SELECT 100+n,randomblob(16),id,
                CASE n WHEN 1 THEN 'not_started' WHEN 2 THEN 'exited' ELSE 'reserved' END,
                iif(n=2,123,NULL),iif(n=2,'started',NULL),iif(n=2,'exited',NULL),iif(n=2,17,NULL),
                iif(n=3,'endpoint',NULL),iif(n=3,'token',NULL),iif(n=3,456,NULL),iif(n=3,'instance',NULL),
                iif(n=3,2,NULL),iif(n=3,7,0),n=3
            FROM (SELECT id,attempt_number AS n FROM agent_run_attempts);
        CREATE TEMP TABLE snapshot AS SELECT rowid AS original_rowid,* FROM agent_process_registry;
    "#).execute(&pool).await.unwrap();
    db::run_migrations(&pool).await.unwrap();
    let unchanged: bool = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM agent_process_registry)=3
         AND NOT EXISTS (SELECT * FROM snapshot EXCEPT SELECT rowid,* FROM agent_process_registry)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(unchanged);
    for change in [
        "registry_status='released'",
        "registry_status='released', launch_requested=0, pid=42",
        "registry_status='released', launch_requested=0, observed_exited_at='now'",
        "registry_status='released', launch_requested=0, exit_code=0",
    ] {
        assert!(
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE agent_process_registry SET {change} WHERE rowid=103"
            )))
            .execute(&pool)
            .await
            .is_err(),
            "{change}"
        );
    }
}

#[tokio::test]
async fn async_answer_upgrade_links_only_matching_commands_without_changing_delivery() {
    use uuid::Uuid;

    let pool = before(20261217100807).await;
    sqlx::raw_sql(r#"
        INSERT INTO workspaces(id,branch) VALUES(X'01','fixture');
        INSERT INTO sessions(id,workspace_id) VALUES(X'02',X'01'),(X'12',X'01');
        INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,
            schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,status,request_envelope)
            VALUES(X'03',X'02',X'01',X'04','run',X'05',1,1,'CODEX','codex','shared_workspace','/fixture','running','{}');
        INSERT INTO agent_turns(id,agent_run_id,request_id,intent) VALUES(X'06',X'03',X'04','initial');
    "#).execute(&pool).await.unwrap();
    let attempt = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,attempt_number,mode,
            transport,schema_version,payload_version,capability_snapshot,request_envelope)
            VALUES(?,X'03',X'06',X'08','attempt',1,'launch','stdio_cli',1,1,'{}','{}')")
        .bind(attempt).execute(&pool).await.unwrap();
    let mut expected = vec![];
    for (case, status, failure) in [
        ("old", "delivered", None),
        ("current", "failed", Some("undelivered")),
        ("retry", "failed", Some("unconfirmed")),
        ("pending", "pending", None),
        ("unknown", "delivering", None),
        ("unrelated", "delivered", None),
        ("foreign", "delivered", None),
        ("wrong-attempt", "delivered", None),
    ] {
        let question = format!("{attempt}:質問🔵:{case}:0");
        let original = Uuid::new_v4();
        let answer = "Blue\0青\nLVK question: quoted";
        sqlx::query("INSERT INTO agent_question_answers(question_id,session_id,request_id,actor,answer,result)
            VALUES(?,CASE WHEN ? THEN X'12' ELSE X'02' END,?,'member',?,?)")
            .bind(&question).bind(case=="foreign").bind(original).bind(answer)
            .bind((case=="old").then_some("{}")).execute(&pool).await.unwrap();
        for retry in [false, true] {
            if retry && case != "retry" {
                break;
            }
            let id = if retry { Uuid::new_v4() } else { original };
            let key = if case == "old" {
                format!("question:{question}")
            } else {
                format!("question:{question}:{id}")
            };
            let content = if case == "unrelated" {
                "ordinary".into()
            } else {
                format!(
                    "Question: Choose\nAnswer: {answer}\n\nLVK question: {question}\nLVK question answer: {id}"
                )
            };
            let envelope = serde_json::json!({"command_id":id,"command":{"type":"steer","data":{"content":content}}}).to_string();
            let status = if retry { "delivered" } else { status };
            let failure = if retry { None } else { failure };
            let admitted = match case {
                "old" => None,
                "wrong-attempt" => Some(Uuid::new_v4()),
                _ => Some(attempt),
            };
            sqlx::query("INSERT INTO agent_run_commands(command_id,agent_run_id,idempotency_key,command_schema_version,
                command_envelope,delivery_status,failure_kind,admitted_attempt_id,retry_of) VALUES(?,X'03',?,1,?,?,?,?,?)")
                .bind(id).bind(key).bind(&envelope).bind(status).bind(failure).bind(admitted)
                .bind(retry.then_some(original)).execute(&pool).await.unwrap();
            let linked = !matches!(case, "unrelated" | "foreign" | "wrong-attempt");
            expected.push((
                id,
                linked.then(|| question.clone()),
                status.to_owned(),
                failure.map(str::to_owned),
                envelope,
                admitted,
                retry.then_some(original),
            ));
        }
    }
    let receipts = || {
        sqlx::query_as::<_,(String,Uuid,String,String,Option<String>)>(
        "SELECT question_id,request_id,actor,answer,result FROM agent_question_answers ORDER BY rowid").fetch_all(&pool)
    };
    let saved = receipts().await.unwrap();
    db::run_migrations(&pool).await.unwrap();
    db::run_migrations(&pool).await.unwrap();
    assert_eq!(saved, receipts().await.unwrap());
    type Delivery = (
        Uuid,
        Option<String>,
        String,
        Option<String>,
        String,
        Option<Uuid>,
        Option<Uuid>,
    );
    let actual: Vec<Delivery> = sqlx::query_as(
        "SELECT command_id,question_id,delivery_status,failure_kind,command_envelope,admitted_attempt_id,retry_of FROM agent_run_commands ORDER BY rowid")
        .fetch_all(&pool).await.unwrap();
    assert_eq!(actual, expected);
}
