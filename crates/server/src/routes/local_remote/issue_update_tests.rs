//! File-backed, separate-connection regressions for Issue writer admission.
use std::time::Duration;

use api_types::{Issue, UpdateIssueRequest};
use sqlx::{
    Connection, SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};
use tokio::{
    task::JoinHandle,
    time::{Instant, timeout},
};

use crate::error::ApiError;

struct Fixture {
    pool: SqlitePool,
    issue: Issue,
    destination: uuid::Uuid,
    _directory: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_mode(SqliteJournalMode::Delete).await
    }

    async fn with_mode(mode: SqliteJournalMode) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let database = directory
            .path()
            .canonicalize()
            .unwrap()
            .join("issues.sqlite");
        eprintln!(
            "disposable Issue concurrency DB: {} ({mode:?})",
            database.display()
        );
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&database)
                    .create_if_missing(true)
                    .journal_mode(mode)
                    .synchronous(SqliteSynchronous::Full)
                    // Match DBService's production budget, including the timeout test.
                    .busy_timeout(Duration::from_secs(5)),
            )
            .await
            .unwrap();
        db::run_migrations(&pool).await.unwrap();
        let project = super::create_local_project(
            &pool,
            serde_json::from_value(serde_json::json!({
                "key": "BUSY", "name": "Writer regression", "color": "blue"
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        let statuses = super::list_project_statuses(&pool, project.id)
            .await
            .unwrap();
        let issue = super::create_local_issue(&pool, serde_json::from_value(serde_json::json!({
            "project_id": project.id, "status_id": statuses[0].id,
            "title": "original", "description": "original body", "sort_order": 0, "extension_metadata": {}
        })).unwrap()).await.unwrap();
        Self {
            pool,
            issue,
            destination: statuses[1].id,
            _directory: directory,
        }
    }

    fn update(&self, changes: serde_json::Value) -> JoinHandle<Result<Issue, ApiError>> {
        let pool = self.pool.clone();
        let id = self.issue.id;
        tokio::spawn(async move { super::update_local_issue(&pool, id, change(changes)).await })
    }

    async fn read(&self) -> Issue {
        super::get_local_issue(&self.pool, self.issue.id)
            .await
            .unwrap()
    }

    async fn keyword_matches(&self, term: &str) -> bool {
        let expression = db::issue_search::keyword_match(&[term.into()], false).unwrap();
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM issue_search_fts
             JOIN issue_search_keys k ON k.key=issue_search_fts.rowid
             WHERE k.issue_id=? AND issue_search_fts MATCH ?)",
        )
        .bind(self.issue.id)
        .bind(expression)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }
}

fn change(value: serde_json::Value) -> UpdateIssueRequest {
    serde_json::from_value(value).unwrap()
}

// A writer owns RESERVED before the update begins. DEFERRED can SELECT here,
// then immediately fails its upgrade; IMMEDIATE must wait before reading.
async fn assert_waiting(task: &mut JoinHandle<Result<Issue, ApiError>>) {
    assert!(
        timeout(Duration::from_millis(100), task).await.is_err(),
        "Issue update returned while another connection still reserved the writer"
    );
}

