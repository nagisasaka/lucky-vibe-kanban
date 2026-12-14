//! Numbered, editable Issue specifications and their retrospective acceptance records.
use axum::{
    Router,
    extract::{Extension, Json, Path, Query, State},
    routing::get,
};
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use deployment::Deployment;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{SqliteConnection, SqlitePool};
use uuid::Uuid;

use super::IssueMutationError;
use crate::{DeploymentImpl, error::ApiError};

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub(crate) struct IssueVersion {
    pub id: Uuid,
    pub issue_id: Uuid,
    pub version_number: i64,
    pub description: Option<String>,
    pub revision: i64,
    pub acceptance_result_updated_at: Option<String>,
}

impl IssueVersion {
    pub(crate) fn metadata(&self) -> Value {
        json!({
            "id": self.id, "issue_id": self.issue_id, "version_number": self.version_number,
            "revision": self.revision,
            "acceptance_result_updated_at": self.acceptance_result_updated_at,
        })
    }
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub(crate) struct VersionDetail {
    #[serde(flatten)]
    #[sqlx(flatten)]
    pub version: IssueVersion,
    pub acceptance_criteria: Option<String>,
    pub acceptance_result: Option<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct VersionState {
    pub versions: Vec<IssueVersion>,
    pub current_version_id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_version_id: Option<Uuid>,
}

impl VersionState {
    pub(crate) fn metadata(&self) -> Value {
        let mut state = json!({
            "versions": self.versions.iter().map(IssueVersion::metadata).collect::<Vec<_>>(),
            "current_version_id": self.current_version_id,
        });
        if let Some(version) = self.created_version_id {
            state["created_version_id"] = json!(version);
        }
        state
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateVersion {
    pub request_id: Uuid,
    pub source_version_id: Uuid,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EditVersion {
    pub expected_revision: i64,
    #[serde(default, deserialize_with = "api_types::some_if_present")]
    pub description: Option<Option<String>>,
    pub acceptance_criteria: Option<String>,
    pub acceptance_result: Option<String>,
    #[serde(default, deserialize_with = "api_types::some_if_present")]
    pub expected_acceptance_result_updated_at: Option<Option<String>>,
}

fn conflict() -> ApiError {
    ApiError::Conflict("Issue version changed; keep your draft and reload before retrying".into())
}

pub(crate) fn result_conflict() -> ApiError {
    ApiError::Conflict(
        "Acceptance result changed; keep your draft and reload before retrying".into(),
    )
}

pub(crate) fn acceptance_text(field: &str, value: String) -> Result<Option<String>, ApiError> {
    if value.chars().count() > 64_000 {
        return Err(ApiError::BadRequest(format!(
            "{field} exceeds 64000 characters"
        )));
    }
    Ok((!value.is_empty()).then_some(value))
}

pub(crate) async fn pointer_on(conn: &mut SqliteConnection, issue: Uuid) -> Result<Uuid, ApiError> {
    sqlx::query_scalar("SELECT current_version_id FROM local_issues WHERE id=?")
        .bind(issue)
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| ApiError::BadRequest("Issue not found".into()))
}

pub(crate) async fn state_on(
    conn: &mut SqliteConnection,
    issue: Uuid,
    include_description: bool,
) -> Result<VersionState, ApiError> {
    let current_version_id = pointer_on(conn, issue).await?;
    let sql = if include_description {
        "SELECT id,issue_id,version_number,description,revision,acceptance_result_updated_at FROM issue_versions WHERE issue_id=? ORDER BY version_number"
    } else {
        "SELECT id,issue_id,version_number,NULL AS description,revision,acceptance_result_updated_at FROM issue_versions WHERE issue_id=? ORDER BY version_number"
    };
    let versions = sqlx::query_as(sql).bind(issue).fetch_all(conn).await?;
    Ok(VersionState {
        versions,
        current_version_id,
        created_version_id: None,
    })
}

#[cfg(test)]
pub(crate) async fn list(pool: &SqlitePool, issue: Uuid) -> Result<VersionState, ApiError> {
    list_with_description(pool, issue, true).await
}

pub(crate) async fn list_with_description(
    pool: &SqlitePool,
    issue: Uuid,
    include_description: bool,
) -> Result<VersionState, ApiError> {
    let mut tx = pool.begin().await?;
    let state = state_on(&mut tx, issue, include_description).await?;
    tx.commit().await?;
    Ok(state)
}

pub(crate) async fn detail_on(
    conn: &mut SqliteConnection,
    issue: Uuid,
    version: Uuid,
) -> Result<VersionDetail, ApiError> {
    sqlx::query_as("SELECT id,issue_id,version_number,description,revision,acceptance_criteria,acceptance_result,acceptance_result_updated_at FROM issue_versions WHERE issue_id=? AND id=?")
        .bind(issue).bind(version).fetch_optional(conn).await?
        .ok_or_else(|| ApiError::BadRequest("Version not found in this Issue".into()))
}

pub(crate) async fn previous_on(
    conn: &mut SqliteConnection,
    issue: Uuid,
    version: Uuid,
) -> Result<Option<Uuid>, ApiError> {
    Ok(sqlx::query_scalar("SELECT id FROM issue_versions WHERE issue_id=? AND version_number<(SELECT version_number FROM issue_versions WHERE issue_id=? AND id=?) ORDER BY version_number DESC LIMIT 1")
        .bind(issue).bind(issue).bind(version).fetch_optional(conn).await?)
}

#[cfg(test)]
pub(crate) async fn clone_version(
    pool: &SqlitePool,
    project: Uuid,
    issue: Uuid,
    source: Uuid,
    destination: Uuid,
) -> Result<VersionState, IssueMutationError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let edit = super::issue_events::Edit::begin(pool, &mut tx, issue).await;
    let state = clone_on(&mut tx, project, issue, source, destination).await?;
    edit.commit(pool, tx, true)
        .await
        .map_err(super::issue_commit_failure)?;
    Ok(state)
}

/// The caller holds the writer transaction and owns the destination UUID.
pub(crate) async fn clone_on(
    conn: &mut SqliteConnection,
    project: Uuid,
    issue: Uuid,
    source: Uuid,
    destination: Uuid,
) -> Result<VersionState, IssueMutationError> {
    let (number, description, criteria): (i64, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT current.version_number, source.description, source.acceptance_criteria
             FROM local_issues i
             JOIN issue_versions current ON current.id=i.current_version_id
             JOIN issue_versions source ON source.issue_id=i.id AND source.id=?
             WHERE i.id=? AND i.project_id=?",
    )
    .bind(source)
    .bind(issue)
    .bind(project)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| ApiError::BadRequest("Source version not found in this Issue".into()))?;
    let reserved: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM integration_reservations WHERE resource_kind='card' AND resource_key=lower(hex(?)))",
    ).bind(issue).fetch_one(&mut *conn).await?;
    if reserved {
        return Err(ApiError::Conflict("Card reserved by formal Integration".into()).into());
    }
    let number = number
        .checked_add(1)
        .ok_or_else(|| ApiError::Conflict("Issue version number exhausted".into()))?;
    sqlx::query("INSERT INTO issue_versions(id,issue_id,version_number,description,acceptance_criteria) VALUES(?,?,?,?,?)")
        .bind(destination).bind(issue).bind(number).bind(description).bind(criteria)
        .execute(&mut *conn).await?;
    sqlx::query("UPDATE local_issues SET current_version_id=?,description=(SELECT description FROM issue_versions WHERE id=?),updated_at=(SELECT next_updated_at FROM local_issue_next_revision WHERE id=local_issues.id) WHERE id=?")
        .bind(destination).bind(destination).bind(issue).execute(&mut *conn).await?;
    db::models::issue_order::promote(conn, issue).await?;
    db::issue_search::sync(conn, issue).await?;
    let mut state = state_on(conn, issue, false).await?;
    state.created_version_id = Some(destination);
    Ok(state)
}

