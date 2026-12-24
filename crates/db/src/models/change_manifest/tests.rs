use utils::change_manifest::SemanticChanges;

use super::*;

async fn fixture() -> (tempfile::TempDir, SqlitePool, Uuid) {
    let temp = tempfile::tempdir().unwrap();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(temp.path().join("db.sqlite"))
                .create_if_missing(true)
                .busy_timeout(std::time::Duration::from_secs(10)),
        )
        .await
        .unwrap();
    crate::run_migrations(&pool).await.unwrap();
    sqlx::query("INSERT INTO workspaces(id,branch) VALUES(?,'fixture')")
        .bind(Uuid::from_u128(1))
        .execute(&pool)
        .await
        .unwrap();
    let repo = Uuid::new_v4();
    (temp, pool, repo)
}

fn event(repo: Uuid, id: Uuid) -> ChangeManifest {
    ChangeManifest {
        version: 1,
        event_id: id,
        repository_id: repo,
        workspace_id: Uuid::from_u128(1),
        task_id: None,
        created_at: chrono::Utc::now(),
        base_commit: "a".repeat(40),
        source_commit: "b".repeat(40),
        target_branch: Some("main".into()),
        changed_paths: vec!["source.rs".into()],
        semantics: SemanticChanges {
            goal: "Preserve intent".into(),
            summary: "fix: fixture".into(),
            ..Default::default()
        },
    }
}

#[tokio::test]
async fn same_run_in_two_repositories_is_distinct_and_immutable_without_event_files() {
    let (_temp, pool, repo) = fixture().await;
    let second = Uuid::new_v4();
    let id = Uuid::new_v4();
    let a = event(repo, id);
    let mut b = event(second, id);
    b.workspace_id = a.workspace_id;
    b.source_commit = "c".repeat(40);
    let (first, duplicate) = tokio::join!(publish_event(&pool, &a), publish_event(&pool, &a));
    first.unwrap();
    duplicate.unwrap();
    publish_event(&pool, &b).await.unwrap();
    assert_eq!(read_event(&pool, repo, id).await.unwrap(), Some(a.clone()));
    assert_eq!(read_event(&pool, second, id).await.unwrap(), Some(b));

    let mut conflict = a.clone();
    conflict.semantics.summary = "different intent".into();
    assert!(publish_event(&pool, &conflict).await.is_err());
    let page = discover_events(&pool, repo, None, 10).await.unwrap();
    assert_eq!(
        page.records[0].url,
        format!("/api/repos/{}/change-manifests/{id}", repo)
    );
}

#[tokio::test]
async fn discovery_pages_past_bad_records_but_strict_readers_reject_them() {
    let (_temp, pool, repo) = fixture().await;
    for number in 1..=3 {
        publish_event(&pool, &event(repo, Uuid::from_u128(number)))
            .await
            .unwrap();
    }
    sqlx::query("UPDATE repository_change_manifests SET payload=json_set(payload,'$.summary','') WHERE id=?")
        .bind(Uuid::from_u128(2)).execute(&pool).await.unwrap();
    let first = discover_events(&pool, repo, None, 1).await.unwrap();
    let second = discover_events(&pool, repo, first.next_after.as_deref(), 1)
        .await
        .unwrap();
    assert_eq!(second.errors.len(), 1);
    let last = discover_events(&pool, repo, second.next_after.as_deref(), 1)
        .await
        .unwrap();
    assert_eq!(last.records[0].event_id, Uuid::from_u128(3));
    assert!(last.next_after.is_none());
    assert!(read_event(&pool, repo, Uuid::from_u128(2)).await.is_err());
    assert!(
        discover_events(&pool, repo, Some("../../"), 10)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn upgrade_keeps_final_events_and_only_clears_idle_obsolete_scopes() {
    use std::borrow::Cow;

    use sqlx::migrate::Migrator;
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let all = sqlx::migrate!("./migrations");
    Migrator {
        migrations: Cow::Owned(
            all.iter()
                .filter(|m| m.version < 20261224200344)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
    .run(&pool)
    .await
    .unwrap();
    let repo = Uuid::new_v4();
    let cm = event(repo, Uuid::new_v4());
    sqlx::query("INSERT INTO repository_coding_runs VALUES(?,?, '{}')")
        .bind(repo)
        .bind(cm.event_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO repository_change_manifests(repository_id,id,workspace_id,payload) VALUES(?,?,?,?)").bind(repo).bind(cm.event_id).bind(cm.workspace_id).bind(sqlx::types::Json(&cm)).execute(&pool).await.unwrap();
    let mut cases = vec![];
    for (kind, error) in [
        ("pending_changes", None),
        ("pending_changes", None),
        ("current_source", None),
        ("pending_changes", Some("unfinished")),
    ] {
        let id = Uuid::new_v4();
        let payload = serde_json::json!({"version":1,"target_branch":"stable","documentation_mode":"openwiki","output_language":"ja","error":error,"active_sync_scope":{"type":kind}});
        sqlx::query("INSERT INTO repository_wiki_state VALUES(?,?)")
            .bind(id)
            .bind(sqlx::types::Json(&payload))
            .execute(&pool)
            .await
            .unwrap();
        cases.push((id, payload));
    }
    crate::run_migrations(&pool).await.unwrap();
    assert_eq!(
        read_event(&pool, repo, cm.event_id).await.unwrap(),
        Some(cm)
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM pragma_table_info('repository_coding_runs')"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        0
    );
    for (id, mut expected) in cases {
        if expected["error"].is_null() && expected["active_sync_scope"]["type"] == "pending_changes"
        {
            expected
                .as_object_mut()
                .unwrap()
                .remove("active_sync_scope");
        }
        let actual: sqlx::types::Json<serde_json::Value> =
            sqlx::query_scalar("SELECT payload FROM repository_wiki_state WHERE repository_id=?")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(actual.0, expected);
        if expected["error"].is_null() {
            let state = crate::models::repository_wiki::state(&pool, id)
                .await
                .unwrap();
            assert_eq!(state.target_branch.as_deref(), Some("stable"));
            assert_eq!(
                state.active_sync_scope,
                utils::repository_wiki::RepositoryWikiSyncScope::CurrentSource
            );
        }
    }
}
