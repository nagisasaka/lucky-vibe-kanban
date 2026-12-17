use axum::{
    Extension, Json, Router,
    extract::{Path as AxumPath, State},
    middleware::from_fn_with_state,
    response::Json as ResponseJson,
    routing::{delete, post},
};
use db::models::{agent_runtime::unlink_workspace_from_issue, workspace::Workspace};
use deployment::Deployment;
use serde::Deserialize;
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{DeploymentImpl, error::ApiError, middleware::load_workspace_middleware};

#[derive(Debug, Deserialize)]
pub struct LinkWorkspaceRequest {
    pub project_id: Uuid,
    pub issue_id: Uuid,
}

pub(crate) async fn upsert_local_workspace_link<'a>(
    pool: impl sqlx::SqliteExecutor<'a>,
    workspace_id: Uuid,
    project_id: Uuid,
    issue_id: Uuid,
) -> Result<(), ApiError> {
    let inserted = sqlx::query(
        r#"
        INSERT INTO local_workspace_links
            (workspace_id, project_id, issue_id)
        VALUES (?, ?, ?)
        ON CONFLICT(workspace_id) DO NOTHING
        "#,
    )
    .bind(workspace_id)
    .bind(project_id)
    .bind(issue_id)
    .execute(pool)
    .await
    .map_err(|error| {
        if error.as_database_error().is_some_and(|error| {
            error.message() == "Workspace contains attachments from another Project"
        }) {
            ApiError::Conflict("Workspace contains attachments from another Project".into())
        } else {
            error.into()
        }
    })?;
    if inserted.rows_affected() == 0 {
        return Err(ApiError::Conflict(
            "Workspace is already linked. Unlink it from its Issue first.".into(),
        ));
    }

    Ok(())
}

pub(crate) async fn link_new_workspace_to_issue(
    pool: &sqlx::SqlitePool,
    workspace: &Workspace,
    project_id: Uuid,
    issue_id: Uuid,
) -> Result<(), ApiError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    link(&mut tx, workspace, project_id, issue_id).await?;
    let events = db::domain_events::for_workspace(
        pool,
        &mut tx,
        workspace.id,
        db::domain_events::Detail::WorkspaceCreated {
            workspace_id: workspace.id,
        },
    )
    .await;
    tx.commit().await?;
    db::domain_events::publish(pool, events);
    Ok(())
}

async fn link(
    conn: &mut sqlx::SqliteConnection,
    workspace: &Workspace,
    project_id: Uuid,
    issue_id: Uuid,
) -> Result<(), ApiError> {
    workspace.require_interactive()?;
    crate::routes::local_remote::issue_archive::require_unarchived(
        &mut *conn, project_id, issue_id,
    )
    .await?;
    upsert_local_workspace_link(conn, workspace.id, project_id, issue_id).await
}

pub async fn link_workspace(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
    Json(payload): Json<LinkWorkspaceRequest>,
) -> Result<ResponseJson<ApiResponse<()>>, ApiError> {
    link(
        &mut *deployment.db().pool.acquire().await?,
        &workspace,
        payload.project_id,
        payload.issue_id,
    )
    .await?;

    Ok(ResponseJson(ApiResponse::success(())))
}

pub async fn unlink_workspace(
    AxumPath(workspace_id): AxumPath<uuid::Uuid>,
    State(deployment): State<DeploymentImpl>,
) -> Result<ResponseJson<ApiResponse<()>>, ApiError> {
    let _lifecycle = services::services::workspace_lifecycle::lock(workspace_id).await;
    // Unlike POST, this idempotent route also accepts already-deleted records.
    // Check an existing workspace before removing its local link.
    if let Some(workspace) = Workspace::find_by_id(&deployment.db().pool, workspace_id).await? {
        workspace.require_interactive()?;
        db::models::integration::guard_workspace(&deployment.db().pool, workspace_id).await?;
    }

    unlink_workspace_from_issue(&deployment.db().pool, workspace_id).await?;

    Ok(ResponseJson(ApiResponse::success(())))
}

pub fn router(deployment: &DeploymentImpl) -> Router<DeploymentImpl> {
    let post_router = Router::new()
        .route("/", post(link_workspace))
        .layer(from_fn_with_state(
            deployment.clone(),
            load_workspace_middleware,
        ));

    let delete_router = Router::new().route("/", delete(unlink_workspace));

    post_router.merge(delete_router)
}

#[cfg(test)]
mod tests {
    use sqlx::{Row, SqlitePool, sqlite::SqlitePoolOptions};
    use uuid::Uuid;

    use super::{unlink_workspace_from_issue, upsert_local_workspace_link};

    async fn setup_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("connect sqlite");