async fn finished(task: JoinHandle<Result<Issue, ApiError>>) -> Result<Issue, ApiError> {
    timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn issue_writer_waits_before_reading_and_preserves_other_fields() {
    for mode in [SqliteJournalMode::Delete, SqliteJournalMode::Wal] {
        let fixture = Fixture::with_mode(mode).await;
        let mut writer = fixture.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        sqlx::query("UPDATE local_issues SET description='other writer body' WHERE id=?")
            .bind(fixture.issue.id)
            .execute(&mut *writer)
            .await
            .unwrap();
        let mut task = fixture.update(serde_json::json!({"title":"saved after wait"}));
        assert_waiting(&mut task).await;
        writer.commit().await.unwrap();
        let saved = finished(task).await.unwrap();
        assert_eq!(saved.title, "saved after wait");
        assert_eq!(saved.description.as_deref(), Some("other writer body"));
        assert_eq!(saved.sort_order, fixture.issue.sort_order);
        assert_eq!(fixture.read().await.title, saved.title);
        assert!(fixture.keyword_matches("saved after wait").await);
        assert!(fixture.keyword_matches("other writer body").await);
        assert!(!fixture.keyword_matches("original").await);
        fixture.pool.close().await;
    }
}

#[tokio::test]
async fn issue_writer_rechecks_revision_and_rejects_unchecked_body() {
    for mode in [SqliteJournalMode::Delete, SqliteJournalMode::Wal] {
        let fixture = Fixture::with_mode(mode).await;
        let version = versions::list(&fixture.pool, fixture.issue.id)
            .await
            .unwrap()
            .current_version_id;
        let mut writer = fixture.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        sqlx::query("UPDATE local_issues SET title='concurrent title', description='concurrent body', updated_at=strftime('%Y-%m-%d %H:%M:%f',julianday(updated_at)+1.0/86400) WHERE id=?")
        .bind(fixture.issue.id).execute(&mut *writer).await.unwrap();
        sqlx::query(
            "UPDATE issue_versions SET description='concurrent body',revision=1 WHERE id=?",
        )
        .bind(version)
        .execute(&mut *writer)
        .await
        .unwrap();
        let pool = fixture.pool.clone();
        let id = fixture.issue.id;
        let revision = fixture.issue.updated_at;
        let mut task = tokio::spawn(async move {
            super::update_local_issue_checked(
                &pool,
                id,
                change(serde_json::json!({"description":"stale checked body","expected_version_id":version,"expected_version_revision":0})),
                Some(revision),
            )
            .await
        });
        assert_waiting(&mut task).await;
        writer.commit().await.unwrap();
        assert!(matches!(finished(task).await, Err(ApiError::Conflict(_))));
        assert_eq!(
            fixture.read().await.description.as_deref(),
            Some("concurrent body")
        );
        assert!(matches!(
            finished(fixture.update(serde_json::json!({"description":"unchecked body"}))).await,
            Err(ApiError::BadRequest(_))
        ));
        let observed = fixture.read().await;
        let last = finished(fixture.update(serde_json::json!({
            "description":"checked UI body", "expected_updated_at":observed.updated_at, "expected_version_id":version,"expected_version_revision":1
        })))
        .await
        .unwrap();
        assert_eq!(last.description.as_deref(), Some("checked UI body"));
        assert_eq!(last.title, "concurrent title");
        fixture.pool.close().await;
    }
}

#[tokio::test]
async fn issue_writer_rechecks_bulk_rank_after_waiting_for_activity() {
    for mode in [SqliteJournalMode::Delete, SqliteJournalMode::Wal] {
        let fixture = Fixture::with_mode(mode).await;
        let mut writer = fixture.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        db::models::issue_order::promote(&mut writer, fixture.issue.id)
            .await
            .unwrap();
        let promoted: f64 = sqlx::query_scalar("SELECT sort_order FROM local_issues WHERE id=?")
            .bind(fixture.issue.id)
            .fetch_one(&mut *writer)
            .await
            .unwrap();
        assert_ne!(promoted, fixture.issue.sort_order);
        let pool = fixture.pool.clone();
        let id = fixture.issue.id;
        let expected = fixture.issue.sort_order;
        // Parse exactly the bulk wire shape before calling its shared helper.
        let request: super::BulkUpdateIssuesRequest = serde_json::from_value(serde_json::json!({
            "updates":[{"id":id,"expected_sort_order":expected,"sort_order":99}]
        }))
        .unwrap();
        let mut task = tokio::spawn(async move {
            let update = request.updates.into_iter().next().unwrap();
            super::update_local_issue_with_order_guard(
                &pool,
                update.id,
                update.changes,
                None,
                update.expected_sort_order,
            )
            .await
        });
        assert_waiting(&mut task).await;
        writer.commit().await.unwrap();
        assert_eq!(finished(task).await.unwrap().sort_order, promoted);
        let moved = super::update_local_issue_with_order_guard(
            &fixture.pool,
            id,
            change(serde_json::json!({"status_id":fixture.destination,"sort_order":99})),
            None,
            Some(expected),
        )
        .await
        .unwrap();
        assert_eq!(moved.status_id, fixture.destination);
        assert_ne!(moved.sort_order, 99.0);
        fixture.pool.close().await;
    }
}

#[tokio::test]
async fn issue_writer_cancelled_while_waiting_does_not_save_later() {
    for mode in [SqliteJournalMode::Delete, SqliteJournalMode::Wal] {
        let fixture = Fixture::with_mode(mode).await;
        let writer = fixture.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let mut task = fixture.update(serde_json::json!({"title":"cancelled"}));
        assert_waiting(&mut task).await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        writer.rollback().await.unwrap();
        // Drain both connection workers, including a cancelled BEGIN and its
        // driver's rollback, before asserting the final state or reusing the pool.
        let mut first = fixture.pool.acquire().await.unwrap();
        let mut second = fixture.pool.acquire().await.unwrap();
        first.ping().await.unwrap();
        second.ping().await.unwrap();
        drop((first, second));
        assert_eq!(fixture.read().await.title, "original");
        assert_eq!(
            finished(fixture.update(serde_json::json!({"title":"next update"})))
                .await
                .unwrap()
                .title,
            "next update"
        );
        fixture.pool.close().await;
    }
}

#[tokio::test]
async fn issue_writer_timeout_is_bounded_and_leaves_no_partial_update() {
    for mode in [SqliteJournalMode::Delete, SqliteJournalMode::Wal] {
        let fixture = Fixture::with_mode(mode).await;
        let writer = fixture.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let started = Instant::now();
        let result = timeout(
            Duration::from_secs(10),
            fixture.update(serde_json::json!({"title":"must not save"})),
        )
        .await
        .expect("writer wait exceeded the bounded budget")
        .unwrap();
        assert!(started.elapsed() >= Duration::from_secs(4));
        match result {
            Err(ApiError::Database(sqlx::Error::Database(error))) => {
                assert_eq!(error.code().as_deref(), Some("5"))
            }
            other => panic!("expected SQLite busy after 5s: {other:?}"),
        }
        writer.rollback().await.unwrap();
        assert_eq!(fixture.read().await.title, "original");
        finished(fixture.update(serde_json::json!({"title":"after timeout"})))
            .await
            .unwrap();
        fixture.pool.close().await;
    }
}

#[tokio::test]
async fn issue_writer_rolls_back_body_when_activity_promotion_fails() {
    for mode in [SqliteJournalMode::Delete, SqliteJournalMode::Wal] {
        let fixture = Fixture::with_mode(mode).await;
        let version = versions::list(&fixture.pool, fixture.issue.id)
            .await
            .unwrap()
            .current_version_id;
        // Initial body UPDATE retains rank, then promotion changes it and fails.
        sqlx::query("CREATE TRIGGER fail_promotion BEFORE UPDATE OF sort_order ON local_issues WHEN NEW.sort_order != OLD.sort_order BEGIN SELECT RAISE(ABORT,'fixture promotion failure'); END")
        .execute(&fixture.pool).await.unwrap();
        assert!(
        finished(fixture.update(serde_json::json!({"description":"must roll back", "expected_updated_at":fixture.issue.updated_at,"expected_version_id":version,"expected_version_revision":0})))
            .await
            .is_err()
    );
        let unchanged = fixture.read().await;
        assert_eq!(unchanged.description, fixture.issue.description);
        assert_eq!(unchanged.sort_order, fixture.issue.sort_order);
        assert_eq!(unchanged.updated_at, fixture.issue.updated_at);
        fixture.pool.close().await;
    }
}

use super::issue_versions as versions;

#[tokio::test]
async fn workspace_prefill_uses_one_selected_specification_at_admission() {
    use db::models::requests::CreateAndStartWorkspaceRequest;
    use executors::{
        executors::BaseCodingAgent,
        profile::{ExecutionMode, ExecutorConfig},
    };

    let f = Fixture::new().await;
    let mut executor = ExecutorConfig::new(BaseCodingAgent::Codex);
    executor.execution_mode = Some(ExecutionMode::Code);
    let mut payload: CreateAndStartWorkspaceRequest = serde_json::from_value(serde_json::json!({
        "repos": [],
        "linked_issue": {"remote_project_id": f.issue.project_id, "issue_id": f.issue.id},
            "executor_config": executor,
        "prompt": "original\n\noriginal body",
        "use_saved_issue_prompt": true
    }))
    .unwrap();
    assert!(payload.prompt.contains("original body"));
    let source = versions::list(&f.pool, f.issue.id)
        .await
        .unwrap()
        .current_version_id;
    let new_version = duplicate(&f, source).await;
    versions::edit(
        &f.pool,
        f.issue.id,
        new_version,
        versions::EditVersion {
            description: Some(Some("new body".into())),
            acceptance_criteria: Some("new criteria".into()),
            acceptance_result: Some("archived evidence".into()),
            expected_acceptance_result_updated_at: Some(None),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    crate::routes::issue_goal::prepare_workspace_prompt(&f.pool, &mut payload)
        .await
        .unwrap();
    assert_eq!(
        payload.prompt,
        "original\n\nnew body\n\n## Acceptance Criteria\n\nnew criteria"
    );

    payload.use_saved_issue_prompt = None;
    payload.prompt = "Explicit instructions".into();
    crate::routes::issue_goal::prepare_workspace_prompt(&f.pool, &mut payload)
        .await
        .unwrap();
    assert_eq!(payload.prompt, "Explicit instructions");

    payload.use_saved_issue_prompt = Some(true);
    payload.executor_config.execution_mode = Some(ExecutionMode::Goal);
    crate::routes::issue_goal::prepare_workspace_prompt(&f.pool, &mut payload)
        .await
        .unwrap();
    assert!(payload.prompt.starts_with("Implement the agreed Issue"));
    assert!(!payload.prompt.contains("new body"));
    assert!(!payload.prompt.contains("Explicit instructions"));
}

async fn duplicate(f: &Fixture, source: uuid::Uuid) -> uuid::Uuid {
    let id = uuid::Uuid::new_v4();
    versions::clone_version(&f.pool, f.issue.project_id, f.issue.id, source, id)
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn numbered_versions_copy_and_adopt_without_moving_other_versions() {
    let f = Fixture::new().await;
    let first = versions::list(&f.pool, f.issue.id)
        .await
        .unwrap()
        .current_version_id;
    versions::edit(
        &f.pool,
        f.issue.id,
        first,
        versions::EditVersion {
            acceptance_criteria: Some("original criteria".into()),
            acceptance_result: Some("retained evidence".into()),
            expected_acceptance_result_updated_at: Some(None),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let second = duplicate(&f, first).await;
    versions::edit(
        &f.pool,
        f.issue.id,
        second,
        versions::EditVersion {
            description: Some(Some("new body".into())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let third = duplicate(&f, second).await;
    assert!(f.keyword_matches("new body").await);
    let snapshot = || async {
        let mut conn = f.pool.acquire().await.unwrap();
        let mut rows = Vec::new();
        for id in [first, second, third] {
            rows.push(serde_json::json!(
                versions::detail_on(&mut conn, f.issue.id, id)
                    .await
                    .unwrap()
            ));
        }
        rows
    };
    let before = snapshot().await;
    assert!(matches!(
        versions::edit(
            &f.pool,
            f.issue.id,
            first,
            versions::EditVersion {
                expected_revision: 1,
                description: Some(Some("older edited".into())),
                ..Default::default()
            }
        )
        .await,
        Err(ApiError::Conflict(_))
    ));
    let mut connection = f.pool.acquire().await.unwrap();
    let source = versions::detail_on(&mut connection, f.issue.id, first)
        .await
        .unwrap();
    let copy = versions::detail_on(&mut connection, f.issue.id, second)
        .await
        .unwrap();
    assert_eq!(
        source.acceptance_result.as_deref(),
        Some("retained evidence")
    );
    assert_eq!(
        copy.acceptance_criteria.as_deref(),
        Some("original criteria")
    );
    assert!(copy.acceptance_result.is_none());
    assert!(copy.version.acceptance_result_updated_at.is_none());
    drop(connection);
    let fourth = duplicate(&f, first).await;
    let state = versions::list(&f.pool, f.issue.id).await.unwrap();
    assert_eq!(state.current_version_id, fourth);
    assert_eq!(snapshot().await, before);
    let copy = versions::detail_on(&mut f.pool.acquire().await.unwrap(), f.issue.id, fourth)
        .await
        .unwrap();
    assert_eq!(copy.version.version_number, 4);
    assert_eq!(copy.version.description, source.version.description);
    assert_eq!(copy.acceptance_criteria, source.acceptance_criteria);
    assert!(copy.acceptance_result.is_none());
    assert!(copy.version.acceptance_result_updated_at.is_none());
    assert!(f.keyword_matches("original body").await);
    assert!(!f.keyword_matches("new body").await);
    assert!(!f.keyword_matches("retained evidence").await);
}

#[tokio::test]
async fn concurrent_clones_allocate_consecutive_numbers() {
    let f = Fixture::new().await;
    let source = versions::list(&f.pool, f.issue.id)
        .await
        .unwrap()
        .current_version_id;
    let (second, third) = tokio::join!(duplicate(&f, source), duplicate(&f, source));
    assert_ne!(second, third);
    let state = versions::list(&f.pool, f.issue.id).await.unwrap();
    assert_eq!(
        state
            .versions
            .iter()
            .map(|v| v.version_number)
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(state.current_version_id, state.versions[2].id);
}

#[tokio::test]
async fn named_versions_roll_back_when_integration_reserves_card() {
    let f = Fixture::new().await;
    let first = versions::list(&f.pool, f.issue.id)
        .await
        .unwrap()
        .current_version_id;
    let repo = uuid::Uuid::new_v4();
    sqlx::query("INSERT INTO repos(id,path,name,display_name) VALUES(?,'/version-fixture','fixture','fixture')")
        .bind(repo)
        .execute(&f.pool)
        .await
        .unwrap();
    let run = uuid::Uuid::new_v4();
    sqlx::query("INSERT INTO integration_runs(id,request_key,project_id,repository_id,storage_identity,target_ref,status,payload) VALUES(?, 'version-fixture', ?, ?, '/version-fixture', 'refs/heads/main', 'blocked', '{}')").bind(run).bind(f.issue.project_id).bind(repo).execute(&f.pool).await.unwrap();
    sqlx::query("INSERT INTO integration_reservations(resource_kind,resource_key,run_id) VALUES('card',lower(hex(?)),?)").bind(f.issue.id).bind(run).execute(&f.pool).await.unwrap();
    assert!(
        versions::edit(
            &f.pool,
            f.issue.id,
            first,
            versions::EditVersion {
                expected_revision: 0,
                description: Some(Some("blocked".into())),
                ..Default::default()
            }
        )
        .await
        .is_err()
    );
    assert!(
        versions::clone_version(
            &f.pool,
            f.issue.project_id,
            f.issue.id,
            first,
            uuid::Uuid::new_v4()
        )
        .await
        .is_err()
    );
    let error = super::update_local_issue_checked(
        &f.pool,
        f.issue.id,
        change(serde_json::json!({
            "description":"blocked",
            "expected_version_id":first,
            "expected_version_revision":0,
        })),
        Some(f.issue.updated_at),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        error,
        ApiError::Database(sqlx::Error::Database(error))
            if error.message() == "Card reserved by formal Integration"
    ));
    let after = versions::list(&f.pool, f.issue.id).await.unwrap();
    assert_eq!(after.current_version_id, first);
    assert_eq!(after.versions.len(), 1);
    assert_eq!(after.versions[0].revision, 0);
    assert_eq!(after.versions[0].version_number, 1);
    assert_eq!(after.versions[0].description, f.issue.description);
    assert_eq!(f.read().await.updated_at, f.issue.updated_at);
    assert_eq!(f.read().await.description, f.issue.description);
    versions::edit(
        &f.pool,
        f.issue.id,
        first,
        versions::EditVersion {
            acceptance_result: Some("retrospective".into()),
            expected_acceptance_result_updated_at: Some(None),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(f.read().await.updated_at, f.issue.updated_at);
}

#[tokio::test]
async fn named_versions_migrate_existing_body_losslessly() {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    // Minimal historical shape proves the migration preserves nullable bodies,
    // Unicode, whitespace and exact IDs rather than inventing earlier history.
    sqlx::raw_sql(
        "PRAGMA foreign_keys=ON; CREATE TABLE local_issues(id BLOB PRIMARY KEY,description TEXT);",
    )
    .execute(&pool)
    .await
    .unwrap();
    let bodies = [
        None,
        Some(""),
        Some("  合意した仕様\n\ndraft → fix\n末尾  \n"),
    ];
    let mut ids = Vec::new();
    for body in bodies {
        let id = uuid::Uuid::new_v4();
        ids.push(id);
        sqlx::query("INSERT INTO local_issues(id,description) VALUES(?,?)")
            .bind(id)
            .bind(body)
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::raw_sql(include_str!(
        "../../../../db/migrations/20261111220000_issue_versions.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    for (id, body) in ids.iter().zip(bodies) {
        // Read the historical projection. Later migrations add fields that the
        // current API selects but this migration did not yet create.
        let rows: Vec<(uuid::Uuid, Option<String>, i64, uuid::Uuid, i64)> = sqlx::query_as(
            "SELECT v.id,v.description,v.revision,i.current_version_id,i.current_version_revision
             FROM issue_versions v JOIN local_issues i ON i.id=v.issue_id WHERE v.issue_id=?",
        )
        .bind(id)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 1);
        let (version, description, revision, current, selection_revision) = &rows[0];
        assert_eq!(description.as_deref(), body);
        assert_eq!(version, current);
        assert_eq!((*revision, *selection_revision), (0, 0));
    }
    // The circular current-version foreign key must allow ordinary Issue deletion.
    sqlx::query("DELETE FROM local_issues WHERE id=?")
        .bind(ids[0])
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM issue_versions")
            .fetch_one(&pool)
            .await
            .unwrap(),
        2
    );
}

#[tokio::test]
async fn named_versions_parallel_edit_has_one_winner() {
    let f = Fixture::new().await;
    let first = versions::list(&f.pool, f.issue.id)
        .await
        .unwrap()
        .current_version_id;
    let update = |body: &str| versions::EditVersion {
        expected_revision: 0,

        description: Some(Some(body.into())),
        ..Default::default()
    };
    let (a, b) = tokio::join!(
        versions::edit(&f.pool, f.issue.id, first, update("screen A")),
        versions::edit(&f.pool, f.issue.id, first, update("screen B"))
    );
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    assert!(matches!(
        if a.is_err() { a } else { b },
        Err(ApiError::Conflict(_))
    ));
    let state = versions::list(&f.pool, f.issue.id).await.unwrap();
    assert_eq!(state.versions[0].revision, 1);
    assert_eq!(state.versions[0].description, f.read().await.description);
}

#[tokio::test]
async fn issue_revision_survives_lifecycle_clock_regression_and_rejects_stale_version_edits() {
    let f = Fixture::new().await;
    let issue = f.issue.id;
    let original = versions::list(&f.pool, issue).await.unwrap();
    let original_id = original.current_version_id;
    // Force writes to advance the stored revision even though the wall clock
    // is behind. Use the RFC3339 format that Project transfer can write.
    sqlx::query("UPDATE local_issues SET updated_at='2100-01-01T00:00:00.000750+00:00' WHERE id=?")
        .bind(issue)
        .execute(&f.pool)
        .await
        .unwrap();
    let observed_revision = f.read().await.updated_at;
    let next_id = duplicate(&f, original_id).await;
    let selected_revision = f.read().await.updated_at;
    assert!(selected_revision > observed_revision);
    super::issue_archive::unarchive(&f.pool, f.issue.project_id, issue, None)
        .await
        .unwrap();
    let restored_revision = f.read().await.updated_at;
    assert_eq!(
        restored_revision - selected_revision,
        chrono::TimeDelta::milliseconds(1)
    );

    let mut result_edit = serde_json::json!({
        "expected_updated_at": observed_revision,
        "expected_version_id": original_id, "expected_version_revision": 0,
        "expected_acceptance_result_updated_at": null,
        "acceptance_result": "Result belongs to the selected version",
    });
    for stale in [
        serde_json::json!({"expected_updated_at": observed_revision, "expected_version_id": original_id, "expected_version_revision": 0, "description": "Stale body"}),
        serde_json::json!({"expected_updated_at": observed_revision, "expected_version_id": original_id, "expected_version_revision": 0, "acceptance_criteria": "Stale criteria"}),
        result_edit.clone(),
    ] {
        assert!(matches!(
            f.update(stale).await.unwrap(),
            Err(ApiError::Conflict(_))
        ));
    }
    result_edit["expected_updated_at"] = serde_json::json!(restored_revision);
    result_edit["expected_version_id"] = serde_json::json!(next_id);
    let saved = f.update(result_edit).await.unwrap().unwrap();
    assert_eq!(saved.updated_at, restored_revision);
    let mut conn = f.pool.acquire().await.unwrap();
    let before = versions::detail_on(&mut conn, issue, original_id)
        .await
        .unwrap();
    let after = versions::detail_on(&mut conn, issue, next_id)
        .await
        .unwrap();
    assert!(before.acceptance_result.is_none());
    assert_eq!(after.version.description.as_deref(), Some("original body"));
    assert!(after.acceptance_criteria.is_none());
    assert_eq!(
        after.acceptance_result.as_deref(),
        Some("Result belongs to the selected version")
    );
}

#[tokio::test]
async fn acceptance_result_mixed_update_commits_metadata_or_rolls_back_together() {
    let f = Fixture::new().await;
    let issue = f.issue.id;
    let version = versions::list(&f.pool, issue)
        .await
        .unwrap()
        .current_version_id;
    let update = |revision, title, result| {
        serde_json::json!({
            "expected_updated_at": revision,
            "expected_version_id": version,
            "expected_version_revision": 0,
            "expected_acceptance_result_updated_at": null,
            "title": title,
            "acceptance_result": result,
        })
    };
    let before = f.read().await;
    let saved = f
        .update(update(before.updated_at, "Updated title", "Accepted"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.title, "Updated title");
    assert!(saved.updated_at > before.updated_at);
    assert!(matches!(
        f.update(update(
            saved.updated_at,
            "Discarded title",
            "Outdated result"
        ))
        .await
        .unwrap(),
        Err(ApiError::Conflict(_))
    ));
    let unchanged = f.read().await;
    assert_eq!(
        (unchanged.title, unchanged.updated_at),
        (saved.title, saved.updated_at)
    );
    let mut conn = f.pool.acquire().await.unwrap();
    let detail = versions::detail_on(&mut conn, issue, version)
        .await
        .unwrap();
    assert_eq!(detail.acceptance_result.as_deref(), Some("Accepted"));
    assert_eq!(detail.version.revision, 0);
}

#[tokio::test]
async fn autosave_refreshes_only_changed_embedding_sources_and_spec_revision() {
    use db::issue_embedding::{self, DocumentSource, EmbeddedDocument};
    let f = Fixture::new().await;
    let id = f.issue.id;
    let version = versions::list(&f.pool, id)
        .await
        .unwrap()
        .current_version_id;
    let save = |patch| versions::edit(&f.pool, id, version, patch);
    let seed = || async {
        let issue = issue_embedding::pending(&f.pool, None, "fixture")
            .await
            .unwrap()
            .unwrap();
        let docs = issue
            .documents_to_embed()
            .map(|document| EmbeddedDocument {
                source: document.source,
                chunks: vec![vec![0_u8; 1536]],
            })
            .collect::<Vec<_>>();
        assert!(
            issue_embedding::save_if_current(&f.pool, &issue, "fixture", &docs)
                .await
                .unwrap()
        );
        docs.into_iter().map(|doc| doc.source).collect::<Vec<_>>()
    };
    assert_eq!(seed().await.len(), 2);
    save(versions::EditVersion {
        description: Some(Some("original body".into())),
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(
        issue_embedding::pending(&f.pool, None, "fixture")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(f.read().await.updated_at, f.issue.updated_at);

    save(versions::EditVersion {
        acceptance_result: Some("verification".into()),
        expected_acceptance_result_updated_at: Some(None),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(seed().await, [DocumentSource::AcceptanceResult(version)]);
    assert_eq!(f.read().await.updated_at, f.issue.updated_at);

    let started = std::time::Instant::now();
    let mut review_revisions = vec![f.issue.updated_at];
    for (revision, body) in ["first blur", "second blur", "third blur"]
        .into_iter()
        .enumerate()
    {
        save(versions::EditVersion {
            expected_revision: revision as i64,
            description: Some(Some(body.into())),
            ..Default::default()
        })
        .await
        .unwrap();
        review_revisions.push(f.read().await.updated_at);
    }
    assert!(review_revisions.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(seed().await, [DocumentSource::Specification(version)]);
    assert!(
        issue_embedding::pending(&f.pool, None, "fixture")
            .await
            .unwrap()
            .is_none()
    );
    let burst_elapsed = started.elapsed();
    let started = std::time::Instant::now();
    for (revision, body) in ["fourth blur", "fifth blur", "sixth blur"]
        .into_iter()
        .enumerate()
    {
        save(versions::EditVersion {
            expected_revision: 3 + revision as i64,
            description: Some(Some(body.into())),
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(seed().await, [DocumentSource::Specification(version)]);
    }
    eprintln!(
        "AC8: 3 saves then one queue poll: 1 specification source ({burst_elapsed:?} including queue drain); poll after each of 3 saves: 3 sources ({:?}); fixture vectors",
        started.elapsed()
    );
}

#[tokio::test]
async fn number_issue_version_migration_preserves_adopted_id_and_existing_references() {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::raw_sql(
        "CREATE TABLE local_issues(id BLOB PRIMARY KEY,description TEXT);
        INSERT INTO local_issues VALUES (x'01','current snapshot'), (x'02',NULL);",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../../../../db/migrations/20261111220000_issue_versions.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql("ALTER TABLE issue_versions ADD COLUMN acceptance_criteria TEXT;
        ALTER TABLE issue_versions ADD COLUMN acceptance_result TEXT;
        ALTER TABLE issue_versions ADD COLUMN acceptance_result_updated_at TEXT;
        CREATE TABLE historical_refs(version_id BLOB REFERENCES issue_versions(id));
        INSERT INTO historical_refs SELECT current_version_id FROM local_issues;
        INSERT INTO issue_versions(id, issue_id, name, description, revision, acceptance_criteria,
            acceptance_result, acceptance_result_updated_at) VALUES
            (x'03', x'01', 'duplicate', 'earlier kept', 4, 'criterion', 'record', '2026-12-03T00:00:00.000Z'),
            (x'04', x'01', 'duplicate', 'later kept', 5, NULL, NULL, '2026-12-03T00:00:00.001Z');")
        .execute(&pool).await.unwrap();
    let rows = |conn: &SqlitePool| {
        let pool = conn.clone();
        async move {
            sqlx::query_as::<_, (Vec<u8>, Option<String>, i64, Option<String>, Option<String>, Option<String>)>(
                "SELECT id,description,revision,acceptance_criteria,acceptance_result,acceptance_result_updated_at FROM issue_versions ORDER BY id",
            ).fetch_all(&pool).await.unwrap()
        }
    };
    let prior = rows(&pool).await;
    let old_predecessors: Vec<Option<Vec<u8>>> = sqlx::query_scalar("SELECT
        (SELECT v.id FROM issue_versions v WHERE v.issue_id=i.id AND v.rowid<
        (SELECT rowid FROM issue_versions WHERE id=i.current_version_id) ORDER BY v.rowid DESC LIMIT 1)
        FROM local_issues i ORDER BY i.id").fetch_all(&pool).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::raw_sql(include_str!(
        "../../../../db/migrations/20261204000000_number_issue_versions.sql"
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(prior, rows(&pool).await);
    let new_predecessors: Vec<Option<Vec<u8>>> = sqlx::query_scalar("SELECT
        (SELECT v.id FROM issue_versions v WHERE v.issue_id=i.id AND v.version_number<
        (SELECT version_number FROM issue_versions WHERE id=i.current_version_id) ORDER BY v.version_number DESC LIMIT 1)
        FROM local_issues i ORDER BY i.id").fetch_all(&pool).await.unwrap();
    assert_eq!(
        old_predecessors
            .iter()
            .zip(&new_predecessors)
            .filter(|(old, new)| old != new)
            .count(),
        1
    );
    assert_eq!(new_predecessors[0], Some(vec![4]));
    let inconsistent: i64 = sqlx::query_scalar("SELECT count(*) FROM local_issues i
        WHERE i.current_version_id NOT IN (SELECT version_id FROM historical_refs)
        OR i.current_version_id IS NOT (SELECT id FROM issue_versions WHERE issue_id=i.id ORDER BY version_number DESC LIMIT 1)")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(inconsistent, 0);
    assert!(
        sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&pool)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn public_events_describe_only_committed_current_issue_changes() {
    use db::domain_events::Detail;
    let f = Fixture::new().await;
    let (_guard, mut recv) = crate::outbound::observe(&f.pool);
    let id = f.issue.id;
    let first = versions::list(&f.pool, id)
        .await
        .unwrap()
        .current_version_id;
    let parent=super::create_local_issue(&f.pool,serde_json::from_value(serde_json::json!({
        "project_id":f.issue.project_id,"status_id":f.issue.status_id,"title":"parent","sort_order":0,"extension_metadata":{}
    })).unwrap()).await.unwrap();
    assert_eq!(recv.try_recv().unwrap().name(), "issue.created");
    super::update_local_issue(
        &f.pool,
        id,
        UpdateIssueRequest {
            title: Some("original".into()),
            sort_order: Some(17.),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    versions::edit(
        &f.pool,
        id,
        first,
        versions::EditVersion {
            acceptance_result: Some("evidence".into()),
            expected_acceptance_result_updated_at: Some(None),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let second = duplicate(&f, first).await;
    versions::edit(
        &f.pool,
        id,
        second,
        versions::EditVersion {
            description: Some(Some("past version".into())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(recv.try_recv().unwrap().name(), "issue.updated");
    assert!(recv.try_recv().is_err());
    duplicate(&f, first).await;
    let event = recv.try_recv().unwrap();
    assert!(
        matches!(event.detail,Detail::IssueUpdated{ref changed_fields} if changed_fields==&["description"])
    );
    assert!(!event.mcp_payload().to_string().contains("past version"));
    super::update_local_issue(
        &f.pool,
        id,
        UpdateIssueRequest {
            title: Some("changed".into()),
            parent_issue_id: Some(Some(parent.id)),
            status_id: Some(f.destination),
            priority: Some(Some(api_types::IssuePriority::High)),
            target_date: Some(Some(chrono::Utc::now())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(
        matches!(recv.try_recv().unwrap().detail, Detail::IssueUpdated{changed_fields} if changed_fields==["title","priority","target_date","parent_issue_id"])
    );
    assert!(
        matches!(recv.try_recv().unwrap().detail,Detail::IssueStatusChanged{previous_status_id} if previous_status_id==f.issue.status_id)
    );
    for parent_issue_id in [None, Some(parent.id)] {
        super::update_local_issue(
            &f.pool,
            id,
            UpdateIssueRequest {
                parent_issue_id: Some(parent_issue_id),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(matches!(recv.try_recv().unwrap().detail,
            Detail::IssueUpdated{changed_fields} if changed_fields==["parent_issue_id"]));
    }
    super::delete_local_issue_outcome(&f.pool, parent.id, Some(f.issue.project_id))
        .await
        .unwrap();
    assert!(f.read().await.parent_issue_id.is_none());
    assert!(recv.try_recv().is_err());
    let current = versions::list(&f.pool, id)
        .await
        .unwrap()
        .current_version_id;
    versions::edit(
        &f.pool,
        id,
        current,
        versions::EditVersion {
            acceptance_criteria: Some("new criteria".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(
        matches!(recv.try_recv().unwrap().detail, Detail::IssueUpdated{changed_fields} if changed_fields==["acceptance_criteria"])
    );
    sqlx::query("CREATE TRIGGER reject_title BEFORE UPDATE OF title ON local_issues BEGIN SELECT RAISE(ABORT,'rejected'); END").execute(&f.pool).await.unwrap();
    assert!(
        super::update_local_issue(
            &f.pool,
            id,
            UpdateIssueRequest {
                title: Some("reject".into()),
                ..Default::default()
            }
        )
        .await
        .is_err()
    );
    assert!(recv.try_recv().is_err());
}
