use std::borrow::Cow;

use sqlx::sqlite::SqlitePoolOptions;
use uuid::Uuid;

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
    let cancelled = Uuid::parse_str("e07a3c96-db2f-40e7-9c50-e8f671524573").unwrap();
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
        (custom, other_project, " Done ", 900, true),
    ] {
        sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order,hidden) VALUES(?,?,?,'custom-color',?,?)")
            .bind(id).bind(project_id).bind(name).bind(order).bind(hidden)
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
    let custom_kind: Option<String> =
        sqlx::query_scalar("SELECT kind FROM local_project_statuses WHERE id=?")
            .bind(custom)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(custom_kind.is_none());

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