        sqlx::raw_sql(
            r#"
            CREATE TABLE local_workspace_links (
                workspace_id BLOB PRIMARY KEY,
                project_id BLOB NOT NULL,
                issue_id BLOB NOT NULL,
                created_at TEXT NOT NULL DEFAULT (datetime('now', 'subsec')),
                updated_at TEXT NOT NULL DEFAULT (datetime('now', 'subsec'))
            );
            CREATE TABLE local_issues (
                id BLOB PRIMARY KEY, project_id BLOB, status_id BLOB, agent_status_owner BLOB,
                agent_status_return_id BLOB, agent_status_manual_changed_at TEXT
            );
            CREATE TABLE local_project_statuses (id BLOB PRIMARY KEY, project_id BLOB, kind TEXT);
            CREATE TABLE generated_issue_workspaces (workspace_id BLOB PRIMARY KEY, issue_id BLOB);
            CREATE TABLE generated_issue_status (workspace_id BLOB PRIMARY KEY);
            "#,
        )
        .execute(&pool)
        .await
        .expect("create local_workspace_links");

        pool
    }

    #[tokio::test]
    async fn link_rejects_replacement_and_preserves_original() {
        let pool = setup_pool().await;
        let workspace_id = Uuid::new_v4();
        let project_id = Uuid::new_v4();
        let first_issue_id = Uuid::new_v4();
        let second_issue_id = Uuid::new_v4();

        upsert_local_workspace_link(&pool, workspace_id, project_id, first_issue_id)
            .await
            .expect("insert link");
        assert!(
            upsert_local_workspace_link(&pool, workspace_id, project_id, second_issue_id)
                .await
                .is_err()
        );

        let row = sqlx::query(
            "SELECT project_id, issue_id FROM local_workspace_links WHERE workspace_id = ?",
        )
        .bind(workspace_id)
        .fetch_one(&pool)
        .await
        .expect("fetch link");

        let linked_project_id: Uuid = row.try_get("project_id").expect("project_id");
        let linked_issue_id: Uuid = row.try_get("issue_id").expect("issue_id");

        assert_eq!(linked_project_id, project_id);
        assert_eq!(linked_issue_id, first_issue_id);
    }

    #[tokio::test]
    async fn concurrent_link_loser_must_detach_before_relinking() {
        let pool = setup_pool().await;
        let workspace = Uuid::new_v4();
        let project = Uuid::new_v4();
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let (left, right) = tokio::join!(
            upsert_local_workspace_link(&pool, workspace, project, a),
            upsert_local_workspace_link(&pool, workspace, project, b)
        );
        assert_ne!(left.is_ok(), right.is_ok());
        unlink_workspace_from_issue(&pool, workspace).await.unwrap();
        upsert_local_workspace_link(&pool, workspace, project, b)
            .await
            .unwrap();
        let issue: Uuid =
            sqlx::query_scalar("SELECT issue_id FROM local_workspace_links WHERE workspace_id=?")
                .bind(workspace)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(issue, b);
    }

    #[tokio::test]
    async fn unlink_workspace_from_issue_removes_link() {
        let pool = setup_pool().await;
        let workspace_id = Uuid::new_v4();

        upsert_local_workspace_link(&pool, workspace_id, Uuid::new_v4(), Uuid::new_v4())
            .await
            .expect("insert link");
        unlink_workspace_from_issue(&pool, workspace_id)
            .await
            .expect("delete link");

        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM local_workspace_links WHERE workspace_id = ?")
                .bind(workspace_id)
                .fetch_one(&pool)
                .await
                .expect("count links");

        assert_eq!(count, 0);
    }
}

#[tokio::test]
async fn workspace_and_session_scope_is_fixed_at_creation() {
    use db::models::{
        session::{CreateSession, Session},
        workspace::CreateWorkspace,
    };
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    db::run_migrations(&pool).await.unwrap();
    let project = Uuid::new_v4();
    let issue = Uuid::new_v4();
    let status = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'Test','FIX')")
        .bind(project)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order) VALUES(?,?,'Todo','blue',0)").bind(status).bind(project).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) VALUES(?,?,1,'FIX-1',?,'Issue',0)").bind(issue).bind(project).bind(status).execute(&pool).await.unwrap();
    let (_guard, mut recv) = crate::outbound::observe(&pool);
    let data = CreateSession {
        name: None,
        executor: None,
    };
    for created in [false, true] {
        let id = Uuid::new_v4();
        let ws = Workspace::create(
            &pool,
            &CreateWorkspace {
                branch: id.to_string(),
                name: None,
            },
            id,
        )
        .await
        .unwrap();
        if created {
            link_new_workspace_to_issue(&pool, &ws, project, issue)
                .await
                .unwrap();
            let event = recv.try_recv().unwrap();
            assert_eq!(event.name(), "workspace.created");
            assert_eq!(event.project_id, project);
            assert!(event.matches_issue(issue));
        } else {
            Session::create(&pool, &data, Uuid::new_v4(), id)
                .await
                .unwrap();
            link(&mut pool.acquire().await.unwrap(), &ws, project, issue)
                .await
                .unwrap();
        }
        assert!(recv.try_recv().is_err());
        let session = Uuid::new_v4();
        Session::create(&pool, &data, session, id).await.unwrap();
        let event = recv.try_recv().unwrap();
        assert_eq!(event.name(), "session.created");
        assert!(event.matches_issue(issue));
        assert_eq!(event.workspace_id(), Some(id));
        assert_eq!(event.mcp_payload()["session_id"], session.to_string());
        assert!(recv.try_recv().is_err());
    }
}
