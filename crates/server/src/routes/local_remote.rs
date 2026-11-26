pub mod board_api;
pub(crate) mod issue_archive;
mod issue_attachments;
pub(crate) mod issue_delete;
pub(crate) mod issue_relations;
#[cfg(test)]
mod issue_update_tests;
pub(crate) mod issue_versions;
pub(crate) mod saved_filter_snapshot;
use api_types::{
    CreateIssueAssigneeRequest, CreateIssueCommentReactionRequest, CreateIssueCommentRequest,
    CreateIssueFollowerRequest, CreateIssueRelationshipRequest, CreateIssueRequest,
    CreateIssueTagRequest, CreateProjectRequest, CreateProjectStatusRequest, CreateTagRequest,
    DeleteResponse, Issue, IssueAssignee, IssueComment, IssueCommentReaction, IssueFollower,
    IssuePriority, IssueRelationship, IssueRelationshipType, IssueSummary, IssueTag,
    ListMembersResponse, ListOrganizationsResponse, MemberRole, MutationResponse,
    OrganizationMember, OrganizationMemberWithProfile, OrganizationWithRole, Project,
    ProjectStatus, Tag, UpdateIssueCommentRequest, UpdateIssueRequest, UpdateProjectRequest,
    UpdateProjectStatusRequest, UpdateTagRequest, User, Workspace,
};
use axum::{
    Router,
    extract::{Json, Path, Query, State},
    response::Json as ResponseJson,
    routing::{delete, get, patch, post},
};
use chrono::{DateTime, Utc};
use db::models::{
    arena_group::{
        ArenaGroup, ArenaGroupError, ArenaLifecycleStatus, ArenaMode, ArenaStatus, CreateArenaGroup,
    },
    execution_process::ExecutionProcessRunReason,
    requests::WorkspaceRepoInput,
    session::{CreateSession, Session},
    workspace::Workspace as DbWorkspace,
    workspace_repo::WorkspaceRepo,
};
use deployment::Deployment;
use executors::{
    profile::ExecutorConfig,
    runtime::{AgentRunStatus, AgentRuntimeMessageRole, RunState},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use services::services::container::ContainerService;
use sqlx::{Row, SqlitePool, sqlite::SqliteRow, types::Json as SqlxJson};
use ts_rs::TS;
use uuid::Uuid;

use crate::{
    DeploymentImpl,
    error::ApiError,
    routes::{scheduled_tasks, sessions, workflows, workspaces::create::create_workspace_record},
};

const LOCAL_PROJECT_COLOR: &str = "210 80% 52%";

const DEFAULT_STATUSES: [(&str, &str, i32, bool); 5] = [
    ("Not Started", "210 80% 52%", 100, false),
    ("In Progress", "38 92% 50%", 200, false),
    ("In Review", "265 70% 62%", 300, false),
    ("Done", "145 63% 42%", 400, false),
    ("Cancelled", "0 0% 50%", 500, true),
];

const DEFAULT_TAGS: [(&str, &str); 4] = [
    ("bug", "355 65% 53%"),
    ("feature", "124 82% 30%"),
    ("survey", "205 100% 40%"),
    ("system", "0 0% 50%"),
];

const ARENA_SYNTHESIS_WORKSPACE_PREFIX: &str = "Arena Synthesis";

#[derive(Debug, Deserialize)]
struct OrganizationQuery {
    organization_id: Option<Uuid>,
}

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
struct BulkUpdateProjectStatusItem {
    id: Uuid,
    #[serde(flatten)]
    changes: UpdateProjectStatusRequest,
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
        .route("/v1/organizations", get(list_organizations))
        .route("/v1/organizations/{org_id}/members", get(list_members))
        .route(
            "/v1/fallback/organization_members",
            get(fallback_organization_members),
        )
        .route("/v1/fallback/users", get(fallback_users))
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
        // ── AI Arena (race mode) ────────────────────────────────────────
        // see openwiki/concepts/arena.md for the current ownership contract
        .route("/v1/fallback/arena_groups", get(fallback_arena_groups))
        .route(
            "/v1/issues/{issue_id}/workspaces",
            get(list_issue_workspaces),
        )
        .route("/v1/issues/{issue_id}/arena", post(create_arena_group))
        .route(
            "/v1/issues/{issue_id}/arena/active",
            get(get_active_arena_for_issue),
        )
        .route(
            "/v1/arena/{group_id}",
            get(get_arena_group).delete(dissolve_arena_group),
        )
        .route("/v1/arena/{group_id}/close", post(close_arena_group))
        .route("/v1/arena/{group_id}/message", post(send_arena_message))
        .route(
            "/v1/arena/{group_id}/start-implementation",
            post(start_arena_implementation),
        )
        .route(
            "/v1/arena/{group_id}/promote",
            post(promote_arena_workspace),
        )
        .route(
            "/v1/arena/{group_id}/workspaces/{workspace_id}/retry",
            post(retry_arena_workspace),
        )
        .merge(workflows::router(deployment))
        .merge(scheduled_tasks::router(deployment))
}

fn local_user_id() -> Uuid {
    server_access::actor_id()
}

fn local_org_id() -> Uuid {
    Uuid::from_u128(2)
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
                (project_id, organization_id, color, sort_order)
            VALUES (?, ?, ?, ?)
            "#,
        )
        .bind(project_id)
        .bind(local_org_id())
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
        organization_id: row.try_get("organization_id")?,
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
            m.organization_id,
            p.name,
            p.key,
            m.color,
            m.sort_order,
            p.created_at,
            p.updated_at
        FROM projects p
        JOIN local_project_metadata m ON m.project_id = p.id
        WHERE m.organization_id = ?
        ORDER BY m.sort_order ASC, p.created_at ASC
        "#,
    )
    .bind(local_org_id())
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
            m.organization_id,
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
            (project_id, organization_id, color, sort_order)
        VALUES (?, ?, ?, ?)
        "#,
    )
    .bind(project_id)
    .bind(local_org_id())
    .bind(request.color)
    .bind(sort_order)
    .execute(&mut *tx)
    .await?;

    seed_default_statuses(&mut tx, project_id).await?;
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
        SELECT id, project_id, name, color, sort_order, hidden, created_at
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

async fn get_project_status(pool: &SqlitePool, status_id: Uuid) -> Result<ProjectStatus, ApiError> {
    let row = sqlx::query(
        r#"
        SELECT id, project_id, name, color, sort_order, hidden, created_at
        FROM local_project_statuses
        WHERE id = ?
        "#,
    )
    .bind(status_id)
    .fetch_optional(pool)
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

    seed_default_statuses(&mut *pool.acquire().await?, project_id).await?;

    list_project_statuses(pool, project_id).await
}

