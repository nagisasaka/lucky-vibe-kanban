pub mod board_api;
pub(crate) mod issue_archive;
pub(crate) mod issue_attachments;
pub(crate) mod issue_delete;
pub(crate) mod issue_relations;
#[cfg(test)]
mod issue_update_tests;
pub(crate) mod issue_versions;
use api_types::{
    BoardMember, BoardMembersResponse, CreateIssueAssigneeRequest,
    CreateIssueCommentReactionRequest, CreateIssueCommentRequest, CreateIssueFollowerRequest,
    CreateIssueRelationshipRequest, CreateIssueRequest, CreateIssueTagRequest,
    CreateProjectRequest, CreateProjectStatusRequest, CreateTagRequest, DeleteResponse, Issue,
    IssueAssignee, IssueComment, IssueCommentReaction, IssueFollower, IssuePriority,
    IssueRelationship, IssueRelationshipType, IssueSummary, IssueTag, MemberRole, MutationResponse,
    Project, ProjectStatus, ProjectStatusKind, Tag, UpdateIssueCommentRequest, UpdateIssueRequest,
    UpdateProjectRequest, UpdateProjectStatusRequest, UpdateTagRequest, Workspace,
};
use axum::{
    Router,
    extract::{Json, Path, Query, State},
    response::Json as ResponseJson,
    routing::{delete, get, patch, post},
};
use chrono::{DateTime, Utc};
use db::models::{agent_runtime::ISSUE_REVIEW_ONLY_SQL, workspace::Workspace as DbWorkspace};
use deployment::Deployment;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqlitePool, sqlite::SqliteRow};
use uuid::Uuid;

use crate::{DeploymentImpl, error::ApiError, routes::workflows};

const LOCAL_PROJECT_COLOR: &str = "210 80% 52%";

const DEFAULT_TAGS: [(&str, &str); 4] = [
    ("bug", "355 65% 53%"),
    ("feature", "124 82% 30%"),
    ("survey", "205 100% 40%"),
    ("system", "0 0% 50%"),
];

#[derive(Debug, Deserialize)]
struct ProjectQuery {
    project_id: Option<Uuid>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum BoardIssueScope {
    #[default]
    Active,
    All,
    Selected,
}

#[derive(Debug, Deserialize)]
struct BoardIssuesQuery {
    project_id: Option<Uuid>,
    #[serde(default)]
    scope: BoardIssueScope,
    selected_issue_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
struct IssueQuery {
    issue_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
struct UserQuery {
    user_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
struct BulkUpdateProjectItem {
    id: Uuid,
    #[serde(flatten)]
    changes: UpdateProjectRequest,
}

#[derive(Debug, Deserialize)]
struct BulkUpdateProjectsRequest {
    updates: Vec<BulkUpdateProjectItem>,
}

#[derive(Debug, Deserialize)]
#[serde(try_from = "Value")]
struct BulkUpdateProjectStatusItem {
    id: Uuid,
    changes: UpdateProjectStatusRequest,
}

impl TryFrom<Value> for BulkUpdateProjectStatusItem {
    type Error = serde_json::Error;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        let Value::Object(mut fields) = value else {
            return Err(serde::de::Error::custom("Expected a status update object"));
        };
        let id = serde_json::from_value(fields.remove("id").unwrap_or_default())?;
        let changes = serde_json::from_value(Value::Object(fields))?;
        Ok(Self { id, changes })
    }
}

#[derive(Debug, Deserialize)]
struct BulkUpdateProjectStatusesRequest {
    updates: Vec<BulkUpdateProjectStatusItem>,
}

#[derive(Debug, Deserialize)]
#[serde(try_from = "Value")]
struct BulkUpdateIssueItem {
    id: Uuid,
    expected_sort_order: Option<f64>,
    changes: UpdateIssueRequest,
}

impl TryFrom<Value> for BulkUpdateIssueItem {
    type Error = serde_json::Error;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        #[derive(Deserialize)]
        struct Header {
            id: Uuid,
            expected_sort_order: Option<f64>,
        }
        // serde flatten buffers decimal JSON numbers as maps when
        // arbitrary_precision is enabled. Deserialize the original JSON Value
        // directly so fractional DnD ranks retain their existing f64 contract.
        let header: Header = serde_json::from_value(value.clone())?;
        Ok(Self {
            id: header.id,
            expected_sort_order: header.expected_sort_order,
            changes: serde_json::from_value(value)?,
        })
    }
}

#[derive(Debug, Deserialize)]
struct BulkUpdateIssuesRequest {
    updates: Vec<BulkUpdateIssueItem>,
}

pub fn router(deployment: &DeploymentImpl) -> Router<DeploymentImpl> {
    Router::new()
        .route("/v1/members", get(list_members))
        .route("/v1/fallback/projects", get(fallback_projects))
        .route(
            "/v1/fallback/project_statuses",
            get(fallback_project_statuses),
        )
        .route("/v1/fallback/issues", get(fallback_issues))
        .route("/v1/fallback/tags", get(fallback_tags))
        .route("/v1/fallback/issue_tags", get(fallback_issue_tags))
        .route(
            "/v1/fallback/issue_assignees",
            get(fallback_issue_assignees),
        )
        .route(
            "/v1/fallback/issue_followers",
            get(fallback_issue_followers),
        )
        .route(
            "/v1/fallback/issue_relationships",
            get(fallback_issue_relationships),
        )
        .route(
            "/v1/fallback/project_workspaces",
            get(fallback_project_workspaces),
        )
        .route(
            "/v1/fallback/user_workspaces",
            get(fallback_user_workspaces),
        )
        .route("/v1/fallback/issue_comments", get(fallback_issue_comments))
        .route(
            "/v1/fallback/issue_comment_reactions",
            get(fallback_issue_comment_reactions),
        )
        .route("/v1/fallback/workflows", get(fallback_workflows))
        .route("/v1/fallback/workflow_runs", get(fallback_workflow_runs))
        .route(
            "/v1/fallback/node_executions",
            get(fallback_node_executions),
        )
        .route("/v1/projects", post(create_project))
        .route("/v1/projects/bulk", post(bulk_update_projects))
        .route(
            "/v1/projects/{project_id}",
            get(get_project)
                .patch(update_project)
                .delete(delete_project),
        )
        .route("/v1/project_statuses", post(create_project_status))
        .route(
            "/v1/project_statuses/bulk",
            post(bulk_update_project_statuses),
        )
        .route(
            "/v1/project_statuses/{status_id}",
            patch(update_project_status).delete(delete_project_status),
        )
        .route("/v1/issues", post(create_issue))
        .route("/v1/issues/bulk", post(bulk_update_issues))
        .merge(issue_versions::router())
        .merge(issue_attachments::router())
        .route(
            "/v1/issues/{issue_id}",
            get(get_issue).patch(update_issue).delete(delete_issue),
        )
        .route("/v1/tags", post(create_tag))
        .route("/v1/tags/{tag_id}", patch(update_tag).delete(delete_tag))
        .route("/v1/issue_tags", post(create_issue_tag))
        .route("/v1/issue_tags/{issue_tag_id}", delete(delete_issue_tag))
        .route("/v1/issue_assignees", post(create_issue_assignee))
        .route(
            "/v1/issue_assignees/{issue_assignee_id}",
            delete(delete_issue_assignee),
        )
        .route("/v1/issue_followers", post(create_issue_follower))
        .route(
            "/v1/issue_followers/{issue_follower_id}",
            delete(delete_issue_follower),
        )
        .route("/v1/issue_relationships", post(create_issue_relationship))
        .route(
            "/v1/issue_relationships/{relationship_id}",
            delete(delete_issue_relationship),
        )
        .route("/v1/issue_comments", post(create_issue_comment))
        .route(
            "/v1/issue_comments/{comment_id}",
            patch(update_issue_comment).delete(delete_issue_comment),
        )
        .route(
            "/v1/issue_comment_reactions",
            post(create_issue_comment_reaction),
        )
        .route(
            "/v1/issue_comment_reactions/{reaction_id}",
            delete(delete_issue_comment_reaction),
        )
        .route(
            "/v1/issues/{issue_id}/workspaces",
            get(list_issue_workspaces),
        )
        .merge(workflows::router(deployment))
}

fn local_user_id() -> Uuid {
    server_access::actor_id()
}

fn txid() -> i64 {
    Utc::now().timestamp_millis()
}

fn priority_to_str(priority: IssuePriority) -> &'static str {
    match priority {
        IssuePriority::Urgent => "urgent",
        IssuePriority::High => "high",
        IssuePriority::Medium => "medium",
        IssuePriority::Low => "low",
    }
}

fn priority_from_str(value: Option<String>) -> Option<IssuePriority> {
    match value.as_deref() {
        Some("urgent") => Some(IssuePriority::Urgent),
        Some("high") => Some(IssuePriority::High),
        Some("medium") => Some(IssuePriority::Medium),
        Some("low") => Some(IssuePriority::Low),
        _ => Some(IssuePriority::Medium),
    }
}

fn relationship_type_to_str(relationship_type: IssueRelationshipType) -> &'static str {
    match relationship_type {
        IssueRelationshipType::Blocking => "blocking",
        IssueRelationshipType::Related => "related",
        IssueRelationshipType::HasDuplicate => "has_duplicate",
    }
}

fn relationship_type_from_str(value: String) -> IssueRelationshipType {
    match value.as_str() {
        "blocking" => IssueRelationshipType::Blocking,
        "has_duplicate" => IssueRelationshipType::HasDuplicate,
        _ => IssueRelationshipType::Related,
    }
}

fn empty_rows(table: &str) -> ResponseJson<Value> {
    ResponseJson(json!({ table: [] }))
}

pub(crate) async fn project_exists(pool: &SqlitePool, project_id: Uuid) -> Result<bool, ApiError> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM projects WHERE id = ?")
        .bind(project_id)
        .fetch_one(pool)
        .await?;
    Ok(count > 0)
}

async fn ensure_project_metadata(pool: &SqlitePool) -> Result<(), ApiError> {
    let rows = sqlx::query(
        r#"
        SELECT p.id
        FROM projects p
        LEFT JOIN local_project_metadata m ON m.project_id = p.id
        WHERE m.project_id IS NULL
        ORDER BY p.created_at ASC
        "#,
    )
    .fetch_all(pool)
    .await?;

    for row in rows {
        let project_id: Uuid = row.try_get("id")?;
        let sort_order: i32 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM local_project_metadata",
        )
        .fetch_one(pool)
        .await?;

        sqlx::query(
            r#"
            INSERT INTO local_project_metadata
                (project_id, color, sort_order)
            VALUES (?, ?, ?)
            "#,
        )
        .bind(project_id)
        .bind(LOCAL_PROJECT_COLOR)
        .bind(sort_order)
        .execute(pool)
        .await?;
    }

    Ok(())
}

