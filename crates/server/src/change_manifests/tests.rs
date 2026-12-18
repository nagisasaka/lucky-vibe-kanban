use db::manifest_search::backfill;
use serde_json::json;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

use super::*;

const PROJECT: Uuid = Uuid::from_u128(1);
const MIGRATION: &str = include_str!("../../../db/migrations/20261217080804_manifest_search.sql");

async fn fixture(dir: &tempfile::TempDir) -> anyhow::Result<SqlitePool> {
    let pool = SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(dir.path().join("history.sqlite"))
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal),
        )
        .await?;
    sqlx::raw_sql(include_str!(
        "../../../db/migrations/20261116000000_change_manifests.sql"
    ))
    .execute(&pool)
    .await?;
    sqlx::query("CREATE TABLE local_issues(id BLOB PRIMARY KEY,project_id BLOB,simple_id TEXT,archived BOOLEAN)")
        .execute(&pool).await?;
    sqlx::query("CREATE INDEX idx_local_issues_project_id ON local_issues(project_id)")
        .execute(&pool)
        .await?;
    sqlx::query("CREATE INDEX idx_local_issues_archive ON local_issues(project_id,archived)")
        .execute(&pool)
        .await?;
    for n in 1..=3 {
        sqlx::query("INSERT INTO local_issues VALUES(?,?,?,1)")
            .bind(Uuid::from_u128(n))
            .bind(Uuid::from_u128(if n == 3 { 2 } else { 1 }))
            .bind(format!("P-{n}"))
            .execute(&pool)
            .await?;
    }
    Ok(pool)
}

fn event(n: u128, issue: u128) -> ChangeManifest {
    serde_json::from_value(json!({
        "version":1,"task_id":Uuid::from_u128(issue),
        "event_id":Uuid::from_u128(n),"workspace_id":Uuid::from_u128(9),
        "repository_id":Uuid::from_u128(1+(n-1)%2),
        "base_commit":"f".repeat(40),"source_commit":"a".repeat(40),
        "created_at":DateTime::<Utc>::from_timestamp(1700000000+((n-1)/8) as i64, 0).unwrap(),
        "changed_paths":["foo.ts"],"goal":"変更確認","summary":"blue",
        "behavioral_changes":["ab","bc",if n<=3 {"希少"} else {"通常"}]
    }))
    .unwrap()
}

pub(crate) async fn publish_fixture(
    pool: &SqlitePool,
    repo: Uuid,
    workspace: Uuid,
    issue: Uuid,
    id: Uuid,
) {
    let mut m = event(1, issue.as_u128());
    m.repository_id = repo;
    m.workspace_id = workspace;
    m.event_id = id;
    let files = utils::repository_memory::RepositoryMemoryStore::paths_for_repository(repo);
    RepositoryMemoryStore::with_artifacts(pool, repo, files)
        .publish_event(&m)
        .await
        .unwrap();
}

async fn import(conn: &mut SqliteConnection, m: &ChangeManifest) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO repository_change_manifests VALUES(?,?,?,?)")
        .bind(m.repository_id)
        .bind(m.event_id)
        .bind(m.workspace_id)
        .bind(serde_json::to_string(m).unwrap())
        .execute(conn)
        .await?;
    Ok(())
}

fn query(words: &[&str]) -> ManifestQuery {
    ManifestQuery {
        keywords: Some(words.iter().map(|w| w.to_string()).collect()),
        ..Default::default()
    }
}

