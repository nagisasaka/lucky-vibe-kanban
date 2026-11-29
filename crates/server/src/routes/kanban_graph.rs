//! Project-authorized snapshots for the browser's read-only graph layouts.
use std::collections::BTreeMap;

use api_types::IssueRelationshipType;
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::header,
    response::{IntoResponse, Response},
    routing::get,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use db::models::board_tag;
use serde::{Deserialize, Serialize};
use server_access::{Lease, Principal};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use ts_rs::TS;
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{
    error::ApiError,
    issue_embedding::{self, DIMENSIONS, EmbeddingState},
};

#[cfg(test)]
mod tests;

pub(super) fn router<S: Clone + Send + Sync + 'static>(pool: SqlitePool) -> Router<S> {
    Router::new()
        .route("/projects/{project_id}/kanban-graph", get(read))
        .with_state(pool)
}

#[derive(Deserialize)]
struct GraphQuery {
    #[serde(default)]
    include_vectors: bool,
}

#[derive(Debug, Serialize, TS)]
pub struct KanbanGraphSnapshot {
    revision: String,
    issue_ids: Vec<Uuid>,
    index_state: EmbeddingState,
    registered_issue_count: usize,
    registered_chunk_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    valid_vector_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    input: Option<KanbanGraphInput>,
}

#[derive(Debug, Serialize, TS)]
pub struct KanbanGraphInput {
    issues: Vec<KanbanGraphIssue>,
    relationships: Vec<KanbanGraphRelationship>,
    /// One representative per indexed Issue, Base64-encoded little-endian float32.
    #[ts(type = "Record<string, string>")]
    vectors: BTreeMap<Uuid, String>,
}

#[derive(Debug, Serialize, sqlx::FromRow, TS)]
pub struct KanbanGraphIssue {
    id: Uuid,
    #[ts(type = "string")]
    created_at: DateTime<Utc>,
    parent_issue_id: Option<Uuid>,
}

#[derive(Debug, Serialize, sqlx::FromRow, TS)]
pub struct KanbanGraphRelationship {
    source: Uuid,
    target: Uuid,
    #[ts(inline)]
    kind: IssueRelationshipType,
}

#[derive(sqlx::FromRow)]
struct IssueRevision {
    #[sqlx(flatten)]
    issue: KanbanGraphIssue,
    current_version_id: Option<Uuid>,
    current_version_revision: i64,
    version_revision: Option<i64>,
    content_hash: Option<Vec<u8>>,
    unindexed_description: Option<String>,
    chunk_count: i64,
    last_chunk: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct Chunk {
    issue_id: Uuid,
    chunk_index: i64,
    embedding: Vec<u8>,
}

async fn read(
    State(pool): State<SqlitePool>,
    Extension(actor): Extension<Principal>,
    Extension(lease): Extension<Lease>,
    Path(project_id): Path<Uuid>,
    Query(query): Query<GraphQuery>,
) -> Result<Response, ApiError> {
    if !actor.scopes.contains("lvk:read") {
        return Err(ApiError::Forbidden(
            "Project read permission required".into(),
        ));
    }
    let graph = snapshot(&pool, project_id, query.include_vectors).await?;
    if !lease.is_valid().await {
        return Err(ApiError::Unauthorized);
    }
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(ApiResponse::<KanbanGraphSnapshot>::success(graph)),
    )
        .into_response())
}