/// Check the adopted version and its contents under the caller's writer transaction.
pub(super) async fn save_current_on(
    conn: &mut SqliteConnection,
    issue: Uuid,
    expected_version_id: Option<Uuid>,
    expected_version_revision: Option<i64>,
    mut patch: EditVersion,
) -> Result<SavedFields, ApiError> {
    let current = pointer_on(conn, issue).await?;
    // An Issue revision issued before the upgrade can recur if a legacy
    // writer already rewound the clock. Verify the selected version too.
    let expected = expected_version_id.ok_or_else(|| {
        ApiError::BadRequest("Supply expected_version_id when editing the current version".into())
    })?;
    if expected != current {
        return Err(conflict());
    }
    patch.expected_revision = expected_version_revision.ok_or_else(|| {
        ApiError::BadRequest(
            "Supply expected_version_revision when editing the current version".into(),
        )
    })?;
    save_on(conn, issue, current, patch).await
}

pub(super) struct SavedFields {
    pub(super) specification_changed: bool,
    pub(super) search_changed: bool,
}

async fn save_on(
    conn: &mut SqliteConnection,
    issue: Uuid,
    version: Uuid,
    patch: EditVersion,
) -> Result<SavedFields, ApiError> {
    // Only the targeted row is read; projection and index writes stay in this transaction.
    let old = detail_on(conn, issue, version).await?;
    if old.version.revision != patch.expected_revision {
        return Err(conflict());
    }
    let criteria = patch
        .acceptance_criteria
        .map(|value| acceptance_text("acceptance_criteria", value))
        .transpose()?;
    let result = patch
        .acceptance_result
        .map(|value| acceptance_text("acceptance_result", value))
        .transpose()?;
    if result.is_some()
        && patch.expected_acceptance_result_updated_at.as_ref()
            != Some(&old.version.acceptance_result_updated_at)
    {
        if patch.expected_acceptance_result_updated_at.is_none() {
            return Err(ApiError::BadRequest(
                "Supply expected_acceptance_result_updated_at when updating the acceptance result"
                    .into(),
            ));
        }
        return Err(result_conflict());
    }
    let description = patch.description.unwrap_or(old.version.description.clone());
    let criteria = criteria.unwrap_or(old.acceptance_criteria.clone());
    let specification_changed =
        description != old.version.description || criteria != old.acceptance_criteria;
    let mut search_changed = specification_changed;
    if specification_changed {
        sqlx::query("UPDATE issue_versions SET description=?,acceptance_criteria=?,revision=revision+1 WHERE id=? AND issue_id=?")
            .bind(description).bind(criteria).bind(version).bind(issue).execute(&mut *conn).await?;
    }

    if let Some(result) = result
        && result != old.acceptance_result
    {
        let now = Utc::now();
        let previous = old
            .version
            .acceptance_result_updated_at
            .as_deref()
            .map(DateTime::parse_from_rfc3339)
            .transpose()
            .map_err(|_| {
                ApiError::BadRequest("Invalid stored acceptance result timestamp".into())
            })?;
        let timestamp = match previous {
            Some(previous) => now.max(
                previous
                    .with_timezone(&Utc)
                    .checked_add_signed(TimeDelta::milliseconds(1))
                    .ok_or_else(|| {
                        ApiError::BadRequest(
                            "Acceptance result timestamp cannot be advanced".into(),
                        )
                    })?,
            ),
            None => now,
        };
        sqlx::query("UPDATE issue_versions SET acceptance_result=?,acceptance_result_updated_at=? WHERE id=? AND issue_id=?")
            .bind(result).bind(timestamp.to_rfc3339_opts(SecondsFormat::Millis, true)).bind(version).bind(issue)
            .execute(conn).await?;
        search_changed = true;
    }
    Ok(SavedFields {
        specification_changed,
        search_changed,
    })
}

