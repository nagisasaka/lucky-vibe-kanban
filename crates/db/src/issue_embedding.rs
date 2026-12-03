use std::{
    collections::HashSet,
    ffi::{c_char, c_int},
};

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DocumentSource {
    Title,
    Specification(Uuid),
    Comment(Uuid),
    AcceptanceResult(Uuid),
}

impl DocumentSource {
    const TITLE_KIND: i64 = 0;
    const SPECIFICATION_KIND: i64 = 1;
    const COMMENT_KIND: i64 = 2;
    const ACCEPTANCE_RESULT_KIND: i64 = 3;

    pub fn from_db(kind: i64, id: Option<Uuid>) -> Result<Self, sqlx::Error> {
        match (kind, id) {
            (Self::TITLE_KIND, None) => Ok(Self::Title),
            (Self::SPECIFICATION_KIND, Some(id)) => Ok(Self::Specification(id)),
            (Self::COMMENT_KIND, Some(id)) => Ok(Self::Comment(id)),
            (Self::ACCEPTANCE_RESULT_KIND, Some(id)) => Ok(Self::AcceptanceResult(id)),
            _ => Err(sqlx::Error::Protocol(
                "Invalid Issue embedding source".into(),
            )),
        }
    }

    fn database_key(self) -> (i64, Option<Uuid>) {
        match self {
            Self::Title => (Self::TITLE_KIND, None),
            Self::Specification(id) => (Self::SPECIFICATION_KIND, Some(id)),
            Self::Comment(id) => (Self::COMMENT_KIND, Some(id)),
            Self::AcceptanceResult(id) => (Self::ACCEPTANCE_RESULT_KIND, Some(id)),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct EmbeddingDocument {
    pub source: DocumentSource,
    pub text: String,
}

pub struct EmbeddedDocument {
    pub source: DocumentSource,
    pub chunks: Vec<Vec<u8>>,
}

#[derive(Debug, PartialEq, Eq)]
struct IssueText {
    key: i64,
    selected_version: Option<Uuid>,
    documents: Vec<EmbeddingDocument>,
}

#[derive(Debug)]
pub struct EmbeddingIssue {
    pub id: Uuid,
    text: IssueText,
    reusable: HashSet<DocumentSource>,
}

impl EmbeddingIssue {
    pub fn documents_to_embed(&self) -> impl Iterator<Item = &EmbeddingDocument> {
        self.text
            .documents
            .iter()
            .filter(|document| !self.reusable.contains(&document.source))
    }

    pub fn content_hash(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"issue-embedding-documents-v1");
        if let Some(version) = self.text.selected_version {
            hash.update([1]);
            hash.update(version.as_bytes());
        } else {
            hash.update([0]);
        }
        for document in &self.text.documents {
            let (kind, id) = document.source.database_key();
            hash.update(kind.to_le_bytes());
            if let Some(id) = id {
                hash.update(id.as_bytes());
            }
            hash.update((document.text.len() as u64).to_le_bytes());
            hash.update(document.text.as_bytes());
        }
        hash.finalize().into()
    }
}

#[derive(sqlx::FromRow)]
struct IssueDocumentFields {
    key: i64,
    title: String,
    current_version_id: Option<Uuid>,
    description: Option<String>,
    acceptance_criteria: Option<String>,
    acceptance_result: Option<String>,
}

async fn read_text(
    conn: &mut SqliteConnection,
    id: Uuid,
) -> Result<Option<IssueText>, sqlx::Error> {
    let base = sqlx::query_as::<_, IssueDocumentFields>(
        "SELECT k.key, i.title, i.current_version_id, v.description,
                v.acceptance_criteria, v.acceptance_result
         FROM local_issues i JOIN issue_search_keys k ON k.issue_id = i.id
         LEFT JOIN issue_versions v ON v.id = i.current_version_id AND v.issue_id = i.id
         WHERE i.id = ?",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(fields) = base else {
        return Ok(None);
    };
    let mut documents = vec![EmbeddingDocument {
        source: DocumentSource::Title,
        text: fields.title,
    }];
    if let Some(id) = fields.current_version_id {
        let mut specification = fields.description.filter(|text| !text.trim().is_empty());
        if let Some(criteria) = fields
            .acceptance_criteria
            .filter(|text| !text.trim().is_empty())
        {
            let text = specification.get_or_insert_with(String::new);
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str("## Acceptance Criteria\n\n");
            text.push_str(&criteria);
        }
        if let Some(text) = specification {
            documents.push(EmbeddingDocument {
                source: DocumentSource::Specification(id),
                text,
            });
        }
        if let Some(text) = fields
            .acceptance_result
            .filter(|text| !text.trim().is_empty())
        {
            documents.push(EmbeddingDocument {
                source: DocumentSource::AcceptanceResult(id),
                text,
            });
        }
    }
    let comments: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, message FROM local_issue_comments WHERE issue_id = ? ORDER BY id",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    documents.extend(
        comments
            .into_iter()
            .filter(|(_, text)| !text.trim().is_empty())
            .map(|(id, text)| EmbeddingDocument {
                source: DocumentSource::Comment(id),
                text,
            }),
    );
    Ok(Some(IssueText {
        key: fields.key,
        selected_version: fields.current_version_id,
        documents,
    }))
}

async fn cached_sources(
    conn: &mut SqliteConnection,
    id: Uuid,
    fingerprint: &str,
) -> Result<HashSet<DocumentSource>, sqlx::Error> {
    let sources: Vec<(i64, Option<Uuid>)> = sqlx::query_as(
        "SELECT DISTINCT c.source_kind, c.source_id FROM issue_embedding_chunks c
         JOIN issue_embedding_index e ON e.issue_id = c.issue_id
         WHERE c.issue_id = ? AND e.model_fingerprint = ?",
    )
    .bind(id)
    .bind(fingerprint)
    .fetch_all(conn)
    .await?;
    sources
        .into_iter()
        .map(|(kind, id)| DocumentSource::from_db(kind, id))
        .collect()
}

pub async fn pending(
    pool: &SqlitePool,
    after: Option<Uuid>,
    fingerprint: &str,
) -> Result<Option<EmbeddingIssue>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let id: Option<Uuid> = sqlx::query_scalar(
        "SELECT i.id FROM local_issues i JOIN issue_search_keys k ON k.issue_id = i.id
         WHERE i.id > ? AND NOT EXISTS (
             SELECT 1 FROM issue_embedding_index e
             WHERE e.issue_id = i.id AND e.model_fingerprint = ? AND e.complete = 1
         )
         ORDER BY i.id LIMIT 1",
    )
    .bind(
        after
            .as_ref()
            .map_or(&[][..], |id| id.as_bytes().as_slice()),
    )
    .bind(fingerprint)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(id) = id else {
        return Ok(None);
    };
    let text = read_text(&mut tx, id)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    let reusable = cached_sources(&mut tx, id, fingerprint).await?;
    tx.commit().await?;
    Ok(Some(EmbeddingIssue { id, text, reusable }))
}

