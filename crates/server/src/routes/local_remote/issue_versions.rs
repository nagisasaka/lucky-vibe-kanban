//! Named, editable Issue specifications and their retrospective acceptance records.
use axum::{
    Router,
    extract::{Json, Path, Query, State},
    routing::{get, post},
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
    pub name: String,
    pub description: Option<String>,
    pub revision: i64,
    pub acceptance_result_updated_at: Option<String>,
}

impl IssueVersion {
    pub(crate) fn metadata(&self) -> Value {
        json!({
            "id": self.id, "issue_id": self.issue_id, "name": self.name,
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
    pub current_revision: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_version_id: Option<Uuid>,
}

impl VersionState {
    pub(crate) fn metadata(&self) -> Value {
        let mut state = json!({
            "versions": self.versions.iter().map(IssueVersion::metadata).collect::<Vec<_>>(),
            "current_version_id": self.current_version_id,
            "current_revision": self.current_revision,
        });
        if let Some(version) = self.created_version_id {
            state["created_version_id"] = json!(version);
        }
        state
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateVersion {
    pub name: String,
    pub source_version_id: Option<Uuid>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EditVersion {
    pub expected_revision: i64,
    pub name: Option<String>,
    #[serde(default, deserialize_with = "api_types::some_if_present")]
    pub description: Option<Option<String>>,
    pub acceptance_criteria: Option<String>,
    pub acceptance_result: Option<String>,
    #[serde(default, deserialize_with = "api_types::some_if_present")]
    pub expected_acceptance_result_updated_at: Option<Option<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SelectVersion {
    pub version_id: Uuid,
    pub expected_current_revision: i64,
    pub expected_version_revision: i64,
}

fn conflict() -> ApiError {
    ApiError::Conflict("Issue version changed; keep your draft and reload before retrying".into())
}

pub(crate) fn result_conflict() -> ApiError {
    ApiError::Conflict(
        "Acceptance result changed; keep your draft and reload before retrying".into(),
    )
}

fn validate_name(name: &str) -> Result<(), ApiError> {
    if name.trim().is_empty() || name.chars().count() > 200 {
        return Err(ApiError::BadRequest(
            "Version name must contain 1–200 characters".into(),
        ));
    }
    Ok(())
}

pub(crate) fn acceptance_text(field: &str, value: String) -> Result<Option<String>, ApiError> {
    if value.chars().count() > 64_000 {
        return Err(ApiError::BadRequest(format!(
            "{field} exceeds 64000 characters"
        )));
    }
    Ok((!value.is_empty()).then_some(value))
}

pub(crate) async fn pointer_on(
    conn: &mut SqliteConnection,
    issue: Uuid,
) -> Result<(Uuid, i64), ApiError> {
    sqlx::query_as(
        "SELECT current_version_id,current_version_revision FROM local_issues WHERE id=?",
    )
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
    let (current_version_id, current_revision) = pointer_on(conn, issue).await?;
    let sql = if include_description {
        "SELECT id,issue_id,name,description,revision,acceptance_result_updated_at FROM issue_versions WHERE issue_id=? ORDER BY rowid"
    } else {
        "SELECT id,issue_id,name,NULL AS description,revision,acceptance_result_updated_at FROM issue_versions WHERE issue_id=? ORDER BY rowid"
    };
    let versions = sqlx::query_as(sql).bind(issue).fetch_all(conn).await?;
    Ok(VersionState {
        versions,
        current_version_id,
        current_revision,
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
    sqlx::query_as("SELECT id,issue_id,name,description,revision,acceptance_criteria,acceptance_result,acceptance_result_updated_at FROM issue_versions WHERE issue_id=? AND id=?")
        .bind(issue).bind(version).fetch_optional(conn).await?
        .ok_or_else(|| ApiError::BadRequest("Version not found in this Issue".into()))
}

/// A previous version is defined by the same insertion order as the version list.
pub(crate) async fn previous_on(
    conn: &mut SqliteConnection,
    issue: Uuid,
    version: Uuid,
) -> Result<Option<Uuid>, ApiError> {
    Ok(sqlx::query_scalar("SELECT id FROM issue_versions WHERE issue_id=? AND rowid<(SELECT rowid FROM issue_versions WHERE issue_id=? AND id=?) ORDER BY rowid DESC LIMIT 1")
        .bind(issue).bind(issue).bind(version).fetch_optional(conn).await?)
}

pub(crate) async fn create(
    pool: &SqlitePool,
    issue: Uuid,
    request: CreateVersion,
) -> Result<VersionState, ApiError> {
    create_outcome(pool, issue, request, true)
        .await
        .map_err(IssueMutationError::into_api_error)
}

pub(crate) async fn create_outcome(
    pool: &SqlitePool,
    issue: Uuid,
    request: CreateVersion,
    include_description: bool,
) -> Result<VersionState, IssueMutationError> {
    validate_name(&request.name)?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let source: (Option<String>, Option<String>) = match request.source_version_id {
        Some(id) => sqlx::query_as(
            "SELECT description,acceptance_criteria FROM issue_versions WHERE issue_id=? AND id=?",
        )
        .bind(issue)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| ApiError::BadRequest("Source version not found in this Issue".into()))?,
        None => (None, None),
    };
    let created_version_id = Uuid::new_v4();
    sqlx::query("INSERT INTO issue_versions(id,issue_id,name,description,acceptance_criteria) VALUES(?,?,?,?,?)")
        .bind(created_version_id)
        .bind(issue)
        .bind(request.name)
        .bind(source.0)
        .bind(source.1)
        .execute(&mut *tx)
        .await?;
    let mut state = state_on(&mut tx, issue, include_description).await?;
    state.created_version_id = Some(created_version_id);
    tx.commit().await.map_err(super::issue_commit_failure)?;
    Ok(state)
}

/// Called under BEGIN IMMEDIATE after the caller checks its Issue revision.
pub(crate) async fn save_current_on(
    conn: &mut SqliteConnection,
    issue: Uuid,
    expected_version_id: Option<Uuid>,
    expected_version_revision: Option<i64>,
    mut patch: EditVersion,
) -> Result<bool, ApiError> {
    let (current, _) = pointer_on(conn, issue).await?;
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

async fn save_on(
    conn: &mut SqliteConnection,
    issue: Uuid,
    version: Uuid,
    patch: EditVersion,
) -> Result<bool, ApiError> {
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
    let spec_changed = patch.name.is_some() || patch.description.is_some() || criteria.is_some();
    let description = patch.description.unwrap_or(old.version.description.clone());
    let criteria = criteria.unwrap_or(old.acceptance_criteria.clone());
    let mut search_changed =
        description != old.version.description || criteria != old.acceptance_criteria;
    if spec_changed {
        sqlx::query("UPDATE issue_versions SET name=?,description=?,acceptance_criteria=?,revision=revision+1 WHERE id=? AND issue_id=?")
            .bind(patch.name.unwrap_or(old.version.name))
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
    Ok(search_changed)
}

pub(crate) async fn edit(
    pool: &SqlitePool,
    issue: Uuid,
    version: Uuid,
    request: EditVersion,
) -> Result<VersionState, ApiError> {
    edit_outcome(pool, issue, version, request, true)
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
    if let Some(name) = &request.name {
        validate_name(name)?;
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let (current, _) = pointer_on(&mut tx, issue).await?;
    let spec_saved = request.description.is_some() || request.acceptance_criteria.is_some();
    let search_changed = save_on(&mut tx, issue, version, request).await?;
    if version == current && spec_saved {
        sqlx::query("UPDATE local_issues SET description=(SELECT description FROM issue_versions WHERE id=?),updated_at=(SELECT next_updated_at FROM local_issue_next_revision WHERE id=local_issues.id) WHERE id=?")
            .bind(version).bind(issue).execute(&mut *tx).await?;
        db::models::issue_order::promote(&mut tx, issue).await?;
    }
    let state = state_on(&mut tx, issue, include_description).await?;
    let commit = if version == current && search_changed {
        db::issue_search::sync(&mut tx, issue).await?;
        db::issue_search::commit(tx, pool).await
    } else {
        tx.commit().await
    };
    commit.map_err(super::issue_commit_failure)?;
    Ok(state)
}

pub(crate) async fn select(
    pool: &SqlitePool,
    issue: Uuid,
    request: SelectVersion,
) -> Result<VersionState, ApiError> {
    select_outcome(pool, issue, request, true)
        .await
        .map_err(IssueMutationError::into_api_error)
}

pub(crate) async fn select_outcome(
    pool: &SqlitePool,
    issue: Uuid,
    request: SelectVersion,
    include_description: bool,
) -> Result<VersionState, IssueMutationError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let (current, revision) = pointer_on(&mut tx, issue).await?;
    let target: Option<i64> =
        sqlx::query_scalar("SELECT revision FROM issue_versions WHERE issue_id=? AND id=?")
            .bind(issue)
            .bind(request.version_id)
            .fetch_optional(&mut *tx)
            .await?;
    if target.is_none() {
        return Err(ApiError::BadRequest("Version not found in this Issue".into()).into());
    }
    if revision != request.expected_current_revision
        || target != Some(request.expected_version_revision)
    {
        return Err(conflict().into());
    }
    let selection_changed = current != request.version_id;
    if selection_changed {
        sqlx::query("UPDATE local_issues SET current_version_id=?,current_version_revision=current_version_revision+1,description=(SELECT description FROM issue_versions WHERE id=?),updated_at=(SELECT next_updated_at FROM local_issue_next_revision WHERE id=local_issues.id) WHERE id=?")
            .bind(request.version_id).bind(request.version_id).bind(issue).execute(&mut *tx).await?;
        db::issue_search::sync(&mut tx, issue).await?;
        db::models::issue_order::promote(&mut tx, issue).await?;
    }
    let state = state_on(&mut tx, issue, include_description).await?;
    let commit = if selection_changed {
        db::issue_search::commit(tx, pool).await
    } else {
        tx.commit().await
    };
    commit.map_err(super::issue_commit_failure)?;
    Ok(state)
}

pub(super) fn router() -> Router<DeploymentImpl> {
    Router::new()
        .route(
            "/v1/issues/{issue_id}/versions",
            get(get_versions).post(create_version),
        )
        .route(
            "/v1/issues/{issue_id}/versions/current",
            post(select_version),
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
    Path(issue): Path<Uuid>,
    Json(request): Json<CreateVersion>,
) -> Result<Json<VersionState>, ApiError> {
    Ok(Json(create(&d.db().pool, issue, request).await?))
}

async fn edit_version(
    State(d): State<DeploymentImpl>,
    Path((issue, version)): Path<(Uuid, Uuid)>,
    Json(request): Json<EditVersion>,
) -> Result<Json<VersionState>, ApiError> {
    Ok(Json(edit(&d.db().pool, issue, version, request).await?))
}

async fn select_version(
    State(d): State<DeploymentImpl>,
    Path(issue): Path<Uuid>,
    Json(request): Json<SelectVersion>,
) -> Result<Json<VersionState>, ApiError> {
    Ok(Json(select(&d.db().pool, issue, request).await?))
}

async fn get_version(
    State(d): State<DeploymentImpl>,
    Path((issue, version)): Path<(Uuid, Uuid)>,
) -> Result<Json<VersionDetail>, ApiError> {
    let mut conn = d.db().pool.acquire().await?;
    Ok(Json(detail_on(&mut conn, issue, version).await?))
}
