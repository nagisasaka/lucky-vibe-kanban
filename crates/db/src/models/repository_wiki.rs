//! Repository documentation settings and publication checkpoints.
use std::io;

use sqlx::{SqliteConnection, SqlitePool};
use utils::repository_wiki::{DocumentationState, WikiPublication, validate_publication};
use uuid::Uuid;

fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

pub async fn state_on(
    conn: &mut SqliteConnection,
    id: Uuid,
) -> io::Result<Option<DocumentationState>> {
    let json: Option<String> =
        sqlx::query_scalar("SELECT payload FROM repository_wiki_state WHERE repository_id=?")
            .bind(id)
            .fetch_optional(conn)
            .await
            .map_err(invalid)?;
    json.map(|json| {
        let value: DocumentationState = serde_json::from_str(&json).map_err(invalid)?;
        if value.version != 1 {
            return Err(invalid("Unsupported repository state version"));
        }
        Ok(value)
    })
    .transpose()
}

pub async fn find(pool: &SqlitePool, id: Uuid) -> io::Result<Option<DocumentationState>> {
    state_on(&mut *pool.acquire().await.map_err(invalid)?, id).await
}

pub async fn state(pool: &SqlitePool, id: Uuid) -> io::Result<DocumentationState> {
    Ok(find(pool, id).await?.unwrap_or_default())
}

pub async fn initialize_defaults(
    pool: &SqlitePool,
    id: Uuid,
    target: Option<String>,
) -> io::Result<()> {
    sqlx::query(
        "INSERT INTO repository_wiki_state(repository_id, payload) VALUES(?, ?)
         ON CONFLICT(repository_id) DO NOTHING",
    )
    .bind(id)
    .bind(sqlx::types::Json(DocumentationState::defaults_for_branch(
        target,
    )))
    .execute(pool)
    .await
    .map_err(invalid)?;
    Ok(())
}

pub async fn save_state(pool: &SqlitePool, id: Uuid, state: &DocumentationState) -> io::Result<()> {
    save_state_on(id, &mut *pool.acquire().await.map_err(invalid)?, state).await
}

pub async fn save_state_on(
    id: Uuid,
    conn: &mut SqliteConnection,
    state: &DocumentationState,
) -> io::Result<()> {
    if state.version != 1 {
        return Err(invalid("Unsupported repository state version"));
    }
    let json = serde_json::to_string(state).map_err(invalid)?;
    if json.len() > 128 * 1024 {
        return Err(invalid("Operational state is too large"));
    }
    sqlx::query(
        "INSERT INTO repository_wiki_state(repository_id, payload) VALUES(?, ?)
         ON CONFLICT(repository_id) DO UPDATE SET payload = excluded.payload",
    )
    .bind(id)
    .bind(json)
    .execute(conn)
    .await
    .map_err(invalid)?;
    Ok(())
}

pub async fn publication(
    pool: &SqlitePool,
    repo: Uuid,
    id: Uuid,
) -> io::Result<Option<WikiPublication>> {
    let value: Option<sqlx::types::Json<WikiPublication>> = sqlx::query_scalar(
        "SELECT payload FROM repository_wiki_publications WHERE repository_id=? AND id=?",
    )
    .bind(repo)
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(invalid)?;
    if value.as_ref().is_some_and(|value| value.run_id != id) {
        return Err(invalid("Publication identity mismatch"));
    }
    Ok(value.map(|v| v.0))
}

pub async fn save_publication(
    pool: &SqlitePool,
    repo: Uuid,
    value: &WikiPublication,
) -> io::Result<()> {
    validate_publication(value)?;
    let json = serde_json::to_string(value).map_err(invalid)?;
    if json.len() > 128 * 1024 {
        return Err(invalid("Publication is too large"));
    }
    let result = sqlx::query(
        "INSERT INTO repository_wiki_publications(repository_id, id, payload) VALUES(?, ?, ?)
         ON CONFLICT(repository_id, id) DO UPDATE SET payload = excluded.payload
         WHERE payload = excluded.payload",
    )
    .bind(repo)
    .bind(value.run_id)
    .bind(json)
    .execute(pool)
    .await
    .map_err(invalid)?;
    if result.rows_affected() != 1 {
        return Err(invalid(
            "Frozen Wiki publication conflicts with existing record",
        ));
    }
    Ok(())
}
