//! Derived indexes for finalized Manifests. New writes are synchronous.
//! Imports are encoded outside the writer lock and committed in short batches.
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

fn terms(event: &ChangeManifest) -> String {
    let mut tokens = Vec::new();
    fields(serde_json::json!(event.semantics), &mut tokens);
    // As in Issue search, 'g' cannot be a hex bigram. It blocks cross-field phrases.
    tokens.join(" g ")
}

pub(crate) async fn index(
    conn: &mut SqliteConnection,
    event: &ChangeManifest,
) -> Result<(), sqlx::Error> {
    if event.task_id.is_some() {
        write(conn, event, terms(event)).await?;
    }
    Ok(())
}

async fn write(
    conn: &mut SqliteConnection,
    event: &ChangeManifest,
    terms: String,
) -> Result<(), sqlx::Error> {
    let key: i64 = sqlx::query_scalar(
        "UPDATE manifest_search SET created_at=?,source_commit=?,changed_paths=?
         WHERE repository_id=? AND event_id=? AND issue_id=? AND created_at IS NULL RETURNING key",
    )
    .bind(timestamp(event.created_at))
    .bind(&event.source_commit)
    .bind(serde_json::json!(event.changed_paths).to_string())
    .bind(event.repository_id)
    .bind(event.event_id)
    .bind(event.task_id)
    .fetch_one(&mut *conn)
    .await?;
    sqlx::query("INSERT INTO manifest_search_fts(rowid,terms) VALUES(?,?)")
        .bind(key)
        .bind(terms)
        .execute(conn)
        .await?;
    Ok(())
}

const BATCH: usize = 32;

type Source = (Uuid, Uuid, Uuid, String);

async fn pending(
    conn: &mut SqliteConnection,
    project: Option<Uuid>,
) -> Result<Vec<Source>, sqlx::Error> {
    let mut sql = QueryBuilder::new(
        "SELECT m.repository_id,m.id,m.workspace_id,m.payload
         FROM manifest_search s INDEXED BY manifest_search_pending
         JOIN repository_change_manifests m ON m.repository_id=s.repository_id AND m.id=s.event_id
         WHERE s.created_at IS NULL",
    );
    if let Some(id) = project {
        sql.push(" AND s.project_id=").push_bind(id);
    }
    sql.push(" ORDER BY s.project_id,s.key LIMIT ")
        .push_bind(BATCH as i64);
    sql.build_query_as::<Source>().fetch_all(conn).await
}

/// Repair one bounded batch. A concurrent repair, replacement or deletion
/// invalidates the prepared batch. The next snapshot picks up any remaining rows.
pub async fn repair_batch(pool: &SqlitePool, project: Option<Uuid>) -> Result<bool, sqlx::Error> {
    let rows = pending(&mut *pool.acquire().await?, project).await?;
    if rows.is_empty() {
        return Ok(false);
    }
    let (rows, prepared) = tokio::task::spawn_blocking(move || {
        let mut prepared = Vec::with_capacity(rows.len());
        for (repo, id, workspace, json) in &rows {
            let event = RepositoryMemoryStore::decode_event(*repo, *id, *workspace, json)
                .map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
            let tokens = terms(&event);
            prepared.push((event, tokens));
        }
        Ok::<_, sqlx::Error>((rows, prepared))
    })
    .await
    .map_err(|e| sqlx::Error::Protocol(e.to_string()))??;

    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if pending(&mut tx, project).await? == rows {
        for (event, tokens) in prepared {
            write(&mut tx, &event, tokens).await?;
        }
    }
    tx.commit().await?;
    Ok(true)
}

pub async fn backfill(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    while repair_batch(pool, None).await? {}
    Ok(())
}
