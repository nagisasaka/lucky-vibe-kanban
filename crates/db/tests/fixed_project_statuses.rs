use std::borrow::Cow;

use serde_json::json;
use sqlx::sqlite::SqlitePoolOptions;
use uuid::{Uuid, uuid};

#[tokio::test]
async fn migration_adopts_confirmed_columns_and_preserves_issues_and_todo_list() {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let current = sqlx::migrate!("./migrations");
    let mut legacy = sqlx::migrate!("./migrations");
    legacy.migrations = Cow::Owned(
        current
            .iter()
            .filter(|m| m.version < 20261129000000)
            .cloned()
            .collect(),
    );
    legacy.run(&pool).await.unwrap();

    let project = Uuid::parse_str("2e066b19-db27-4b8a-943e-ea097aa601c3").unwrap();
    let ready = Uuid::parse_str("a5c46ad0-8877-4a40-92b1-6cf0da2ca939").unwrap();
    let todo = Uuid::parse_str("a5e9a3f7-9ea5-45e1-a6a7-9ca39d0a5078").unwrap();
    let cancelled = uuid!("e07a3c96-db2f-40e7-9c50-e8f671524573");
    let in_progress = uuid!("b0192391-f941-4a3c-b40b-6fa76b7c83e1");
    let in_review = uuid!("6815243e-a734-467f-9d6c-08ed3b16b943");
    let done = uuid!("07ebedbd-0153-4745-8433-616c5612835e");
    let custom = Uuid::new_v4();
    let other_project = Uuid::new_v4();
    for (id, key) in [(project, "LVK"), (other_project, "FIX")] {
        sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'Fixture',?)")
            .bind(id)
            .bind(key)
            .execute(&pool)
            .await
            .unwrap();
    }
    for (id, project_id, name, order, hidden) in [
        (ready, project, "Not Started", 1, false),
        (todo, project, "To Do", 0, false),
        (cancelled, project, "Cancelled", 5, true),
        (in_progress, project, "In Progress", 2, false),
        (in_review, project, "In Review", 3, false),
        (done, project, "Done", 4, false),
        (custom, other_project, "Done", 900, true),
    ] {
        sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order,hidden) VALUES(?,?,?,?,?,?)")
            .bind(id).bind(project_id).bind(name)
            .bind(if id == custom { "145 63% 42%" } else { "custom-color" })
            .bind(order).bind(hidden)
            .execute(&pool).await.unwrap();
    }
    let ready_issue = Uuid::new_v4();
    for (issue, status, number, title, archived) in [
        (ready_issue, ready, 1, "Agreed implementation", true),
        (Uuid::new_v4(), todo, 2, "Investigate", false),
    ] {
        sqlx::query("INSERT INTO local_issues(id,project_id,status_id,issue_number,simple_id,title,description,priority,sort_order,archived)
                     VALUES(?,?,?,?,?,?,'Original body','low',0,?)")
            .bind(issue).bind(project).bind(status).bind(number).bind(format!("LVK-{number}"))
            .bind(title).bind(archived).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO project_todo_counters VALUES(?,1)")
        .bind(project)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO project_todos(id,project_id,number,body,category,completed,issue_id)
                 VALUES(?,?,1,'Independent item','Ideas',1,?)",
    )
    .bind(Uuid::new_v4())
    .bind(project)
    .bind(ready_issue)
    .execute(&pool)
    .await
    .unwrap();

    current.run(&pool).await.unwrap();
    current.run(&pool).await.unwrap();
    for (id, kind, name, hidden) in [
        (ready, "ready", "Ready", false),
        (todo, "todo", "TODO", false),
        (cancelled, "cancelled", "Cancelled", true),
        (in_progress, "in_progress", "In Progress", false),
        (in_review, "in_review", "In Review", false),
        (done, "done", "Done", false),
    ] {
        let row: (String, String, bool) =
            sqlx::query_as("SELECT kind,name,hidden FROM local_project_statuses WHERE id=?")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(row, (kind.into(), name.into(), hidden));
    }
    for project_id in [project, other_project] {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM local_project_statuses WHERE project_id=? AND kind IS NOT NULL",
        )
        .bind(project_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 6);
    }
    let manual: (Option<String>, String, String, i32, bool) = sqlx::query_as(
        "SELECT kind,name,color,sort_order,hidden FROM local_project_statuses WHERE id=?",
    )
    .bind(custom)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        manual,
        (
            None,
            format!("Done (custom {})", custom.simple()),
            "145 63% 42%".into(),
            900,
            true
        )
    );

    let saved: Vec<(String, Uuid, String, String, bool)> = sqlx::query_as(
        "SELECT title,status_id,description,priority,archived FROM local_issues WHERE project_id=? ORDER BY issue_number",
    ).bind(project).fetch_all(&pool).await.unwrap();
    assert_eq!(
        saved,
        vec![
            (
                "Agreed implementation".into(),
                ready,
                "Original body".into(),
                "low".into(),
                true
            ),
            (
                "Investigate".into(),
                todo,
                "Original body".into(),
                "low".into(),
                false
            ),
        ]
    );
    let standalone: (String, String, bool, Uuid) = sqlx::query_as(
        "SELECT body,category,completed,issue_id FROM project_todos WHERE project_id=?",
    )
    .bind(project)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        standalone,
        ("Independent item".into(), "Ideas".into(), true, ready_issue)
    );
}

