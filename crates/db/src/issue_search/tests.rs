use sqlx::sqlite::SqlitePoolOptions;

use super::*;

const MIGRATION: &str = include_str!("../../migrations/20261127000000_issue_search_fts.sql");

async fn before_migration() -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::raw_sql(
        "PRAGMA foreign_keys=ON;
         CREATE TABLE projects(id INTEGER PRIMARY KEY);
         INSERT INTO projects VALUES(1);
         CREATE TABLE local_issues(
             id BLOB PRIMARY KEY, project_id INTEGER NOT NULL DEFAULT 1
                 REFERENCES projects(id) ON DELETE CASCADE,
             title TEXT NOT NULL, description TEXT, archived INTEGER NOT NULL DEFAULT 0
         );",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool
}

async fn migrate(pool: &SqlitePool) {
    for migration in [
        include_str!("../../migrations/20261111220000_issue_versions.sql"),
        MIGRATION,
        include_str!("../../migrations/20261127000001_issue_embeddings.sql"),
        "CREATE TABLE local_issue_comments (id BLOB PRIMARY KEY, issue_id BLOB NOT NULL
         REFERENCES local_issues(id) ON DELETE CASCADE, message TEXT NOT NULL);",
        include_str!("../../migrations/20261130000000_issue_embedding_sources.sql"),
        include_str!("../../migrations/20261203000000_issue_acceptance_records.sql"),
    ] {
        sqlx::raw_sql(migration).execute(pool).await.unwrap();
    }
}

async fn insert(conn: &mut SqliteConnection, id: Uuid, title: &str, description: Option<&str>) {
    sqlx::query("INSERT INTO local_issues(id,title,description) VALUES(?,?,?)")
        .bind(id)
        .bind(title)
        .bind(description)
        .execute(conn)
        .await
        .unwrap();
}

async fn search(conn: &mut SqliteConnection, terms: &[&str], any: bool) -> Vec<Uuid> {
    let terms: Vec<_> = terms.iter().map(|term| term.to_string()).collect();
    let expression = keyword_match(&terms, any).unwrap();
    sqlx::query_scalar(
        "SELECT k.issue_id FROM issue_search_fts
         JOIN issue_search_keys k ON k.key=issue_search_fts.rowid
         WHERE issue_search_fts MATCH ? ORDER BY k.issue_id",
    )
    .bind(expression)
    .fetch_all(conn)
    .await
    .unwrap()
}

fn normalized(text: &str) -> String {
    text.nfc().flat_map(char::to_lowercase).collect()
}

#[tokio::test]
async fn phrases_match_normalized_literal_substrings() {
    let pool = before_migration().await;
    migrate(&pool).await;
    let docs = [
        ("共有資源管理を廃止", "承認されたSQLiteDBとget_issue"),
        ("ARCHIVE-aI", "cafe\u{301} 🔍𠮷 raw\"' OR *"),
        ("ＤＢ", "unrelated"),
        ("source:DB", "ab--bc--ca \u{0000}終"),
        ("UI 配布", "日本 語 and abca"),
        ("phase ab", "ca across fields"),
        ("ΟΣΑ", "TITLE"),
        ("C2AI\" OR *", "字"),
    ];
    let mut tx = pool.begin().await.unwrap();
    for (index, (title, description)) in docs.iter().enumerate() {
        let id = Uuid::from_u128(index as u128 + 1);
        insert(&mut tx, id, title, Some(description)).await;
        sync(&mut tx, id).await.unwrap();
    }
    tx.commit().await.unwrap();

    let mut conn = pool.acquire().await.unwrap();
    let cases: &[&[&str]] = &[
        &["廃止"],
        &["承認"],
        &["資源管理"],
        &["AI"],
        &["UI"],
        &["DB"],
        &["ＤＢ"],
        &["t_i"],
        &["café"],
        &["FE\u{301}"],
        &["🔍𠮷"],
        &["\"'"],
        &[" OR *"],
        &["日本 語"],
        &["\u{0000}終"],
        &["ΟΣ"],
        &["abca"],
        &["AI", "t_i"],
        &["ＤＢ", "廃止"],
        &["AI", "café", "nonexistent"],
    ];
    for terms in cases {
        for any in [false, true] {
            let expected: Vec<_> = docs
                .iter()
                .enumerate()
                .filter_map(|(index, (title, body))| {
                    let title = normalized(title);
                    let body = normalized(body);
                    let mut matches = terms.iter().map(|term| {
                        let term = normalized(term);
                        title.contains(&term) || body.contains(&term)
                    });
                    let matched = if any {
                        matches.any(|item| item)
                    } else {
                        matches.all(|item| item)
                    };
                    matched.then(|| Uuid::from_u128(index as u128 + 1))
                })
                .collect();
            assert_eq!(search(&mut conn, terms, any).await, expected, "{terms:?}");
        }
    }
}