async fn seed_default_statuses(
    connection: &mut sqlx::SqliteConnection,
    project_id: Uuid,
) -> Result<(), ApiError> {
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM local_project_statuses WHERE project_id = ?")
            .bind(project_id)
            .fetch_one(&mut *connection)
            .await?;

    if count == 0 {
        for (name, color, sort_order, hidden) in DEFAULT_STATUSES {
            sqlx::query(
                r#"
                INSERT INTO local_project_statuses
                    (id, project_id, name, color, sort_order, hidden)
                VALUES (?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(Uuid::new_v4())
            .bind(project_id)
            .bind(name)
            .bind(color)
            .bind(sort_order)
            .bind(hidden)
            .execute(&mut *connection)
            .await?;
        }
    }

    Ok(())
}

async fn create_local_status(
    pool: &SqlitePool,
    request: CreateProjectStatusRequest,
) -> Result<ProjectStatus, ApiError> {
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
    .bind(request.name)
    .bind(request.color)
    .bind(request.sort_order)
    .bind(request.hidden)
    .execute(pool)
    .await?;

    get_project_status(pool, id).await
}

async fn update_local_status(
    pool: &SqlitePool,
    status_id: Uuid,
    changes: UpdateProjectStatusRequest,
) -> Result<ProjectStatus, ApiError> {
    let existing = get_project_status(pool, status_id).await?;

    sqlx::query(
        r#"
        UPDATE local_project_statuses
        SET name = ?, color = ?, sort_order = ?, hidden = ?
        WHERE id = ?
        "#,
    )
    .bind(changes.name.unwrap_or(existing.name))
    .bind(changes.color.unwrap_or(existing.color))
    .bind(changes.sort_order.unwrap_or(existing.sort_order))
    .bind(changes.hidden.unwrap_or(existing.hidden))
    .bind(status_id)
    .execute(pool)
    .await?;

    get_project_status(pool, status_id).await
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
    let rows = sqlx::query(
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
            created_at, updated_at
        FROM local_issues
        WHERE project_id = ?1 AND (?2 OR id IN (SELECT id FROM visible_ids))
        ORDER BY sort_order ASC, created_at ASC
        "#,
    )
    .bind(project_id)
    .bind(matches!(scope, BoardIssueScope::All))
    .bind(selected_issue_id)
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(issue_summary_from_row)
        .collect::<Result<Vec<_>, _>>()
        .map_err(ApiError::from)
}

pub(crate) async fn list_project_issues(
    pool: &SqlitePool,
    project_id: Uuid,
) -> Result<Vec<Issue>, ApiError> {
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

async fn get_local_issue_on<'e>(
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
    fn into_api_error(self) -> ApiError {
        match self {
            Self::Failed(error) | Self::OutcomeUnknown(error) => error,
        }
    }
}

fn issue_commit_failure(error: sqlx::Error) -> IssueMutationError {
    // SQLite constraint or lock rejection proves COMMIT did not apply. SQLx retains
    // the open transaction and rolls it back on drop. I/O/connection failures
    // do not supply that evidence and must remain unknown.
    if db::models::todo::commit_definitely_rejected(&error) {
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
    let id = request.id.unwrap_or_else(Uuid::new_v4);
    issue_relations::validate_parent(&mut tx, id, request.project_id, request.parent_issue_id)
        .await?;
    let (issue_number, simple_id) =
        db::models::issue_number::next_issue_number(&mut tx, request.project_id)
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
    .bind(request.sort_order)
    .bind(request.parent_issue_id)
    .bind(request.parent_issue_sort_order)
    .bind(extension_metadata)
    .bind(local_user_id())
    .execute(&mut *tx)
    .await?;

    for tag in tag_ids {
        db::models::board_tag::add(&mut tx, id, *tag, None)
            .await
            .map_err(board_tag_error)?;
    }
    tx.commit().await.map_err(issue_commit_failure)?;
    get_local_issue(pool, id)
        .await
        .map_err(IssueMutationError::OutcomeUnknown)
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

pub(crate) async fn update_local_issue_checked_outcome(
    pool: &SqlitePool,
    issue_id: Uuid,
    changes: UpdateIssueRequest,
    expected_updated_at: Option<DateTime<Utc>>,
) -> Result<Issue, IssueMutationError> {
    update_local_issue_with_order_guard_outcome(pool, issue_id, changes, expected_updated_at, None)
        .await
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
    mut changes: UpdateIssueRequest,
    expected_updated_at: Option<DateTime<Utc>>,
    expected_sort_order: Option<f64>,
) -> Result<Issue, IssueMutationError> {
    let body_saved = changes.description.is_some();
    let expected_updated_at = expected_updated_at.or(changes.expected_updated_at);
    if body_saved && expected_updated_at.is_none() {
        return Err(ApiError::Conflict(
            "Read the Issue before updating its description; expected_updated_at is required"
                .into(),
        )
        .into());
    }
    // Reserve the writer before reading: a DEFERRED read transaction can fail
    // its write upgrade immediately despite busy_timeout when another writer
    // is reserved. Keep revision/rank checks on the snapshot acquired here.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let existing = get_local_issue_on(&mut *tx, issue_id).await?;
    if expected_updated_at.is_some_and(|revision| revision != existing.updated_at) {
        return Err(ApiError::Conflict(
            "Issue changed while the update was being submitted".into(),
        )
        .into());
    }
    if let Some(description) = &changes.description {
        issue_versions::save_current_on(&mut tx, issue_id, description.clone()).await?;
    }
    if let Some(parent) = changes.parent_issue_id {
        issue_relations::validate_parent(&mut tx, issue_id, existing.project_id, parent).await?;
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
    let updated = sqlx::query(
        r#"
        UPDATE local_issues
        SET
            status_id = COALESCE(?, status_id),
            agent_status_owner = CASE WHEN ? THEN NULL ELSE agent_status_owner END,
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
            updated_at = strftime('%Y-%m-%d %H:%M:%f', MAX(julianday('now'), julianday(updated_at) + 0.001 / 86400.0))
        WHERE id = ? AND (? IS NULL OR julianday(updated_at) = julianday(?))
        "#,
    )
    .bind(changes.status_id)
    .bind(changes.status_id.is_some())
    .bind(changes.title.unwrap_or(existing.title))
    .bind(changes.description.unwrap_or(existing.description))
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
    .bind(expected_updated_at)
    .bind(expected_updated_at)
    .execute(&mut *tx)
    .await?;

    if updated.rows_affected() == 0 {
        return Err(ApiError::Conflict(
            "Issue changed while the update was being submitted".into(),
        )
        .into());
    }
    if body_saved || carry_activity {
        db::models::issue_order::promote(&mut tx, issue_id).await?;
    }
    tx.commit().await.map_err(issue_commit_failure)?;
    get_local_issue(pool, issue_id)
        .await
        .map_err(IssueMutationError::OutcomeUnknown)
}

fn tag_from_row(row: &SqliteRow) -> Result<Tag, sqlx::Error> {
    Ok(Tag {
        id: row.try_get("id")?,
        project_id: row.try_get("project_id")?,
        name: row.try_get("name")?,
        color: row.try_get("color")?,
    })
}

async fn list_project_tags(pool: &SqlitePool, project_id: Uuid) -> Result<Vec<Tag>, ApiError> {
    let rows = sqlx::query(
        "SELECT id, project_id, name, color FROM local_tags WHERE project_id = ? ORDER BY name ASC",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?;

    rows.iter()
        .map(tag_from_row)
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

    tag_from_row(&row).map_err(ApiError::from)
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

async fn list_organizations() -> ResponseJson<ListOrganizationsResponse> {
    let now = Utc::now();
    ResponseJson(ListOrganizationsResponse {
        organizations: vec![OrganizationWithRole {
            id: local_org_id(),
            name: "Local".to_string(),
            slug: "local".to_string(),
            is_personal: true,
            issue_prefix: "LOCAL".to_string(),
            created_at: now,
            updated_at: now,
            user_role: if server_access::actor_is_admin() {
                MemberRole::Admin
            } else {
                MemberRole::Member
            },
        }],
    })
}

async fn visible_members(
    pool: &SqlitePool,
) -> Result<Vec<OrganizationMemberWithProfile>, ApiError> {
    if server_access::actor_issuer() == "urn:lvk:local" {
        return Ok(vec![OrganizationMemberWithProfile {
            user_id: Uuid::from_u128(1),
            role: MemberRole::Admin,
            joined_at: Utc::now(),
            first_name: Some("Local".into()),
            last_name: None,
            username: Some("local".into()),
            email: None,
            avatar_url: None,
        }]);
    }
    let rows = sqlx::query("SELECT id,display_name,role FROM access_members WHERE issuer=? AND state='active' ORDER BY created_at")
        .bind(server_access::actor_issuer()).fetch_all(pool).await?;
    rows.iter()
        .map(|row| {
            Ok(OrganizationMemberWithProfile {
                user_id: Uuid::parse_str(row.try_get::<&str, _>("id")?)
                    .map_err(|_| ApiError::BadRequest("Invalid member identity".into()))?,
                role: if row.try_get::<&str, _>("role")? == "admin" {
                    MemberRole::Admin
                } else {
                    MemberRole::Member
                },
                joined_at: Utc::now(),
                first_name: Some(row.try_get("display_name")?),
                last_name: None,
                username: None,
                email: None,
                avatar_url: None,
            })
        })
        .collect()
}
async fn list_members(
    State(deployment): State<DeploymentImpl>,
    Path(_org_id): Path<Uuid>,
) -> Result<ResponseJson<ListMembersResponse>, ApiError> {
    Ok(ResponseJson(ListMembersResponse {
        members: visible_members(&deployment.db().pool).await?,
    }))
}
async fn fallback_organization_members(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<OrganizationQuery>,
) -> Result<ResponseJson<Value>, ApiError> {
    if query.organization_id != Some(local_org_id()) {
        return Ok(empty_rows("organization_member_metadata"));
    }
    let members = visible_members(&deployment.db().pool)
        .await?
        .into_iter()
        .map(|m| OrganizationMember {
            organization_id: local_org_id(),
            user_id: m.user_id,
            role: m.role,
            joined_at: m.joined_at,
            last_seen_at: None,
        })
        .collect::<Vec<_>>();
    Ok(ResponseJson(
        json!({"organization_member_metadata":members}),
    ))
}
async fn fallback_users(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<OrganizationQuery>,
) -> Result<ResponseJson<Value>, ApiError> {
    if query.organization_id != Some(local_org_id()) {
        return Ok(empty_rows("users"));
    }
    let mut users = visible_members(&deployment.db().pool)
        .await?
        .into_iter()
        .map(|m| User {
            id: m.user_id,
            email: String::new(),
            first_name: m.first_name,
            last_name: None,
            username: m.username,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        })
        .collect::<Vec<_>>();
    if !users.iter().any(|u| u.id == Uuid::from_u128(1)) {
        users.push(User {
            id: Uuid::from_u128(1),
            email: String::new(),
            first_name: Some("Legacy local user (unattributed)".into()),
            last_name: None,
            username: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        });
    }
    Ok(ResponseJson(json!({"users":users})))
}

async fn fallback_projects(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<OrganizationQuery>,
) -> Result<ResponseJson<Value>, ApiError> {
    if query.organization_id != Some(local_org_id()) {
        return Ok(empty_rows("projects"));
    }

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
    delete_project_preserving_design_history(&deployment.db().pool, project_id).await?;
    Ok(ResponseJson(DeleteResponse { txid: txid() }))
}

// Design-note identity retention is atomic with DELETE via the database trigger.
// All other Project deletion constraints (including integration/MCP FKs) remain.
async fn delete_project_preserving_design_history(
    pool: &sqlx::SqlitePool,
    project_id: Uuid,
) -> Result<(), ApiError> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM projects WHERE id=?")
        .bind(project_id)
        .execute(&mut *tx)
        .await?;
    db::ui_changes::commit(tx, pool, db::ui_changes::UiChange::All).await?;
    Ok(())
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
    let data = update_local_status(&deployment.db().pool, status_id, changes).await?;
    Ok(ResponseJson(MutationResponse { data, txid: txid() }))
}

async fn bulk_update_project_statuses(
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<BulkUpdateProjectStatusesRequest>,
) -> Result<ResponseJson<DeleteResponse>, ApiError> {
    for update in request.updates {
        update_local_status(&deployment.db().pool, update.id, update.changes).await?;
    }

    Ok(ResponseJson(DeleteResponse { txid: txid() }))
}

async fn delete_project_status(
    State(deployment): State<DeploymentImpl>,
    Path(status_id): Path<Uuid>,
) -> Result<ResponseJson<DeleteResponse>, ApiError> {
    sqlx::query("DELETE FROM local_project_statuses WHERE id = ?")
        .bind(status_id)
        .execute(&deployment.db().pool)
        .await?;

    Ok(ResponseJson(DeleteResponse { txid: txid() }))
}

async fn create_issue(
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<CreateIssueRequest>,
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
    delete_local_issue_outcome(&deployment.db().pool, issue_id, None)
        .await
        .map_err(IssueMutationError::into_api_error)?;

    Ok(ResponseJson(DeleteResponse { txid: txid() }))
}

/// The existing physical Board deletion, including its FK/trigger constraints.
/// Remote callers supply a Project to enforce the target boundary atomically;
/// HTTP callers retain their historical success for an already absent Issue.
pub(crate) async fn delete_local_issue_outcome(
    pool: &SqlitePool,
    issue_id: Uuid,
    project_id: Option<Uuid>,
) -> Result<bool, IssueMutationError> {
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
    Ok(deleted)
}

async fn create_tag(
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<CreateTagRequest>,
) -> Result<ResponseJson<MutationResponse<Tag>>, ApiError> {
    let data = create_local_tag(&deployment.db().pool, request).await?;
    Ok(ResponseJson(MutationResponse { data, txid: txid() }))
}

async fn create_local_tag(pool: &SqlitePool, request: CreateTagRequest) -> Result<Tag, ApiError> {
    if db::models::board_tag::is_system(&request.name) {
        return Err(ApiError::BadRequest(
            "System tags are managed by LVK".into(),
        ));
    }
    let id = request.id.unwrap_or_else(Uuid::new_v4);
    sqlx::query("INSERT INTO local_tags (id, project_id, name, color) VALUES (?, ?, ?, ?)")
        .bind(id)
        .bind(request.project_id)
        .bind(request.name)
        .bind(request.color)
        .execute(pool)
        .await?;
    get_local_tag(pool, id).await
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
    let existing = get_local_tag(pool, tag_id).await?;
    if changes.name.as_ref().is_some_and(|name| {
        (db::models::board_tag::is_system(&existing.name) && name != &existing.name)
            || (!db::models::board_tag::is_system(&existing.name)
                && db::models::board_tag::is_system(name))
    }) {
        return Err(ApiError::BadRequest("System tags cannot be renamed".into()));
    }
    sqlx::query("UPDATE local_tags SET name = ?, color = ? WHERE id = ?")
        .bind(changes.name.unwrap_or(existing.name))
        .bind(changes.color.unwrap_or(existing.color))
        .bind(tag_id)
        .execute(pool)
        .await?;
    get_local_tag(pool, tag_id).await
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
    let id = request.id.unwrap_or_else(Uuid::new_v4);
    sqlx::query(
        "INSERT OR IGNORE INTO local_issue_assignees (id, issue_id, user_id) VALUES (?, ?, ?)",
    )
    .bind(id)
    .bind(request.issue_id)
    .bind(request.user_id)
    .execute(&deployment.db().pool)
    .await?;

    let data = IssueAssignee {
        id,
        issue_id: request.issue_id,
        user_id: request.user_id,
        assigned_at: Utc::now(),
    };
    Ok(ResponseJson(MutationResponse { data, txid: txid() }))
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
    tx.commit().await?;
    let data = get_issue_comment(&deployment.db().pool, id).await?;
    Ok(ResponseJson(MutationResponse { data, txid: txid() }))
}

async fn update_issue_comment(
    State(deployment): State<DeploymentImpl>,
    Path(comment_id): Path<Uuid>,
    Json(changes): Json<UpdateIssueCommentRequest>,
) -> Result<ResponseJson<MutationResponse<IssueComment>>, ApiError> {
    let existing = get_issue_comment(&deployment.db().pool, comment_id).await?;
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
    .execute(&deployment.db().pool)
    .await?;

    let data = get_issue_comment(&deployment.db().pool, comment_id).await?;
    Ok(ResponseJson(MutationResponse { data, txid: txid() }))
}

async fn delete_issue_comment(
    State(deployment): State<DeploymentImpl>,
    Path(comment_id): Path<Uuid>,
) -> Result<ResponseJson<DeleteResponse>, ApiError> {
    sqlx::query("DELETE FROM local_issue_comments WHERE id = ?")
        .bind(comment_id)
        .execute(&deployment.db().pool)
        .await?;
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

// ─────────────────────────────────────────────────────────────────────
// AI Arena (race mode)
//
// One arena_group represents N parallel attempts at a single local
// kanban issue, each running in its own workspace + worktree under a
// different executor. See openwiki/concepts/arena.md for the full
// design. Arena outcomes do not archive or delete Workspace worktrees.
// ─────────────────────────────────────────────────────────────────────

const ARENA_MIN_ATTEMPTS: usize = 2;
const ARENA_MAX_ATTEMPTS: usize = 6;

/// Per-project ceiling for parallel arena attempts. Falls back to the
/// global hard limit (`ARENA_MAX_ATTEMPTS`) when the row hasn't been
/// migrated yet (e.g. very old DBs predating the `arena_max_workspaces`
/// column).
async fn arena_max_for_project(pool: &SqlitePool, project_id: Uuid) -> Result<usize, ApiError> {
    let row: Option<i64> = sqlx::query_scalar(
        r#"SELECT arena_max_workspaces
             FROM local_project_metadata
            WHERE project_id = ?"#,
    )
    .bind(project_id)
    .fetch_optional(pool)
    .await?;

    let project_cap = row
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(ARENA_MAX_ATTEMPTS);

    Ok(project_cap.clamp(ARENA_MIN_ATTEMPTS, ARENA_MAX_ATTEMPTS))
}

/// One executor slot in a `CreateArenaRequest`. Mirrors the structure
/// of `CreateAndStartWorkspaceRequest` for a single attempt: a fully
/// resolved `ExecutorConfig`, an optional per-attempt name, and an
/// optional per-attempt prompt override (defaults to the group's
/// shared `prompt`).
#[derive(Debug, Clone, Deserialize, Serialize, TS)]
pub struct ArenaAttemptInput {
    pub executor_config: ExecutorConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional per-attempt prompt override. Falls back to the
    /// group-level `prompt` when not provided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, TS)]
pub struct CreateArenaRequest {
    pub project_id: Uuid,
    pub base_branch: String,
    pub prompt: String,
    #[serde(default)]
    pub mode: ArenaMode,
    pub repos: Vec<WorkspaceRepoInput>,
    pub attempts: Vec<ArenaAttemptInput>,
}

#[derive(Debug, Clone, Serialize, TS)]
pub struct ArenaWorkspaceSummary {
    pub workspace_id: Uuid,
    pub session_id: Option<Uuid>,
    pub name: Option<String>,
    pub branch: String,
    pub purpose: ArenaWorkspacePurpose,
    pub arena_status: ArenaStatus,
    pub executor: Option<String>,
    pub variant: Option<String>,
    pub latest_agent_run_status: Option<AgentRunStatus>,
    pub has_uncommitted_changes: Option<bool>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum ArenaWorkspacePurpose {
    #[default]
    Attempt,
    Synthesis,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, TS, sqlx::Type)]
#[sqlx(type_name = "arena_event_kind", rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum ArenaEventKind {
    AskAll,
    Workspace,
    Challenge,
    Synthesize,
    StartImplementation,
}

#[derive(Debug, Clone, Serialize, TS, sqlx::FromRow)]
pub struct ArenaEvent {
    pub id: Uuid,
    pub arena_group_id: Uuid,
    pub kind: ArenaEventKind,
    pub prompt: String,
    pub source_workspace_id: Option<Uuid>,
    pub target_workspace_id: Option<Uuid>,
    pub synthesis_workspace_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, TS)]
pub struct ArenaGroupResponse {
    #[serde(flatten)]
    pub group: ArenaGroup,
    pub workspaces: Vec<ArenaWorkspaceSummary>,
    pub events: Vec<ArenaEvent>,
}

#[derive(Debug, Clone, Deserialize, Serialize, TS)]
pub struct PromoteArenaRequest {
    pub workspace_id: Uuid,
}

#[derive(Debug, Clone, Deserialize, Serialize, TS)]
pub struct RetryArenaRequest {
    pub executor_config: ExecutorConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional override; falls back to the group's prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

#[derive(Debug, Clone, Serialize, TS)]
pub struct DissolveArenaResponse {
    pub group_id: Uuid,
    pub workspaces_archived: usize,
}

#[derive(Debug, Clone, Serialize, TS)]
pub struct CloseArenaResponse {
    pub group_id: Uuid,
    pub lifecycle_status: ArenaLifecycleStatus,
}

#[derive(Debug, Clone, Deserialize, Serialize, TS)]
pub struct StartArenaImplementationRequest {
    pub workspace_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_up_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor_config: Option<ExecutorConfig>,
}

#[derive(Debug, Clone, Deserialize, Serialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ArenaMessageTarget {
    All,
    Workspace {
        workspace_id: Uuid,
    },
    Challenge {
        responder_workspace_id: Uuid,
        source_workspace_id: Uuid,
    },
    Synthesize {
        #[serde(default)]
        options: ArenaSynthesizeOptions,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ArenaSynthesizeOptions {
    pub include_original_prompt: bool,
    pub include_attempt_summaries: bool,
    pub include_activity: bool,
}

impl Default for ArenaSynthesizeOptions {
    fn default() -> Self {
        Self {
            include_original_prompt: true,
            include_attempt_summaries: true,
            include_activity: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, TS)]
pub struct ArenaMessageRequest {
    pub target: ArenaMessageTarget,
    pub prompt: String,
    pub executor_config: ExecutorConfig,
    #[serde(default)]
    pub executor_configs: Vec<ArenaWorkspaceExecutorConfig>,
}

#[derive(Debug, Clone, Deserialize, Serialize, TS)]
pub struct ArenaWorkspaceExecutorConfig {
    pub workspace_id: Uuid,
    pub executor_config: ExecutorConfig,
}

/// Insert (or upsert) a row into `local_workspace_links` so the new
/// workspace shows up under the issue everywhere the rest of the
/// fallback queries already join through that table.
async fn insert_workspace_link(
    pool: &SqlitePool,
    workspace_id: Uuid,
    project_id: Uuid,
    issue_id: Uuid,
) -> Result<(), ApiError> {
    db::models::workspace_usage::require_interactive(pool, workspace_id).await?;
    crate::routes::workspaces::links::upsert_local_workspace_link(
        pool,
        workspace_id,
        project_id,
        issue_id,
    )
    .await?;
    Ok(())
}

/// Verify the issue exists and belongs to the project.
async fn ensure_issue_in_project(
    pool: &SqlitePool,
    issue_id: Uuid,
    project_id: Uuid,
) -> Result<(), ApiError> {
    let row = sqlx::query("SELECT 1 FROM local_issues WHERE id = ? AND project_id = ?")
        .bind(issue_id)
        .bind(project_id)
        .fetch_optional(pool)
        .await?;
    if row.is_none() {
        return Err(ApiError::BadRequest(format!(
            "issue {issue_id} does not belong to project {project_id}"
        )));
    }
    Ok(())
}

fn arena_workspace_purpose_from_name(name: Option<&str>) -> ArenaWorkspacePurpose {
    if name
        .map(str::trim)
        .is_some_and(|name| name.starts_with(ARENA_SYNTHESIS_WORKSPACE_PREFIX))
    {
        ArenaWorkspacePurpose::Synthesis
    } else {
        ArenaWorkspacePurpose::Attempt
    }
}

fn is_synthesis_workspace(workspace: &DbWorkspace) -> bool {
    arena_workspace_purpose_from_name(workspace.name.as_deref()) == ArenaWorkspacePurpose::Synthesis
}

fn find_attempt_workspace_in_group(
    workspaces: &[DbWorkspace],
    group_id: Uuid,
    workspace_id: Uuid,
) -> Result<&DbWorkspace, ArenaGroupError> {
    workspaces
        .iter()
        .find(|workspace| workspace.id == workspace_id && !is_synthesis_workspace(workspace))
        .ok_or(ArenaGroupError::WorkspaceNotInGroup {
            group_id,
            workspace_id,
        })
}

fn build_synthesis_prompt(
    instruction: &str,
    original_prompt: &str,
    attempt_sections: &[String],
    activity_sections: &[String],
    options: &ArenaSynthesizeOptions,
) -> String {
    let mut sections = vec![
        "You are the independent synthesis agent for an AI Arena.\n\
         Write a neutral decision memo. Compare the attempts, preserve disagreement, tradeoffs, and open risks.\n\
         Do not inherit or assume any single attempt's position. Do not create commits, push branches, or open PRs."
            .to_string(),
        format!("User synthesis instruction:\n{}", instruction.trim()),
    ];

    if options.include_original_prompt {
        sections.push(format!(
            "Original Arena prompt:\n{}",
            original_prompt.trim()
        ));
    }

    if options.include_attempt_summaries {
        sections.push(format!(
            "Attempt summaries:\n\n{}",
            if attempt_sections.is_empty() {
                "No attempt summaries available yet.".to_string()
            } else {
                attempt_sections.join("\n\n")
            }
        ));
    }

    if options.include_activity {
        sections.push(format!(
            "Arena activity history:\n\n{}",
            if activity_sections.is_empty() {
                "No prior page-level activity recorded.".to_string()
            } else {
                activity_sections.join("\n\n")
            }
        ));
    }

    sections.join("\n\n---\n\n")
}

async fn latest_agent_run_state_for_workspace(
    pool: &SqlitePool,
    workspace_id: Uuid,
) -> Result<Option<RunState>, ApiError> {
    Ok(sqlx::query_scalar::<_, SqlxJson<RunState>>(
        r#"SELECT state.state_json
             FROM agent_runs run
             JOIN agent_run_state state ON state.agent_run_id = run.id
            WHERE run.workspace_id = ?
            ORDER BY run.created_at DESC, run.id DESC
            LIMIT 1"#,
    )
    .bind(workspace_id)
    .fetch_optional(pool)
    .await?
    .map(|state| state.0))
}

async fn workspace_to_summary(
    pool: &SqlitePool,
    ws: &DbWorkspace,
    executor_config: Option<&ExecutorConfig>,
) -> Result<ArenaWorkspaceSummary, ApiError> {
    let latest_agent_run = latest_agent_run_state_for_workspace(pool, ws.id).await?;

    Ok(ArenaWorkspaceSummary {
        workspace_id: ws.id,
        session_id: latest_agent_run.as_ref().map(|state| state.session_id),
        name: ws.name.clone(),
        branch: ws.branch.clone(),
        purpose: arena_workspace_purpose_from_name(ws.name.as_deref()),
        arena_status: ws.arena_status,
        executor: executor_config.map(|c| c.executor.to_string()),
        variant: executor_config.and_then(|c| c.variant.clone()),
        latest_agent_run_status: latest_agent_run.map(|state| state.status),
        has_uncommitted_changes: None,
    })
}

async fn start_arena_workspace(
    deployment: &DeploymentImpl,
    workspace: &DbWorkspace,
    executor_config: ExecutorConfig,
    prompt: String,
) -> Result<(), ApiError> {
    let pool = &deployment.db().pool;
    db::models::workspace_usage::require_interactive(pool, workspace.id).await?;
    deployment.container().create(workspace).await?;

    let workspace = DbWorkspace::find_by_id(pool, workspace.id)
        .await?
        .ok_or_else(|| ApiError::BadRequest("Arena workspace not found".to_string()))?;
    let session = Session::create(
        pool,
        &CreateSession {
            executor: Some(executor_config.executor.to_string()),
            name: None,
        },
        Uuid::new_v4(),
        workspace.id,
    )
    .await?;
    let repos = WorkspaceRepo::find_repos_for_workspace(pool, workspace.id).await?;
    let repos_with_setup = repos
        .iter()
        .filter(|repo| repo.setup_script.is_some())
        .collect::<Vec<_>>();

    if repos_with_setup.is_empty() {
        sessions::start_coding_agent_execution_for_session(
            deployment,
            session,
            prompt,
            None,
            executor_config,
            None,
            None,
        )
        .await?;
    } else if repos_with_setup
        .iter()
        .all(|repo| repo.parallel_setup_script)
    {
        for repo in repos_with_setup {
            if let Some(setup_action) = deployment
                .container()
                .setup_actions_for_repos(std::slice::from_ref(repo))
                && let Err(error) = deployment
                    .container()
                    .start_execution(
                        &workspace,
                        &session,
                        &setup_action,
                        &ExecutionProcessRunReason::SetupScript,
                    )
                    .await
            {
                tracing::warn!(
                    workspace_id = %workspace.id,
                    repo_id = %repo.id,
                    "failed to start parallel Arena setup script: {error:#}"
                );
            }
        }
        sessions::start_coding_agent_execution_for_session(
            deployment,
            session,
            prompt,
            None,
            executor_config,
            None,
            None,
        )
        .await?;
    } else if let Some(setup_action) = deployment.container().setup_actions_for_repos(&repos) {
        let reserved = sessions::reserve_coding_agent_execution_for_session(
            deployment,
            session,
            prompt,
            None,
            executor_config,
            None,
            None,
        )
        .await?;
        sessions::setup_gate::start_reserved_after_setup(
            deployment,
            reserved.agent_run_id,
            &setup_action,
        )
        .await?;
    } else {
        return Err(ApiError::BadRequest(
            "Arena workspace setup configuration was inconsistent".to_string(),
        ));
    }

    Ok(())
}

/// Spawn one workspace inside a group: create the DB row, attach
/// repos, link to the issue, mark `arena_group_id`, then start the
/// initial coding agent execution. The whole thing is sequential per
/// call so we can surface a precise error per-attempt; the caller
/// loops over N attempts.
async fn spawn_arena_attempt(
    deployment: &DeploymentImpl,
    group: &ArenaGroup,
    issue_id: Uuid,
    project_id: Uuid,
    repos: &[WorkspaceRepoInput],
    attempt: ArenaAttemptInput,
    attempt_index: usize,
) -> Result<(DbWorkspace, ExecutorConfig), ApiError> {
    let pool = &deployment.db().pool;

    let attempt_prompt = attempt
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| group.prompt.clone());
    if attempt_prompt.trim().is_empty() {
        return Err(ApiError::BadRequest(
            "Arena prompt must not be empty.".to_string(),
        ));
    }

    let display_name = attempt.name.clone().unwrap_or_else(|| {
        format!(
            "{}-arena-{}",
            attempt.executor_config.executor.to_string().to_lowercase(),
            attempt_index + 1
        )
    });

    let _issue_creation_guard = issue_archive::lock_issue(issue_id).await;
    issue_archive::require_unarchived(pool, project_id, issue_id).await?;
    let workspace = create_workspace_record(deployment, Some(display_name)).await?;

    let mut managed_workspace = deployment
        .workspace_manager()
        .load_managed_workspace(workspace.clone())
        .await?;
    for repo in repos {
        managed_workspace
            .add_repository(repo, deployment.git())
            .await
            .map_err(ApiError::from)?;
    }

    let workspace = managed_workspace.workspace.clone();

    DbWorkspace::set_arena_group_id(pool, workspace.id, Some(group.id)).await?;
    DbWorkspace::set_arena_status(pool, workspace.id, ArenaStatus::Active).await?;
    insert_workspace_link(pool, workspace.id, project_id, issue_id).await?;

    start_arena_workspace(
        deployment,
        &workspace,
        attempt.executor_config.clone(),
        attempt_prompt,
    )
    .await?;

    let updated = DbWorkspace::find_by_id(pool, workspace.id)
        .await?
        .unwrap_or(workspace);

    Ok((updated, attempt.executor_config))
}

async fn workspaces_for_group(
    pool: &SqlitePool,
    group_id: Uuid,
) -> Result<Vec<ArenaWorkspaceSummary>, ApiError> {
    let workspaces = DbWorkspace::find_by_arena_group_id(pool, group_id).await?;
    let mut summaries = Vec::with_capacity(workspaces.len());
    for ws in workspaces.iter() {
        summaries.push(workspace_to_summary(pool, ws, None).await?);
    }
    Ok(summaries)
}

async fn arena_events_for_group(
    pool: &SqlitePool,
    group_id: Uuid,
) -> Result<Vec<ArenaEvent>, ApiError> {
    Ok(sqlx::query_as::<_, ArenaEvent>(
        r#"SELECT id,
                  arena_group_id,
                  kind,
                  prompt,
                  source_workspace_id,
                  target_workspace_id,
                  synthesis_workspace_id,
                  created_at
             FROM arena_events
            WHERE arena_group_id = ?
            ORDER BY created_at ASC"#,
    )
    .bind(group_id)
    .fetch_all(pool)
    .await?)
}

struct RecordArenaEvent<'a> {
    group_id: Uuid,
    kind: ArenaEventKind,
    prompt: &'a str,
    source_workspace_id: Option<Uuid>,
    target_workspace_id: Option<Uuid>,
    synthesis_workspace_id: Option<Uuid>,
}

async fn record_arena_event(
    pool: &SqlitePool,
    event: RecordArenaEvent<'_>,
) -> Result<(), ApiError> {
    sqlx::query(
        r#"INSERT INTO arena_events
               (id, arena_group_id, kind, prompt, source_workspace_id, target_workspace_id, synthesis_workspace_id)
           VALUES (?, ?, ?, ?, ?, ?, ?)"#,
    )
    .bind(Uuid::new_v4())
    .bind(event.group_id)
    .bind(event.kind)
    .bind(event.prompt)
    .bind(event.source_workspace_id)
    .bind(event.target_workspace_id)
    .bind(event.synthesis_workspace_id)
    .execute(pool)
    .await?;
    Ok(())
}

async fn arena_group_response(
    pool: &SqlitePool,
    group: ArenaGroup,
) -> Result<ArenaGroupResponse, ApiError> {
    let workspaces = workspaces_for_group(pool, group.id).await?;
    let events = arena_events_for_group(pool, group.id).await?;
    Ok(ArenaGroupResponse {
        group,
        workspaces,
        events,
    })
}

async fn create_arena_group(
    State(deployment): State<DeploymentImpl>,
    Path(issue_id): Path<Uuid>,
    Json(payload): Json<CreateArenaRequest>,
) -> Result<ResponseJson<MutationResponse<ArenaGroupResponse>>, ApiError> {
    super::workflows::require_preset_entry()?;
    let CreateArenaRequest {
        project_id,
        base_branch,
        prompt,
        mode,
        repos,
        attempts,
    } = payload;

    if attempts.len() < ARENA_MIN_ATTEMPTS {
        return Err(ApiError::BadRequest(format!(
            "Arena requires at least {ARENA_MIN_ATTEMPTS} attempts, got {}",
            attempts.len()
        )));
    }

    let pool = &deployment.db().pool;
    let project_max = arena_max_for_project(pool, project_id).await?;
    if attempts.len() > project_max {
        return Err(ApiError::BadRequest(format!(
            "Project allows at most {project_max} arena attempts, got {}",
            attempts.len()
        )));
    }
    if repos.is_empty() {
        return Err(ApiError::BadRequest(
            "At least one repository is required.".to_string(),
        ));
    }
    if prompt.trim().is_empty() {
        return Err(ApiError::BadRequest(
            "Arena prompt must not be empty.".to_string(),
        ));
    }

    ensure_issue_in_project(pool, issue_id, project_id).await?;

    if ArenaGroup::find_active_by_issue_id(pool, issue_id)
        .await?
        .is_some()
    {
        return Err(ApiError::BadRequest(format!(
            "issue {issue_id} already has an active arena group; close, adopt, promote, or dissolve it first"
        )));
    }

    let group = ArenaGroup::create(
        pool,
        &CreateArenaGroup {
            issue_id,
            project_id,
            prompt: prompt.clone(),
            base_branch: base_branch.clone(),
            mode,
        },
    )
    .await?;

    let mut summaries = Vec::with_capacity(attempts.len());
    for (idx, attempt) in attempts.into_iter().enumerate() {
        match spawn_arena_attempt(
            &deployment,
            &group,
            issue_id,
            project_id,
            &repos,
            attempt,
            idx,
        )
        .await
        {
            Ok((workspace, executor_config)) => {
                summaries
                    .push(workspace_to_summary(pool, &workspace, Some(&executor_config)).await?);
            }
            Err(err) => {
                tracing::error!(
                    arena_group_id = %group.id,
                    attempt_index = idx,
                    "failed to spawn arena attempt: {err:#}"
                );
                if let Err(cleanup_err) = cleanup_failed_arena_group(pool, group.id).await {
                    tracing::warn!(
                        arena_group_id = %group.id,
                        "failed to clean up partially-created arena group: {cleanup_err:#}"
                    );
                }
                return Err(err);
            }
        }
    }

    deployment
        .track_if_analytics_allowed(
            "arena_group_created",
            json!({
                "arena_group_id": group.id.to_string(),
                "issue_id":       issue_id.to_string(),
                "attempt_count":  summaries.len(),
            }),
        )
        .await;

    Ok(ResponseJson(MutationResponse {
        data: ArenaGroupResponse {
            group,
            workspaces: summaries,
            events: Vec::new(),
        },
        txid: txid(),
    }))
}

async fn cleanup_failed_arena_group(pool: &SqlitePool, group_id: Uuid) -> Result<usize, ApiError> {
    let siblings = DbWorkspace::find_by_arena_group_id(pool, group_id).await?;
    let mut archived = 0usize;

    for ws in siblings.iter() {
        DbWorkspace::set_arena_status(pool, ws.id, ArenaStatus::Archived).await?;

        archived += 1;
    }

    ArenaGroup::delete(pool, group_id).await?;
    Ok(archived)
}

async fn get_active_arena_for_issue(
    State(deployment): State<DeploymentImpl>,
    Path(issue_id): Path<Uuid>,
) -> Result<ResponseJson<Option<ArenaGroupResponse>>, ApiError> {
    let pool = &deployment.db().pool;
    let Some(group) = ArenaGroup::find_active_by_issue_id(pool, issue_id).await? else {
        return Ok(ResponseJson(None));
    };
    Ok(ResponseJson(Some(arena_group_response(pool, group).await?)))
}

async fn get_arena_group(
    State(deployment): State<DeploymentImpl>,
    Path(group_id): Path<Uuid>,
) -> Result<ResponseJson<ArenaGroupResponse>, ApiError> {
    let pool = &deployment.db().pool;
    let group = ArenaGroup::find_by_id(pool, group_id)
        .await?
        .ok_or_else(|| ApiError::from(ArenaGroupError::NotFound))?;
    Ok(ResponseJson(arena_group_response(pool, group).await?))
}

async fn close_arena_group(
    State(deployment): State<DeploymentImpl>,
    Path(group_id): Path<Uuid>,
) -> Result<ResponseJson<MutationResponse<CloseArenaResponse>>, ApiError> {
    let pool = &deployment.db().pool;
    let group = ArenaGroup::find_by_id(pool, group_id)
        .await?
        .ok_or_else(|| ApiError::from(ArenaGroupError::NotFound))?;

    if group.lifecycle_status == ArenaLifecycleStatus::Open {
        ArenaGroup::set_lifecycle_status(pool, group.id, ArenaLifecycleStatus::Closed).await?;
    }

    Ok(ResponseJson(MutationResponse {
        data: CloseArenaResponse {
            group_id,
            lifecycle_status: ArenaLifecycleStatus::Closed,
        },
        txid: txid(),
    }))
}

async fn start_arena_implementation(
    State(deployment): State<DeploymentImpl>,
    Path(group_id): Path<Uuid>,
    Json(payload): Json<StartArenaImplementationRequest>,
) -> Result<ResponseJson<MutationResponse<ArenaGroupResponse>>, ApiError> {
    let pool = &deployment.db().pool;
    let group = ArenaGroup::find_by_id(pool, group_id)
        .await?
        .ok_or_else(|| ApiError::from(ArenaGroupError::NotFound))?;

    let siblings = DbWorkspace::find_by_arena_group_id(pool, group.id).await?;
    let workspace = find_attempt_workspace_in_group(&siblings, group.id, payload.workspace_id)
        .map_err(ApiError::from)?;

    ArenaGroup::set_implementation_workspace(pool, group.id, payload.workspace_id).await?;
    record_arena_event(
        pool,
        RecordArenaEvent {
            group_id: group.id,
            kind: ArenaEventKind::StartImplementation,
            prompt: payload.follow_up_prompt.as_deref().unwrap_or(""),
            source_workspace_id: None,
            target_workspace_id: Some(payload.workspace_id),
            synthesis_workspace_id: None,
        },
    )
    .await?;

    if let Some(prompt) = payload
        .follow_up_prompt
        .as_deref()
        .map(str::trim)
        .filter(|prompt| !prompt.is_empty())
    {
        let _ = start_arena_follow_up(
            &deployment,
            workspace,
            prompt.to_string(),
            payload.executor_config.clone(),
        )
        .await?;
    }

    let group = ArenaGroup::find_by_id(pool, group.id)
        .await?
        .ok_or_else(|| ApiError::from(ArenaGroupError::NotFound))?;

    Ok(ResponseJson(MutationResponse {
        data: arena_group_response(pool, group).await?,
        txid: txid(),
    }))
}

async fn latest_workspace_summary_text(
    pool: &SqlitePool,
    workspace_id: Uuid,
) -> Result<Option<String>, ApiError> {
    Ok(latest_agent_run_state_for_workspace(pool, workspace_id)
        .await?
        .and_then(|state| state.terminal_output)
        .filter(|message| message.role == AgentRuntimeMessageRole::Assistant)
        .map(|message| message.content))
}

fn build_challenge_prompt(user_prompt: &str, source_label: &str, source_summary: &str) -> String {
    format!(
        "The user wants you to critique or respond to another Arena attempt.\n\
         Other attempt: {source_label}\n\n\
         Other attempt summary:\n{source_summary}\n\n\
         User instruction:\n{user_prompt}"
    )
}

fn workspace_label(workspace: &DbWorkspace, index: usize) -> String {
    workspace
        .name
        .clone()
        .unwrap_or_else(|| format!("Attempt {}", index + 1))
}

async fn workspace_repo_inputs(
    pool: &SqlitePool,
    workspace_id: Uuid,
) -> Result<Vec<WorkspaceRepoInput>, ApiError> {
    let repo_rows: Vec<(Uuid, String)> = sqlx::query_as::<_, (Uuid, String)>(
        r#"SELECT repo_id, target_branch
             FROM workspace_repos
            WHERE workspace_id = ?
            ORDER BY created_at ASC"#,
    )
    .bind(workspace_id)
    .fetch_all(pool)
    .await?;

    Ok(repo_rows
        .into_iter()
        .map(|(repo_id, target_branch)| WorkspaceRepoInput {
            repo_id,
            target_branch,
        })
        .collect())
}

fn event_activity_section(event: &ArenaEvent, workspaces: &[DbWorkspace]) -> String {
    let label_for = |workspace_id: Option<Uuid>| {
        workspace_id
            .and_then(|id| {
                workspaces
                    .iter()
                    .position(|workspace| workspace.id == id)
                    .map(|index| workspace_label(&workspaces[index], index))
            })
            .unwrap_or_else(|| "Arena".to_string())
    };

    let title = match event.kind {
        ArenaEventKind::AskAll => "Ask all".to_string(),
        ArenaEventKind::Workspace => format!("Message to {}", label_for(event.target_workspace_id)),
        ArenaEventKind::Challenge => format!(
            "{} challenged {}",
            label_for(event.target_workspace_id),
            label_for(event.source_workspace_id)
        ),
        ArenaEventKind::Synthesize => "Synthesize".to_string(),
        ArenaEventKind::StartImplementation => {
            format!(
                "Start implementation from {}",
                label_for(event.target_workspace_id)
            )
        }
    };

    format!("{title}:\n{}", event.prompt)
}

async fn spawn_arena_synthesis_workspace(
    deployment: &DeploymentImpl,
    group: &ArenaGroup,
    source_workspace: &DbWorkspace,
    existing_synthesis_count: usize,
    prompt: String,
    executor_config: ExecutorConfig,
) -> Result<DbWorkspace, ApiError> {
    let pool = &deployment.db().pool;
    let repos = workspace_repo_inputs(pool, source_workspace.id).await?;
    if repos.is_empty() {
        return Err(ApiError::BadRequest(format!(
            "workspace {} has no repos to mirror for synthesis",
            source_workspace.id
        )));
    }

    let display_name = format!(
        "{} {}",
        ARENA_SYNTHESIS_WORKSPACE_PREFIX,
        existing_synthesis_count + 1
    );
    let _issue_creation_guard = issue_archive::lock_issue(group.issue_id).await;
    issue_archive::require_unarchived(pool, group.project_id, group.issue_id).await?;
    let workspace = create_workspace_record(deployment, Some(display_name)).await?;

    let mut managed_workspace = deployment
        .workspace_manager()
        .load_managed_workspace(workspace.clone())
        .await?;
    for repo in &repos {
        managed_workspace
            .add_repository(repo, deployment.git())
            .await
            .map_err(ApiError::from)?;
    }

    let workspace = managed_workspace.workspace.clone();
    DbWorkspace::set_arena_group_id(pool, workspace.id, Some(group.id)).await?;
    DbWorkspace::set_arena_status(pool, workspace.id, ArenaStatus::Active).await?;
    insert_workspace_link(pool, workspace.id, group.project_id, group.issue_id).await?;

    start_arena_workspace(deployment, &workspace, executor_config, prompt).await?;

    let updated = DbWorkspace::find_by_id(pool, workspace.id)
        .await?
        .unwrap_or(workspace);

    Ok(updated)
}

fn executor_config_for_arena_message(
    default_config: &ExecutorConfig,
    overrides: &[ArenaWorkspaceExecutorConfig],
    workspace_id: Uuid,
) -> ExecutorConfig {
    overrides
        .iter()
        .find(|override_config| override_config.workspace_id == workspace_id)
        .map(|override_config| override_config.executor_config.clone())
        .unwrap_or_else(|| default_config.clone())
}

async fn start_arena_follow_up(
    deployment: &DeploymentImpl,
    workspace: &DbWorkspace,
    prompt: String,
    executor_config: Option<ExecutorConfig>,
) -> Result<Uuid, ApiError> {
    let pool = &deployment.db().pool;
    let latest_agent_run = latest_agent_run_state_for_workspace(pool, workspace.id)
        .await?
        .ok_or_else(|| ApiError::BadRequest("Arena workspace has no AgentRun".to_string()))?;
    let session = Session::find_by_id(pool, latest_agent_run.session_id)
        .await?
        .ok_or_else(|| ApiError::BadRequest("Arena AgentRun session not found".to_string()))?;

    let executor_config = executor_config.ok_or_else(|| {
        ApiError::BadRequest("Arena follow-up requires an executor_config".to_string())
    })?;
    let snapshot = sessions::start_coding_agent_execution_for_session(
        deployment,
        session,
        prompt,
        None,
        executor_config,
        None,
        None,
    )
    .await?;

    Ok(snapshot.agent_run_id)
}

async fn send_arena_message(
    State(deployment): State<DeploymentImpl>,
    Path(group_id): Path<Uuid>,
    Json(payload): Json<ArenaMessageRequest>,
) -> Result<ResponseJson<MutationResponse<ArenaGroupResponse>>, ApiError> {
    let ArenaMessageRequest {
        target,
        prompt,
        executor_config,
        executor_configs,
    } = payload;
    let pool = &deployment.db().pool;
    let group = ArenaGroup::find_by_id(pool, group_id)
        .await?
        .ok_or_else(|| ApiError::from(ArenaGroupError::NotFound))?;
    let siblings = DbWorkspace::find_by_arena_group_id(pool, group.id).await?;
    let attempt_siblings: Vec<&DbWorkspace> = siblings
        .iter()
        .filter(|workspace| !is_synthesis_workspace(workspace))
        .collect();

    match target {
        ArenaMessageTarget::All => {
            if attempt_siblings.is_empty() {
                return Err(ApiError::BadRequest(
                    "Arena group has no attempts to message".to_string(),
                ));
            }
            for workspace in attempt_siblings.iter().copied() {
                let workspace_executor_config = executor_config_for_arena_message(
                    &executor_config,
                    &executor_configs,
                    workspace.id,
                );
                start_arena_follow_up(
                    &deployment,
                    workspace,
                    prompt.clone(),
                    Some(workspace_executor_config),
                )
                .await?;
            }
            record_arena_event(
                pool,
                RecordArenaEvent {
                    group_id: group.id,
                    kind: ArenaEventKind::AskAll,
                    prompt: &prompt,
                    source_workspace_id: None,
                    target_workspace_id: None,
                    synthesis_workspace_id: None,
                },
            )
            .await?;
        }
        ArenaMessageTarget::Workspace { workspace_id } => {
            let workspace = attempt_siblings
                .iter()
                .copied()
                .find(|ws| ws.id == workspace_id)
                .ok_or_else(|| ArenaGroupError::WorkspaceNotInGroup {
                    group_id: group.id,
                    workspace_id,
                })?;
            start_arena_follow_up(
                &deployment,
                workspace,
                prompt.clone(),
                Some(executor_config.clone()),
            )
            .await?;
            record_arena_event(
                pool,
                RecordArenaEvent {
                    group_id: group.id,
                    kind: ArenaEventKind::Workspace,
                    prompt: &prompt,
                    source_workspace_id: None,
                    target_workspace_id: Some(workspace_id),
                    synthesis_workspace_id: None,
                },
            )
            .await?;
        }
        ArenaMessageTarget::Challenge {
            responder_workspace_id,
            source_workspace_id,
        } => {
            let responder = attempt_siblings
                .iter()
                .copied()
                .find(|ws| ws.id == responder_workspace_id)
                .ok_or_else(|| ArenaGroupError::WorkspaceNotInGroup {
                    group_id: group.id,
                    workspace_id: responder_workspace_id,
                })?;
            if !attempt_siblings
                .iter()
                .any(|ws| ws.id == source_workspace_id)
            {
                return Err(ApiError::from(ArenaGroupError::WorkspaceNotInGroup {
                    group_id: group.id,
                    workspace_id: source_workspace_id,
                }));
            }
            let source_summary = latest_workspace_summary_text(pool, source_workspace_id)
                .await?
                .unwrap_or_else(|| "No summary available yet.".to_string());
            let challenge_prompt =
                build_challenge_prompt(&prompt, &source_workspace_id.to_string(), &source_summary);
            start_arena_follow_up(
                &deployment,
                responder,
                challenge_prompt,
                Some(executor_config.clone()),
            )
            .await?;
            record_arena_event(
                pool,
                RecordArenaEvent {
                    group_id: group.id,
                    kind: ArenaEventKind::Challenge,
                    prompt: &prompt,
                    source_workspace_id: Some(source_workspace_id),
                    target_workspace_id: Some(responder_workspace_id),
                    synthesis_workspace_id: None,
                },
            )
            .await?;
        }
        ArenaMessageTarget::Synthesize { options } => {
            let Some(source_workspace) = attempt_siblings.first().copied() else {
                return Err(ApiError::BadRequest(
                    "Arena group has no workspaces to synthesize".to_string(),
                ));
            };
            let mut summaries = Vec::new();
            for (index, sibling) in attempt_siblings.iter().copied().enumerate() {
                let summary = latest_workspace_summary_text(pool, sibling.id)
                    .await?
                    .unwrap_or_else(|| "No summary available yet.".to_string());
                summaries.push(format!(
                    "{} ({})\n{}",
                    workspace_label(sibling, index),
                    sibling.id,
                    summary
                ));
            }

            let events = arena_events_for_group(pool, group.id).await?;
            let activity_sections: Vec<String> = events
                .iter()
                .map(|event| event_activity_section(event, &siblings))
                .collect();
            let synthesis_prompt = build_synthesis_prompt(
                &prompt,
                &group.prompt,
                &summaries,
                &activity_sections,
                &options,
            );
            let synthesis_count = siblings
                .iter()
                .filter(|ws| is_synthesis_workspace(ws))
                .count();
            let synthesis_workspace = spawn_arena_synthesis_workspace(
                &deployment,
                &group,
                source_workspace,
                synthesis_count,
                synthesis_prompt,
                executor_config.clone(),
            )
            .await?;
            record_arena_event(
                pool,
                RecordArenaEvent {
                    group_id: group.id,
                    kind: ArenaEventKind::Synthesize,
                    prompt: &prompt,
                    source_workspace_id: None,
                    target_workspace_id: None,
                    synthesis_workspace_id: Some(synthesis_workspace.id),
                },
            )
            .await?;
        }
    }

    let group = ArenaGroup::find_by_id(pool, group.id)
        .await?
        .ok_or_else(|| ApiError::from(ArenaGroupError::NotFound))?;

    Ok(ResponseJson(MutationResponse {
        data: arena_group_response(pool, group).await?,
        txid: txid(),
    }))
}

async fn promote_arena_workspace(
    State(deployment): State<DeploymentImpl>,
    Path(group_id): Path<Uuid>,
    Json(payload): Json<PromoteArenaRequest>,
) -> Result<ResponseJson<MutationResponse<ArenaGroupResponse>>, ApiError> {
    let pool = &deployment.db().pool;

    let group = ArenaGroup::find_by_id(pool, group_id)
        .await?
        .ok_or_else(|| ApiError::from(ArenaGroupError::NotFound))?;

    if group.mode == ArenaMode::Design
        && group.lifecycle_status != ArenaLifecycleStatus::ImplementationStarted
    {
        return Err(ApiError::BadRequest(
            "Design Arena attempts must be started as implementation before promote.".to_string(),
        ));
    }

    let siblings = DbWorkspace::find_by_arena_group_id(pool, group.id).await?;
    find_attempt_workspace_in_group(&siblings, group.id, payload.workspace_id)
        .map_err(ApiError::from)?;

    // 1. Mark the chosen workspace as promoted.
    DbWorkspace::set_arena_status(pool, payload.workspace_id, ArenaStatus::Promoted).await?;
    ArenaGroup::set_promoted(pool, group.id, payload.workspace_id).await?;

    // 2. Record the Arena outcome; retain sibling Workspaces and worktrees.
    for ws in siblings.iter() {
        if ws.id == payload.workspace_id {
            continue;
        }
        DbWorkspace::set_arena_status(pool, ws.id, ArenaStatus::Archived).await?;
    }

    let group = ArenaGroup::find_by_id(pool, group.id)
        .await?
        .ok_or_else(|| ApiError::from(ArenaGroupError::NotFound))?;

    deployment
        .track_if_analytics_allowed(
            "arena_workspace_promoted",
            json!({
                "arena_group_id":       group.id.to_string(),
                "promoted_workspace_id": payload.workspace_id.to_string(),
                "sibling_count":        siblings.len().saturating_sub(1),
            }),
        )
        .await;

    Ok(ResponseJson(MutationResponse {
        data: arena_group_response(pool, group).await?,
        txid: txid(),
    }))
}

async fn retry_arena_workspace(
    State(deployment): State<DeploymentImpl>,
    Path((group_id, workspace_id)): Path<(Uuid, Uuid)>,
    Json(payload): Json<RetryArenaRequest>,
) -> Result<ResponseJson<MutationResponse<ArenaGroupResponse>>, ApiError> {
    let pool = &deployment.db().pool;

    let group = ArenaGroup::find_by_id(pool, group_id)
        .await?
        .ok_or_else(|| ApiError::from(ArenaGroupError::NotFound))?;
    if group.promoted_workspace_id.is_some() {
        return Err(ApiError::from(ArenaGroupError::AlreadyPromoted {
            group_id: group.id,
        }));
    }

    // Verify workspace belongs to group + figure out repos to reuse.
    let siblings = DbWorkspace::find_by_arena_group_id(pool, group.id).await?;
    let target = find_attempt_workspace_in_group(&siblings, group.id, workspace_id)
        .map_err(ApiError::from)?;

    // Pull repo set from the failing workspace so the retry mirrors it.
    // Runtime-checked query to avoid requiring a fresh .sqlx cache for
    // a fork-only path; matches the style of sibling queries in this file.
    let repo_rows: Vec<(Uuid, String)> = sqlx::query_as::<_, (Uuid, String)>(
        r#"SELECT repo_id, target_branch
             FROM workspace_repos
            WHERE workspace_id = ?
            ORDER BY created_at ASC"#,
    )
    .bind(target.id)
    .fetch_all(pool)
    .await?;
    let repos: Vec<WorkspaceRepoInput> = repo_rows
        .into_iter()
        .map(|(repo_id, target_branch)| WorkspaceRepoInput {
            repo_id,
            target_branch,
        })
        .collect();

    if repos.is_empty() {
        return Err(ApiError::BadRequest(format!(
            "workspace {workspace_id} has no repos to mirror; cannot retry"
        )));
    }

    // Mark the failing attempt as archived (arena-internally) but
    // **don't** flip the user-archived flag — the user might want to
    // keep its logs around.
    DbWorkspace::set_arena_status(pool, workspace_id, ArenaStatus::Archived).await?;

    let attempts_so_far = siblings
        .iter()
        .filter(|workspace| !is_synthesis_workspace(workspace))
        .count();
    let attempt = ArenaAttemptInput {
        executor_config: payload.executor_config,
        name: payload.name,
        prompt: payload.prompt,
    };
    spawn_arena_attempt(
        &deployment,
        &group,
        group.issue_id,
        group.project_id,
        &repos,
        attempt,
        attempts_so_far,
    )
    .await?;

    let group = ArenaGroup::find_by_id(pool, group.id)
        .await?
        .ok_or_else(|| ApiError::from(ArenaGroupError::NotFound))?;

    Ok(ResponseJson(MutationResponse {
        data: arena_group_response(pool, group).await?,
        txid: txid(),
    }))
}

async fn dissolve_arena_group(
    State(deployment): State<DeploymentImpl>,
    Path(group_id): Path<Uuid>,
) -> Result<ResponseJson<MutationResponse<DissolveArenaResponse>>, ApiError> {
    let pool = &deployment.db().pool;

    let group = ArenaGroup::find_by_id(pool, group_id)
        .await?
        .ok_or_else(|| ApiError::from(ArenaGroupError::NotFound))?;
    if group.promoted_workspace_id.is_some() {
        return Err(ApiError::BadRequest(
            "Cannot dissolve a promoted arena group; the merged attempt is now your work."
                .to_string(),
        ));
    }

    let siblings = DbWorkspace::find_by_arena_group_id(pool, group.id).await?;
    let mut archived = 0usize;
    for ws in siblings.iter() {
        DbWorkspace::set_arena_status(pool, ws.id, ArenaStatus::Archived).await?;

        archived += 1;
    }

    ArenaGroup::delete(pool, group.id).await?;

    Ok(ResponseJson(MutationResponse {
        data: DissolveArenaResponse {
            group_id: group.id,
            workspaces_archived: archived,
        },
        txid: txid(),
    }))
}

async fn fallback_arena_groups(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<ProjectQuery>,
) -> Result<ResponseJson<Value>, ApiError> {
    let Some(project_id) = query.project_id else {
        return Ok(empty_rows("arena_groups"));
    };

    let groups = ArenaGroup::find_all_by_project_id(&deployment.db().pool, project_id).await?;
    Ok(ResponseJson(json!({ "arena_groups": groups })))
}

async fn list_issue_workspaces(
    State(deployment): State<DeploymentImpl>,
    Path(issue_id): Path<Uuid>,
) -> Result<ResponseJson<Vec<DbWorkspace>>, ApiError> {
    // List every workspace linked to the local kanban issue, regardless
    // of arena membership.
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
    use chrono::Utc;
    use executors::runtime::{AgentRunStatus, ProjectionStatus, RunState};
    use serde_json::Value;
    use sqlx::{SqlitePool, sqlite::SqlitePoolOptions, types::Json};
    use uuid::Uuid;

    use super::{
        BoardIssueScope, get_local_issue, list_project_issue_summaries, list_project_issues,
    };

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
        let body = super::update_local_issue_checked(
            &pool,
            second.id,
            update(serde_json::json!({"description":"saved"})),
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
            update(serde_json::json!({"description":"saved", "status_id":statuses[1].id})),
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
            update(serde_json::json!({"description":"saved during explicit sort"})),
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
        let org = Uuid::new_v4();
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
        let identity: (String, Uuid, Option<String>) = sqlx::query_as(
            "SELECT name,organization_id,deleted_at FROM design_note_projects WHERE id=?",
        )
        .bind(p)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(identity.0, "name at deletion");
        assert_eq!(identity.1, org);
        assert!(identity.2.is_some());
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
                organization_id BLOB NOT NULL,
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
                created_at TEXT NOT NULL DEFAULT (datetime('now', 'subsec'))
            )
            "#,
            r#"
            CREATE TABLE local_issues (
                id BLOB PRIMARY KEY,
                project_id BLOB NOT NULL,
                issue_number INTEGER NOT NULL,
                simple_id TEXT NOT NULL,
                status_id BLOB NOT NULL,
                agent_status_owner BLOB,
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

    async fn setup_agent_run_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("connect in-memory sqlite");

        for statement in [
            r#"
            CREATE TABLE agent_runs (
                id BLOB PRIMARY KEY,
                session_id BLOB NOT NULL,
                workspace_id BLOB NOT NULL,
                created_at TEXT NOT NULL
            )
            "#,
            r#"
            CREATE TABLE agent_run_state (
                agent_run_id BLOB PRIMARY KEY,
                state_json TEXT NOT NULL
            )
            "#,
        ] {
            sqlx::query(statement)
                .execute(&pool)
                .await
                .expect("create AgentRun test schema");
        }

        pool
    }

    fn run_state(session_id: Uuid, agent_run_id: Uuid, status: AgentRunStatus) -> RunState {
        RunState {
            state_schema_version: 1,
            reducer_version: 1,
            session_id,
            agent_run_id,
            turn_id: Uuid::new_v4(),
            status,
            projection_status: ProjectionStatus::Current,
            last_run_attempt_id: None,
            last_run_attempt_number: 0,
            last_event_sequence: 0,
            last_event_id: None,
            provider_session: None,
            terminal_output: None,
            last_error: None,
            goal: None,
            unknown_event_count: 0,
            updated_at: Utc::now(),
        }
    }

    #[tokio::test]
    async fn latest_arena_agent_run_keeps_session_and_state_together() {
        let pool = setup_agent_run_pool().await;
        let workspace_id = Uuid::new_v4();
        let older_session_id = Uuid::new_v4();
        let older_run_id = Uuid::new_v4();
        let latest_session_id = Uuid::new_v4();
        let latest_run_id = Uuid::new_v4();

        for (run_id, session_id, created_at, state) in [
            (
                older_run_id,
                older_session_id,
                "2026-08-14T01:00:00Z",
                run_state(older_session_id, older_run_id, AgentRunStatus::Succeeded),
            ),
            (
                latest_run_id,
                latest_session_id,
                "2026-08-14T02:00:00Z",
                run_state(latest_session_id, latest_run_id, AgentRunStatus::Running),
            ),
        ] {
            sqlx::query(
                "INSERT INTO agent_runs (id, session_id, workspace_id, created_at) VALUES (?, ?, ?, ?)",
            )
            .bind(run_id)
            .bind(session_id)
            .bind(workspace_id)
            .bind(created_at)
            .execute(&pool)
            .await
            .expect("insert AgentRun");
            sqlx::query("INSERT INTO agent_run_state (agent_run_id, state_json) VALUES (?, ?)")
                .bind(run_id)
                .bind(Json(state))
                .execute(&pool)
                .await
                .expect("insert RunState");
        }

        let latest = super::latest_agent_run_state_for_workspace(&pool, workspace_id)
            .await
            .expect("load latest Arena AgentRun")
            .expect("latest Arena AgentRun");

        assert_eq!(latest.agent_run_id, latest_run_id);
        assert_eq!(latest.session_id, latest_session_id);
        assert_eq!(latest.status, AgentRunStatus::Running);
    }

    fn project_request(key: &str) -> CreateProjectRequest {
        CreateProjectRequest {
            id: None,
            organization_id: super::local_org_id(),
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
            priority: None,
            start_date: None,
            target_date: None,
            completed_at: None,
            sort_order: 0.0,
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
                "organization_id":super::local_org_id(),"name":"No key","color":"blue"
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
                super::create_local_issue(&pool, issue_request(project.id, status))
                    .await
                    .unwrap()
            });
        }
        let mut numbers = Vec::new();
        while let Some(result) = tasks.join_next().await {
            let issue = result.unwrap();
            assert_eq!(issue.simple_id, format!("CON-{}", issue.issue_number));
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

    #[tokio::test]
    async fn local_issue_create_seeds_default_statuses_and_simple_id() {
        let pool = setup_pool().await;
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

        assert_eq!(statuses.len(), 5);
        assert_eq!(statuses[0].name, "Not Started");
        assert_eq!(statuses[4].name, "Cancelled");
        assert!(statuses[4].hidden);

        let issue = super::create_local_issue(
            &pool,
            CreateIssueRequest {
                id: None,
                project_id,
                status_id: statuses[0].id,
                title: "First local issue".to_string(),
                description: Some("stored only in SQLite".to_string()),
                priority: Some(IssuePriority::High),
                start_date: None,
                target_date: None,
                completed_at: None,
                sort_order: 1001.0,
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
        sqlx::query("UPDATE local_issues SET agent_status_owner=? WHERE id=?")
            .bind(owner)
            .bind(issue.id)
            .execute(&pool)
            .await
            .unwrap();
        let title_change: UpdateIssueRequest =
            serde_json::from_value(serde_json::json!({"title":"Edited title"})).unwrap();
        super::update_local_issue(&pool, issue.id, title_change)
            .await
            .unwrap();
        let retained: Option<Uuid> =
            sqlx::query_scalar("SELECT agent_status_owner FROM local_issues WHERE id=?")
                .bind(issue.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            retained,
            Some(owner),
            "title edits must not disable lifecycle sync"
        );
        let status_change: UpdateIssueRequest =
            serde_json::from_value(serde_json::json!({"status_id":issue.status_id})).unwrap();
        super::update_local_issue(&pool, issue.id, status_change)
            .await
            .unwrap();
        let cleared: Option<Uuid> =
            sqlx::query_scalar("SELECT agent_status_owner FROM local_issues WHERE id=?")
                .bind(issue.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            cleared, None,
            "explicit manual status wins even in the same column"
        );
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
                    organization_id: super::local_org_id(),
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
                organization_id: super::local_org_id(),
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
        let pool = setup_pool().await;
        let project = super::create_local_project(
            &pool,
            CreateProjectRequest {
                id: None,
                organization_id: super::local_org_id(),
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

    #[test]
    fn arena_workspace_purpose_detects_synthesis_workspace_names() {
        assert_eq!(
            super::arena_workspace_purpose_from_name(Some("Arena Synthesis 1")),
            super::ArenaWorkspacePurpose::Synthesis
        );
        assert_eq!(
            super::arena_workspace_purpose_from_name(Some("codex-arena-1")),
            super::ArenaWorkspacePurpose::Attempt
        );
        assert_eq!(
            super::arena_workspace_purpose_from_name(None),
            super::ArenaWorkspacePurpose::Attempt
        );
    }

    fn test_workspace(
        group_id: Uuid,
        workspace_id: Uuid,
        name: Option<&str>,
    ) -> super::DbWorkspace {
        let now = Utc::now();
        super::DbWorkspace {
            id: workspace_id,
            task_id: None,
            container_ref: None,
            workspace_kind: db::models::workspace::WorkspaceKind::Worktree,
            container_ownership: db::models::workspace::ContainerOwnership::Managed,
            usage: Default::default(),
            execution_owner: None,
            branch: "arena-test".to_string(),
            setup_completed_at: None,
            created_at: now,
            updated_at: now,
            archived: false,
            pinned: false,
            name: name.map(str::to_string),
            worktree_deleted: false,
            arena_group_id: Some(group_id),
            arena_status: super::ArenaStatus::Active,
        }
    }

    #[test]
    fn attempt_workspace_lookup_rejects_synthesis_workspaces() {
        let group_id = Uuid::new_v4();
        let attempt_id = Uuid::new_v4();
        let synthesis_id = Uuid::new_v4();
        let workspaces = vec![
            test_workspace(group_id, attempt_id, Some("codex-arena-1")),
            test_workspace(group_id, synthesis_id, Some("Arena Synthesis 1")),
        ];

        let attempt = super::find_attempt_workspace_in_group(&workspaces, group_id, attempt_id)
            .expect("attempt workspace");
        assert_eq!(attempt.id, attempt_id);

        let synthesis_result =
            super::find_attempt_workspace_in_group(&workspaces, group_id, synthesis_id);
        assert!(synthesis_result.is_err());
    }

    #[test]
    fn synthesis_prompt_only_includes_selected_context_sections() {
        let options = super::ArenaSynthesizeOptions {
            include_original_prompt: true,
            include_attempt_summaries: true,
            include_activity: false,
        };

        let prompt = super::build_synthesis_prompt(
            "Write the decision memo.",
            "Original arena prompt",
            &[
                "Attempt A:\nUse the lightweight design.".to_string(),
                "Attempt B:\nUse the workflow design.".to_string(),
            ],
            &["Ask all: explain risks".to_string()],
            &options,
        );

        assert!(prompt.contains("Write the decision memo."));
        assert!(prompt.contains("Original arena prompt"));
        assert!(prompt.contains("Attempt A"));
        assert!(!prompt.contains("Ask all: explain risks"));
    }
}