#[tokio::test]
async fn migration_recovers_run_modes_only_from_persisted_evidence() {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let current = sqlx::migrate!("./migrations");
    let mut legacy = sqlx::migrate!("./migrations");
    legacy.migrations = Cow::Owned(
        current
            .iter()
            .filter(|m| m.version < 20261129000000)
            .cloned()
            .collect(),
    );
    legacy.run(&pool).await.unwrap();

    let workspace = Uuid::new_v4();
    let session = Uuid::new_v4();
    sqlx::query("INSERT INTO workspaces(id,branch) VALUES(?,'fixture')")
        .bind(workspace)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO sessions(id,workspace_id) VALUES(?,?)")
        .bind(session)
        .bind(workspace)
        .execute(&pool)
        .await
        .unwrap();
    let runs = [
        ("codex", "initial", None, Some("accepted"), Some("review")),
        ("codex", "follow_up", None, Some("attempted"), None),
        ("codex", "review", None, None, Some("review")),
        ("codex", "initial", Some("code"), None, Some("code")),
        ("claude_code", "review", None, None, None),
        (
            "claude_code",
            "follow_up",
            Some("review"),
            None,
            Some("review"),
        ),
        ("codex", "follow_up", None, None, None),
    ];
    let mut expected_modes = Vec::new();
    for (provider, intent, mode, receipt, expected) in runs {
        let run = Uuid::new_v4();
        let attempt = Uuid::new_v4();
        let turn = Uuid::new_v4();
        let correlation = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,request_envelope) VALUES(?,?,?,?,?,?,1,1,'fixture',?,'shared_workspace','/fixture',?)")
            .bind(run).bind(session).bind(workspace).bind(Uuid::new_v4()).bind(run.to_string())
            .bind(correlation).bind(provider).bind(json!({"intent": intent}).to_string())
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO agent_turns(id,agent_run_id,request_id,intent,input_message) VALUES(?,?,?,?,'{}')")
            .bind(turn).bind(run).bind(Uuid::new_v4()).bind(intent).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,attempt_number,mode,transport,schema_version,payload_version,capability_snapshot,request_envelope) VALUES(?,?,?,?,?,1,'launch','app_server_jsonrpc',1,1,'{}',?)")
            .bind(attempt).bind(run).bind(turn).bind(Uuid::new_v4()).bind(attempt.to_string())
            .bind(json!({"executor_config": {"execution_mode": mode}}).to_string())
            .execute(&pool).await.unwrap();
        if let Some(status) = receipt {
            let envelope = json!({
                "payload": {"type": "provider_extension", "data": {
                    "provider_namespace": "lvk",
                    "provider_event": "instruction_delivery",
                    "payload": {
                        "route": "thread/start.developerInstructions", "role": "developer", "status": status,
                        "content": concat!(
                            "LVK REVIEW mode: review and investigate the requested target and scope. ",
                            "Product implementation requires a separate explicit instruction."
                        ),
                    },
                }},
            });
            sqlx::query("INSERT INTO agent_events(event_id,session_id,agent_run_id,turn_id,run_attempt_id,run_attempt_number,sequence,correlation_id,schema_version,payload_version,event_envelope) VALUES(?,?,?,?,?,1,1,?,1,1,?)")
                .bind(Uuid::new_v4()).bind(session).bind(run).bind(turn).bind(attempt)
                .bind(correlation).bind(envelope.to_string()).execute(&pool).await.unwrap();
        }
        expected_modes.push((run, expected.map(str::to_owned)));
    }
    current.run(&pool).await.unwrap();
    for (run, expected) in expected_modes {
        let actual: Option<String> =
            sqlx::query_scalar("SELECT execution_mode FROM agent_runs WHERE id=?")
                .bind(run)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(actual, expected, "{run}");
    }
}
