//! Derived indexes for finalized Manifests. Writes and repairs use the same
//! transaction as the source insert or the snapshot that observed a pending row.
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::Value;
use sqlx::{QueryBuilder, SqliteConnection, SqlitePool};
use utils::repository_memory::ChangeManifest;
use uuid::Uuid;

use crate::{issue_search::bigrams, models::repository_state::RepositoryMemoryStore};

// Fixed precision keeps lexical order identical to the cursor's UTC timestamp.
pub fn timestamp(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

fn fields(value: Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(bigrams(&text)),
        Value::Array(values) => values.into_iter().for_each(|v| fields(v, out)),
        Value::Object(map) => map.into_values().for_each(|v| fields(v, out)),
        _ => {}
    }
}

pub(crate) async fn index(
    conn: &mut SqliteConnection,
    event: &ChangeManifest,
) -> Result<(), sqlx::Error> {
    let Some(issue) = event.task_id else {
        return Ok(());
    };
    let mut tokens = Vec::new();
    fields(serde_json::json!(event.semantics), &mut tokens);
    let key: i64 = sqlx::query_scalar(
        "UPDATE manifest_search SET created_at=?,source_commit=?,changed_paths=?
         WHERE repository_id=? AND event_id=? AND issue_id=? AND created_at IS NULL RETURNING key",
    )
    .bind(timestamp(event.created_at))
    .bind(&event.source_commit)
    .bind(serde_json::json!(event.changed_paths).to_string())
    .bind(event.repository_id)
    .bind(event.event_id)
    .bind(issue)
    .fetch_one(&mut *conn)
    .await?;
    // As in Issue search, 'g' cannot be a hex bigram. It blocks cross-field phrases.
    sqlx::query("INSERT INTO manifest_search_fts(rowid,terms) VALUES(?,?)")
        .bind(key)
        .bind(tokens.join(" g "))
        .execute(conn)
        .await?;
    Ok(())
}

const BATCH: usize = 32;

async fn batch(conn: &mut SqliteConnection, project: Option<Uuid>) -> Result<usize, sqlx::Error> {
    let mut sql = QueryBuilder::new(
        "SELECT m.repository_id,m.id,m.workspace_id,m.payload
         FROM manifest_search s INDEXED BY manifest_search_pending
         JOIN repository_change_manifests m ON m.repository_id=s.repository_id AND m.id=s.event_id
         WHERE s.created_at IS NULL",
    );
    if let Some(id) = project {
        sql.push(" AND s.project_id=").push_bind(id);
    }
    sql.push(" LIMIT ").push_bind(BATCH as i64);
    let rows = sql
        .build_query_as::<(Uuid, Uuid, Uuid, String)>()
        .fetch_all(&mut *conn)
        .await?;
    let count = rows.len();
    for (repo, id, workspace, json) in rows {
        let event = RepositoryMemoryStore::decode_event(repo, id, workspace, &json)
            .map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
        index(conn, &event).await?;
    }
    Ok(count)
}

pub async fn backfill(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    loop {
        let mut tx = pool.begin().await?;
        let n = batch(&mut tx, None).await?;
        tx.commit().await?;
        if n < BATCH {
            return Ok(());
        }
    }
}

/// Handles direct imports after startup. Normal reads only probe the partial
/// pending index. A failed import must surface an error, never a false miss.
pub async fn ensure_indexed(conn: &mut SqliteConnection, project: Uuid) -> Result<(), sqlx::Error> {
    while batch(conn, Some(project)).await? == BATCH {}
    Ok(())
}