pub(crate) async fn edit(
    pool: &SqlitePool,
    issue: Uuid,
    version: Uuid,
    request: EditVersion,
) -> Result<VersionState, ApiError> {
    edit_outcome(pool, issue, version, request, false)
        .await
        .map_err(IssueMutationError::into_api_error)
}

pub(crate) async fn edit_outcome(
    pool: &SqlitePool,
    issue: Uuid,
    version: Uuid,
    request: EditVersion,
    include_description: bool,
) -> Result<VersionState, IssueMutationError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let edit = super::issue_events::Edit::begin(pool, &mut tx, issue).await;
    let (state, search_changed) =
        edit_on(&mut tx, issue, version, request, include_description).await?;
    edit.commit(pool, tx, search_changed)
        .await
        .map_err(super::issue_commit_failure)?;
    Ok(state)
}

pub(crate) async fn edit_on(
    conn: &mut SqliteConnection,
    issue: Uuid,
    version: Uuid,
    request: EditVersion,
    include_description: bool,
) -> Result<(VersionState, bool), IssueMutationError> {
    let current = pointer_on(conn, issue).await?;
    let saved = save_on(conn, issue, version, request).await?;
    if version == current && saved.specification_changed {
        sqlx::query("UPDATE local_issues SET description=(SELECT description FROM issue_versions WHERE id=?),updated_at=(SELECT next_updated_at FROM local_issue_next_revision WHERE id=local_issues.id) WHERE id=?")
            .bind(version).bind(issue).execute(&mut *conn).await?;
        db::models::issue_order::promote(conn, issue).await?;
    }
    let state = state_on(conn, issue, include_description).await?;
    let search_changed = version == current && saved.search_changed;
    if search_changed {
        db::issue_search::sync(conn, issue).await?;
    }
    Ok((state, search_changed))
}

