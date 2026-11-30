//! Project-authorized snapshots for the browser's read-only graph layouts.

use api_types::IssueRelationshipType;
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::header,
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::{DateTime, Utc};
use db::models::board_tag;
use serde::{Deserialize, Serialize};
use server_access::{Lease, Principal};
use services::services::kanban_code_history::{CodeHistory, CodeHistorySnapshot};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use ts_rs::TS;
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::error::ApiError;

#[cfg(test)]
mod tests;

pub(super) fn router<S: Clone + Send + Sync + 'static>(pool: SqlitePool) -> Router<S> {
    Router::new()
        .route("/projects/{project_id}/kanban-graph", get(read))
        .with_state(GraphState {
            pool,
            history: CodeHistory::default(),
        })
}

#[derive(Clone)]
struct GraphState {
    pool: SqlitePool,
    history: CodeHistory,
}

#[derive(Deserialize)]
struct GraphQuery {
    #[serde(default, alias = "include_vectors")]
    include_input: bool,
    #[serde(default)]
    refresh_history: bool,
}

#[derive(Debug, Serialize, TS)]
pub struct KanbanGraphSnapshot {
    revision: String,
    issue_ids: Vec<Uuid>,
    code_history: CodeHistorySnapshot,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    input: Option<KanbanGraphInput>,
}

#[derive(Debug, Serialize, TS)]
pub struct KanbanGraphInput {
    issues: Vec<KanbanGraphIssue>,
    relationships: Vec<KanbanGraphRelationship>,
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

async fn read(
    State(state): State<GraphState>,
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
    let (revision, issue_ids, input) =
        snapshot(&state.pool, project_id, query.include_input).await?;
    if !lease.is_valid().await {
        return Err(ApiError::Unauthorized);
    }
    let code_history = state
        .history
        .snapshot(&state.pool, project_id, &issue_ids, query.refresh_history)
        .await;
    let graph = KanbanGraphSnapshot {
        revision,
        issue_ids,
        code_history,
        input,
    };
    if !lease.is_valid().await {
        return Err(ApiError::Unauthorized);
    }
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(ApiResponse::<KanbanGraphSnapshot>::success(graph)),
    )
        .into_response())
}

pub(super) async fn snapshot(
    pool: &SqlitePool,
    project_id: Uuid,
    include_input: bool,
) -> Result<(String, Vec<Uuid>, Option<KanbanGraphInput>), ApiError> {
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
    let issues: Vec<KanbanGraphIssue> = sqlx::query_as(graph_query!(
        "SELECT i.id, i.created_at, p.id AS parent_issue_id
         FROM eligible ids JOIN local_issues i ON i.id=ids.id
         LEFT JOIN eligible p ON p.id=i.parent_issue_id
         ORDER BY i.id",
    ))
    .bind(project_id)
    .bind(&system_tag_ids)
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
    tx.commit().await?;

    let revision = revision(project_id, &issues, &relationships);
    let issue_ids = issues.iter().map(|issue| issue.id).collect();
    let input = include_input.then_some(KanbanGraphInput {
        issues,
        relationships,
    });
    Ok((revision, issue_ids, input))
}

fn revision(
    project_id: Uuid,
    issues: &[KanbanGraphIssue],
    relationships: &[KanbanGraphRelationship],
) -> String {
    let mut digest = Sha256::new();
    digest.update(b"kanban-graph-date-v5");
    digest.update(project_id.as_bytes());
    digest.update((issues.len() as u64).to_le_bytes());
    for issue in issues {
        digest.update(issue.id.as_bytes());
        digest.update(issue.created_at.timestamp().to_le_bytes());
        digest.update(issue.created_at.timestamp_subsec_nanos().to_le_bytes());
        digest.update([u8::from(issue.parent_issue_id.is_some())]);
        if let Some(id) = issue.parent_issue_id {
            digest.update(id.as_bytes());
        }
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