async fn snapshot(
    pool: &SqlitePool,
    project_id: Uuid,
    include_vectors: bool,
) -> Result<KanbanGraphSnapshot, ApiError> {
    let fingerprint = issue_embedding::fingerprint();
    let generation = issue_embedding::index_generation();
    let mut tx = pool.begin().await?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM projects WHERE id=?)")
        .bind(project_id)
        .fetch_one(&mut *tx)
        .await?;
    if !exists {
        return Err(ApiError::BadRequest("Project not found".into()));
    }
    let tags: Vec<(String, String)> =
        sqlx::query_as("SELECT hex(id), name FROM local_tags WHERE project_id=?")
            .bind(project_id)
            .fetch_all(&mut *tx)
            .await?;
    let system_tag_ids = serde_json::json!(
        tags.into_iter()
            .filter_map(|(id, name)| board_tag::is_system(&name).then_some(id))
            .collect::<Vec<_>>()
    )
    .to_string();
    // Apply the same population before resolving parents, relationships and
    // index records. A child of an excluded Issue becomes a graph root.
    macro_rules! graph_query {
        ($query:literal $(,)?) => {
            concat!(
                "WITH eligible AS (
                    SELECT i.id FROM local_issues i WHERE i.project_id=?1 AND NOT EXISTS (
                        SELECT 1 FROM local_issue_tags t WHERE t.issue_id=i.id
                        AND hex(t.tag_id) IN (SELECT value FROM json_each(?2))
                    )
                ) ",
                $query
            )
        };
    }
    // Registrations can be checked without transferring vector BLOBs on polls.
    let issues: Vec<IssueRevision> = sqlx::query_as(graph_query!(
        "SELECT i.id, i.created_at, p.id AS parent_issue_id,
                i.current_version_id, i.current_version_revision, v.revision AS version_revision,
                e.content_hash, CASE WHEN e.issue_id IS NULL THEN i.description END AS unindexed_description,
                (SELECT count(*) FROM issue_embedding_chunks c WHERE c.issue_id=e.issue_id) AS chunk_count,
                (SELECT max(chunk_index) FROM issue_embedding_chunks c WHERE c.issue_id=e.issue_id) AS last_chunk
         FROM eligible ids JOIN local_issues i ON i.id=ids.id
         LEFT JOIN eligible p ON p.id=i.parent_issue_id
         LEFT JOIN issue_versions v ON v.id=i.current_version_id AND v.issue_id=i.id
         LEFT JOIN issue_embedding_index e ON e.issue_id=i.id AND e.model_fingerprint=?3
         ORDER BY i.id",
    ))
    .bind(project_id)
    .bind(&system_tag_ids)
    .bind(fingerprint)
    .fetch_all(&mut *tx)
    .await?;
    let relationships: Vec<KanbanGraphRelationship> = sqlx::query_as(graph_query!(
        "SELECT DISTINCT r.issue_id AS source, r.related_issue_id AS target, r.relationship_type AS kind
         FROM eligible i JOIN local_issue_relationships r ON r.issue_id=i.id
         JOIN eligible j ON j.id=r.related_issue_id
         ORDER BY source,target,kind",
    ))
    .bind(project_id)
    .bind(&system_tag_ids)
    .fetch_all(&mut *tx)
    .await?;
    let chunks = if include_vectors {
        Some(
            sqlx::query_as::<_, Chunk>(graph_query!(
                "SELECT c.issue_id,c.chunk_index,c.embedding
                 FROM eligible i JOIN issue_embedding_index e ON e.issue_id=i.id
                 JOIN issue_embedding_chunks c ON c.issue_id=e.issue_id
                 WHERE e.model_fingerprint=?3
                 ORDER BY c.issue_id,c.chunk_index",
            ))
            .bind(project_id)
            .bind(&system_tag_ids)
            .bind(fingerprint)
            .fetch_all(&mut *tx)
            .await?,
        )
    } else {
        None
    };
    tx.commit().await?;

    let revision = revision(project_id, fingerprint, generation, &issues, &relationships);
    let issue_ids: Vec<_> = issues.iter().map(|row| row.issue.id).collect();
    let registered_issue_count = issues
        .iter()
        .filter(|row| row.last_chunk == Some(row.chunk_count - 1))
        .count();
    let registered_chunk_count = issues.iter().map(|row| row.chunk_count as usize).sum();
    let input = if let Some(chunks) = chunks {
        // Keep numerical work off the request executor and release the DB
        // snapshot before validating and averaging the vectors.
        let vectors = tokio::task::spawn_blocking(move || {
            chunks
                .chunk_by(|a, b| a.issue_id == b.issue_id)
                .filter_map(|rows| representative(rows).map(|vector| (rows[0].issue_id, vector)))
                .collect::<BTreeMap<_, _>>()
        })
        .await
        .map_err(|error| {
            tracing::error!(%error, "Kanban graph vector calculation did not complete");
            ApiError::BadGateway("Kanban graph vector calculation did not complete".into())
        })?;
        Some(KanbanGraphInput {
            issues: issues.into_iter().map(|row| row.issue).collect(),
            relationships,
            vectors,
        })
    } else {
        None
    };
    let valid_vector_count = input.as_ref().map(|input| input.vectors.len());
    let index_state = issue_embedding::graph_index_state(issue_ids.len() == registered_issue_count);
    Ok(KanbanGraphSnapshot {
        revision,
        issue_ids,
        index_state,
        registered_issue_count,
        registered_chunk_count,
        valid_vector_count,
        input,
    })
}

