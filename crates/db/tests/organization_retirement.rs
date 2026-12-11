use std::borrow::Cow;

use sqlite_test_init as _;
use sqlx::{migrate::Migrator, sqlite::SqlitePoolOptions};

const RETIREMENT: i64 = 20261206000000;
const FIXED: &str = "00000000000000000000000000000002";

#[tokio::test]
async fn removes_only_fixed_organization_and_keeps_project_history() {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let all = sqlx::migrate!("./migrations");
    Migrator {
        migrations: Cow::Owned(
            all.iter()
                .filter(|migration| migration.version < RETIREMENT)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
    .run(&pool)
    .await
    .unwrap();

    sqlx::raw_sql(
        r#"
        INSERT INTO projects(id, name, key) VALUES (X'01', 'Active', 'ACTIVE');
        INSERT INTO local_project_metadata(project_id, organization_id, color, sort_order)
            VALUES (X'01', X'03', 'blue', 7);
        INSERT INTO design_note_projects(id, name, organization_id, deleted_at)
            VALUES (X'02', 'Removed', NULL, '2026-01-01');
        INSERT INTO design_notes(id, project_id, title, body, revision, editor, created_at, updated_at)
            VALUES (X'04', X'02', 'Retained note', 'Original body', 1, 'author', '2025-12-01', '2025-12-01');
        INSERT INTO scratch(id, scratch_type, payload)
            VALUES (X'01', 'UI_PREFERENCES',
            '{"type":"UI_PREFERENCES","data":{"selected_org_id":"old","selected_project_id":"p","pet_preferences":{"pet":"selected"},"kanban_project_view_selections":{"p":{"activeViewId":"personal"}}}}');
        "#,
    )
    .execute(&pool)
    .await
    .unwrap();

    for _ in 0..2 {
        let error = db::run_migrations(&pool).await.unwrap_err();
        assert!(
            error.to_string().contains("no_nonlocal_organization"),
            "{error}"
        );
        let applied: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version = ?)")
                .bind(RETIREMENT)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(!applied);
        let columns: String = sqlx::query_scalar(
            "SELECT hex(organization_id) FROM local_project_metadata WHERE project_id = X'01'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!columns.is_empty());
        sqlx::query("UPDATE local_project_metadata SET organization_id = unhex(?)")
            .bind(FIXED)
            .execute(&pool)
            .await
            .unwrap();
        // Once the active row is valid, an unexpected historical value also blocks.
        sqlx::query("UPDATE design_note_projects SET organization_id = X'03'")
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query("UPDATE design_note_projects SET organization_id = NULL")
        .execute(&pool)
        .await
        .unwrap();
    db::run_migrations(&pool).await.unwrap();
    db::run_migrations(&pool).await.unwrap();

    let metadata: (String, String, i64) = sqlx::query_as(
        "SELECT p.key, m.color, m.sort_order FROM projects p JOIN local_project_metadata m ON p.id=m.project_id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(metadata, ("ACTIVE".into(), "blue".into(), 7));
    let history: (String, String, String) = sqlx::query_as(
        "SELECT p.deleted_at, n.body, n.editor FROM design_notes n JOIN design_note_projects p ON n.project_id=p.id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        history,
        ("2026-01-01".into(), "Original body".into(), "author".into())
    );
    let preferences: String = sqlx::query_scalar("SELECT payload FROM scratch")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&preferences).unwrap(),
        serde_json::json!({"type":"UI_PREFERENCES","data":{
            "selected_project_id":"p",
            "pet_preferences":{"pet":"selected"},
            "kanban_project_view_selections":{"p":{"activeViewId":"personal"}}
        }})
    );
    assert!(
        sqlx::query("INSERT INTO projects(id, name, key) VALUES (X'02','Reused','REUSED')")
            .execute(&pool)
            .await
            .is_err()
    );
    for table in ["local_project_metadata", "design_note_projects"] {
        let has_organization: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name = 'organization_id')",
        )
        .bind(table)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!has_organization, "{table}");
    }
    assert!(
        sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&pool)
            .await
            .unwrap()
            .is_empty()
    );
}