pub async fn counts(pool: &SqlitePool, fingerprint: &str) -> Result<(i64, i64), sqlx::Error> {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM local_issues),
                (SELECT count(*) FROM issue_embedding_index WHERE model_fingerprint = ? AND complete = 1)",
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
    documents: &[EmbeddedDocument],
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if read_text(&mut tx, issue.id).await?.as_ref() != Some(&issue.text) {
        return Ok(false);
    }

    let complete: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM issue_embedding_index
         WHERE issue_id = ? AND model_fingerprint = ? AND complete = 1)",
    )
    .bind(issue.id)
    .bind(fingerprint)
    .fetch_one(&mut *tx)
    .await?;
    if complete {
        return Ok(false);
    }

    sqlx::query("DELETE FROM issue_embedding_index WHERE issue_id = ? AND model_fingerprint <> ?")
        .bind(issue.id)
        .bind(fingerprint)
        .execute(&mut *tx)
        .await?;
    let mut available = cached_sources(&mut tx, issue.id, fingerprint).await?;
    // A cache reset after inference may have discarded a reused document.
    // Replan rather than publishing a partially populated Issue.
    if !issue.reusable.is_subset(&available) {
        return Ok(false);
    }
    let hash = issue.content_hash();
    sqlx::query(
        "INSERT INTO issue_embedding_index (issue_id, content_hash, model_fingerprint, complete)
         VALUES (?, ?, ?, 0) ON CONFLICT (issue_id) DO UPDATE SET content_hash=excluded.content_hash",
    )
    .bind(issue.id)
    .bind(hash.as_slice())
    .bind(fingerprint)
    .execute(&mut *tx)
    .await?;

    let mut next_index: i64 = sqlx::query_scalar(
        "SELECT coalesce(max(chunk_index) + 1, 0) FROM issue_embedding_chunks WHERE issue_id = ?",
    )
    .bind(issue.id)
    .fetch_one(&mut *tx)
    .await?;
    for document in documents {
        let (kind, source_id) = document.source.database_key();
        if document.chunks.is_empty() || !available.insert(document.source) {
            return Err(sqlx::Error::Protocol(
                "Expected new, non-empty Issue embedding document".into(),
            ));
        }
        for vector in &document.chunks {
            sqlx::query(
                "INSERT INTO issue_embedding_chunks
                    (issue_id, chunk_index, embedding, source_kind, source_id)
                 VALUES (?, ?, ?, ?, ?)",
            )
            .bind(issue.id)
            .bind(next_index)
            .bind(vector)
            .bind(kind)
            .bind(source_id)
            .execute(&mut *tx)
            .await?;
            next_index += 1;
        }
    }
    let expected: HashSet<_> = issue
        .text
        .documents
        .iter()
        .map(|document| document.source)
        .collect();
    if available != expected {
        return Err(sqlx::Error::Protocol(
            "Incomplete Issue embedding document set".into(),
        ));
    }
    sqlx::query("UPDATE issue_embedding_index SET complete = 1 WHERE issue_id = ?")
        .bind(issue.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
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
        sqlx::raw_sql(include_str!(
            "../migrations/20261111220000_issue_versions.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("CREATE TABLE local_issue_comments (
            id BLOB PRIMARY KEY, issue_id BLOB NOT NULL REFERENCES local_issues(id) ON DELETE CASCADE,
            message TEXT NOT NULL
        )")
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(include_str!(
            "../migrations/20261130000000_issue_embedding_sources.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        assert_acceptance_migration_preserves_vectors(&pool).await;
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
        let title = DocumentSource::Title;
        let specification = DocumentSource::Specification(snapshot.text.selected_version.unwrap());
        assert_eq!(
            plan(&snapshot),
            [(title, "current"), (specification, "body")]
        );
        assert_eq!(counts(&pool, "model-a").await.unwrap(), (1, 0));
        assert!(pending(&pool, Some(id), "model-a").await.unwrap().is_none());
        let hash = snapshot.content_hash();
        assert!(
            save_if_current(
                &pool,
                &snapshot,
                "model-a",
                &[
                    EmbeddedDocument {
                        source: title,
                        chunks: vec![vector(0)]
                    },
                    EmbeddedDocument {
                        source: specification,
                        chunks: vec![vec![]]
                    },
                ]
            )
            .await
            .is_err()
        );
        assert_eq!(counts(&pool, "model-a").await.unwrap(), (1, 0));
        assert_eq!(chunk_count(&pool).await, 0);
        assert!(save(&pool, &snapshot, "model-a", 0).await);
        assert_eq!(chunk_count(&pool).await, 2);
        assert!(pending(&pool, None, "model-a").await.unwrap().is_none());
        assert_eq!(counts(&pool, "model-b").await.unwrap(), (1, 0));

        // Metadata and writes to the non-authoritative projection do not reindex.
        sqlx::query("UPDATE local_issues SET archived=1, description='legacy copy'")
            .execute(&pool)
            .await
            .unwrap();
        let draft = Uuid::new_v4();
        sqlx::query("INSERT INTO issue_versions(id,issue_id,name,description) VALUES (?,?,'Draft','draft only')")
            .bind(draft).bind(id).execute(&pool).await.unwrap();
        sqlx::query("UPDATE issue_versions SET description='selected later' WHERE id=?")
            .bind(draft)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(counts(&pool, "model-a").await.unwrap(), (1, 1));
        assert!(pending(&pool, None, "model-a").await.unwrap().is_none());

        // Analysis that started on an old snapshot cannot republish it.
        let comment_id = Uuid::new_v4();
        let comment = DocumentSource::Comment(comment_id);
        sqlx::query("INSERT INTO local_issue_comments VALUES (?,?,'original idea')")
            .bind(comment_id)
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(counts(&pool, "model-a").await.unwrap(), (1, 0));
        let with_comment = pending(&pool, None, "model-a").await.unwrap().unwrap();
        assert_eq!(plan(&with_comment), [(comment, "original idea")]);
        sqlx::query("UPDATE local_issue_comments SET message='current edited text' WHERE id=?")
            .bind(comment_id)
            .execute(&pool)
            .await
            .unwrap();
        assert!(!save(&pool, &with_comment, "model-a", 3).await);
        assert!(!save(&pool, &snapshot, "model-a", 4).await);
        assert_eq!(chunk_count(&pool).await, 2);
        let edited = pending(&pool, None, "model-a").await.unwrap().unwrap();
        assert_eq!(plan(&edited), [(comment, "current edited text")]);
        assert_ne!(edited.content_hash(), hash);
        assert!(save(&pool, &edited, "model-a", 5).await);
        assert_eq!(chunk_count(&pool).await, 3);

        // Current body updates drop only that document, in the writer's transaction.
        let mut edit = pool.begin().await.unwrap();
        sqlx::query("UPDATE issue_versions SET description='other' WHERE id=(SELECT current_version_id FROM local_issues WHERE id=?)")
            .bind(id).execute(&mut *edit).await.unwrap();
        let inside: i64 = sqlx::query_scalar("SELECT count(*) FROM issue_embedding_chunks")
            .fetch_one(&mut *edit)
            .await
            .unwrap();
        assert_eq!(inside, 2);
        assert_eq!(counts(&pool, "model-a").await.unwrap(), (1, 1));
        edit.rollback().await.unwrap();
        assert_eq!(chunk_count(&pool).await, 3);

        sqlx::query("UPDATE local_issues SET current_version_id=? WHERE id=?")
            .bind(draft)
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(counts(&pool, "model-a").await.unwrap(), (1, 0));
        let switched = pending(&pool, None, "model-a").await.unwrap().unwrap();
        assert_eq!(
            plan(&switched),
            [(DocumentSource::Specification(draft), "selected later")]
        );
        assert!(save(&pool, &switched, "model-a", 6).await);
        sqlx::query("DELETE FROM local_issue_comments WHERE id=?")
            .bind(comment_id)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(counts(&pool, "model-a").await.unwrap(), (1, 0));
        assert_eq!(chunk_count(&pool).await, 2);
        let deleted = pending(&pool, None, "model-a").await.unwrap().unwrap();
        assert!(plan(&deleted).is_empty());
        assert!(save(&pool, &deleted, "model-a", 7).await);

        sqlx::query("UPDATE local_issues SET title='new title' WHERE id=?")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        let retitled = pending(&pool, None, "model-a").await.unwrap().unwrap();
        assert_eq!(plan(&retitled), [(title, "new title")]);
        assert!(save(&pool, &retitled, "model-a", 9).await);

        let result = DocumentSource::AcceptanceResult(draft);
        let specification = DocumentSource::Specification(draft);
        sqlx::query("UPDATE issue_versions SET acceptance_result='reviewed' WHERE id=?")
            .bind(draft)
            .execute(&pool)
            .await
            .unwrap();
        let added_result = pending(&pool, None, "model-a").await.unwrap().unwrap();
        assert_eq!(plan(&added_result), [(result, "reviewed")]);
        assert!(save(&pool, &added_result, "model-a", 0).await);
        sqlx::query("UPDATE issue_versions SET acceptance_criteria='check this' WHERE id=?")
            .bind(draft)
            .execute(&pool)
            .await
            .unwrap();
        let added_criteria = pending(&pool, None, "model-a").await.unwrap().unwrap();
        assert_eq!(
            plan(&added_criteria),
            [(
                specification,
                "selected later\n\n## Acceptance Criteria\n\ncheck this"
            )]
        );
        assert!(save(&pool, &added_criteria, "model-a", 0).await);
        sqlx::query("UPDATE issue_versions SET acceptance_result=NULL WHERE id=?")
            .bind(draft)
            .execute(&pool)
            .await
            .unwrap();
        let cleared_result = pending(&pool, None, "model-a").await.unwrap().unwrap();
        assert!(plan(&cleared_result).is_empty());
        assert!(save(&pool, &cleared_result, "model-a", 0).await);
        assert_eq!(chunk_count(&pool).await, 2);
        sqlx::query("UPDATE issue_versions SET acceptance_criteria=NULL WHERE id=?")
            .bind(draft)
            .execute(&pool)
            .await
            .unwrap();
        let cleared_criteria = pending(&pool, None, "model-a").await.unwrap().unwrap();
        assert_eq!(plan(&cleared_criteria), [(specification, "selected later")]);
        assert!(save(&pool, &cleared_criteria, "model-a", 0).await);

        // A changed format cannot reuse the text's old vectors.
        let reindex = pending(&pool, None, "model-b").await.unwrap().unwrap();
        assert_eq!(plan(&reindex).len(), 2);
        clear_outdated(&pool, "model-b").await.unwrap();
        assert_eq!(chunk_count(&pool).await, 0);
        assert!(save(&pool, &reindex, "model-b", 10).await);
        sqlx::query("DELETE FROM local_issues WHERE id=?")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(counts(&pool, "model-b").await.unwrap(), (0, 0));
        assert_eq!(chunk_count(&pool).await, 0);
        assert!(!save(&pool, &reindex, "model-b", 11).await);
        sqlx::query("INSERT INTO local_issues (id,title) VALUES (?,'new title')")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        assert!(!save(&pool, &reindex, "model-b", 12).await);
        pool.close().await;
    }

    async fn assert_acceptance_migration_preserves_vectors(pool: &SqlitePool) {
        let issue_id = Uuid::new_v4();
        let version: Uuid = {
            sqlx::query(
                "INSERT INTO local_issues(id,title,description) VALUES(?,'title','legacy body')",
            )
            .bind(issue_id)
            .execute(pool)
            .await
            .unwrap();
            sqlx::query_scalar("SELECT current_version_id FROM local_issues WHERE id=?")
                .bind(issue_id)
                .fetch_one(pool)
                .await
                .unwrap()
        };
        let documents = vec![
            EmbeddingDocument {
                source: DocumentSource::Title,
                text: "title".into(),
            },
            EmbeddingDocument {
                source: DocumentSource::Specification(version),
                text: "legacy body".into(),
            },
        ];
        let old_hash = EmbeddingIssue {
            id: issue_id,
            text: IssueText {
                key: 0,
                selected_version: Some(version),
                documents,
            },
            reusable: HashSet::new(),
        }
        .content_hash();
        sqlx::query("INSERT INTO issue_embedding_index VALUES(?,?,'legacy-model',1)")
            .bind(issue_id)
            .bind(old_hash.as_slice())
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO issue_embedding_chunks VALUES(?,0,?,0,NULL),(?,1,?,1,?)")
            .bind(issue_id)
            .bind(vector(0))
            .bind(issue_id)
            .bind(vector(1))
            .bind(version)
            .execute(pool)
            .await
            .unwrap();

        sqlx::raw_sql(include_str!(
            "../migrations/20261203000000_issue_acceptance_records.sql"
        ))
        .execute(pool)
        .await
        .unwrap();

        assert_eq!(counts(pool, "legacy-model").await.unwrap(), (1, 1));
        assert!(pending(pool, None, "legacy-model").await.unwrap().is_none());
        let chunks: Vec<(i64, Option<Uuid>, Vec<u8>)> = sqlx::query_as(
            "SELECT source_kind,source_id,embedding FROM issue_embedding_chunks ORDER BY chunk_index"
        ).fetch_all(pool).await.unwrap();
        assert_eq!(
            chunks,
            [(0, None, vector(0)), (1, Some(version), vector(1))]
        );
        let mut conn = pool.acquire().await.unwrap();
        let text = read_text(&mut conn, issue_id).await.unwrap().unwrap();
        let reread_hash = EmbeddingIssue {
            id: issue_id,
            text,
            reusable: HashSet::new(),
        }
        .content_hash();
        assert_eq!(reread_hash, old_hash);
        for (kind, source_id) in [
            (4, Some(version.as_bytes().as_slice())),
            (3, None),
            (3, Some(&[1, 2][..])),
        ] {
            assert!(
                sqlx::query("INSERT INTO issue_embedding_chunks VALUES(?,2,?,?,?)")
                    .bind(issue_id)
                    .bind(vector(2))
                    .bind(kind)
                    .bind(source_id)
                    .execute(&mut *conn)
                    .await
                    .is_err()
            );
        }
        sqlx::query("DELETE FROM local_issues WHERE id=?")
            .bind(issue_id)
            .execute(&mut *conn)
            .await
            .unwrap();
        let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM issue_embedding_chunks")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        assert_eq!(remaining, 0);
    }

    fn plan(issue: &EmbeddingIssue) -> Vec<(DocumentSource, &str)> {
        issue
            .documents_to_embed()
            .map(|document| (document.source, document.text.as_str()))
            .collect()
    }

    async fn save(pool: &SqlitePool, issue: &EmbeddingIssue, model: &str, dim: usize) -> bool {
        let docs: Vec<_> = issue
            .documents_to_embed()
            .map(|document| EmbeddedDocument {
                source: document.source,
                chunks: vec![vector(dim)],
            })
            .collect();
        save_if_current(pool, issue, model, &docs).await.unwrap()
    }

    async fn chunk_count(pool: &SqlitePool) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM issue_embedding_chunks")
            .fetch_one(pool)
            .await
            .unwrap()
    }
}