fn revision(
    project_id: Uuid,
    fingerprint: &str,
    generation: u64,
    issues: &[IssueRevision],
    relationships: &[KanbanGraphRelationship],
) -> String {
    let mut digest = Sha256::new();
    digest.update(b"kanban-graph-v2");
    digest.update(project_id.as_bytes());
    digest.update((fingerprint.len() as u64).to_le_bytes());
    digest.update(fingerprint);
    digest.update(generation.to_le_bytes());
    digest.update((issues.len() as u64).to_le_bytes());
    for row in issues {
        digest.update(row.issue.id.as_bytes());
        digest.update(row.issue.created_at.timestamp().to_le_bytes());
        digest.update(row.issue.created_at.timestamp_subsec_nanos().to_le_bytes());
        for id in [row.issue.parent_issue_id, row.current_version_id] {
            digest.update([u8::from(id.is_some())]);
            if let Some(id) = id {
                digest.update(id.as_bytes());
            }
        }
        digest.update(row.current_version_revision.to_le_bytes());
        digest.update(row.version_revision.unwrap_or(-1).to_le_bytes());
        digest.update([u8::from(row.content_hash.is_some())]);
        if let Some(hash) = &row.content_hash {
            digest.update(hash);
        }
        // There is no indexed content hash for an unindexed Issue. Include its
        // body so a legacy write that bypasses the current-version revision
        // still invalidates the graph. This value never leaves the server.
        digest.update([u8::from(row.unindexed_description.is_some())]);
        if let Some(body) = &row.unindexed_description {
            digest.update((body.len() as u64).to_le_bytes());
            digest.update(body);
        }
        digest.update(row.chunk_count.to_le_bytes());
        digest.update(row.last_chunk.unwrap_or(-1).to_le_bytes());
    }
    for edge in relationships {
        digest.update(edge.source.as_bytes());
        digest.update(edge.target.as_bytes());
        digest.update([match edge.kind {
            IssueRelationshipType::Blocking => 0,
            IssueRelationshipType::Related => 1,
            IssueRelationshipType::HasDuplicate => 2,
        }]);
    }
    format!("{:x}", digest.finalize())
}

fn representative(chunks: &[Chunk]) -> Option<String> {
    let mut mean = [0.0_f64; DIMENSIONS];
    for (index, chunk) in chunks.iter().enumerate() {
        if chunk.chunk_index != index as i64 || chunk.embedding.len() != DIMENSIONS * 4 {
            return None;
        }
        let mut squared_norm = 0.0;
        for (sum, packed) in mean.iter_mut().zip(chunk.embedding.chunks_exact(4)) {
            // The SQLite representation is native-endian (sqlite-vec's format).
            let value = f64::from(f32::from_ne_bytes(packed.try_into().ok()?));
            squared_norm += value * value;
            *sum += value;
        }
        if !squared_norm.is_finite() || (squared_norm - 1.0).abs() > 0.001 {
            return None;
        }
    }
    if chunks.is_empty() {
        return None;
    }
    for value in &mut mean {
        *value /= chunks.len() as f64;
    }
    let norm = mean.iter().map(|value| value * value).sum::<f64>().sqrt();
    if !norm.is_finite() || norm == 0.0 {
        return None;
    }
    let bytes: Vec<_> = mean
        .into_iter()
        .flat_map(|value| ((value / norm) as f32).to_le_bytes())
        .collect();
    Some(STANDARD.encode(bytes))
}
