use std::ffi::{c_char, c_int};

use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool};
use uuid::Uuid;

/// sqlite-vec 0.1.7 compiles with SQLITE_CORE, so this entry point calls the
/// same bundled SQLite symbols as SQLx and needs no extension loader or API
/// dispatch table.
pub async fn register_vector_extension(conn: &mut SqliteConnection) -> Result<(), sqlx::Error> {
    type Init = unsafe extern "C" fn(
        *mut libsqlite3_sys::sqlite3,
        *mut *mut c_char,
        *const libsqlite3_sys::sqlite3_api_routines,
    ) -> c_int;

    let mut conn = conn.lock_handle().await?;
    let mut error = std::ptr::null_mut();
    // SAFETY: sqlite-vec's Rust binding erases the parameters and return
    // value. This is the exact upstream C signature; lock_handle grants
    // exclusive access to the live connection for the call.
    let code = unsafe {
        let init: Init = std::mem::transmute(sqlite_vec::sqlite3_vec_init as *const ());
        let code = init(conn.as_raw_handle().as_ptr(), &mut error, std::ptr::null());
        libsqlite3_sys::sqlite3_free(error.cast());
        code
    };
    if code != libsqlite3_sys::SQLITE_OK {
        return Err(sqlx::Error::Protocol(format!(
            "sqlite-vec initialization returned {code}"
        )));
    }
    Ok(())
}

#[derive(Debug, sqlx::FromRow)]
pub struct EmbeddingIssue {
    pub id: Uuid,
    pub title: String,
    pub description: Option<String>,
    key: i64,
}

impl EmbeddingIssue {
    pub fn content_hash(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update((self.title.len() as u64).to_le_bytes());
        hash.update(self.title.as_bytes());
        if let Some(description) = &self.description {
            hash.update([1]);
            hash.update(description.as_bytes());
        } else {
            hash.update([0]);
        }
        hash.finalize().into()
    }
}

pub async fn pending(
    pool: &SqlitePool,
    after: Option<Uuid>,
    fingerprint: &str,
) -> Result<Option<EmbeddingIssue>, sqlx::Error> {
    sqlx::query_as(
        "SELECT i.id, i.title, i.description, k.key
         FROM local_issues i JOIN issue_search_keys k ON k.issue_id = i.id
         WHERE i.id > ? AND NOT EXISTS (
             SELECT 1 FROM issue_embedding_index e
             WHERE e.issue_id = i.id AND e.model_fingerprint = ?
         )
         ORDER BY i.id LIMIT 1",
    )
    .bind(
        after
            .as_ref()
            .map_or(&[][..], |id| id.as_bytes().as_slice()),
    )
    .bind(fingerprint)
    .fetch_optional(pool)
    .await
}

pub async fn counts(pool: &SqlitePool, fingerprint: &str) -> Result<(i64, i64), sqlx::Error> {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM local_issues),
                (SELECT count(*) FROM issue_embedding_index WHERE model_fingerprint = ?)",
    )
    .bind(fingerprint)
    .fetch_one(pool)
    .await
}