#[test]
fn rejects_the_entire_request_for_empty_or_short_terms() {
    assert!(matches!(
        keyword_match(&[], false),
        Err(KeywordError::Empty)
    ));
    for any in [false, true] {
        for short_term in ["", "字", "e\u{301}"] {
            assert!(matches!(
                keyword_match(&["valid".into(), short_term.into()], any),
                Err(KeywordError::TooShort { position: 2 })
            ));
        }
    }
    assert_eq!(bigrams("A𠮷"), "000061020bb7");
}

#[tokio::test]
async fn trigger_and_repair_preserve_current_content_and_stable_identity() {
    let pool = before_migration().await;
    let id = Uuid::from_u128(10);
    let empty = Uuid::from_u128(20);
    let mut conn = pool.acquire().await.unwrap();
    insert(&mut conn, id, "old title", Some("old body")).await;
    insert(&mut conn, empty, "字", None).await;
    drop(conn);
    migrate(&pool).await;
    assert_eq!(missing_batch(&pool, 0).await.unwrap().len(), 2);
    assert!(!repair_pass(&pool).await.unwrap());
    assert!(missing_batch(&pool, 0).await.unwrap().is_empty());

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("UPDATE local_issues SET title='discarded' WHERE id=?")
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(search(&mut tx, &["old body"], false).await.is_empty());
    sync(&mut tx, id).await.unwrap();
    assert_eq!(search(&mut tx, &["discarded"], false).await, [id]);
    tx.rollback().await.unwrap();

    let mut conn = pool.acquire().await.unwrap();
    assert_eq!(search(&mut conn, &["old body"], false).await, [id]);
    assert!(search(&mut conn, &["discarded"], false).await.is_empty());
    sqlx::query(
        "UPDATE local_issues SET archived=1,title=title,description=description WHERE id=?",
    )
    .bind(id)
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query("VACUUM").execute(&mut *conn).await.unwrap();
    assert_eq!(search(&mut conn, &["old body"], false).await, [id]);
    sqlx::query("UPDATE local_issues SET description='in flight' WHERE id=?")
        .bind(id)
        .execute(&mut *conn)
        .await
        .unwrap();
    assert!(search(&mut conn, &["old body"], false).await.is_empty());
    drop(conn);

    let stale = missing_batch(&pool, 0).await.unwrap().remove(0).encode();
    let old_key = stale.source.key;
    let mut conn = pool.acquire().await.unwrap();
    sqlx::query("UPDATE local_issues SET description='current body' WHERE id=?")
        .bind(id)
        .execute(&mut *conn)
        .await
        .unwrap();
    stale.write(&mut conn).await.unwrap();
    assert!(search(&mut conn, &["in flight"], false).await.is_empty());
    drop(conn);
    assert_eq!(missing_batch(&pool, 0).await.unwrap()[0].key, old_key);
    assert!(!repair_pass(&pool).await.unwrap());

    let mut tx = pool.begin().await.unwrap();
    assert_eq!(search(&mut tx, &["current body"], false).await, [id]);
    sqlx::query("DELETE FROM local_issues WHERE id=?")
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
    insert(&mut tx, id, "replacement", None).await;
    sync(&mut tx, id).await.unwrap();
    assert!(search(&mut tx, &["current body"], false).await.is_empty());
    assert_eq!(search(&mut tx, &["replacement"], false).await, [id]);
    let new_key: i64 = sqlx::query_scalar("SELECT key FROM issue_search_keys WHERE issue_id=?")
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert!(new_key > old_key);
    tx.commit().await.unwrap();

    sqlx::query("INSERT INTO issue_search_fts(issue_search_fts) VALUES('delete-all')")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(missing_batch(&pool, 0).await.unwrap().len(), 2);
    assert!(!repair_pass(&pool).await.unwrap());
    assert!(missing_batch(&pool, 0).await.unwrap().is_empty());
    sqlx::query("DELETE FROM projects")
        .execute(&pool)
        .await
        .unwrap();
    for query in [
        "SELECT COUNT(*) FROM issue_search_keys",
        "SELECT COUNT(*) FROM issue_search_fts",
    ] {
        let count: i64 = sqlx::query_scalar(query).fetch_one(&pool).await.unwrap();
        assert_eq!(count, 0);
    }
}