#[tokio::test]
async fn indexed_history_lifecycle() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let pool = fixture(&dir).await?;
    let mut tx = pool.begin().await?;
    for n in 1..=24 {
        import(&mut tx, &event(n, if n <= 3 { 2 } else { 1 })).await?;
    }
    tx.commit().await?;
    sqlx::raw_sql(MIGRATION).execute(&pool).await?;
    backfill(&pool).await?;

    // Publishing writes FTS immediately. Direct imports leave pending keys.
    let m = event(25, 1);
    sqlx::query("CREATE TABLE workspaces(id BLOB PRIMARY KEY)")
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO workspaces VALUES(?)")
        .bind(m.workspace_id)
        .execute(&pool)
        .await?;
    let files = utils::repository_memory::RepositoryMemoryStore::at_artifacts(dir.path())?;
    RepositoryMemoryStore::with_artifacts(&pool, m.repository_id, files)
        .publish_event(&m)
        .await?;
    let mut tx = pool.begin().await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM manifest_search_fts")
            .fetch_one(&mut *tx)
            .await?,
        25
    );
    import(&mut tx, &event(26, 1)).await?;
    import(&mut tx, &event(27, 3)).await?;
    tx.commit().await?;
    let mut tx = loop {
        if let Some(tx) = ready_snapshot(&pool, pool.begin().await?, PROJECT).await? {
            break tx;
        }
    };
    let page = search(
        &mut tx,
        PROJECT,
        query(&["確認", "BLUE"]),
        Selection::default(),
    )
    .await?;
    assert_eq!(page.items.len(), 20);
    assert!(page.has_more);
    // Issue 2 only occurs beyond the first page. The graph must include it.
    let all = search(
        &mut tx,
        PROJECT,
        query(&["確認"]),
        Selection {
            issues_only: true,
            ..Default::default()
        },
    )
    .await?;
    assert_eq!(
        all.issue_ids.unwrap(),
        BTreeSet::from([Uuid::from_u128(1), Uuid::from_u128(2)])
    );
    assert!(
        search(&mut tx, PROJECT, query(&["abc"]), Selection::default())
            .await?
            .items
            .is_empty()
    );
    let next = search(
        &mut tx,
        PROJECT,
        ManifestQuery {
            cursor: page.next_cursor,
            ..query(&["確認", "BLUE"])
        },
        Selection::default(),
    )
    .await?;
    assert_eq!(next.items.len(), 6);
    let keys = page.items.iter().chain(&next.items).map(|item| match item {
        ManifestItem::Summary { fields, .. } => {
            (fields.created_at, fields.repository_id, fields.event_id)
        }
        _ => unreachable!(),
    });
    assert!(keys.is_sorted_by(|a, b| a > b));

    sqlx::query("DELETE FROM repository_change_manifests WHERE id=?")
        .bind(m.event_id)
        .execute(&mut *tx)
        .await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM manifest_search_fts")
            .fetch_one(&mut *tx)
            .await?,
        25
    );
    sqlx::query("DELETE FROM local_issues WHERE id=?")
        .bind(Uuid::from_u128(2))
        .execute(&mut *tx)
        .await?;
    assert!(
        search(&mut tx, PROJECT, query(&["希少"]), Selection::default())
            .await?
            .items
            .is_empty()
    );

    // A bad replacement must fail even a query that otherwise has no hits.
    sqlx::query(
        "UPDATE repository_change_manifests SET payload=json_set(payload,'$.version',99) WHERE id=?",
    )
    .bind(Uuid::from_u128(26))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    assert!(
        ready_snapshot(&pool, pool.begin().await?, PROJECT)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn import_allows_another_writer_between_batches() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let pool = fixture(&dir).await?;
    sqlx::raw_sql(MIGRATION).execute(&pool).await?;
    let mut tx = pool.begin().await?;
    for n in 1..=33 {
        import(&mut tx, &event(n, 1)).await?;
    }
    tx.commit().await?;

    // Reserve a separate connection before repair. Its deferred transaction
    // takes no lock until the first batch has committed.
    let mut writer = pool.begin().await?;
    assert!(
        ready_snapshot(&pool, pool.begin().await?, PROJECT)
            .await?
            .is_none()
    );
    let indexed: i64 = sqlx::query_scalar("SELECT count(*) FROM manifest_search_fts")
        .fetch_one(&mut *writer)
        .await?;
    assert_eq!(indexed, 32);
    import(&mut writer, &event(34, 2)).await?;
    writer.commit().await?;

    assert!(
        ready_snapshot(&pool, pool.begin().await?, PROJECT)
            .await?
            .is_none()
    );
    let mut tx = ready_snapshot(&pool, pool.begin().await?, PROJECT)
        .await?
        .expect("both imports indexed");
    let all = search(
        &mut tx,
        PROJECT,
        query(&["確認"]),
        Selection {
            issues_only: true,
            ..Default::default()
        },
    )
    .await?;
    assert_eq!(
        all.issue_ids.unwrap(),
        BTreeSet::from([Uuid::from_u128(1), Uuid::from_u128(2)])
    );
    Ok(())
}