fn project_from_row(row: &SqliteRow) -> Result<Project, sqlx::Error> {
    Ok(Project {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        key: row.try_get("key")?,
        color: row.try_get("color")?,
        sort_order: row.try_get("sort_order")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

async fn list_local_projects(pool: &SqlitePool) -> Result<Vec<Project>, ApiError> {
    ensure_project_metadata(pool).await?;

    let rows = sqlx::query(
        r#"
        SELECT
            p.id,
            p.name,
            p.key,
            m.color,
            m.sort_order,
            p.created_at,
            p.updated_at
        FROM projects p
        JOIN local_project_metadata m ON m.project_id = p.id
        ORDER BY m.sort_order ASC, p.created_at ASC
        "#,
    )
    .fetch_all(pool)
    .await?;

    rows.iter()
        .map(project_from_row)
        .collect::<Result<Vec<_>, _>>()
        .map_err(ApiError::from)
}

pub(crate) async fn get_local_project(
    pool: &SqlitePool,
    project_id: Uuid,
) -> Result<Project, ApiError> {
    ensure_project_metadata(pool).await?;

    let row = sqlx::query(
        r#"
        SELECT
            p.id,
            p.name,
            p.key,
            m.color,
            m.sort_order,
            p.created_at,
            p.updated_at
        FROM projects p
        JOIN local_project_metadata m ON m.project_id = p.id
        WHERE p.id = ?
        "#,
    )
    .bind(project_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| ApiError::BadRequest("Project not found".to_string()))?;

    project_from_row(&row).map_err(ApiError::from)
}

async fn create_local_project(
    pool: &SqlitePool,
    request: CreateProjectRequest,
) -> Result<Project, ApiError> {
    let key = api_types::normalize_project_key(&request.key)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let project_id = request.id.unwrap_or_else(Uuid::new_v4);
    let sort_order: i32 =
        sqlx::query_scalar("SELECT COALESCE(MAX(sort_order), -1) + 1 FROM local_project_metadata")
            .fetch_one(&mut *tx)
            .await?;

    sqlx::query("INSERT INTO projects (id, name, key) VALUES (?, ?, ?)")
        .bind(project_id)
        .bind(request.name)
        .bind(key)
        .execute(&mut *tx)
        .await
        .map_err(|error| match &error {
            sqlx::Error::Database(db)
                if db.is_unique_violation() && db.message().contains("projects.key") =>
            {
                ApiError::Conflict("Project key is already in use".into())
            }
            _ => ApiError::from(error),
        })?;

    sqlx::query(
        r#"
        INSERT INTO local_project_metadata
            (project_id, color, sort_order)
        VALUES (?, ?, ?)
        "#,
    )
    .bind(project_id)
    .bind(request.color)
    .bind(sort_order)
    .execute(&mut *tx)
    .await?;

    db::models::project_status::seed_default_statuses(&mut tx, project_id).await?;
    seed_default_tags(&mut tx, project_id).await?;
    tx.commit().await?;
    get_local_project(pool, project_id).await
}

async fn update_local_project(
    pool: &SqlitePool,
    project_id: Uuid,
    changes: UpdateProjectRequest,
) -> Result<Project, ApiError> {
    if let Some(name) = changes.name {
        sqlx::query(
            "UPDATE projects SET name = ?, updated_at = datetime('now', 'subsec') WHERE id = ?",
        )
        .bind(name)
        .bind(project_id)
        .execute(pool)
        .await?;
    }

    if changes.color.is_some() || changes.sort_order.is_some() {
        ensure_project_metadata(pool).await?;

        let existing = get_local_project(pool, project_id).await?;
        sqlx::query(
            r#"
            UPDATE local_project_metadata
            SET color = ?, sort_order = ?, updated_at = datetime('now', 'subsec')
            WHERE project_id = ?
            "#,
        )
        .bind(changes.color.unwrap_or(existing.color))
        .bind(changes.sort_order.unwrap_or(existing.sort_order))
        .bind(project_id)
        .execute(pool)
        .await?;
    }

    get_local_project(pool, project_id).await
}

fn status_from_row(row: &SqliteRow) -> Result<ProjectStatus, sqlx::Error> {
    Ok(ProjectStatus {
        id: row.try_get("id")?,
        project_id: row.try_get("project_id")?,
        name: row.try_get("name")?,
        kind: row.try_get("kind")?,
        color: row.try_get("color")?,
        sort_order: row.try_get("sort_order")?,
        hidden: row.try_get("hidden")?,
        created_at: row.try_get("created_at")?,
    })
}

pub(crate) async fn list_project_statuses(
    pool: &SqlitePool,
    project_id: Uuid,
) -> Result<Vec<ProjectStatus>, ApiError> {
    let rows = sqlx::query(
        r#"
        SELECT id, project_id, name, kind, color, sort_order, hidden, created_at
        FROM local_project_statuses
        WHERE project_id = ?
        ORDER BY sort_order ASC
        "#,
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?;

    rows.iter()
        .map(status_from_row)
        .collect::<Result<Vec<_>, _>>()
        .map_err(ApiError::from)
}

async fn get_project_status<'a>(
    executor: impl sqlx::Executor<'a, Database = sqlx::Sqlite>,
    status_id: Uuid,
) -> Result<ProjectStatus, ApiError> {
    let row = sqlx::query(
        r#"
        SELECT id, project_id, name, kind, color, sort_order, hidden, created_at
        FROM local_project_statuses
        WHERE id = ?
        "#,
    )
    .bind(status_id)
    .fetch_optional(executor)
    .await?
    .ok_or_else(|| ApiError::BadRequest("Project status not found".to_string()))?;

    status_from_row(&row).map_err(ApiError::from)
}

pub(crate) async fn ensure_default_statuses(
    pool: &SqlitePool,
    project_id: Uuid,
) -> Result<Vec<ProjectStatus>, ApiError> {
    if !project_exists(pool, project_id).await? {
        return Ok(Vec::new());
    }

    let statuses = list_project_statuses(pool, project_id).await?;
    if statuses
        .iter()
        .filter(|status| status.kind.is_some())
        .count()
        == ProjectStatusKind::DEFAULTS.len()
    {
        return Ok(statuses);
    }
    let mut tx = pool.begin().await?;
    db::models::project_status::seed_default_statuses(&mut tx, project_id).await?;
    tx.commit().await?;
    list_project_statuses(pool, project_id).await
}

fn validate_custom_status_name(name: &str) -> Result<(), ApiError> {
    if name.trim().is_empty() {
        return Err(ApiError::BadRequest("Column name must not be empty".into()));
    }
    if ProjectStatusKind::is_reserved_name(name) {
        return Err(ApiError::BadRequest(
            "Column name is reserved for a system status".into(),
        ));
    }
    Ok(())
}

async fn create_local_status(
    pool: &SqlitePool,
    request: CreateProjectStatusRequest,
) -> Result<ProjectStatus, ApiError> {
    validate_custom_status_name(&request.name)?;
    let id = request.id.unwrap_or_else(Uuid::new_v4);
    sqlx::query(
        r#"
        INSERT INTO local_project_statuses
            (id, project_id, name, color, sort_order, hidden)
        VALUES (?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(id)
    .bind(request.project_id)
    .bind(request.name.trim())
    .bind(request.color)
    .bind(request.sort_order)
    .bind(request.hidden)
    .execute(pool)
    .await?;

    get_project_status(pool, id).await
}

async fn update_local_status(
    connection: &mut sqlx::SqliteConnection,
    status_id: Uuid,
    changes: UpdateProjectStatusRequest,
) -> Result<ProjectStatus, ApiError> {
    let existing = get_project_status(&mut *connection, status_id).await?;
    if let Some(name) = &changes.name
        && name != &existing.name
    {
        if existing.kind.is_some() {
            return Err(ApiError::BadRequest(
                "System statuses cannot be renamed".into(),
            ));
        }
        validate_custom_status_name(name)?;
    }

    sqlx::query(
        r#"
        UPDATE local_project_statuses
        SET name = ?, color = ?, sort_order = ?, hidden = ?
        WHERE id = ?
        "#,
    )
    .bind(
        changes
            .name
            .as_deref()
            .map(str::trim)
            .unwrap_or(&existing.name),
    )
    .bind(changes.color.unwrap_or(existing.color))
    .bind(changes.sort_order.unwrap_or(existing.sort_order))
    .bind(changes.hidden.unwrap_or(existing.hidden))
    .bind(status_id)
    .execute(&mut *connection)
    .await?;

    get_project_status(connection, status_id).await
}

fn issue_from_row(row: &SqliteRow) -> Result<Issue, sqlx::Error> {
    let extension_metadata = row
        .try_get::<String, _>("extension_metadata")
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .unwrap_or(Value::Null);

    Ok(Issue {
        id: row.try_get("id")?,
        project_id: row.try_get("project_id")?,
        issue_number: row.try_get("issue_number")?,
        simple_id: row.try_get("simple_id")?,
        status_id: row.try_get("status_id")?,
        archived: row.try_get("archived")?,
        title: row.try_get("title")?,
        description: row.try_get("description")?,
        priority: priority_from_str(row.try_get("priority")?),
        start_date: row.try_get("start_date")?,
        target_date: row.try_get("target_date")?,
        completed_at: row.try_get("completed_at")?,
        sort_order: row.try_get("sort_order")?,
        parent_issue_id: row.try_get("parent_issue_id")?,
        parent_issue_sort_order: row.try_get("parent_issue_sort_order")?,
        extension_metadata,
        creator_user_id: row.try_get("creator_user_id")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn issue_summary_from_row(row: &SqliteRow) -> Result<IssueSummary, sqlx::Error> {
    let extension_metadata = row
        .try_get::<String, _>("extension_metadata")
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .unwrap_or(Value::Null);

    Ok(IssueSummary {
        id: row.try_get("id")?,
        project_id: row.try_get("project_id")?,
        issue_number: row.try_get("issue_number")?,
        simple_id: row.try_get("simple_id")?,
        status_id: row.try_get("status_id")?,
        review_only: row.try_get("review_only")?,
        archived: row.try_get("archived")?,
        title: row.try_get("title")?,
        description_preview: row.try_get("description_preview")?,
        priority: priority_from_str(row.try_get("priority")?),
        start_date: row.try_get("start_date")?,
        target_date: row.try_get("target_date")?,
        completed_at: row.try_get("completed_at")?,
        sort_order: row.try_get("sort_order")?,
        parent_issue_id: row.try_get("parent_issue_id")?,
        parent_issue_sort_order: row.try_get("parent_issue_sort_order")?,
        extension_metadata,
        creator_user_id: row.try_get("creator_user_id")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

// The board needs bounded previews, not the canonical body. Include only direct
// references of visible/selected Issues so archived relationships remain usable.
async fn list_project_issue_summaries(
    pool: &SqlitePool,
    project_id: Uuid,
    scope: BoardIssueScope,
    selected_issue_id: Option<Uuid>,
) -> Result<Vec<IssueSummary>, ApiError> {
    let sql = format!(
        r#"
        WITH seed AS (
            SELECT id, parent_issue_id FROM local_issues
            WHERE project_id = ?1 AND (archived = 0 OR id = ?3)
        ), visible_ids AS (
            SELECT id FROM seed
            UNION SELECT parent_issue_id FROM seed WHERE parent_issue_id IS NOT NULL
            UNION SELECT id FROM local_issues WHERE parent_issue_id IN (SELECT id FROM seed)
            UNION SELECT related_issue_id FROM local_issue_relationships
                WHERE issue_id IN (SELECT id FROM seed)
            UNION SELECT issue_id FROM local_issue_relationships
                WHERE related_issue_id IN (SELECT id FROM seed)
        )
        SELECT id, project_id, issue_number, simple_id, status_id, archived,
            title, substr(description, 1, 512) AS description_preview, priority,
            start_date, target_date, completed_at, sort_order, parent_issue_id,
            parent_issue_sort_order, extension_metadata, creator_user_id,
            created_at, updated_at, {ISSUE_REVIEW_ONLY_SQL} AS review_only
        FROM local_issues i
        WHERE project_id = ?1 AND CASE
            WHEN ?4 THEN id = ?3
            ELSE ?2 OR id IN (SELECT id FROM visible_ids)
        END
        ORDER BY sort_order ASC, created_at ASC
        "#,
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(project_id)
        .bind(matches!(scope, BoardIssueScope::All))
        .bind(selected_issue_id)
        .bind(matches!(scope, BoardIssueScope::Selected))
        .fetch_all(pool)
        .await?;
    rows.iter()
        .map(issue_summary_from_row)
        .collect::<Result<Vec<_>, _>>()
        .map_err(ApiError::from)
}

#[cfg(test)]
async fn list_project_issues(pool: &SqlitePool, project_id: Uuid) -> Result<Vec<Issue>, ApiError> {
    let rows = sqlx::query(
        r#"
        SELECT
            id,
            project_id,
            issue_number,
            simple_id,
            status_id,
            archived,
            title,
            description,
            priority,
            start_date,
            target_date,
            completed_at,
            sort_order,
            parent_issue_id,
            parent_issue_sort_order,
            extension_metadata,
            creator_user_id,
            created_at,
            updated_at
        FROM local_issues
        WHERE project_id = ?
        ORDER BY sort_order ASC, created_at ASC
        "#,
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?;

    rows.iter()
        .map(issue_from_row)
        .collect::<Result<Vec<_>, _>>()
        .map_err(ApiError::from)
}

pub(crate) async fn get_local_issue(pool: &SqlitePool, issue_id: Uuid) -> Result<Issue, ApiError> {
    get_local_issue_on(pool, issue_id).await
}

pub(crate) async fn get_local_issue_on<'e>(
    executor: impl sqlx::Executor<'e, Database = sqlx::Sqlite>,
    issue_id: Uuid,
) -> Result<Issue, ApiError> {
    let row = sqlx::query(
        r#"
        SELECT
            id,
            project_id,
            issue_number,
            simple_id,
            status_id,
            archived,
            title,
            description,
            priority,
            start_date,
            target_date,
            completed_at,
            sort_order,
            parent_issue_id,
            parent_issue_sort_order,
            extension_metadata,
            creator_user_id,
            created_at,
            updated_at
        FROM local_issues
        WHERE id = ?
        "#,
    )
    .bind(issue_id)
    .fetch_optional(executor)
    .await?
    .ok_or_else(|| ApiError::BadRequest("Issue not found".to_string()))?;

    issue_from_row(&row).map_err(ApiError::from)
}

pub(crate) async fn create_local_issue(
    pool: &SqlitePool,
    request: CreateIssueRequest,
) -> Result<Issue, ApiError> {
    create_local_issue_with_tags(pool, request, &[]).await
}

pub(crate) fn board_tag_error(error: db::models::board_tag::TagError) -> ApiError {
    match error {
        db::models::board_tag::TagError::Validation(message) => {
            ApiError::BadRequest(message.into())
        }
        db::models::board_tag::TagError::Database(error) => ApiError::from(error),
    }
}

/// Evidence about the write boundary, kept separate from the HTTP error contract.
#[derive(Debug)]
pub(crate) enum IssueMutationError {
    Failed(ApiError),
    OutcomeUnknown(ApiError),
}
impl From<ApiError> for IssueMutationError {
    fn from(error: ApiError) -> Self {
        Self::Failed(error)
    }
}
impl From<sqlx::Error> for IssueMutationError {
    fn from(error: sqlx::Error) -> Self {
        Self::Failed(error.into())
    }
}
impl IssueMutationError {
    pub(crate) fn into_api_error(self) -> ApiError {
        match self {
            Self::Failed(error) | Self::OutcomeUnknown(error) => error,
        }
    }
}

pub(crate) fn issue_commit_failure(error: sqlx::Error) -> IssueMutationError {
    // SQLite constraint or lock rejection proves COMMIT did not apply. SQLx retains
    // the open transaction and rolls it back on drop. I/O/connection failures
    // do not supply that evidence and must remain unknown.
    if db::commit_definitely_rejected(&error) {
        IssueMutationError::Failed(error.into())
    } else {
        IssueMutationError::OutcomeUnknown(error.into())
    }
}

pub(crate) async fn create_local_issue_with_tags(
    pool: &SqlitePool,
    request: CreateIssueRequest,
    tag_ids: &[Uuid],
) -> Result<Issue, ApiError> {
    create_local_issue_with_tags_outcome(pool, request, tag_ids)
        .await
        .map_err(IssueMutationError::into_api_error)
}

pub(crate) async fn create_local_issue_with_tags_outcome(
    pool: &SqlitePool,
    request: CreateIssueRequest,
    tag_ids: &[Uuid],
) -> Result<Issue, IssueMutationError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let created = create_issue_on(&mut tx, request, tag_ids).await?;
    db::issue_search::commit(tx, pool)
        .await
        .map_err(issue_commit_failure)?;
    Ok(created)
}

pub(crate) async fn create_issue_on(
    conn: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    request: CreateIssueRequest,
    tag_ids: &[Uuid],
) -> Result<Issue, IssueMutationError> {
    let criteria = request
        .acceptance_criteria
        .map(|value| issue_versions::acceptance_text("acceptance_criteria", value))
        .transpose()?
        .flatten();
    let id = request.id.unwrap_or_else(Uuid::new_v4);
    issue_relations::validate_parent(conn, id, request.project_id, request.parent_issue_id).await?;
    let (issue_number, simple_id) =
        db::models::issue_number::next_issue_number(conn, request.project_id)
            .await
            .map_err(|error| match error {
                db::models::issue_number::IssueNumberError::Database(error) => {
                    ApiError::Database(error)
                }
                error @ db::models::issue_number::IssueNumberError::Exhausted => {
                    ApiError::BadRequest(error.to_string())
                }
            })?;
    let extension_metadata =
        serde_json::to_string(&request.extension_metadata).unwrap_or_else(|_| "null".to_string());

    sqlx::query(
        r#"
        INSERT INTO local_issues (
            id,
            project_id,
            issue_number,
            simple_id,
            status_id,
            title,
            description,
            priority,
            start_date,
            target_date,
            completed_at,
            sort_order,
            parent_issue_id,
            parent_issue_sort_order,
            extension_metadata,
            creator_user_id
        )
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(id)
    .bind(request.project_id)
    .bind(issue_number)
    .bind(simple_id)
    .bind(request.status_id)
    .bind(request.title)
    .bind(request.description)
    .bind(priority_to_str(
        request.priority.unwrap_or(IssuePriority::Medium),
    ))
    .bind(request.start_date)
    .bind(request.target_date)
    .bind(request.completed_at)
    .bind(request.sort_order.unwrap_or_default())
    .bind(request.parent_issue_id)
    .bind(request.parent_issue_sort_order)
    .bind(extension_metadata)
    .bind(local_user_id())
    .execute(&mut **conn)
    .await?;

    if let Some(criteria) = criteria {
        sqlx::query("UPDATE issue_versions SET acceptance_criteria=? WHERE issue_id=? AND id=(SELECT current_version_id FROM local_issues WHERE id=?)")
            .bind(criteria).bind(id).bind(id).execute(&mut **conn).await?;
    }
    if request.sort_order.is_none() {
        db::models::issue_order::promote_new(conn, id).await?;
    }
    db::issue_search::sync(conn, id).await?;
    for tag in tag_ids {
        db::models::board_tag::add(conn, id, *tag, None)
            .await
            .map_err(board_tag_error)?;
    }
    let created = get_local_issue_on(&mut **conn, id).await?;
    Ok(created)
}

pub(crate) async fn update_local_issue(
    pool: &SqlitePool,
    issue_id: Uuid,
    changes: UpdateIssueRequest,
) -> Result<Issue, ApiError> {
    update_local_issue_checked(pool, issue_id, changes, None).await
}

pub(crate) async fn update_local_issue_checked(
    pool: &SqlitePool,
    issue_id: Uuid,
    changes: UpdateIssueRequest,
    expected_updated_at: Option<DateTime<Utc>>,
) -> Result<Issue, ApiError> {
    update_local_issue_with_order_guard(pool, issue_id, changes, expected_updated_at, None).await
}

async fn update_local_issue_with_order_guard(
    pool: &SqlitePool,
    issue_id: Uuid,
    changes: UpdateIssueRequest,
    expected_updated_at: Option<DateTime<Utc>>,
    expected_sort_order: Option<f64>,
) -> Result<Issue, ApiError> {
    update_local_issue_with_order_guard_outcome(
        pool,
        issue_id,
        changes,
        expected_updated_at,
        expected_sort_order,
    )
    .await
    .map_err(IssueMutationError::into_api_error)
}

async fn update_local_issue_with_order_guard_outcome(
    pool: &SqlitePool,
    issue_id: Uuid,
    changes: UpdateIssueRequest,
    expected_updated_at: Option<DateTime<Utc>>,
    expected_sort_order: Option<f64>,
) -> Result<Issue, IssueMutationError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let (issue, search_changed) = update_issue_on(
        &mut tx,
        issue_id,
        changes,
        expected_updated_at,
        expected_sort_order,
    )
    .await?;
    if search_changed {
        db::issue_search::commit(tx, pool).await
    } else {
        tx.commit().await
    }
    .map_err(issue_commit_failure)?;
    Ok(issue)
}

pub(crate) async fn update_issue_on(
    conn: &mut sqlx::SqliteConnection,
    issue_id: Uuid,
    mut changes: UpdateIssueRequest,
    expected_updated_at: Option<DateTime<Utc>>,
    expected_sort_order: Option<f64>,
) -> Result<(Issue, bool), IssueMutationError> {
    let description = changes.description.take();
    let acceptance_criteria = changes.acceptance_criteria.take();
    let expected_updated_at = expected_updated_at.or(changes.expected_updated_at.take());
    let acceptance_result = changes.acceptance_result.take();
    let expected_acceptance_result_updated_at =
        changes.expected_acceptance_result_updated_at.take();
    let expected_version_id = changes.expected_version_id.take();
    let expected_version_revision = changes.expected_version_revision.take();
    let has_version_changes =
        description.is_some() || acceptance_criteria.is_some() || acceptance_result.is_some();
    let metadata_saved = changes != UpdateIssueRequest::default();
    // Reserve the writer before reading: a DEFERRED read transaction can fail
    // its write upgrade immediately despite busy_timeout when another writer
    // is reserved. Keep revision/rank checks on the snapshot acquired here.
    let existing = get_local_issue_on(&mut *conn, issue_id).await?;
    if metadata_saved && expected_updated_at.is_some_and(|revision| revision != existing.updated_at)
    {
        return Err(ApiError::Conflict(
            "Issue changed while the update was being submitted".into(),
        )
        .into());
    }
    let mut search_text_changed = changes
        .title
        .as_ref()
        .is_some_and(|title| title != &existing.title);
    let mut specification_changed = false;
    if has_version_changes {
        let saved = issue_versions::save_current_on(
            conn,
            issue_id,
            expected_version_id,
            expected_version_revision,
            issue_versions::EditVersion {
                description: description.clone(),
                acceptance_criteria,
                acceptance_result,
                expected_acceptance_result_updated_at,
                ..Default::default()
            },
        )
        .await?;
        specification_changed = saved.specification_changed;
        search_text_changed |= saved.search_changed;
    }
    // Retrospective records and unchanged version patches leave the Issue revision alone.
    if has_version_changes && !metadata_saved && !specification_changed {
        if search_text_changed {
            db::issue_search::sync(conn, issue_id).await?;
        }
        return Ok((existing, search_text_changed));
    }
    if let Some(parent) = changes.parent_issue_id {
        issue_relations::validate_parent(conn, issue_id, existing.project_id, parent).await?;
    }
    let extension_metadata = changes
        .extension_metadata
        .unwrap_or(existing.extension_metadata);
    let extension_metadata =
        serde_json::to_string(&extension_metadata).unwrap_or_else(|_| "null".to_string());

    // Recheck the drag's observed rank inside the write transaction. If an
    // activity committed after the browser calculated its drop, retain that
    // newer order; a simultaneous status move carries it to the new head.
    let order_conflict =
        expected_sort_order.is_some_and(|expected| existing.sort_order != expected);
    let carry_activity = order_conflict && changes.status_id.is_some();
    if order_conflict {
        changes.sort_order = None;
    }
    let manual_status_change = changes.status_id.map(|_| Utc::now());
    let updated = sqlx::query(
        r#"
        UPDATE local_issues
        SET
            status_id = COALESCE(?, status_id),
            agent_status_owner = CASE WHEN ? THEN NULL ELSE agent_status_owner END,
            agent_status_return_id = CASE WHEN ? THEN NULL ELSE agent_status_return_id END,
            agent_status_manual_changed_at = COALESCE(?, agent_status_manual_changed_at),
            title = ?,
            description = ?,
            priority = ?,
            start_date = ?,
            target_date = ?,
            completed_at = ?,
            sort_order = COALESCE(?, sort_order),
            parent_issue_id = ?,
            parent_issue_sort_order = ?,
            extension_metadata = ?,
            updated_at = (SELECT next_updated_at FROM local_issue_next_revision WHERE id=local_issues.id)
        WHERE id = ?
        "#,
    )
    .bind(changes.status_id)
    .bind(manual_status_change.is_some())
    .bind(manual_status_change.is_some())
    .bind(manual_status_change)
    .bind(changes.title.unwrap_or(existing.title))
    .bind(description.unwrap_or(existing.description))
    .bind(
        changes
            .priority
            .unwrap_or(existing.priority)
            .or(Some(IssuePriority::Medium))
            .map(priority_to_str),
    )
    .bind(changes.start_date.unwrap_or(existing.start_date))
    .bind(changes.target_date.unwrap_or(existing.target_date))
    .bind(changes.completed_at.unwrap_or(existing.completed_at))
    .bind(changes.sort_order)
    .bind(changes.parent_issue_id.unwrap_or(existing.parent_issue_id))
    .bind(
        changes
            .parent_issue_sort_order
            .unwrap_or(existing.parent_issue_sort_order),
    )
    .bind(extension_metadata)
    .bind(issue_id)
    .execute(&mut *conn)
    .await?;

    if updated.rows_affected() == 0 {
        return Err(ApiError::Conflict(
            "Issue changed while the update was being submitted".into(),
        )
        .into());
    }
    if specification_changed || carry_activity {
        db::models::issue_order::promote(conn, issue_id).await?;
    }
    if search_text_changed {
        db::issue_search::sync(conn, issue_id).await?;
    }
    Ok((
        get_local_issue_on(&mut *conn, issue_id).await?,
        search_text_changed,
    ))
}

async fn list_project_tags(pool: &SqlitePool, project_id: Uuid) -> Result<Vec<Tag>, ApiError> {
    let rows = sqlx::query(
        "SELECT id, project_id, name, color FROM local_tags WHERE project_id = ? ORDER BY name ASC",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?;

    rows.iter()
        .map(db::models::board_tag::definition_from_row)
        .collect::<Result<Vec<_>, _>>()
        .map_err(ApiError::from)
}

async fn seed_default_tags(
    connection: &mut sqlx::SqliteConnection,
    project_id: Uuid,
) -> Result<(), ApiError> {
    for (name, color) in DEFAULT_TAGS {
        sqlx::query(
            r#"
            INSERT INTO local_tags (id, project_id, name, color)
            SELECT ?, ?, ?, ?
            WHERE NOT EXISTS (
                SELECT 1 FROM local_tags
                WHERE project_id = ? AND name = ?
            )
            "#,
        )
        .bind(Uuid::new_v4())
        .bind(project_id)
        .bind(name)
        .bind(color)
        .bind(project_id)
        .bind(name)
        .execute(&mut *connection)
        .await?;
    }

    Ok(())
}

async fn get_local_tag(pool: &SqlitePool, tag_id: Uuid) -> Result<Tag, ApiError> {
    let row = sqlx::query("SELECT id, project_id, name, color FROM local_tags WHERE id = ?")
        .bind(tag_id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| ApiError::BadRequest("Tag not found".to_string()))?;

    db::models::board_tag::definition_from_row(&row).map_err(ApiError::from)
}

fn issue_tag_from_row(row: &SqliteRow) -> Result<IssueTag, sqlx::Error> {
    Ok(IssueTag {
        id: row.try_get("id")?,
        issue_id: row.try_get("issue_id")?,
        tag_id: row.try_get("tag_id")?,
    })
}

async fn list_project_issue_tags(
    pool: &SqlitePool,
    project_id: Uuid,
) -> Result<Vec<IssueTag>, ApiError> {
    let rows = sqlx::query(
        r#"
        SELECT it.id, it.issue_id, it.tag_id
        FROM local_issue_tags it
        JOIN local_issues i ON i.id = it.issue_id
        WHERE i.project_id = ?
        "#,
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?;

    rows.iter()
        .map(issue_tag_from_row)
        .collect::<Result<Vec<_>, _>>()
        .map_err(ApiError::from)
}

fn issue_assignee_from_row(row: &SqliteRow) -> Result<IssueAssignee, sqlx::Error> {
    Ok(IssueAssignee {
        id: row.try_get("id")?,
        issue_id: row.try_get("issue_id")?,
        user_id: row.try_get("user_id")?,
        assigned_at: row.try_get("assigned_at")?,
    })
}

async fn list_project_issue_assignees(
    pool: &SqlitePool,
    project_id: Uuid,
) -> Result<Vec<IssueAssignee>, ApiError> {
    let rows = sqlx::query(
        r#"
        SELECT ia.id, ia.issue_id, ia.user_id, ia.assigned_at
        FROM local_issue_assignees ia
        JOIN local_issues i ON i.id = ia.issue_id
        WHERE i.project_id = ?
        "#,
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?;

    rows.iter()
        .map(issue_assignee_from_row)
        .collect::<Result<Vec<_>, _>>()
        .map_err(ApiError::from)
}

fn issue_follower_from_row(row: &SqliteRow) -> Result<IssueFollower, sqlx::Error> {
    Ok(IssueFollower {
        id: row.try_get("id")?,
        issue_id: row.try_get("issue_id")?,
        user_id: row.try_get("user_id")?,
    })
}

async fn list_project_issue_followers(
    pool: &SqlitePool,
    project_id: Uuid,
) -> Result<Vec<IssueFollower>, ApiError> {
    let rows = sqlx::query(
        r#"
        SELECT f.id, f.issue_id, f.user_id
        FROM local_issue_followers f
        JOIN local_issues i ON i.id = f.issue_id
        WHERE i.project_id = ?
        "#,
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?;

    rows.iter()
        .map(issue_follower_from_row)
        .collect::<Result<Vec<_>, _>>()
        .map_err(ApiError::from)
}

fn issue_relationship_from_row(row: &SqliteRow) -> Result<IssueRelationship, sqlx::Error> {
    Ok(IssueRelationship {
        id: row.try_get("id")?,
        issue_id: row.try_get("issue_id")?,
        related_issue_id: row.try_get("related_issue_id")?,
        relationship_type: relationship_type_from_str(row.try_get("relationship_type")?),
        created_at: row.try_get("created_at")?,
    })
}

async fn list_project_issue_relationships(
    pool: &SqlitePool,
    project_id: Uuid,
) -> Result<Vec<IssueRelationship>, ApiError> {
    let rows = sqlx::query(
        r#"
        SELECT r.id, r.issue_id, r.related_issue_id, r.relationship_type, r.created_at
        FROM local_issue_relationships r
        JOIN local_issues i ON i.id = r.issue_id
        WHERE i.project_id = ?
        "#,
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?;

    rows.iter()
        .map(issue_relationship_from_row)
        .collect::<Result<Vec<_>, _>>()
        .map_err(ApiError::from)
}

fn issue_comment_from_row(row: &SqliteRow) -> Result<IssueComment, sqlx::Error> {
    Ok(IssueComment {
        id: row.try_get("id")?,
        issue_id: row.try_get("issue_id")?,
        author_id: row.try_get("author_id")?,
        parent_id: row.try_get("parent_id")?,
        message: row.try_get("message")?,
        reviewer_label: row.try_get("reviewer_label")?,
        target_revision: row.try_get("target_revision")?,
        recorded_principal: row.try_get("recorded_principal")?,
        current_issue_revision: row.try_get("current_issue_revision")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

async fn list_issue_comments(
    pool: &SqlitePool,
    issue_id: Uuid,
) -> Result<Vec<IssueComment>, ApiError> {
    let rows = sqlx::query(
        r#"
        SELECT c.*, i.updated_at AS current_issue_revision
        FROM local_issue_comments c JOIN local_issues i ON i.id = c.issue_id
        WHERE c.issue_id = ?
        ORDER BY c.created_at ASC, c.id ASC
        "#,
    )
    .bind(issue_id)
    .fetch_all(pool)
    .await?;

    rows.iter()
        .map(issue_comment_from_row)
        .collect::<Result<Vec<_>, _>>()
        .map_err(ApiError::from)
}

async fn get_issue_comment(pool: &SqlitePool, comment_id: Uuid) -> Result<IssueComment, ApiError> {
    let row = sqlx::query(
        r#"
        SELECT c.*, i.updated_at AS current_issue_revision
        FROM local_issue_comments c JOIN local_issues i ON i.id = c.issue_id
        WHERE c.id = ?
        "#,
    )
    .bind(comment_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| ApiError::BadRequest("Issue comment not found".to_string()))?;

    issue_comment_from_row(&row).map_err(ApiError::from)
}

fn issue_comment_reaction_from_row(row: &SqliteRow) -> Result<IssueCommentReaction, sqlx::Error> {
    Ok(IssueCommentReaction {
        id: row.try_get("id")?,
        comment_id: row.try_get("comment_id")?,
        user_id: row.try_get("user_id")?,
        emoji: row.try_get("emoji")?,
        created_at: row.try_get("created_at")?,
    })
}

async fn list_issue_comment_reactions(
    pool: &SqlitePool,
    issue_id: Uuid,
) -> Result<Vec<IssueCommentReaction>, ApiError> {
    let rows = sqlx::query(
        r#"
        SELECT r.id, r.comment_id, r.user_id, r.emoji, r.created_at
        FROM local_issue_comment_reactions r
        JOIN local_issue_comments c ON c.id = r.comment_id
        WHERE c.issue_id = ?
        ORDER BY r.created_at ASC
        "#,
    )
    .bind(issue_id)
    .fetch_all(pool)
    .await?;

    rows.iter()
        .map(issue_comment_reaction_from_row)
        .collect::<Result<Vec<_>, _>>()
        .map_err(ApiError::from)
}

async fn get_issue_comment_reaction(
    pool: &SqlitePool,
    reaction_id: Uuid,
) -> Result<IssueCommentReaction, ApiError> {
    let row = sqlx::query(
        r#"
        SELECT id, comment_id, user_id, emoji, created_at
        FROM local_issue_comment_reactions
        WHERE id = ?
        "#,
    )
    .bind(reaction_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| ApiError::BadRequest("Issue comment reaction not found".to_string()))?;

    issue_comment_reaction_from_row(&row).map_err(ApiError::from)
}

pub(crate) async fn list_project_workspaces(
    pool: &SqlitePool,
    project_id: Uuid,
) -> Result<Vec<Workspace>, ApiError> {
    let workspaces = sqlx::query_as::<_, Workspace>(
        r#"
        SELECT
            w.id,
            i.project_id,
            ? AS owner_user_id,
            i.id AS issue_id,
            i.simple_id AS issue_simple_id,
            w.id AS local_workspace_id,
            w.name,
            w.archived,
            NULL AS files_changed,
            NULL AS lines_added,
            NULL AS lines_removed,
            w.created_at,
            w.updated_at
        FROM workspaces w
        JOIN local_workspace_links l ON l.workspace_id = w.id
        JOIN local_issues i ON i.id = l.issue_id
        WHERE l.project_id = ? AND i.project_id = l.project_id
        ORDER BY w.updated_at DESC
        "#,
    )
    .bind(Uuid::from_u128(1))
    .bind(project_id)
    .fetch_all(pool)
    .await?;

    Ok(workspaces)
}

async fn list_user_workspaces(pool: &SqlitePool) -> Result<Vec<Workspace>, ApiError> {
    let workspaces = sqlx::query_as::<_, Workspace>(
        r#"
        SELECT
            w.id,
            i.project_id,
            ? AS owner_user_id,
            i.id AS issue_id,
            i.simple_id AS issue_simple_id,
            w.id AS local_workspace_id,
            w.name,
            w.archived,
            NULL AS files_changed,
            NULL AS lines_added,
            NULL AS lines_removed,
            w.created_at,
            w.updated_at
        FROM workspaces w
        JOIN local_workspace_links l ON l.workspace_id = w.id
        JOIN local_issues i ON i.id = l.issue_id
        ORDER BY w.updated_at DESC
        "#,
    )
    .bind(Uuid::from_u128(1))
    .fetch_all(pool)
    .await?;

    Ok(workspaces)
}

pub(crate) async fn visible_members(
    pool: &SqlitePool,
    issuer: &str,
) -> Result<Vec<BoardMember>, ApiError> {
    if issuer == "urn:lvk:local" {
        return Ok(vec![BoardMember {
            user_id: Uuid::from_u128(1),
            role: MemberRole::Admin,
            display_name: "Local".into(),
        }]);
    }
    let rows = sqlx::query("SELECT id,display_name,role FROM access_members WHERE issuer=? AND state='active' ORDER BY created_at")
        .bind(issuer).fetch_all(pool).await?;
    rows.iter()
        .map(|row| {
            Ok(BoardMember {
                user_id: Uuid::parse_str(row.try_get::<&str, _>("id")?)
                    .map_err(|_| ApiError::BadRequest("Invalid member identity".into()))?,
                role: if row.try_get::<&str, _>("role")? == "admin" {
                    MemberRole::Admin
                } else {
                    MemberRole::Member
                },
                display_name: row.try_get("display_name")?,
            })
        })
        .collect()
}
async fn list_members(
    State(deployment): State<DeploymentImpl>,
) -> Result<ResponseJson<BoardMembersResponse>, ApiError> {
    Ok(ResponseJson(BoardMembersResponse {
        members: visible_members(&deployment.db().pool, &server_access::actor_issuer()).await?,
    }))
}

async fn fallback_projects(
    State(deployment): State<DeploymentImpl>,
) -> Result<ResponseJson<Value>, ApiError> {
    let projects = list_local_projects(&deployment.db().pool).await?;
    Ok(ResponseJson(json!({ "projects": projects })))
}

async fn fallback_project_statuses(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<ProjectQuery>,
) -> Result<ResponseJson<Value>, ApiError> {
    let Some(project_id) = query.project_id else {
        return Ok(empty_rows("project_statuses"));
    };

    let statuses = ensure_default_statuses(&deployment.db().pool, project_id).await?;
    Ok(ResponseJson(json!({ "project_statuses": statuses })))
}

async fn fallback_issues(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<BoardIssuesQuery>,
) -> Result<ResponseJson<Value>, ApiError> {
    let Some(project_id) = query.project_id else {
        return Ok(empty_rows("issues"));
    };

    let issues = list_project_issue_summaries(
        &deployment.db().pool,
        project_id,
        query.scope,
        query.selected_issue_id,
    )
    .await?;
    Ok(ResponseJson(json!({ "issues": issues })))
}

async fn fallback_tags(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<ProjectQuery>,
) -> Result<ResponseJson<Value>, ApiError> {
    let Some(project_id) = query.project_id else {
        return Ok(empty_rows("tags"));
    };

    let tags = list_project_tags(&deployment.db().pool, project_id).await?;
    Ok(ResponseJson(json!({ "tags": tags })))
}

async fn fallback_issue_tags(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<ProjectQuery>,
) -> Result<ResponseJson<Value>, ApiError> {
    let Some(project_id) = query.project_id else {
        return Ok(empty_rows("issue_tags"));
    };

    let issue_tags = list_project_issue_tags(&deployment.db().pool, project_id).await?;
    Ok(ResponseJson(json!({ "issue_tags": issue_tags })))
}

async fn fallback_issue_assignees(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<ProjectQuery>,
) -> Result<ResponseJson<Value>, ApiError> {
    let Some(project_id) = query.project_id else {
        return Ok(empty_rows("issue_assignees"));
    };

    let issue_assignees = list_project_issue_assignees(&deployment.db().pool, project_id).await?;
    Ok(ResponseJson(json!({ "issue_assignees": issue_assignees })))
}

async fn fallback_issue_followers(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<ProjectQuery>,
) -> Result<ResponseJson<Value>, ApiError> {
    let Some(project_id) = query.project_id else {
        return Ok(empty_rows("issue_followers"));
    };

    let issue_followers = list_project_issue_followers(&deployment.db().pool, project_id).await?;
    Ok(ResponseJson(json!({ "issue_followers": issue_followers })))
}

async fn fallback_issue_relationships(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<ProjectQuery>,
) -> Result<ResponseJson<Value>, ApiError> {
    let Some(project_id) = query.project_id else {
        return Ok(empty_rows("issue_relationships"));
    };

    let issue_relationships =
        list_project_issue_relationships(&deployment.db().pool, project_id).await?;
    Ok(ResponseJson(
        json!({ "issue_relationships": issue_relationships }),
    ))
}

async fn fallback_project_workspaces(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<ProjectQuery>,
) -> Result<ResponseJson<Value>, ApiError> {
    let Some(project_id) = query.project_id else {
        return Ok(empty_rows("workspaces"));
    };

    let workspaces = list_project_workspaces(&deployment.db().pool, project_id).await?;
    Ok(ResponseJson(json!({ "workspaces": workspaces })))
}

async fn fallback_user_workspaces(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<UserQuery>,
) -> Result<ResponseJson<Value>, ApiError> {
    if query
        .user_id
        .is_some_and(|user_id| user_id != local_user_id())
    {
        return Ok(empty_rows("workspaces"));
    }

    let workspaces = list_user_workspaces(&deployment.db().pool).await?;
    Ok(ResponseJson(json!({ "workspaces": workspaces })))
}

async fn fallback_issue_comments(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<IssueQuery>,
) -> Result<ResponseJson<Value>, ApiError> {
    let Some(issue_id) = query.issue_id else {
        return Ok(empty_rows("issue_comments"));
    };

    let issue_comments = list_issue_comments(&deployment.db().pool, issue_id).await?;
    Ok(ResponseJson(json!({ "issue_comments": issue_comments })))
}

async fn fallback_issue_comment_reactions(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<IssueQuery>,
) -> Result<ResponseJson<Value>, ApiError> {
    let Some(issue_id) = query.issue_id else {
        return Ok(empty_rows("issue_comment_reactions"));
    };

    let issue_comment_reactions =
        list_issue_comment_reactions(&deployment.db().pool, issue_id).await?;
    Ok(ResponseJson(
        json!({ "issue_comment_reactions": issue_comment_reactions }),
    ))
}

async fn fallback_workflows(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<workflows::FallbackWorkflowsQuery>,
) -> Result<ResponseJson<Value>, ApiError> {
    Ok(ResponseJson(
        workflows::fallback_workflows_payload(&deployment.db().pool, query.project_id).await?,
    ))
}

async fn fallback_workflow_runs(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<workflows::FallbackWorkflowRunsQuery>,
) -> Result<ResponseJson<Value>, ApiError> {
    Ok(ResponseJson(
        workflows::fallback_workflow_runs_payload(
            &deployment.db().pool,
            query.issue_id,
            query.workflow_id,
        )
        .await?,
    ))
}

async fn fallback_node_executions(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<workflows::FallbackNodeExecutionsQuery>,
) -> Result<ResponseJson<Value>, ApiError> {
    Ok(ResponseJson(
        workflows::fallback_node_executions_payload(&deployment.db().pool, query.run_id).await?,
    ))
}

async fn create_project(
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<CreateProjectRequest>,
) -> Result<ResponseJson<MutationResponse<Project>>, ApiError> {
    let data = create_local_project(&deployment.db().pool, request).await?;
    Ok(ResponseJson(MutationResponse { data, txid: txid() }))
}

async fn get_project(
    State(deployment): State<DeploymentImpl>,
    Path(project_id): Path<Uuid>,
) -> Result<ResponseJson<Project>, ApiError> {
    Ok(ResponseJson(
        get_local_project(&deployment.db().pool, project_id).await?,
    ))
}

async fn update_project(
    State(deployment): State<DeploymentImpl>,
    Path(project_id): Path<Uuid>,
    Json(changes): Json<UpdateProjectRequest>,
) -> Result<ResponseJson<MutationResponse<Project>>, ApiError> {
    let data = update_local_project(&deployment.db().pool, project_id, changes).await?;
    Ok(ResponseJson(MutationResponse { data, txid: txid() }))
}

async fn bulk_update_projects(
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<BulkUpdateProjectsRequest>,
) -> Result<ResponseJson<DeleteResponse>, ApiError> {
    for update in request.updates {
        update_local_project(&deployment.db().pool, update.id, update.changes).await?;
    }

    Ok(ResponseJson(DeleteResponse { txid: txid() }))
}

async fn delete_project(
    State(deployment): State<DeploymentImpl>,
    Path(project_id): Path<Uuid>,
) -> Result<ResponseJson<DeleteResponse>, ApiError> {
    let issues =
        delete_project_preserving_design_history(&deployment.db().pool, project_id).await?;
    let mut pending = false;
    for issue in issues {
        pending |= deployment
            .file()
            .cleanup_originals(Some(db::models::file::AttachmentOwner::Issue(issue)))
            .await
            .is_err();
    }
    if pending {
        return Err(ApiError::Conflict(
            "Project deleted. Attachment original cleanup is pending and will retry.".into(),
        ));
    }
    Ok(ResponseJson(DeleteResponse { txid: txid() }))
}

// Design-note identity retention is atomic with DELETE via the database trigger.
// All other Project deletion constraints (including integration/MCP FKs) remain.
async fn delete_project_preserving_design_history(
    pool: &sqlx::SqlitePool,
    project_id: Uuid,
) -> Result<Vec<Uuid>, ApiError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let issues = sqlx::query_scalar("SELECT id FROM local_issues WHERE project_id=?")
        .bind(project_id)
        .fetch_all(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM projects WHERE id=?")
        .bind(project_id)
        .execute(&mut *tx)
        .await?;
    db::ui_changes::commit(tx, pool, db::ui_changes::UiChange::All).await?;
    Ok(issues)
}

async fn create_project_status(
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<CreateProjectStatusRequest>,
) -> Result<ResponseJson<MutationResponse<ProjectStatus>>, ApiError> {
    let data = create_local_status(&deployment.db().pool, request).await?;
    Ok(ResponseJson(MutationResponse { data, txid: txid() }))
}

async fn update_project_status(
    State(deployment): State<DeploymentImpl>,
    Path(status_id): Path<Uuid>,
    Json(changes): Json<UpdateProjectStatusRequest>,
) -> Result<ResponseJson<MutationResponse<ProjectStatus>>, ApiError> {
    let mut tx = deployment.db().pool.begin_with("BEGIN IMMEDIATE").await?;
    let data = update_local_status(&mut tx, status_id, changes).await?;
    tx.commit().await?;
    Ok(ResponseJson(MutationResponse { data, txid: txid() }))
}

async fn bulk_update_project_statuses(
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<BulkUpdateProjectStatusesRequest>,
) -> Result<ResponseJson<DeleteResponse>, ApiError> {
    let mut tx = deployment.db().pool.begin_with("BEGIN IMMEDIATE").await?;
    for update in request.updates {
        update_local_status(&mut tx, update.id, update.changes).await?;
    }
    tx.commit().await?;
    Ok(ResponseJson(DeleteResponse { txid: txid() }))
}

async fn delete_local_status(pool: &SqlitePool, status_id: Uuid) -> Result<(), ApiError> {
    let result = sqlx::query(
        "DELETE FROM local_project_statuses WHERE id=? AND kind IS NULL
         AND NOT EXISTS (SELECT 1 FROM local_issues WHERE status_id=?)",
    )
    .bind(status_id)
    .bind(status_id)
    .execute(pool)
    .await?;
    if result.rows_affected() == 0 {
        let kind: Option<Option<ProjectStatusKind>> =
            sqlx::query_scalar("SELECT kind FROM local_project_statuses WHERE id=?")
                .bind(status_id)
                .fetch_optional(pool)
                .await?;
        if let Some(kind) = kind {
            let message = if kind.is_some() {
                "System statuses cannot be deleted"
            } else {
                "Move all Issues out of the column before deleting it"
            };
            return Err(ApiError::BadRequest(message.into()));
        }
    }
    Ok(())
}

async fn delete_project_status(
    State(deployment): State<DeploymentImpl>,
    Path(status_id): Path<Uuid>,
) -> Result<ResponseJson<DeleteResponse>, ApiError> {
    delete_local_status(&deployment.db().pool, status_id).await?;

    Ok(ResponseJson(DeleteResponse { txid: txid() }))
}

#[derive(Deserialize)]
struct BoardCreateIssue {
    #[serde(flatten)]
    request: CreateIssueRequest,
    #[serde(
        rename = "acceptance_result",
        default,
        deserialize_with = "reject_initial_acceptance_result"
    )]
    _acceptance_result: (),
}

fn reject_initial_acceptance_result<'de, D: serde::Deserializer<'de>>(
    _: D,
) -> Result<(), D::Error> {
    Err(serde::de::Error::custom(
        "Acceptance result can only be added to an existing Issue",
    ))
}

async fn create_issue(
    State(deployment): State<DeploymentImpl>,
    Json(BoardCreateIssue { request, .. }): Json<BoardCreateIssue>,
) -> Result<ResponseJson<MutationResponse<Issue>>, ApiError> {
    let data = create_local_issue(&deployment.db().pool, request).await?;
    Ok(ResponseJson(MutationResponse { data, txid: txid() }))
}

async fn get_issue(
    State(deployment): State<DeploymentImpl>,
    Path(issue_id): Path<Uuid>,
) -> Result<ResponseJson<Value>, ApiError> {
    let issue = get_local_issue(&deployment.db().pool, issue_id).await?;
    Ok(ResponseJson(json!({ "issue": issue })))
}

async fn update_issue(
    State(deployment): State<DeploymentImpl>,
    Path(issue_id): Path<Uuid>,
    Json(changes): Json<UpdateIssueRequest>,
) -> Result<ResponseJson<MutationResponse<Issue>>, ApiError> {
    let data = update_local_issue(&deployment.db().pool, issue_id, changes).await?;
    Ok(ResponseJson(MutationResponse { data, txid: txid() }))
}

async fn bulk_update_issues(
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<BulkUpdateIssuesRequest>,
) -> Result<ResponseJson<DeleteResponse>, ApiError> {
    for update in request.updates {
        update_local_issue_with_order_guard(
            &deployment.db().pool,
            update.id,
            update.changes,
            None,
            update.expected_sort_order,
        )
        .await?;
    }

    Ok(ResponseJson(DeleteResponse { txid: txid() }))
}

async fn delete_issue(
    State(deployment): State<DeploymentImpl>,
    Path(issue_id): Path<Uuid>,
) -> Result<ResponseJson<DeleteResponse>, ApiError> {
    let result = delete_local_issue_outcome(&deployment.db().pool, issue_id, None)
        .await
        .map_err(IssueMutationError::into_api_error)?;
    if !result.attachment_cleanup_completed {
        return Err(ApiError::Conflict(
            "Issue deleted. Attachment original cleanup is pending and will retry.".into(),
        ));
    }

    Ok(ResponseJson(DeleteResponse { txid: txid() }))
}

pub(crate) struct IssueDeletion {
    pub attachment_cleanup_completed: bool,
}

/// The existing physical Board deletion, including its FK/trigger constraints.
/// Remote callers supply a Project to enforce the target boundary atomically;
/// HTTP callers retain their historical success for an already absent Issue.
pub(crate) async fn delete_local_issue_outcome(
    pool: &SqlitePool,
    issue_id: Uuid,
    project_id: Option<Uuid>,
) -> Result<IssueDeletion, IssueMutationError> {
    let mut tx = pool.begin().await?;
    let deleted =
        sqlx::query("DELETE FROM local_issues WHERE id = ? AND (? IS NULL OR project_id = ?)")
            .bind(issue_id)
            .bind(project_id)
            .bind(project_id)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            == 1;
    db::ui_changes::commit(tx, pool, db::ui_changes::UiChange::All)
        .await
        .map_err(issue_commit_failure)?;
    let attachment_cleanup_completed = if deleted || project_id.is_none() {
        use db::models::file::AttachmentOwner;
        use services::services::file::FileService;
        FileService::new(pool.clone())
            .cleanup_originals(Some(AttachmentOwner::Issue(issue_id)))
            .await
            .is_ok()
    } else {
        true
    };
    Ok(IssueDeletion {
        attachment_cleanup_completed,
    })
}

async fn create_tag(
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<CreateTagRequest>,
) -> Result<ResponseJson<MutationResponse<Tag>>, ApiError> {
    let data = create_local_tag(&deployment.db().pool, request).await?;
    Ok(ResponseJson(MutationResponse { data, txid: txid() }))
}

async fn create_local_tag(pool: &SqlitePool, request: CreateTagRequest) -> Result<Tag, ApiError> {
    db::models::board_tag::create_definition(pool, request)
        .await
        .map(|result| result.tag)
        .map_err(tag_definition_error)
}

fn tag_definition_error(error: db::models::board_tag::DefinitionError) -> ApiError {
    use db::models::board_tag::DefinitionError;
    match error {
        DefinitionError::Validation(rejection) => {
            let message = rejection.message();
            if let api_types::TagDefinitionRejection::AmbiguousName { candidates } = rejection {
                ApiError::BadRequest(format!("{message}: {}", serde_json::json!(candidates)))
            } else {
                ApiError::BadRequest(message.into())
            }
        }
        DefinitionError::Database(error) | DefinitionError::Commit(error) => error.into(),
    }
}

async fn update_tag(
    State(deployment): State<DeploymentImpl>,
    Path(tag_id): Path<Uuid>,
    Json(changes): Json<UpdateTagRequest>,
) -> Result<ResponseJson<MutationResponse<Tag>>, ApiError> {
    let data = update_local_tag(&deployment.db().pool, tag_id, changes).await?;
    Ok(ResponseJson(MutationResponse { data, txid: txid() }))
}

async fn update_local_tag(
    pool: &SqlitePool,
    tag_id: Uuid,
    changes: UpdateTagRequest,
) -> Result<Tag, ApiError> {
    db::models::board_tag::update_definition(pool, tag_id, changes)
        .await
        .map_err(tag_definition_error)
}

async fn delete_tag(
    State(deployment): State<DeploymentImpl>,
    Path(tag_id): Path<Uuid>,
) -> Result<ResponseJson<DeleteResponse>, ApiError> {
    delete_local_tag(&deployment.db().pool, tag_id).await?;
    Ok(ResponseJson(DeleteResponse { txid: txid() }))
}

async fn delete_local_tag(pool: &SqlitePool, tag_id: Uuid) -> Result<(), ApiError> {
    let tag = get_local_tag(pool, tag_id).await?;
    if db::models::board_tag::is_system(&tag.name) {
        return Err(ApiError::BadRequest("System tags cannot be deleted".into()));
    }
    sqlx::query("DELETE FROM local_tags WHERE id = ?")
        .bind(tag_id)
        .execute(pool)
        .await?;
    Ok(())
}

async fn create_issue_tag(
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<CreateIssueTagRequest>,
) -> Result<ResponseJson<MutationResponse<IssueTag>>, ApiError> {
    let mut tx = deployment.db().pool.begin_with("BEGIN IMMEDIATE").await?;
    let id = db::models::board_tag::add(&mut tx, request.issue_id, request.tag_id, request.id)
        .await
        .map_err(board_tag_error)?;
    tx.commit().await?;
    let data = IssueTag {
        id,
        issue_id: request.issue_id,
        tag_id: request.tag_id,
    };
    Ok(ResponseJson(MutationResponse { data, txid: txid() }))
}

async fn delete_issue_tag(
    State(deployment): State<DeploymentImpl>,
    Path(issue_tag_id): Path<Uuid>,
) -> Result<ResponseJson<DeleteResponse>, ApiError> {
    let mut tx = deployment.db().pool.begin_with("BEGIN IMMEDIATE").await?;
    db::models::board_tag::remove(&mut tx, issue_tag_id)
        .await
        .map_err(board_tag_error)?;
    tx.commit().await?;
    Ok(ResponseJson(DeleteResponse { txid: txid() }))
}

async fn create_issue_assignee(
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<CreateIssueAssigneeRequest>,
) -> Result<ResponseJson<MutationResponse<IssueAssignee>>, ApiError> {
    let mut tx = deployment.db().pool.begin().await?;
    let data = assign_issue_on(
        &mut tx,
        request.id.unwrap_or_else(Uuid::new_v4),
        request.issue_id,
        request.user_id,
    )
    .await?;
    tx.commit().await?;
    Ok(ResponseJson(MutationResponse { data, txid: txid() }))
}

pub(crate) async fn assign_issue_on(
    conn: &mut sqlx::SqliteConnection,
    id: Uuid,
    issue: Uuid,
    user: Uuid,
) -> Result<IssueAssignee, sqlx::Error> {
    sqlx::query("INSERT INTO local_issue_assignees(id,issue_id,user_id) VALUES(?,?,?) ON CONFLICT(issue_id,user_id) DO NOTHING")
        .bind(id).bind(issue).bind(user).execute(&mut *conn).await?;
    let row = sqlx::query("SELECT id,issue_id,user_id,assigned_at FROM local_issue_assignees WHERE issue_id=? AND user_id=?")
        .bind(issue).bind(user).fetch_one(conn).await?;
    issue_assignee_from_row(&row)
}

async fn delete_issue_assignee(
    State(deployment): State<DeploymentImpl>,
    Path(issue_assignee_id): Path<Uuid>,
) -> Result<ResponseJson<DeleteResponse>, ApiError> {
    sqlx::query("DELETE FROM local_issue_assignees WHERE id = ?")
        .bind(issue_assignee_id)
        .execute(&deployment.db().pool)
        .await?;
    Ok(ResponseJson(DeleteResponse { txid: txid() }))
}

async fn create_issue_follower(
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<CreateIssueFollowerRequest>,
) -> Result<ResponseJson<MutationResponse<IssueFollower>>, ApiError> {
    let id = request.id.unwrap_or_else(Uuid::new_v4);
    sqlx::query(
        "INSERT OR IGNORE INTO local_issue_followers (id, issue_id, user_id) VALUES (?, ?, ?)",
    )
    .bind(id)
    .bind(request.issue_id)
    .bind(request.user_id)
    .execute(&deployment.db().pool)
    .await?;

    let data = IssueFollower {
        id,
        issue_id: request.issue_id,
        user_id: request.user_id,
    };
    Ok(ResponseJson(MutationResponse { data, txid: txid() }))
}

async fn delete_issue_follower(
    State(deployment): State<DeploymentImpl>,
    Path(issue_follower_id): Path<Uuid>,
) -> Result<ResponseJson<DeleteResponse>, ApiError> {
    sqlx::query("DELETE FROM local_issue_followers WHERE id = ?")
        .bind(issue_follower_id)
        .execute(&deployment.db().pool)
        .await?;
    Ok(ResponseJson(DeleteResponse { txid: txid() }))
}

async fn create_issue_relationship(
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<CreateIssueRelationshipRequest>,
) -> Result<ResponseJson<MutationResponse<IssueRelationship>>, ApiError> {
    let data = issue_relations::create(&deployment.db().pool, &request, None)
        .await
        .map_err(IssueMutationError::into_api_error)?;
    Ok(ResponseJson(MutationResponse { data, txid: txid() }))
}

async fn delete_issue_relationship(
    State(deployment): State<DeploymentImpl>,
    Path(relationship_id): Path<Uuid>,
) -> Result<ResponseJson<DeleteResponse>, ApiError> {
    issue_relations::delete(&deployment.db().pool, relationship_id, None)
        .await
        .map_err(IssueMutationError::into_api_error)?;
    Ok(ResponseJson(DeleteResponse { txid: txid() }))
}

async fn create_issue_comment(
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<CreateIssueCommentRequest>,
) -> Result<ResponseJson<MutationResponse<IssueComment>>, ApiError> {
    let id = request.id.unwrap_or_else(Uuid::new_v4);
    let mut tx = deployment.db().pool.begin().await?;
    sqlx::query(
        r#"
        INSERT INTO local_issue_comments
            (id, issue_id, author_id, parent_id, message)
        VALUES (?, ?, ?, ?, ?)
        "#,
    )
    .bind(id)
    .bind(request.issue_id)
    .bind(local_user_id())
    .bind(request.parent_id)
    .bind(request.message)
    .execute(&mut *tx)
    .await?;

    db::models::issue_order::promote(&mut tx, request.issue_id).await?;
    db::issue_search::commit(tx, &deployment.db().pool).await?;
    let data = get_issue_comment(&deployment.db().pool, id).await?;
    Ok(ResponseJson(MutationResponse { data, txid: txid() }))
}

async fn update_issue_comment(
    State(deployment): State<DeploymentImpl>,
    Path(comment_id): Path<Uuid>,
    Json(changes): Json<UpdateIssueCommentRequest>,
) -> Result<ResponseJson<MutationResponse<IssueComment>>, ApiError> {
    let existing = get_issue_comment(&deployment.db().pool, comment_id).await?;
    let mut tx = deployment.db().pool.begin().await?;
    sqlx::query(
        r#"
        UPDATE local_issue_comments
        SET message = ?, parent_id = ?, updated_at = datetime('now', 'subsec')
        WHERE id = ?
        "#,
    )
    .bind(changes.message.unwrap_or(existing.message))
    .bind(changes.parent_id.unwrap_or(existing.parent_id))
    .bind(comment_id)
    .execute(&mut *tx)
    .await?;
    db::issue_search::commit(tx, &deployment.db().pool).await?;

    let data = get_issue_comment(&deployment.db().pool, comment_id).await?;
    Ok(ResponseJson(MutationResponse { data, txid: txid() }))
}

async fn delete_issue_comment(
    State(deployment): State<DeploymentImpl>,
    Path(comment_id): Path<Uuid>,
) -> Result<ResponseJson<DeleteResponse>, ApiError> {
    let mut tx = deployment.db().pool.begin().await?;
    sqlx::query("DELETE FROM local_issue_comments WHERE id = ?")
        .bind(comment_id)
        .execute(&mut *tx)
        .await?;
    db::issue_search::commit(tx, &deployment.db().pool).await?;
    Ok(ResponseJson(DeleteResponse { txid: txid() }))
}

async fn create_issue_comment_reaction(
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<CreateIssueCommentReactionRequest>,
) -> Result<ResponseJson<MutationResponse<IssueCommentReaction>>, ApiError> {
    let id = request.id.unwrap_or_else(Uuid::new_v4);
    sqlx::query(
        r#"
        INSERT OR IGNORE INTO local_issue_comment_reactions
            (id, comment_id, user_id, emoji)
        VALUES (?, ?, ?, ?)
        "#,
    )
    .bind(id)
    .bind(request.comment_id)
    .bind(local_user_id())
    .bind(request.emoji)
    .execute(&deployment.db().pool)
    .await?;

    let data = get_issue_comment_reaction(&deployment.db().pool, id).await?;
    Ok(ResponseJson(MutationResponse { data, txid: txid() }))
}

async fn delete_issue_comment_reaction(
    State(deployment): State<DeploymentImpl>,
    Path(reaction_id): Path<Uuid>,
) -> Result<ResponseJson<DeleteResponse>, ApiError> {
    sqlx::query("DELETE FROM local_issue_comment_reactions WHERE id = ?")
        .bind(reaction_id)
        .execute(&deployment.db().pool)
        .await?;
    Ok(ResponseJson(DeleteResponse { txid: txid() }))
}

async fn list_issue_workspaces(
    State(deployment): State<DeploymentImpl>,
    Path(issue_id): Path<Uuid>,
) -> Result<ResponseJson<Vec<DbWorkspace>>, ApiError> {
    // List every workspace linked to the local kanban issue, regardless
    // linked to this Issue.
    let pool = &deployment.db().pool;
    // Use runtime-checked query (matches other `local_workspace_links`
    // queries in this file) so this handler does not require a refreshed
    // .sqlx offline cache to compile.
    let workspace_ids: Vec<Uuid> = sqlx::query_scalar::<_, Uuid>(
        r#"SELECT workspace_id
             FROM local_workspace_links
            WHERE issue_id = ?
            ORDER BY created_at ASC"#,
    )
    .bind(issue_id)
    .fetch_all(pool)
    .await?;

    let mut workspaces = Vec::with_capacity(workspace_ids.len());
    for ws_id in workspace_ids {
        if let Some(ws) = DbWorkspace::find_by_id(pool, ws_id).await? {
            workspaces.push(ws);
        }
    }
    Ok(ResponseJson(workspaces))
}

pub(crate) async fn project_creation_repository_ids(
    pool: &sqlx::SqlitePool,
    project: Uuid,
) -> anyhow::Result<Vec<Uuid>> {
    use db::models::scratch::{Scratch, ScratchPayload, ScratchType};
    let mut ids = Vec::new();
    if let Some(scratch) =
        Scratch::find_by_id(pool, project, &ScratchType::ProjectRepoDefaults).await?
        && let ScratchPayload::ProjectRepoDefaults(defaults) = scratch.payload
    {
        // A legacy direct-folder default is not a Git preset, even if stale
        // repository entries remain in the old payload.
        if defaults
            .directory_path
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty())
        {
            return Ok(ids);
        }
        for repo in defaults.repos {
            if !ids.contains(&repo.repo_id) {
                ids.push(repo.repo_id);
            }
        }
    } else {
        ids = sqlx::query_scalar("SELECT repo_id FROM project_repos WHERE project_id = ?")
            .bind(project)
            .fetch_all(pool)
            .await?;
    }
    Ok(ids)
}

/// Read/maintenance scope includes actual linked Git Workspaces independently
/// of the mutable creation preset. Linking never rewrites Workspace ownership.
pub(crate) async fn project_associated_repository_ids(
    pool: &sqlx::SqlitePool,
    project: Uuid,
) -> anyhow::Result<Vec<Uuid>> {
    let mut ids = project_creation_repository_ids(pool, project).await?;
    for id in crate::routes::integrations::project_repository_ids(pool, project).await? {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use api_types::{CreateIssueRequest, CreateProjectRequest, IssuePriority, UpdateIssueRequest};
    use chrono::{DateTime, Utc};
    use serde_json::Value;
    use sqlx::{SqlitePool, sqlite::SqlitePoolOptions};
    use uuid::Uuid;

    use super::{
        BoardIssueScope, get_local_issue, list_project_issue_summaries, list_project_issues,
    };

    #[tokio::test]
    async fn board_members_include_only_active_members_of_the_actor_issuer() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(include_str!(
            "../../../db/migrations/20261015000000_server_access.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();

        let owner = Uuid::new_v4();
        let member = Uuid::new_v4();
        for (id, issuer, state, role) in [
            (owner, "issuer-a", "active", "admin"),
            (member, "issuer-a", "active", "member"),
            (Uuid::new_v4(), "issuer-a", "disabled", "member"),
            (Uuid::new_v4(), "issuer-a", "pending", "member"),
            (Uuid::new_v4(), "issuer-b", "active", "member"),
        ] {
            sqlx::query(
                "INSERT INTO access_members(id,issuer,subject,display_name,state,role,created_at) VALUES(?,?,?,?,?,?,1)",
            )
            .bind(id.to_string())
            .bind(issuer)
            .bind(id.to_string())
            .bind(role)
            .bind(state)
            .bind(role)
            .execute(&pool)
            .await
            .unwrap();
        }
        let members = super::visible_members(&pool, "issuer-a").await.unwrap();
        assert_eq!(members.len(), 2);
        assert!(
            members
                .iter()
                .any(|row| row.user_id == owner && row.role == api_types::MemberRole::Admin)
        );
        assert!(
            members
                .iter()
                .any(|row| row.user_id == member && row.role == api_types::MemberRole::Member)
        );
        assert!(
            super::visible_members(&pool, "urn:lvk:internal")
                .await
                .unwrap()
                .is_empty()
        );
        let local = super::visible_members(&pool, "urn:lvk:local")
            .await
            .unwrap();
        assert_eq!(local.len(), 1);
        assert_eq!(local[0].user_id, Uuid::from_u128(1));
        assert_eq!(local[0].role, api_types::MemberRole::Admin);
    }

    #[tokio::test]
    async fn project_preset_changes_never_reconfigure_existing_workspace() {
        use db::models::{
            repo::Repo,
            scratch::{
                CreateScratch, DraftWorkspaceRepo, ProjectRepoDefaultsData, Scratch,
                ScratchPayload, ScratchType, UpdateScratch,
            },
            session::{CreateSession, Session},
            workspace::{CreateWorkspace, Workspace},
            workspace_repo::{CreateWorkspaceRepo, WorkspaceRepo},
        };
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
        let project = super::create_local_project(&pool, project_request("PRESET"))
            .await
            .unwrap()
            .id;
        let statuses = super::list_project_statuses(&pool, project).await.unwrap();
        let issue = super::create_local_issue(&pool, issue_request(project, statuses[0].id))
            .await
            .unwrap();
        let a = Repo::find_or_create(&pool, std::path::Path::new("/fixture/a"), "a")
            .await
            .unwrap();
        let b = Repo::find_or_create(&pool, std::path::Path::new("/fixture/b"), "b")
            .await
            .unwrap();
        let preset = |ids: Vec<Uuid>| {
            ScratchPayload::ProjectRepoDefaults(ProjectRepoDefaultsData {
                repos: ids
                    .into_iter()
                    .map(|repo_id| DraftWorkspaceRepo {
                        repo_id,
                        target_branch: String::new(),
                    })
                    .collect(),
                directory_path: None,
            })
        };
        Scratch::create(
            &pool,
            project,
            &CreateScratch {
                payload: preset(vec![a.id, b.id]),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            super::project_creation_repository_ids(&pool, project)
                .await
                .unwrap(),
            vec![a.id, b.id]
        );
        let ws = Workspace::create(
            &pool,
            &CreateWorkspace {
                branch: "fixture".into(),
                name: None,
            },
            Uuid::new_v4(),
        )
        .await
        .unwrap();
        WorkspaceRepo::create_many(
            &pool,
            ws.id,
            &[CreateWorkspaceRepo {
                repo_id: a.id,
                target_branch: "stable".into(),
            }],
        )
        .await
        .unwrap();
        let old_session = Session::create(
            &pool,
            &CreateSession {
                name: None,
                executor: None,
            },
            Uuid::new_v4(),
            ws.id,
        )
        .await
        .unwrap();
        assert_eq!(old_session.agent_working_dir, None);
        // Simulate a saved legacy session path. Creating another Session must
        // neither change it nor inherit its single-repository cwd exception.
        sqlx::query("UPDATE sessions SET agent_working_dir='a/src' WHERE id=?")
            .bind(old_session.id)
            .execute(&pool)
            .await
            .unwrap();
        Scratch::update(
            &pool,
            project,
            &ScratchType::ProjectRepoDefaults,
            &UpdateScratch {
                payload: preset(vec![b.id]),
            },
        )
        .await
        .unwrap();
        // A preset-external orphan can be linked without replacing its targets.
        super::super::workspaces::links::upsert_local_workspace_link(
            &pool, ws.id, project, issue.id,
        )
        .await
        .unwrap();
        assert!(
            super::project_associated_repository_ids(&pool, project)
                .await
                .unwrap()
                .contains(&a.id)
        );
        let attached = WorkspaceRepo::find_by_workspace_id(&pool, ws.id)
            .await
            .unwrap();
        assert_eq!(
            (attached[0].repo_id, attached[0].target_branch.as_str()),
            (a.id, "stable")
        );
        assert_eq!(
            super::project_creation_repository_ids(&pool, project)
                .await
                .unwrap(),
            vec![b.id]
        );
        let new_session = Session::create(
            &pool,
            &CreateSession {
                name: None,
                executor: None,
            },
            Uuid::new_v4(),
            ws.id,
        )
        .await
        .unwrap();
        assert_eq!(new_session.agent_working_dir, None);
        assert_eq!(
            Session::find_by_id(&pool, old_session.id)
                .await
                .unwrap()
                .unwrap()
                .agent_working_dir
                .as_deref(),
            Some("a/src")
        );
        Scratch::update(
            &pool,
            project,
            &ScratchType::ProjectRepoDefaults,
            &UpdateScratch {
                payload: preset(vec![]),
            },
        )
        .await
        .unwrap();
        assert!(
            super::project_creation_repository_ids(&pool, project)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn bulk_issue_decimal_ranks_deserialize_from_http_json() {
        let id = Uuid::new_v4();
        for (rank, expected) in [(1.5, 0.25), (-0.125, -1.75), (99.0, 0.0)] {
            let json = format!(
                r#"{{"updates":[{{"id":"{id}","expected_sort_order":{expected},"sort_order":{rank}}}]}}"#
            );
            let request: super::BulkUpdateIssuesRequest = serde_json::from_str(&json).unwrap();
            assert_eq!(request.updates[0].id, id);
            assert_eq!(request.updates[0].expected_sort_order, Some(expected));
            assert_eq!(request.updates[0].changes.sort_order, Some(rank));
            assert_eq!(request.updates[0].changes.status_id, None);
        }
        let invalid = format!(r#"{{"updates":[{{"id":"{id}","sort_order":"1.5"}}]}}"#);
        assert!(serde_json::from_str::<super::BulkUpdateIssuesRequest>(&invalid).is_err());
    }

    #[tokio::test]
    async fn issue_activity_body_only_and_destination_order() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
        let project = super::create_local_project(&pool, project_request("ACT"))
            .await
            .unwrap();
        let statuses = super::list_project_statuses(&pool, project.id)
            .await
            .unwrap();
        let first = super::create_local_issue(&pool, issue_request(project.id, statuses[0].id))
            .await
            .unwrap();
        let second = super::create_local_issue(&pool, issue_request(project.id, statuses[0].id))
            .await
            .unwrap();
        let third = super::create_local_issue(&pool, issue_request(project.id, statuses[1].id))
            .await
            .unwrap();
        let update = |v| serde_json::from_value::<UpdateIssueRequest>(v).unwrap();
        let title_only = super::update_local_issue_checked(
            &pool,
            second.id,
            update(serde_json::json!({"title":"title only", "priority":"high"})),
            None,
        )
        .await
        .unwrap();
        assert_eq!(title_only.sort_order, second.sort_order);
        let version = super::issue_versions::list(&pool, second.id)
            .await
            .unwrap()
            .current_version_id;
        let body = super::update_local_issue_checked(
            &pool,
            second.id,
            update(serde_json::json!({"description":"saved","expected_version_id":version,"expected_version_revision":0})),
            Some(title_only.updated_at),
        )
        .await
        .unwrap();
        assert!(body.sort_order < first.sort_order);
        let other = super::get_local_issue(&pool, first.id).await.unwrap();
        assert_eq!(other.sort_order, first.sort_order);
        let same_body = super::update_local_issue_checked(
            &pool,
            second.id,
            update(serde_json::json!({"description":"saved","status_id":statuses[1].id,"expected_version_id":version,"expected_version_revision":1})),
            Some(body.updated_at),
        )
        .await
        .unwrap();
        assert!(same_body.sort_order < third.sort_order);
        assert_eq!(same_body.status_id, statuses[1].id);
        let manual = super::update_local_issue_checked(
            &pool,
            second.id,
            update(serde_json::json!({"sort_order":42})),
            None,
        )
        .await
        .unwrap();
        assert_eq!(manual.sort_order, 42.0);
        let preferences = serde_json::json!({"type":"UI_PREFERENCES","data":{"kanban_project_view_preferences":{project.id.to_string():{"team":{"filters":{"sortField":"updated_at"}}}}}});
        sqlx::query("INSERT INTO scratch(id,scratch_type,payload) VALUES(?,'UI_PREFERENCES',?)")
            .bind(Uuid::from_u128(1))
            .bind(preferences.to_string())
            .execute(&pool)
            .await
            .unwrap();
        let sorted_body = super::update_local_issue_checked(
            &pool,
            second.id,
            update(serde_json::json!({"description":"saved during explicit sort","expected_version_id":version,"expected_version_revision":2})),
            Some(manual.updated_at),
        )
        .await
        .unwrap();
        assert_eq!(sorted_body.sort_order, 42.0);
    }

    #[tokio::test]
    async fn issue_activity_drop_guard_preserves_late_promotion_and_destination() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
        let project = super::create_local_project(&pool, project_request("DRAG"))
            .await
            .unwrap();
        let statuses = super::list_project_statuses(&pool, project.id)
            .await
            .unwrap();
        let dragged = super::create_local_issue(&pool, issue_request(project.id, statuses[0].id))
            .await
            .unwrap();
        let neighbour = super::create_local_issue(&pool, issue_request(project.id, statuses[1].id))
            .await
            .unwrap();
        let change = |v| serde_json::from_value::<UpdateIssueRequest>(v).unwrap();
        let request: super::BulkUpdateIssuesRequest = serde_json::from_value(serde_json::json!({
            "updates":[{"id":dragged.id,"expected_sort_order":dragged.sort_order,"sort_order":99}]
        }))
        .unwrap();
        assert_eq!(
            request.updates[0].expected_sort_order,
            Some(dragged.sort_order)
        );
        assert_eq!(request.updates[0].changes.sort_order, Some(99.0));
        // The request was calculated first, then a body/comment/terminal's
        // shared promotion committed before that request reached the server.
        let mut conn = pool.acquire().await.unwrap();
        db::models::issue_order::promote(&mut conn, dragged.id)
            .await
            .unwrap();
        drop(conn);
        let promoted = super::get_local_issue(&pool, dragged.id).await.unwrap();
        let same_column = super::update_local_issue_with_order_guard(
            &pool,
            dragged.id,
            change(serde_json::json!({"sort_order":99})),
            None,
            Some(dragged.sort_order),
        )
        .await
        .unwrap();
        assert_eq!(same_column.sort_order, promoted.sort_order);
        let destination = super::update_local_issue_with_order_guard(
            &pool,
            dragged.id,
            change(serde_json::json!({"status_id":statuses[1].id,"sort_order":99})),
            None,
            Some(dragged.sort_order),
        )
        .await
        .unwrap();
        assert_eq!(destination.status_id, statuses[1].id);
        assert!(destination.sort_order < neighbour.sort_order);
        assert_eq!(
            super::get_local_issue(&pool, neighbour.id)
                .await
                .unwrap()
                .sort_order,
            neighbour.sort_order
        );
        // The opposite serialization (drop first, event second) promotes in
        // the destination, using the same existing event transaction helper.
        let moved = super::update_local_issue_with_order_guard(
            &pool,
            dragged.id,
            change(serde_json::json!({"sort_order":99})),
            None,
            Some(destination.sort_order),
        )
        .await
        .unwrap();
        assert_eq!(moved.sort_order, 99.0);
        let mut conn = pool.acquire().await.unwrap();
        db::models::issue_order::promote(&mut conn, dragged.id)
            .await
            .unwrap();
        drop(conn);
        assert!(
            super::get_local_issue(&pool, dragged.id)
                .await
                .unwrap()
                .sort_order
                < neighbour.sort_order
        );
    }

    #[tokio::test]
    async fn project_delete_retains_design_history_atomically() {
        use db::models::design_note::{DesignNote, DesignNoteError, DesignNoteWrite};
        let directory = tempfile::tempdir().unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(directory.path().join("old.sqlite"))
                    .create_if_missing(true)
                    .foreign_keys(true),
            )
            .await
            .unwrap();
        // A real old-schema database with recorded applied migrations and saved notes.
        let mut old = sqlx::migrate!("../db/migrations");
        old.migrations = std::borrow::Cow::Owned(
            old.migrations
                .into_owned()
                .into_iter()
                .filter(|m| m.version < 20261023110000)
                .collect(),
        );
        old.run(&pool).await.unwrap();
        let p = Uuid::new_v4();
        let other = Uuid::new_v4();
        let org = Uuid::from_u128(2);
        for id in [p, other] {
            sqlx::query("INSERT INTO projects(id,name) VALUES(?,'original project')")
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO local_project_metadata(project_id,organization_id) VALUES(?,?)",
            )
            .bind(id)
            .bind(org)
            .execute(&pool)
            .await
            .unwrap();
        }
        fn input(v: Value) -> DesignNoteWrite {
            serde_json::from_value(serde_json::json!({"request_id":Uuid::new_v4(),"operation":v}))
                .unwrap()
        }
        let create = input(
            serde_json::json!({"action":"create","title":"human intent","body":"original 理😀"}),
        );
        let n = DesignNote::write(&pool, p, "human", create.clone())
            .await
            .unwrap()
            .note;
        DesignNote::write(&pool,p,"human",input(serde_json::json!({"action":"update","note_id":n.id,"expected_revision":1,"title":"revised","body":"new intent"}))).await.unwrap();
        let add = DesignNote::write(&pool,p,"AI",input(serde_json::json!({"action":"append","note_id":n.id,"addition":{"heading":"idea","content":"keep","kind":"proposal","source":"message/1","speaker":"AI","referenced_body_revision":1}}))).await.unwrap().addition.unwrap();
        DesignNote::write(&pool,p,"human",input(serde_json::json!({"action":"set_addition_hidden","note_id":n.id,"addition_id":add.id,"expected_revision":1,"hidden":true}))).await.unwrap();
        async fn dump(pool: &SqlitePool, table: &str) -> Vec<String> {
            use sqlx::Row;
            let columns = sqlx::query(sqlx::AssertSqlSafe(format!("PRAGMA table_info({table})")))
                .fetch_all(pool)
                .await
                .unwrap();
            let fields = columns
                .iter()
                .map(|r| format!("quote(\"{}\")", r.get::<String, _>("name")))
                .collect::<Vec<_>>()
                .join(",");
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT json_array({fields}) FROM {table} ORDER BY rowid"
            )))
            .fetch_all(pool)
            .await
            .unwrap()
        }
        let tables = [
            "design_notes",
            "design_note_revisions",
            "design_note_additions",
            "design_note_addition_revisions",
            "design_note_requests",
        ];
        let mut before = Vec::new();
        for table in tables {
            before.push(dump(&pool, table).await);
        }
        let mut retention = sqlx::migrate!("../db/migrations");
        retention.migrations = std::borrow::Cow::Owned(
            retention
                .migrations
                .into_owned()
                .into_iter()
                .filter(|m| m.version <= 20261023110000)
                .collect(),
        );
        retention.run(&pool).await.unwrap();
        for (table, rows) in tables.iter().zip(&before) {
            assert_eq!(*rows, dump(&pool, table).await, "migration changed {table}");
        }
        db::run_migrations(&pool).await.unwrap();
        // Existing non-design-note constraints still reject DELETE, atomically.
        let repo = Uuid::new_v4();
        sqlx::query("INSERT INTO repos(id,path,name,display_name) VALUES(?,'/synthetic/retention','fixture','fixture')").bind(repo).execute(&pool).await.unwrap();
        for table in ["remote_mcp_operations", "integration_runs"] {
            if table == "remote_mcp_operations" {
                sqlx::query("INSERT INTO remote_mcp_operations(id,principal,request_id,project_id,operation,input_hash,targets,process_instance) VALUES(?,'fixture',?,?,'fixture','hash','{}',?)")
                    .bind(Uuid::new_v4()).bind(Uuid::new_v4()).bind(p).bind(Uuid::new_v4()).execute(&pool).await.unwrap();
            } else {
                sqlx::query("INSERT INTO integration_runs(id,request_key,project_id,repository_id,storage_identity,target_ref,status,payload) VALUES(?,'fixture',?,?,'fixture','main','succeeded','{}')")
                    .bind(Uuid::new_v4()).bind(p).bind(repo).execute(&pool).await.unwrap();
            }
            let identities = dump(&pool, "design_note_projects").await;
            let projects = dump(&pool, "projects").await;
            let metadata = dump(&pool, "local_project_metadata").await;
            let blockers = dump(&pool, table).await;
            assert!(
                super::delete_project_preserving_design_history(&pool, p)
                    .await
                    .is_err()
            );
            assert_eq!(identities, dump(&pool, "design_note_projects").await);
            assert_eq!(projects, dump(&pool, "projects").await);
            assert_eq!(metadata, dump(&pool, "local_project_metadata").await);
            assert_eq!(blockers, dump(&pool, table).await);
            for (table, rows) in tables.iter().zip(&before) {
                assert_eq!(*rows, dump(&pool, table).await);
            }
            assert!(DesignNote::detail(&pool, p, n.id).await.is_ok());
            // Remove only the synthetic blocker in this isolated fixture.
            sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {table}")))
                .execute(&pool)
                .await
                .unwrap();
        }
        sqlx::query("UPDATE projects SET name='name at deletion' WHERE id=?")
            .bind(p)
            .execute(&pool)
            .await
            .unwrap();
        super::delete_project_preserving_design_history(&pool, p)
            .await
            .unwrap();
        let identity: (String, Option<String>) =
            sqlx::query_as("SELECT name,deleted_at FROM design_note_projects WHERE id=?")
                .bind(p)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(identity.0, "name at deletion");
        assert!(identity.1.is_some());
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM local_project_metadata WHERE project_id=?"
            )
            .bind(p)
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
        let identities = dump(&pool, "design_note_projects").await;
        super::delete_project_preserving_design_history(&pool, p)
            .await
            .unwrap();
        assert_eq!(identities, dump(&pool, "design_note_projects").await);
        for (table, rows) in tables.iter().zip(&before) {
            assert_eq!(*rows, dump(&pool, table).await, "deletion changed {table}");
        }
        assert!(matches!(
            DesignNote::detail(&pool, p, n.id).await,
            Err(DesignNoteError::NotFound)
        ));
        assert!(matches!(
            DesignNote::detail(&pool, other, n.id).await,
            Err(DesignNoteError::NotFound)
        ));
        assert!(matches!(
            DesignNote::history(&pool, p, n.id, 0).await,
            Err(DesignNoteError::NotFound)
        ));
        assert!(matches!(
            DesignNote::addition_history(&pool, p, n.id, add.id, 0).await,
            Err(DesignNoteError::NotFound)
        ));
        assert!(matches!(
            DesignNote::write(&pool, p, "human", create).await,
            Err(DesignNoteError::NotFound)
        ));
        assert!(DesignNote::write(&pool,other,"human",input(serde_json::json!({"action":"restore","note_id":n.id,"expected_revision":2,"revision":1}))).await.is_err());
        assert!(
            sqlx::query("INSERT INTO projects(id,name) VALUES(?,'reused')")
                .bind(p)
                .execute(&pool)
                .await
                .is_err()
        );
        assert!(
            sqlx::query("PRAGMA foreign_key_check")
                .fetch_all(&pool)
                .await
                .unwrap()
                .is_empty()
        );
        super::delete_project_preserving_design_history(&pool, other)
            .await
            .unwrap();
        pool.close().await;
    }

    async fn setup_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("connect in-memory sqlite");

        setup_board_test_schema(pool).await
    }

    async fn setup_board_test_schema(pool: SqlitePool) -> SqlitePool {
        for statement in [
            r#"
            CREATE TABLE projects (
                id BLOB PRIMARY KEY,
                name TEXT NOT NULL,
                key TEXT NOT NULL DEFAULT 'LOCAL' UNIQUE,
                created_at TEXT NOT NULL DEFAULT (datetime('now', 'subsec')),
                updated_at TEXT NOT NULL DEFAULT (datetime('now', 'subsec'))
            )
            "#,
            r#"
            CREATE TABLE local_project_metadata (
                project_id BLOB PRIMARY KEY,
                color TEXT NOT NULL DEFAULT '210 80% 52%',
                sort_order INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL DEFAULT (datetime('now', 'subsec')),
                updated_at TEXT NOT NULL DEFAULT (datetime('now', 'subsec'))
            )
            "#,
            r#"
            CREATE TABLE local_project_statuses (
                id BLOB PRIMARY KEY,
                project_id BLOB NOT NULL,
                name TEXT NOT NULL,
                color TEXT NOT NULL,
                sort_order INTEGER NOT NULL,
                hidden INTEGER NOT NULL DEFAULT 0,
                kind TEXT,
                created_at TEXT NOT NULL DEFAULT (datetime('now', 'subsec'))
            )
            "#,
            r#"
            CREATE UNIQUE INDEX idx_local_project_statuses_kind ON local_project_statuses(project_id,kind) WHERE kind IS NOT NULL;
            "#,
            r#"
            CREATE TABLE local_issues (
                id BLOB PRIMARY KEY,
                project_id BLOB NOT NULL,
                issue_number INTEGER NOT NULL,
                simple_id TEXT NOT NULL,
                status_id BLOB NOT NULL,
                agent_status_owner BLOB,
                agent_status_return_id BLOB,
                agent_status_manual_changed_at TEXT,
                archived INTEGER NOT NULL DEFAULT 0,
                title TEXT NOT NULL,
                description TEXT,
                priority TEXT,
                start_date TEXT,
                target_date TEXT,
                completed_at TEXT,
                sort_order REAL NOT NULL,
                parent_issue_id BLOB,
                parent_issue_sort_order REAL,
                extension_metadata TEXT NOT NULL DEFAULT 'null',
                creator_user_id BLOB,
                created_at TEXT NOT NULL DEFAULT (datetime('now', 'subsec')),
                updated_at TEXT NOT NULL DEFAULT (datetime('now', 'subsec'))
            )
            "#,
            r#"
            CREATE TABLE local_tags (
                id BLOB PRIMARY KEY,
                project_id BLOB NOT NULL,
                name TEXT NOT NULL,
                color TEXT NOT NULL
            )
            "#,
        ] {
            sqlx::query(statement)
                .execute(&pool)
                .await
                .expect("create test schema");
        }

        sqlx::raw_sql(include_str!(
            "../../../db/migrations/20261027090100_issue_number_high_water.sql"
        ))
        .execute(&pool)
        .await
        .expect("install numbering schema");
        pool
    }

    #[tokio::test]
    async fn board_summaries_bound_bodies_and_load_only_needed_archives() {
        let pool = setup_pool().await;
        sqlx::query(
            "CREATE TABLE local_issue_relationships (issue_id BLOB, related_issue_id BLOB)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let project = Uuid::new_v4();
        let other_project = Uuid::new_v4();
        let ids: Vec<_> = (0..9).map(|_| Uuid::new_v4()).collect();
        let body = "本文🙂".repeat(1000);
        for (index, id) in ids.iter().enumerate() {
            // 0 active, 1 parent, 2 child, 3/4 both relationship directions,
            // 5 unrelated archived, 6 selected archived, 7 its child, 8 foreign.
            let parent = match index {
                0 => Some(ids[1]),
                2 => Some(ids[0]),
                7 => Some(ids[6]),
                _ => None,
            };
            sqlx::query("INSERT INTO local_issues (id, project_id, issue_number, simple_id, status_id, archived, title, description, sort_order, parent_issue_id) VALUES (?, ?, ?, ?, ?, ?, 'title', ?, ?, ?)")
                .bind(id).bind(if index == 8 { other_project } else { project })
                .bind(index as i32).bind(format!("TEST-{index}"))
                .bind(Uuid::new_v4()).bind(index != 0).bind(&body)
                .bind(index as f64).bind(parent).execute(&pool).await.unwrap();
        }
        for (source, target) in [(0, 3), (4, 0), (0, 8)] {
            sqlx::query("INSERT INTO local_issue_relationships VALUES (?, ?)")
                .bind(ids[source])
                .bind(ids[target])
                .execute(&pool)
                .await
                .unwrap();
        }
        let active = list_project_issue_summaries(&pool, project, BoardIssueScope::Active, None)
            .await
            .unwrap();
        assert_eq!(
            active.iter().map(|issue| issue.id).collect::<Vec<_>>(),
            ids[..5]
        );
        for issue in &active {
            assert_eq!(
                issue.description_preview.as_ref().unwrap().chars().count(),
                512
            );
            assert!(
                !serde_json::to_value(issue)
                    .unwrap()
                    .as_object()
                    .unwrap()
                    .contains_key("description")
            );
        }
        let selected =
            list_project_issue_summaries(&pool, project, BoardIssueScope::Active, Some(ids[6]))
                .await
                .unwrap();
        assert_eq!(
            selected.iter().map(|issue| issue.id).collect::<Vec<_>>(),
            vec![ids[0], ids[1], ids[2], ids[3], ids[4], ids[6], ids[7]]
        );
        let todo = Uuid::new_v4();
        let in_progress = Uuid::new_v4();
        for (id, kind) in [(todo, "todo"), (in_progress, "in_progress")] {
            sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order,kind) VALUES(?,?,?,'blue',0,?)")
                .bind(id).bind(project).bind(kind).bind(kind)
                .execute(&pool).await.unwrap();
        }
        sqlx::query("UPDATE local_issues SET status_id=?,agent_status_owner=?,agent_status_return_id=? WHERE id=?")
            .bind(in_progress)
            .bind(Uuid::new_v4())
            .bind(todo)
            .bind(ids[6])
            .execute(&pool)
            .await
            .unwrap();
        let selected =
            list_project_issue_summaries(&pool, project, BoardIssueScope::Selected, Some(ids[6]))
                .await
                .unwrap();
        assert_eq!(
            selected.iter().map(|issue| issue.id).collect::<Vec<_>>(),
            vec![ids[6]]
        );
        assert_eq!(selected[0].status_id, in_progress);
        assert!(selected[0].review_only);
        assert!(
            list_project_issue_summaries(&pool, project, BoardIssueScope::Selected, Some(ids[8]))
                .await
                .unwrap()
                .is_empty()
        );
        let all = list_project_issue_summaries(&pool, project, BoardIssueScope::All, None)
            .await
            .unwrap();
        assert_eq!(all.len(), 8);
        // Canonical details and MCP list callers retain the full body.
        assert_eq!(
            get_local_issue(&pool, ids[0]).await.unwrap().description,
            Some(body.clone())
        );
        let full = list_project_issues(&pool, project).await.unwrap();
        assert_eq!(full.len(), 8);
        let summary_json = serde_json::to_vec(&serde_json::json!({ "issues": active })).unwrap();
        let full_json = serde_json::to_vec(&serde_json::json!({ "issues": full })).unwrap();
        assert!(summary_json.len() * 4 < full_json.len());
        assert!(!String::from_utf8(summary_json).unwrap().contains(&body));
        assert_eq!(full[0].description, Some(body));
        sqlx::query("UPDATE local_issues SET description = NULL WHERE id = ?")
            .bind(ids[0])
            .execute(&pool)
            .await
            .unwrap();
        let active = list_project_issue_summaries(&pool, project, BoardIssueScope::Active, None)
            .await
            .unwrap();
        assert!(active[0].description_preview.is_none());
    }

    // Isolated anonymous fixture; exercises the production queries, row mapping,
    // JSON and compression middleware, not the deployed router/authentication.
    #[tokio::test]
    #[ignore = "performance measurement requires the exclusive heavy lock"]
    async fn board_summary_http_benchmark() {
        use std::time::Instant;

        use axum::{Json, Router, routing::get};
        use tower_http::compression::CompressionLayer;

        let fixture = tempfile::tempdir().unwrap();
        let database = fixture.path().join("board-summary.sqlite");
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(&database)
                    .create_if_missing(true)
                    .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
                    .synchronous(sqlx::sqlite::SqliteSynchronous::Full),
            )
            .await
            .unwrap();
        let pool = setup_board_test_schema(pool).await;
        sqlx::query(
            "CREATE TABLE local_issue_relationships (issue_id BLOB, related_issue_id BLOB)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let project = Uuid::new_v4();
        let status = Uuid::new_v4();
        for index in 0..510 {
            let body = (0..50).map(|line| format!("Issue {index} anonymous line {line}: acceptance scenario and implementation details.\n")).collect::<String>();
            sqlx::query("INSERT INTO local_issues (id, project_id, issue_number, simple_id, status_id, archived, title, description, sort_order) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)")
                .bind(Uuid::new_v4()).bind(project).bind(index)
                .bind(format!("BENCH-{index}")).bind(status).bind(index >= 133)
                .bind(format!("Anonymous issue {index}")).bind(body).bind(index as f64)
                .execute(&pool).await.unwrap();
        }
        let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&pool)
            .await
            .unwrap();
        let synchronous: i64 = sqlx::query_scalar("PRAGMA synchronous")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(journal_mode, "wal");
        assert_eq!(synchronous, 2);
        let before_pool = pool.clone();
        let after_pool = pool.clone();
        let app = Router::new()
            .route("/before", get(move || {
                let pool = before_pool.clone();
                async move { Json(serde_json::json!({ "issues": list_project_issues(&pool, project).await.unwrap() })) }
            }))
            .route("/after", get(move || {
                let pool = after_pool.clone();
                async move { Json(serde_json::json!({ "issues": list_project_issue_summaries(&pool, project, BoardIssueScope::Active, None).await.unwrap() })) }
            }))
            .layer(CompressionLayer::new());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await
                .unwrap();
        });
        let client = reqwest::Client::builder()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .build()
            .unwrap();
        let mut results = Vec::new();
        for route in ["before", "after"] {
            let mut json_bytes = 0;
            let mut rows = 0;
            for encoding in ["identity", "gzip"] {
                let mut timings = Vec::new();
                let mut body_bytes = 0;
                for iteration in 0..31 {
                    let started = Instant::now();
                    let response = client
                        .get(format!("http://{address}/{route}"))
                        .header("Accept-Encoding", encoding)
                        .send()
                        .await
                        .unwrap();
                    assert!(response.status().is_success());
                    if encoding == "gzip" {
                        assert_eq!(response.headers().get("content-encoding").unwrap(), "gzip");
                    }
                    let bytes = response.bytes().await.unwrap();
                    let elapsed = started.elapsed().as_secs_f64() * 1000.0;
                    if encoding == "identity" {
                        json_bytes = bytes.len();
                        rows = serde_json::from_slice::<Value>(&bytes).unwrap()["issues"]
                            .as_array()
                            .unwrap()
                            .len();
                    }
                    body_bytes = bytes.len();
                    if iteration > 0 {
                        timings.push(elapsed);
                    }
                }
                timings.sort_by(f64::total_cmp);
                results.push(serde_json::json!({ "route": route, "encoding": encoding, "rows": rows, "json_bytes": json_bytes, "http_body_bytes": body_bytes, "median_ms": (timings[14] + timings[15]) / 2.0, "iterations": timings.len(), "journal_mode": journal_mode, "synchronous": synchronous }));
            }
        }
        stop.send(()).unwrap();
        server.await.unwrap();
        pool.close().await;
        println!(
            "BOARD_SUMMARY_HTTP_BENCHMARK {}",
            serde_json::to_string(&results).unwrap()
        );
    }

    fn project_request(key: &str) -> CreateProjectRequest {
        CreateProjectRequest {
            id: None,
            name: "Project".into(),
            key: key.into(),
            color: "blue".into(),
        }
    }

    fn issue_request(project_id: Uuid, status_id: Uuid) -> CreateIssueRequest {
        CreateIssueRequest {
            id: None,
            project_id,
            status_id,
            title: "Issue".into(),
            description: None,
            acceptance_criteria: None,
            priority: None,
            start_date: None,
            target_date: None,
            completed_at: None,
            sort_order: Some(0.0),
            parent_issue_id: None,
            parent_issue_sort_order: None,
            extension_metadata: Value::Null,
        }
    }

    #[tokio::test]
    async fn project_keys_normalize_reject_duplicates_reuse_and_remain_immutable() {
        let pool = setup_pool().await;
        let project = super::create_local_project(&pool, project_request(" lvk "))
            .await
            .unwrap();
        assert_eq!(project.key, "LVK");
        let duplicate = super::create_local_project(&pool, project_request("lvk"))
            .await
            .unwrap_err();
        assert!(matches!(duplicate, crate::error::ApiError::Conflict(_)));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM projects")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
        for key in ["", "A", "1AB", "A-B", "あい", "ABCDEFGHIJK"] {
            assert!(
                super::create_local_project(&pool, project_request(key))
                    .await
                    .is_err()
            );
        }
        assert!(
            serde_json::from_value::<CreateProjectRequest>(serde_json::json!({
                "name":"No key","color":"blue"
            }))
            .is_err()
        );
        let changes: api_types::UpdateProjectRequest =
            serde_json::from_value(serde_json::json!({"name":"Renamed","key":"NEW"})).unwrap();
        let updated = super::update_local_project(&pool, project.id, changes)
            .await
            .unwrap();
        assert_eq!(updated.key, "LVK");
        let status = super::list_project_statuses(&pool, project.id)
            .await
            .unwrap()[0]
            .id;
        let issue = super::create_local_issue(&pool, issue_request(project.id, status))
            .await
            .unwrap();
        assert_eq!(issue.simple_id, "LVK-1");
        // Use an empty Project for the supported typo-and-recreate workflow.
        let empty = super::create_local_project(&pool, project_request("EMPTY"))
            .await
            .unwrap();
        super::delete_project_preserving_design_history(&pool, empty.id)
            .await
            .unwrap();
        assert_eq!(
            super::create_local_project(&pool, project_request("empty"))
                .await
                .unwrap()
                .key,
            "EMPTY"
        );
    }

    #[tokio::test]
    async fn project_creation_rolls_back_key_metadata_and_statuses_on_seed_failure() {
        let pool = setup_pool().await;
        sqlx::query("CREATE TRIGGER fail_tag BEFORE INSERT ON local_tags BEGIN SELECT RAISE(ABORT, 'seed failure'); END").execute(&pool).await.unwrap();
        assert!(
            super::create_local_project(&pool, project_request("ROLL"))
                .await
                .is_err()
        );
        for table in [
            "projects",
            "local_project_metadata",
            "local_project_statuses",
            "local_tags",
        ] {
            assert_eq!(
                sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
                    "SELECT count(*) FROM {table}"
                )))
                .fetch_one(&pool)
                .await
                .unwrap(),
                0
            );
        }
        sqlx::query("DROP TRIGGER fail_tag")
            .execute(&pool)
            .await
            .unwrap();
        super::create_local_project(&pool, project_request("ROLL"))
            .await
            .unwrap();
    }

    #[test]
    fn issue_commit_connection_loss_remains_unknown() {
        assert!(matches!(
            super::issue_commit_failure(sqlx::Error::Io(std::io::Error::other("connection lost"))),
            super::IssueMutationError::OutcomeUnknown(_)
        ));
    }

    #[tokio::test]
    async fn issue_mutation_boundary_distinguishes_rollback_from_commit_failure() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
        let project = super::create_local_project(&pool, project_request("EVIDENCE"))
            .await
            .unwrap();
        let status = super::list_project_statuses(&pool, project.id)
            .await
            .unwrap()[0]
            .id;
        sqlx::query("CREATE TRIGGER fail_issue BEFORE INSERT ON local_issues BEGIN SELECT RAISE(ABORT, 'private-token'); END")
            .execute(&pool).await.unwrap();
        let error = super::create_local_issue_with_tags_outcome(
            &pool,
            issue_request(project.id, status),
            &[],
        )
        .await
        .unwrap_err();
        assert!(matches!(error, super::IssueMutationError::Failed(_)));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM local_issues")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
        sqlx::query("DROP TRIGGER fail_issue")
            .execute(&pool)
            .await
            .unwrap();
        // A deferred constraint fails at COMMIT, exercising a genuinely different
        // observation boundary from an INSERT failure, with proven non-commit.
        sqlx::query("CREATE TABLE commit_parent(id INTEGER PRIMARY KEY)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE commit_child(id INTEGER REFERENCES commit_parent(id) DEFERRABLE INITIALLY DEFERRED)").execute(&pool).await.unwrap();
        sqlx::query("CREATE TRIGGER fail_commit AFTER INSERT ON local_issues BEGIN INSERT INTO commit_child VALUES(1); END").execute(&pool).await.unwrap();
        let error = super::create_local_issue_with_tags_outcome(
            &pool,
            issue_request(project.id, status),
            &[],
        )
        .await
        .unwrap_err();
        assert!(matches!(error, super::IssueMutationError::Failed(_)));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM local_issues")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn project_key_tagged_create_rolls_back_issue_tags_and_number_together() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
        let project = super::create_local_project(&pool, project_request("MIX"))
            .await
            .unwrap();
        let other = super::create_local_project(&pool, project_request("OTHER"))
            .await
            .unwrap();
        let status = super::list_project_statuses(&pool, project.id)
            .await
            .unwrap()[0]
            .id;
        let tags = super::list_project_tags(&pool, project.id).await.unwrap();
        assert_eq!(
            tags.iter().map(|tag| tag.name.as_str()).collect::<Vec<_>>(),
            vec!["bug", "feature", "survey", "system"]
        );
        let tag = |name: &str| tags.iter().find(|tag| tag.name == name).unwrap().id;
        let foreign = super::list_project_tags(&pool, other.id).await.unwrap()[0].id;
        let first = super::create_local_issue_with_tags(
            &pool,
            issue_request(project.id, status),
            &[tag("bug"), tag("survey")],
        )
        .await
        .unwrap();
        assert_eq!(first.simple_id, "MIX-1");
        assert_eq!(first.priority, Some(IssuePriority::Medium));
        for invalid_tag in [tag("system"), foreign, Uuid::new_v4()] {
            let mut request = issue_request(project.id, status);
            let failed = Uuid::new_v4();
            request.id = Some(failed);
            assert!(
                super::create_local_issue_with_tags(&pool, request, &[tag("bug"), invalid_tag])
                    .await
                    .is_err()
            );
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM local_issues WHERE id=?")
                    .bind(failed)
                    .fetch_one(&pool)
                    .await
                    .unwrap(),
                0
            );
            assert_eq!(
                sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM local_issue_tags WHERE issue_id=?"
                )
                .bind(failed)
                .fetch_one(&pool)
                .await
                .unwrap(),
                0
            );
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM local_issue_tags WHERE issue_id=?")
                .bind(first.id)
                .fetch_one(&pool)
                .await
                .unwrap(),
            2
        );
        let next = super::create_local_issue_with_tags(
            &pool,
            issue_request(project.id, status),
            &[tag("bug")],
        )
        .await
        .unwrap();
        assert_eq!(next.simple_id, "MIX-2");
    }

    #[tokio::test]
    async fn issue_creation_uses_persisted_manual_direction_and_preserves_explicit_ranks() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
        let project = super::create_local_project(&pool, project_request("RANK"))
            .await
            .unwrap()
            .id;
        let statuses = super::list_project_statuses(&pool, project).await.unwrap();
        for (status, direction, ranks) in [
            (statuses[0].id, "asc", [0.0, 9.0, 8.0, 7.0]),
            (statuses[1].id, "desc", [0.0, -9.0, -8.0, -7.0]),
        ] {
            let prefs = serde_json::json!({"data":{
                "kanban_project_view_preferences":{project.to_string():{"team":{"filters":{
                    "sortField":"sort_order","sortDirection":direction
                }}}}
            }});
            sqlx::query("INSERT OR REPLACE INTO scratch(id,scratch_type,payload) VALUES(?,'UI_PREFERENCES',?)")
                .bind(Uuid::from_u128(1)).bind(prefs.to_string()).execute(&pool).await.unwrap();
            let mut request = issue_request(project, status);
            request.sort_order = None;
            let empty = super::create_local_issue(&pool, request.clone())
                .await
                .unwrap();
            assert_eq!(empty.sort_order, ranks[0]);
            super::update_local_issue_checked(
                &pool,
                empty.id,
                serde_json::from_value(serde_json::json!({"sort_order": ranks[1]})).unwrap(),
                None,
            )
            .await
            .unwrap();
            let first = super::create_local_issue(&pool, request.clone())
                .await
                .unwrap();
            assert_eq!(first.sort_order, ranks[2]);
            let second = super::create_local_issue(&pool, request).await.unwrap();
            assert_eq!(second.sort_order, ranks[3]);
            assert_eq!(
                get_local_issue(&pool, empty.id).await.unwrap().sort_order,
                ranks[1]
            );
            assert_eq!(
                get_local_issue(&pool, first.id).await.unwrap().sort_order,
                ranks[2]
            );
            assert_eq!(
                get_local_issue(&pool, second.id).await.unwrap().sort_order,
                ranks[3]
            );

            let mut explicit = issue_request(project, status);
            explicit.sort_order = Some(42.0);
            assert_eq!(
                super::create_local_issue(&pool, explicit)
                    .await
                    .unwrap()
                    .sort_order,
                42.0
            );
        }
        for overrides in [
            serde_json::json!({"kanban_project_view_preferences":{
                project.to_string():{"team":{"filters":{"sortField":"title"}}}
            }}),
            serde_json::json!({"kanban_project_view_selections":{
                project.to_string():{"activeViewId":"personal"}
            }}),
        ] {
            sqlx::query("UPDATE scratch SET payload=? WHERE id=?")
                .bind(serde_json::json!({"data":overrides}).to_string())
                .bind(Uuid::from_u128(1))
                .execute(&pool)
                .await
                .unwrap();
            let mut request = issue_request(project, statuses[0].id);
            request.sort_order = None;
            assert_eq!(
                super::create_local_issue(&pool, request)
                    .await
                    .unwrap()
                    .sort_order,
                0.0
            );
        }
    }

    #[tokio::test]
    async fn project_key_issue_creation_serializes_concurrent_writers() {
        let directory = tempfile::tempdir().unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(directory.path().join("concurrent.sqlite"))
                    .create_if_missing(true)
                    .busy_timeout(std::time::Duration::from_secs(10)),
            )
            .await
            .unwrap();
        sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
        let project = super::create_local_project(&pool, project_request("CON"))
            .await
            .unwrap();
        let status = super::list_project_statuses(&pool, project.id)
            .await
            .unwrap()[0]
            .id;
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..12 {
            let pool = pool.clone();
            tasks.spawn(async move {
                let mut request = issue_request(project.id, status);
                request.sort_order = None;
                super::create_local_issue(&pool, request).await.unwrap()
            });
        }
        let mut numbers = Vec::new();
        while let Some(result) = tasks.join_next().await {
            let issue = result.unwrap();
            assert_eq!(issue.simple_id, format!("CON-{}", issue.issue_number));
            assert_eq!(issue.sort_order, 1.0 - issue.issue_number as f64);
            numbers.push(issue.issue_number);
        }
        numbers.sort();
        assert_eq!(numbers, (1..=12).collect::<Vec<_>>());
        pool.close().await;
    }

    #[tokio::test]
    async fn local_issue_creation_never_reuses_deleted_highest_number() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
        let project = super::create_local_project(&pool, project_request("DEL"))
            .await
            .unwrap();
        let status = super::list_project_statuses(&pool, project.id)
            .await
            .unwrap()[0]
            .id;
        let first = super::create_local_issue(&pool, issue_request(project.id, status))
            .await
            .unwrap();
        sqlx::query("DELETE FROM local_issues WHERE id=?")
            .bind(first.id)
            .execute(&pool)
            .await
            .unwrap();
        let second = super::create_local_issue(&pool, issue_request(project.id, status))
            .await
            .unwrap();
        assert_eq!(first.simple_id, "DEL-1");
        assert_eq!(second.simple_id, "DEL-2");
        assert_ne!(first.id, second.id);
        sqlx::query("UPDATE projects SET issue_number_high_water=2147483647 WHERE id=?")
            .bind(project.id)
            .execute(&pool)
            .await
            .unwrap();
        let error = super::create_local_issue(&pool, issue_request(project.id, status))
            .await
            .unwrap_err();
        assert!(
            matches!(error, crate::error::ApiError::BadRequest(ref message) if message.contains("exhausted"))
        );
    }

    async fn migrated_status_test_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn system_columns_are_protected_and_custom_columns_require_empty_deletion() {
        use api_types::{CreateProjectStatusRequest, UpdateProjectStatusRequest};
        let pool = migrated_status_test_pool().await;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,name) VALUES(?,'Fixture')")
            .bind(project)
            .execute(&pool)
            .await
            .unwrap();
        let bulk: super::BulkUpdateProjectStatusesRequest = serde_json::from_value(
            serde_json::json!({"updates":[{"id":Uuid::new_v4(),"sort_order":42,"hidden":true}]}),
        )
        .unwrap();
        assert_eq!(bulk.updates[0].changes.sort_order, Some(42));
        assert_eq!(bulk.updates[0].changes.hidden, Some(true));
        assert!(
            serde_json::from_value::<super::BulkUpdateProjectStatusesRequest>(
                serde_json::json!({"updates":[{"id":Uuid::new_v4(),"kind":"done"}]}),
            )
            .is_err()
        );

        let statuses = super::ensure_default_statuses(&pool, project)
            .await
            .unwrap();
        let changes = |value| serde_json::from_value::<UpdateProjectStatusRequest>(value).unwrap();
        let create = |name: &str| CreateProjectStatusRequest {
            id: None,
            project_id: project,
            name: name.into(),
            color: "blue".into(),
            sort_order: 700,
            hidden: false,
        };
        for status in &statuses {
            assert!(super::delete_local_status(&pool, status.id).await.is_err());
            assert!(
                super::update_local_status(
                    &mut pool.acquire().await.unwrap(),
                    status.id,
                    changes(serde_json::json!({"name":"Other"}))
                )
                .await
                .is_err()
            );
            assert!(
                super::create_local_status(
                    &pool,
                    create(&format!(" \t{} ", status.name.to_lowercase()))
                )
                .await
                .is_err()
            );
            let changed = super::update_local_status(
                &mut pool.acquire().await.unwrap(),
                status.id,
                changes(serde_json::json!({"color":"green","hidden":true,"sort_order":900})),
            )
            .await
            .unwrap();
            assert_eq!(changed.kind, status.kind);
            assert_eq!(changed.name, status.name);
        }
        assert!(
            serde_json::from_value::<UpdateProjectStatusRequest>(
                serde_json::json!({"kind":"done"})
            )
            .is_err()
        );
        let custom = super::create_local_status(&pool, create("Manual"))
            .await
            .unwrap();
        assert!(custom.kind.is_none());
        let renamed = super::update_local_status(
            &mut pool.acquire().await.unwrap(),
            custom.id,
            changes(serde_json::json!({"name":"Parking lot"})),
        )
        .await
        .unwrap();
        assert_eq!(renamed.name, "Parking lot");
        assert!(
            super::update_local_status(
                &mut pool.acquire().await.unwrap(),
                custom.id,
                changes(serde_json::json!({"name":" DoNe "}))
            )
            .await
            .is_err()
        );
        let issue = super::create_local_issue(&pool, issue_request(project, custom.id))
            .await
            .unwrap();
        assert!(super::delete_local_status(&pool, custom.id).await.is_err());
        assert_eq!(
            super::get_local_issue(&pool, issue.id)
                .await
                .unwrap()
                .status_id,
            custom.id
        );
        sqlx::query("UPDATE local_issues SET status_id=? WHERE id=?")
            .bind(statuses[0].id)
            .bind(issue.id)
            .execute(&pool)
            .await
            .unwrap();
        super::delete_local_status(&pool, custom.id).await.unwrap();
        assert_eq!(
            super::ensure_default_statuses(&pool, project)
                .await
                .unwrap()
                .len(),
            6
        );
    }

    #[tokio::test]
    async fn local_issue_create_seeds_default_statuses_and_simple_id() {
        let pool = migrated_status_test_pool().await;
        let project_id = Uuid::new_v4();

        sqlx::query("INSERT INTO projects (id, name) VALUES (?, ?)")
            .bind(project_id)
            .bind("Local Project")
            .execute(&pool)
            .await
            .expect("insert project");

        let statuses = super::ensure_default_statuses(&pool, project_id)
            .await
            .expect("seed statuses");

        assert_eq!(
            statuses.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            [
                "TODO",
                "Ready",
                "In Progress",
                "In Review",
                "Done",
                "Cancelled"
            ]
        );
        assert!(statuses[..5].iter().all(|s| !s.hidden));
        assert!(statuses[5].hidden);

        let issue = super::create_local_issue(
            &pool,
            CreateIssueRequest {
                id: None,
                project_id,
                status_id: statuses[0].id,
                title: "First local issue".to_string(),
                description: Some("stored only in SQLite".to_string()),
                acceptance_criteria: None,
                priority: Some(IssuePriority::High),
                start_date: None,
                target_date: None,
                completed_at: None,
                sort_order: Some(1001.0),
                parent_issue_id: None,
                parent_issue_sort_order: None,
                extension_metadata: Value::Null,
            },
        )
        .await
        .expect("create local issue");

        assert_eq!(issue.project_id, project_id);
        assert_eq!(issue.issue_number, 1);
        assert_eq!(issue.simple_id, "LOCAL-1");
        assert_eq!(issue.title, "First local issue");
        assert_eq!(issue.priority, Some(IssuePriority::High));

        let owner = Uuid::new_v4();
        sqlx::query(
            "UPDATE local_issues SET agent_status_owner=?, agent_status_return_id=? WHERE id=?",
        )
        .bind(owner)
        .bind(statuses[1].id)
        .bind(issue.id)
        .execute(&pool)
        .await
        .unwrap();
        let title_change: UpdateIssueRequest =
            serde_json::from_value(serde_json::json!({"title":"Edited title"})).unwrap();
        super::update_local_issue(&pool, issue.id, title_change)
            .await
            .unwrap();
        let retained: (Option<Uuid>, Option<Uuid>, Option<DateTime<Utc>>) =
            sqlx::query_as("SELECT agent_status_owner, agent_status_return_id, agent_status_manual_changed_at FROM local_issues WHERE id=?")
                .bind(issue.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            retained,
            (Some(owner), Some(statuses[1].id), None),
            "title edits must not disable lifecycle sync"
        );
        let before = Utc::now();
        let status_change: UpdateIssueRequest =
            serde_json::from_value(serde_json::json!({"status_id":issue.status_id})).unwrap();
        super::update_local_issue(&pool, issue.id, status_change)
            .await
            .unwrap();
        let cleared: (Option<Uuid>, Option<Uuid>, DateTime<Utc>) =
            sqlx::query_as("SELECT agent_status_owner, agent_status_return_id, agent_status_manual_changed_at FROM local_issues WHERE id=?")
                .bind(issue.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            (cleared.0, cleared.1),
            (None, None),
            "explicit manual status wins even in the same column"
        );
        assert!(cleared.2 >= before && cleared.2 <= Utc::now());
    }

    #[tokio::test]
    async fn workspace_lists_return_issue_simple_ids() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
        let mut expected = Vec::new();
        for project_index in 0..2 {
            let project = super::create_local_project(
                &pool,
                CreateProjectRequest {
                    id: None,
                    name: format!("Project {project_index}"),
                    key: format!("PR{project_index}"),
                    color: "210 80% 52%".into(),
                },
            )
            .await
            .unwrap();
            let statuses = super::ensure_default_statuses(&pool, project.id)
                .await
                .unwrap();
            let issue_id = Uuid::new_v4();
            sqlx::query("INSERT INTO local_issues (id, project_id, issue_number, simple_id, status_id, title, sort_order) VALUES (?, ?, 106, 'LOCAL-106', ?, 'Issue', 1)")
                .bind(issue_id).bind(project.id).bind(statuses[0].id).execute(&pool).await.unwrap();
            for archived in [false, true] {
                let id = Uuid::new_v4();
                sqlx::query("INSERT INTO workspaces (id, branch, name, archived) VALUES (?, 'feature/example', 'Example', ?)")
                    .bind(id).bind(archived).execute(&pool).await.unwrap();
                sqlx::query("INSERT INTO local_workspace_links (workspace_id, project_id, issue_id) VALUES (?, ?, ?)")
                    .bind(id).bind(project.id).bind(issue_id).execute(&pool).await.unwrap();
                expected.push((id, project.id, archived));
            }
            let rows = super::list_project_workspaces(&pool, project.id)
                .await
                .unwrap();
            assert_eq!(rows.len(), 2);
            for row in rows {
                assert_eq!(row.project_id, project.id);
                assert_eq!(row.issue_simple_id.as_deref(), Some("LOCAL-106"));
                assert_eq!(
                    serde_json::to_value(&row).unwrap()["issue_simple_id"],
                    "LOCAL-106"
                );
            }
        }
        // Unlinked workspaces remain absent from related metadata lists.
        sqlx::query("INSERT INTO workspaces (id, branch, name) VALUES (?, 'unlinked', 'Unlinked')")
            .bind(Uuid::new_v4())
            .execute(&pool)
            .await
            .unwrap();
        let rows = super::list_user_workspaces(&pool).await.unwrap();
        assert_eq!(rows.len(), 4);
        for row in rows {
            assert!(expected.contains(&(row.id, row.project_id, row.archived)));
            assert_eq!(row.issue_simple_id.as_deref(), Some("LOCAL-106"));
            assert_eq!(
                serde_json::to_value(&row).unwrap()["issue_simple_id"],
                "LOCAL-106"
            );
        }
        // Both lists read current identifiers on the next ordinary fetch.
        sqlx::query("UPDATE local_issues SET simple_id='LOCAL-107' WHERE project_id=?")
            .bind(expected[0].1)
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            super::list_project_workspaces(&pool, expected[0].1)
                .await
                .unwrap()
                .iter()
                .all(|row| row.issue_simple_id.as_deref() == Some("LOCAL-107"))
        );
        assert_eq!(
            super::list_user_workspaces(&pool)
                .await
                .unwrap()
                .iter()
                .filter(|row| row.issue_simple_id.as_deref() == Some("LOCAL-107"))
                .count(),
            2
        );
    }

    #[tokio::test]
    async fn local_project_create_seeds_default_tags() {
        let pool = setup_pool().await;

        let project = super::create_local_project(
            &pool,
            CreateProjectRequest {
                id: None,
                name: "Tagged Project".to_string(),
                key: "TAG".into(),
                color: "210 80% 52%".to_string(),
            },
        )
        .await
        .expect("create local project");

        let tags = super::list_project_tags(&pool, project.id)
            .await
            .expect("list default tags");

        let tag_names: Vec<_> = tags.iter().map(|tag| tag.name.as_str()).collect();
        assert_eq!(tag_names, vec!["bug", "feature", "survey", "system"]);
    }

    #[tokio::test]
    async fn classification_defaults_null_updates_and_system_definition_guards() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
        let project = super::create_local_project(
            &pool,
            CreateProjectRequest {
                id: None,
                name: "classification".into(),
                key: "CLASS".into(),
                color: "blue".into(),
            },
        )
        .await
        .unwrap();
        let status: Uuid =
            sqlx::query_scalar("SELECT id FROM local_project_statuses WHERE project_id=? LIMIT 1")
                .bind(project.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        let request = serde_json::from_value(serde_json::json!({"project_id":project.id,"status_id":status,"title":"normal","priority":null,"sort_order":0,"extension_metadata":null})).unwrap();
        let issue = super::create_local_issue(&pool, request).await.unwrap();
        assert_eq!(issue.priority, Some(IssuePriority::Medium));
        let change = |value| serde_json::from_value(value).unwrap();
        let high = super::update_local_issue(
            &pool,
            issue.id,
            change(serde_json::json!({"priority":"high"})),
        )
        .await
        .unwrap();
        let retained = super::update_local_issue(
            &pool,
            issue.id,
            change(serde_json::json!({"title":"renamed"})),
        )
        .await
        .unwrap();
        assert_eq!(retained.priority, Some(IssuePriority::High));
        assert!(
            super::update_local_issue_checked(
                &pool,
                issue.id,
                change(serde_json::json!({"priority":"low"})),
                Some(high.updated_at)
            )
            .await
            .is_err()
        );
        let normalized = super::update_local_issue(
            &pool,
            issue.id,
            change(serde_json::json!({"priority":null})),
        )
        .await
        .unwrap();
        assert_eq!(normalized.priority, Some(IssuePriority::Medium));
        let tags = super::list_project_tags(&pool, project.id).await.unwrap();
        let system = tags.iter().find(|t| t.name == "system").unwrap();
        let bug = tags.iter().find(|t| t.name == "bug").unwrap();
        assert!(super::delete_local_tag(&pool, system.id).await.is_err());
        assert!(
            super::update_local_tag(
                &pool,
                system.id,
                serde_json::from_value(serde_json::json!({"name":"normal"})).unwrap()
            )
            .await
            .is_err()
        );
        assert!(
            super::update_local_tag(
                &pool,
                bug.id,
                serde_json::from_value(serde_json::json!({"name":"system"})).unwrap()
            )
            .await
            .is_err()
        );
        let colored = super::update_local_tag(
            &pool,
            system.id,
            serde_json::from_value(serde_json::json!({"color":"new color"})).unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(colored.color, "new color");
        assert!(
            super::create_local_tag(
                &pool,
                serde_json::from_value(
                    serde_json::json!({"project_id":project.id,"name":" System ","color":"blue"})
                )
                .unwrap()
            )
            .await
            .is_err()
        );
        super::delete_local_tag(&pool, bug.id).await.unwrap();
        assert!(
            !super::list_project_tags(&pool, project.id)
                .await
                .unwrap()
                .iter()
                .any(|t| t.name == "bug")
        );
    }
}