pub(super) fn router() -> Router<DeploymentImpl> {
    Router::new()
        .route(
            "/v1/issues/{issue_id}/versions",
            get(get_versions).post(create_version),
        )
        .route(
            "/v1/issues/{issue_id}/versions/{version_id}",
            get(get_version).patch(edit_version),
        )
}

#[derive(Deserialize)]
struct VersionsQuery {
    #[serde(default)]
    metadata_only: bool,
}

async fn get_versions(
    State(d): State<DeploymentImpl>,
    Path(issue): Path<Uuid>,
    Query(query): Query<VersionsQuery>,
) -> Result<Json<Value>, ApiError> {
    let state = list_with_description(&d.db().pool, issue, !query.metadata_only).await?;
    Ok(Json(if query.metadata_only {
        state.metadata()
    } else {
        json!(state)
    }))
}

async fn create_version(
    State(d): State<DeploymentImpl>,
    Extension(actor): Extension<server_access::Principal>,
    Path(issue): Path<Uuid>,
    Json(request): Json<CreateVersion>,
) -> Result<(axum::http::StatusCode, Json<Value>), ApiError> {
    crate::remote_mcp::issue_versions::board_clone(&d.db().pool, &actor, issue, request).await
}

async fn edit_version(
    State(d): State<DeploymentImpl>,
    Path((issue, version)): Path<(Uuid, Uuid)>,
    Json(request): Json<EditVersion>,
) -> Result<Json<VersionState>, ApiError> {
    Ok(Json(edit(&d.db().pool, issue, version, request).await?))
}

async fn get_version(
    State(d): State<DeploymentImpl>,
    Path((issue, version)): Path<(Uuid, Uuid)>,
) -> Result<Json<VersionDetail>, ApiError> {
    let mut conn = d.db().pool.acquire().await?;
    Ok(Json(detail_on(&mut conn, issue, version).await?))
}