pub async fn clear_outdated(pool: &SqlitePool, fingerprint: &str) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM issue_embedding_index WHERE model_fingerprint <> ?")
        .bind(fingerprint)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn clear(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM issue_embedding_index")
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn save_if_current(
    pool: &SqlitePool,
    issue: &EmbeddingIssue,
    fingerprint: &str,
    content_hash: &[u8; 32],
    chunks: &[Vec<u8>],
) -> Result<bool, sqlx::Error> {
    if chunks.is_empty() {
        return Err(sqlx::Error::Protocol(
            "An embedding index requires a complete chunk set".into(),
        ));
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM local_issues i JOIN issue_search_keys k ON k.issue_id = i.id
            WHERE i.id = ? AND k.key = ? AND i.title = ? AND i.description IS ?
        )",
    )
    .bind(issue.id)
    .bind(issue.key)
    .bind(&issue.title)
    .bind(&issue.description)
    .fetch_one(&mut *tx)
    .await?;
    if !current {
        tx.rollback().await?;
        return Ok(false);
    }

    sqlx::query("DELETE FROM issue_embedding_index WHERE issue_id = ? AND model_fingerprint <> ?")
        .bind(issue.id)
        .bind(fingerprint)
        .execute(&mut *tx)
        .await?;
    let inserted = sqlx::query(
        "INSERT INTO issue_embedding_index (issue_id, content_hash, model_fingerprint)
         VALUES (?, ?, ?) ON CONFLICT (issue_id) DO NOTHING",
    )
    .bind(issue.id)
    .bind(content_hash.as_slice())
    .bind(fingerprint)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if inserted != 0 {
        for (index, vector) in chunks.iter().enumerate() {
            sqlx::query(
                "INSERT INTO issue_embedding_chunks (issue_id, chunk_index, embedding)
                 VALUES (?, ?, ?)",
            )
            .bind(issue.id)
            .bind(index as i64)
            .bind(vector)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    Ok(inserted != 0)
}

#[cfg(test)]
mod tests {
    use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

    use super::*;

    fn vector(dimension: usize) -> Vec<u8> {
        (0..384)
            .flat_map(|i| (if i == dimension { 1.0_f32 } else { 0.0 }).to_ne_bytes())
            .collect()
    }

    #[tokio::test]
    async fn exact_distance_on_pooled_connections_and_atomic_index_lifecycle() {
        let directory = tempfile::tempdir().unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .after_connect(|conn, _| Box::pin(register_vector_extension(conn)))
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(directory.path().join("vectors.sqlite"))
                    .create_if_missing(true)
                    .journal_mode(SqliteJournalMode::Wal),
            )
            .await
            .unwrap();
        sqlx::query("CREATE TABLE local_issues (id BLOB NOT NULL PRIMARY KEY, title TEXT NOT NULL, description TEXT, archived INTEGER NOT NULL DEFAULT 0)")
            .execute(&pool).await.unwrap();
        sqlx::raw_sql(include_str!(
            "../migrations/20261127000000_issue_search_fts.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(include_str!(
            "../migrations/20261127000001_issue_embeddings.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        let mut first = pool.acquire().await.unwrap();
        let mut second = pool.acquire().await.unwrap();
        for conn in [&mut first, &mut second] {
            let (exact, orthogonal): (f64, f64) =
                sqlx::query_as("SELECT vec_distance_cosine(?1,?1), vec_distance_cosine(?1,?2)")
                    .bind(vector(0))
                    .bind(vector(1))
                    .fetch_one(&mut **conn)
                    .await
                    .unwrap();
            assert_eq!((exact, orthogonal), (0.0, 1.0));
        }
        drop((first, second));

        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO local_issues (id,title,description) VALUES (?,'current','body')")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        let snapshot = pending(&pool, None, "model-a").await.unwrap().unwrap();
        assert_eq!(counts(&pool, "model-a").await.unwrap(), (1, 0));
        assert!(pending(&pool, Some(id), "model-a").await.unwrap().is_none());
        let hash = snapshot.content_hash();
        assert!(
            save_if_current(&pool, &snapshot, "model-a", &hash, &[vector(0), vec![]])
                .await
                .is_err()
        );
        assert_eq!(counts(&pool, "model-a").await.unwrap(), (1, 0));
        assert_eq!(chunk_count(&pool).await, 0);
        assert!(
            save_if_current(&pool, &snapshot, "model-a", &hash, &[vector(0), vector(1)])
                .await
                .unwrap()
        );
        assert_eq!(chunk_count(&pool).await, 2);
        assert!(pending(&pool, None, "model-a").await.unwrap().is_none());
        assert_eq!(counts(&pool, "model-b").await.unwrap(), (1, 0));
        assert_eq!(
            pending(&pool, None, "model-b").await.unwrap().unwrap().id,
            id
        );

        sqlx::query("UPDATE local_issues SET archived=1, title=title, description=description")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(counts(&pool, "model-a").await.unwrap(), (1, 1));
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("UPDATE local_issues SET description='other'")
            .execute(&mut *tx)
            .await
            .unwrap();
        let inside: i64 = sqlx::query_scalar("SELECT count(*) FROM issue_embedding_chunks")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(inside, 0);
        assert_eq!(counts(&pool, "model-a").await.unwrap(), (1, 1));
        tx.rollback().await.unwrap();
        assert_eq!(chunk_count(&pool).await, 2);

        sqlx::query("UPDATE local_issues SET description=NULL")
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            !save_if_current(&pool, &snapshot, "model-a", &hash, &[vector(2)])
                .await
                .unwrap()
        );
        assert_eq!(counts(&pool, "model-a").await.unwrap(), (1, 0));
        assert_eq!(chunk_count(&pool).await, 0);
        let newest = pending(&pool, None, "model-b").await.unwrap().unwrap();
        assert_ne!(newest.content_hash(), hash);
        assert!(
            save_if_current(
                &pool,
                &newest,
                "model-b",
                &newest.content_hash(),
                &[vector(2)]
            )
            .await
            .unwrap()
        );
        clear_outdated(&pool, "model-c").await.unwrap();
        assert_eq!(chunk_count(&pool).await, 0);
        assert!(
            save_if_current(
                &pool,
                &newest,
                "model-c",
                &newest.content_hash(),
                &[vector(2)]
            )
            .await
            .unwrap()
        );
        sqlx::query("DELETE FROM local_issues WHERE id=?")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(counts(&pool, "model-c").await.unwrap(), (0, 0));
        assert_eq!(chunk_count(&pool).await, 0);
        assert!(
            !save_if_current(
                &pool,
                &newest,
                "model-c",
                &newest.content_hash(),
                &[vector(2)]
            )
            .await
            .unwrap()
        );
        sqlx::query("INSERT INTO local_issues (id,title) VALUES (?,'current')")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            !save_if_current(
                &pool,
                &newest,
                "model-c",
                &newest.content_hash(),
                &[vector(2)]
            )
            .await
            .unwrap()
        );
        pool.close().await;
    }

    async fn chunk_count(pool: &SqlitePool) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM issue_embedding_chunks")
            .fetch_one(pool)
            .await
            .unwrap()
    }
}