async fn await_keyword(pool: &SqlitePool, id: Uuid, term: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let mut conn = pool.acquire().await.unwrap();
            if search(&mut conn, &[term], false).await == [id] {
                return;
            }
            drop(conn);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

async fn change_without_index(pool: &SqlitePool, id: Uuid, title: &str) {
    sqlx::query("UPDATE local_issues SET title=? WHERE id=?")
        .bind(title)
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn worker_repairs_on_start_notification_and_periodic_rescan() {
    let pool = before_migration().await;
    migrate(&pool).await;
    let id = Uuid::from_u128(10);
    let mut conn = pool.acquire().await.unwrap();
    insert(&mut conn, id, "initial", None).await;
    drop(conn);

    let worker = tokio::spawn(backfill(pool.clone()));
    await_keyword(&pool, id, "initial").await;
    change_without_index(&pool, id, "notified").await;
    notify(&pool);
    await_keyword(&pool, id, "notified").await;
    worker.abort();
    let _ = worker.await;

    change_without_index(&pool, id, "restart").await;
    let worker_pool = pool.clone();
    let worker = tokio::spawn(async move {
        backfill_with_interval(&worker_pool, Duration::from_millis(25)).await;
    });
    await_keyword(&pool, id, "restart").await;
    change_without_index(&pool, id, "unannounced").await;
    await_keyword(&pool, id, "unannounced").await;
    worker.abort();
    let _ = worker.await;
}

#[tokio::test]
async fn repair_pass_continues_after_a_failed_row_and_retries_it_later() {
    let pool = before_migration().await;
    migrate(&pool).await;
    let failing = Uuid::from_u128(10);
    let healthy = Uuid::from_u128(20);
    let mut conn = pool.acquire().await.unwrap();
    insert(&mut conn, failing, "temporary failure", None).await;
    insert(&mut conn, healthy, "healthy", None).await;
    drop(conn);

    // Substitute a writable test table that can reject one row. SQLite does
    // not allow extra triggers on virtual tables to inject this failure.
    sqlx::raw_sql(
        "DROP TABLE issue_search_fts;
         CREATE TABLE issue_search_fts(rowid INTEGER PRIMARY KEY, title TEXT, description TEXT);
         CREATE TRIGGER inject_index_failure BEFORE INSERT ON issue_search_fts
         WHEN NEW.rowid = 1 BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(repair_pass(&pool).await.unwrap());
    let still_missing = missing_batch(&pool, 0).await.unwrap();
    assert_eq!(still_missing.len(), 1);
    assert_eq!(still_missing[0].issue_id, failing);
    sqlx::query("DROP TRIGGER inject_index_failure")
        .execute(&pool)
        .await
        .unwrap();
    assert!(!repair_pass(&pool).await.unwrap());
    assert!(missing_batch(&pool, 0).await.unwrap().is_empty());
}

#[tokio::test]
async fn acceptance_fields_match_independently_and_follow_the_selected_version() {
    let pool = before_migration().await;
    migrate(&pool).await;
    let issue = Uuid::from_u128(10);
    let draft = Uuid::from_u128(20);
    let mut tx = pool.begin().await.unwrap();
    insert(&mut tx, issue, "title", Some("prefix ab")).await;
    sqlx::query("UPDATE issue_versions SET acceptance_criteria='bc criteria', acceptance_result='evidence checked' WHERE issue_id=?")
        .bind(issue).execute(&mut *tx).await.unwrap();
    sync(&mut tx, issue).await.unwrap();
    assert_eq!(
        search(&mut tx, &["prefix", "criteria", "evidence"], false).await,
        [issue]
    );
    assert!(search(&mut tx, &["abc"], false).await.is_empty());
    sqlx::query("INSERT INTO issue_versions(id,issue_id,name,description,acceptance_criteria,acceptance_result) VALUES(?,?,'Draft','prefix ab','draft conditions','draft evidence')")
        .bind(draft).bind(issue).execute(&mut *tx).await.unwrap();
    assert!(
        search(&mut tx, &["draft conditions"], false)
            .await
            .is_empty()
    );
    sqlx::query("UPDATE local_issues SET current_version_id=? WHERE id=?")
        .bind(draft)
        .bind(issue)
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(search(&mut tx, &["criteria"], false).await.is_empty());
    sync(&mut tx, issue).await.unwrap();
    assert_eq!(
        search(&mut tx, &["draft conditions", "draft evidence"], false).await,
        [issue]
    );
    sqlx::query("UPDATE issue_versions SET acceptance_result=NULL WHERE id=?")
        .bind(draft)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let stale = missing_batch(&pool, 0).await.unwrap().remove(0).encode();
    let mut conn = pool.acquire().await.unwrap();
    sqlx::query("UPDATE issue_versions SET acceptance_criteria=NULL, acceptance_result='new judgment' WHERE id=?")
        .bind(draft).execute(&mut *conn).await.unwrap();
    stale.write(&mut conn).await.unwrap();
    assert!(
        search(&mut conn, &["draft conditions"], false)
            .await
            .is_empty()
    );
    sync(&mut conn, issue).await.unwrap();
    assert!(
        search(&mut conn, &["draft evidence", "draft conditions"], true)
            .await
            .is_empty()
    );
    assert_eq!(search(&mut conn, &["new judgment"], false).await, [issue]);
}
