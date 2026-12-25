//! The final semantic record is immutable and keyed by (registered Repo, Run).
use std::io;

use sqlx::{SqliteConnection, SqlitePool};
use utils::change_manifest::{
    ChangeManifest, ManifestDiscoveryError, ManifestDiscoveryPage, ManifestReference,
};
use uuid::Uuid;

fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

fn validate_event(repository_id: Uuid, value: &ChangeManifest, id: Uuid) -> io::Result<()> {
    value.validate()?;
    if value.repository_id != repository_id || value.event_id != id {
        return Err(invalid("Manifest repository/Run identity mismatch"));
    }
    Ok(())
}

pub async fn read_event_on(
    repository_id: Uuid,
    conn: &mut SqliteConnection,
    id: Uuid,
) -> io::Result<Option<ChangeManifest>> {
    let row: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT workspace_id, payload FROM repository_change_manifests
         WHERE repository_id = ? AND id = ?",
    )
    .bind(repository_id)
    .bind(id)
    .fetch_optional(conn)
    .await
    .map_err(invalid)?;
    row.map(|(workspace, json)| decode_event(repository_id, id, workspace, &json))
        .transpose()
}

/// Apply the same identity and payload checks to single and bulk reads.
pub fn decode_event(
    repository_id: Uuid,
    id: Uuid,
    workspace: Uuid,
    json: &str,
) -> io::Result<ChangeManifest> {
    // Serde errors can quote payload values. Only log the trusted row keys.
    serde_json::from_str::<ChangeManifest>(json)
        .map_err(|_| invalid("Invalid Manifest payload"))
        .and_then(|event| {
            validate_event(repository_id, &event, id)?;
            if workspace != event.workspace_id {
                return Err(invalid("Manifest Workspace identity mismatch"));
            }
            Ok(event)
        })
        .inspect_err(|_| {
            tracing::warn!(%repository_id, event_id = %id, "Failed to decode finalized Manifest");
        })
}

/// Public record lookup without resolving or creating shared directories.
pub async fn read_event(
    pool: &SqlitePool,
    repository_id: Uuid,
    id: Uuid,
) -> io::Result<Option<ChangeManifest>> {
    read_event_on(
        repository_id,
        &mut *pool.acquire().await.map_err(invalid)?,
        id,
    )
    .await
}

async fn publish_event_on(
    repository_id: Uuid,
    conn: &mut SqliteConnection,
    event: &ChangeManifest,
) -> io::Result<()> {
    validate_event(repository_id, event, event.event_id)?;
    let json = serde_json::to_string(event).map_err(invalid)?;
    if json.len() > 128 * 1024 {
        return Err(invalid("Manifest is too large"));
    }
    if let Some(old) = read_event_on(repository_id, conn, event.event_id).await? {
        if old == *event {
            return Ok(());
        }
        return Err(invalid(format!(
            "Immutable Manifest conflict: repository {} / event {}",
            repository_id, event.event_id
        )));
    }
    sqlx::query(
        "INSERT INTO repository_change_manifests(repository_id, id, workspace_id, payload)
         VALUES(?, ?, ?, ?)",
    )
    .bind(repository_id)
    .bind(event.event_id)
    .bind(event.workspace_id)
    .bind(json)
    .execute(&mut *conn)
    .await
    .map_err(invalid)?;
    crate::manifest_search::index(conn, event)
        .await
        .map_err(invalid)?;
    Ok(())
}

pub async fn publish_event(pool: &SqlitePool, event: &ChangeManifest) -> io::Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(invalid)?;
    // Serialize publication with permanent deletion. Historical reads and
    // imports remain independent of the live Workspace and Run tables.
    if !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM workspaces WHERE id=?)")
        .bind(event.workspace_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(invalid)?
    {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Manifest Workspace no longer exists",
        ));
    }
    publish_event_on(event.repository_id, &mut tx, event).await?;
    tx.commit().await.map_err(invalid)
}

/// Bad records advance the cursor and are reported; strict readers fail.
pub async fn discover_events(
    pool: &SqlitePool,
    repository_id: Uuid,
    after: Option<&str>,
    limit: usize,
) -> io::Result<ManifestDiscoveryPage> {
    let (records, next_after) = manifest_page(pool, repository_id, after, limit).await?;
    let mut page = ManifestDiscoveryPage {
        next_after,
        ..Default::default()
    };
    for record in records {
        match record {
            Ok(event) => page.records.push(ManifestReference {
                event_id: event.event_id,
                repository_id: event.repository_id,
                workspace_id: event.workspace_id,
                base_commit: event.base_commit,
                source_commit: event.source_commit,
                target_branch: event.target_branch,
                created_at: event.created_at,
                url: format!(
                    "/api/repos/{repository_id}/change-manifests/{}",
                    event.event_id
                ),
            }),
            Err(error) => page.errors.push(error),
        }
    }
    Ok(page)
}

pub async fn manifest_page(
    pool: &SqlitePool,
    repository_id: Uuid,
    after: Option<&str>,
    limit: usize,
) -> io::Result<(
    Vec<Result<ChangeManifest, ManifestDiscoveryError>>,
    Option<String>,
)> {
    let after = after
        .map(|cursor| Uuid::parse_str(cursor).map_err(invalid))
        .transpose()?;
    let limit = limit.clamp(1, 100);
    let mut conn = pool.acquire().await.map_err(invalid)?;
    let mut ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM repository_change_manifests
         WHERE repository_id = ? AND (? IS NULL OR id > ?) ORDER BY id LIMIT ?",
    )
    .bind(repository_id)
    .bind(after)
    .bind(after)
    .bind((limit + 1) as i64)
    .fetch_all(&mut *conn)
    .await
    .map_err(invalid)?;
    let next_after = (ids.len() > limit).then(|| ids[limit - 1].to_string());
    ids.truncate(limit);
    let mut records = Vec::with_capacity(ids.len());
    for id in ids {
        records.push(match read_event_on(repository_id, &mut conn, id).await {
            Ok(Some(event)) => Ok(event),
            result => Err(ManifestDiscoveryError {
                event_id: id,
                error: match result {
                    Err(error) => error.to_string(),
                    _ => "Manifest disappeared".into(),
                },
            }),
        });
    }
    Ok((records, next_after))
}
#[cfg(test)]
mod tests;
