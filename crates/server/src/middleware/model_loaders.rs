use std::collections::BTreeSet;

use axum::{
    extract::{Path, Request, State},
    http::StatusCode,
    middleware::Next,
    response::Response,
};
use db::models::{
    execution_process::ExecutionProcess, session::Session, tag::Tag, workspace::Workspace,
};
use deployment::Deployment;
use sqlx::SqliteConnection;
use uuid::Uuid;

use crate::DeploymentImpl;

pub(crate) const VISIBLE_WORKSPACES: &str = concat!(
    include_str!("../../../db/src/models/workspace_membership.sql"),
    include_str!("sql/visible_workspaces.sql")
);
pub(crate) use db::models::workspace::WorkspaceMembership;

pub(crate) fn visible_projects(project_ids: &BTreeSet<Uuid>) -> String {
    serde_json::json!(
        project_ids
            .iter()
            .map(|id| id.simple().to_string())
            .collect::<Vec<_>>()
    )
    .to_string()
}

pub(crate) async fn workspace_membership(
    conn: &mut SqliteConnection,
    id: Uuid,
    project_ids: &BTreeSet<Uuid>,
) -> Result<Option<WorkspaceMembership>, sqlx::Error> {
    Ok(Workspace::membership(conn, id)
        .await?
        .filter(|(owner, _)| owner.is_none_or(|id| project_ids.contains(&id))))
}

pub async fn load_workspace_middleware(
    State(deployment): State<DeploymentImpl>,
    Path(workspace_id): Path<Uuid>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    load_workspace_from_pool(
        State(deployment.db().pool.clone()),
        Path(workspace_id),
        request,
        next,
    )
    .await
}

async fn load_workspace_from_pool(
    State(pool): State<sqlx::SqlitePool>,
    Path(workspace_id): Path<Uuid>,
    mut request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let mutating = !matches!(
        *request.method(),
        axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
    );
    let owner_stop = request.uri().path().ends_with("/execution/stop");
    // The Git panel only refreshes remote-tracking refs. Keep Workspace
    // authorization below, without blocking unrelated mutations on Git I/O.
    let remote_status_refresh = request.method() == axum::http::Method::POST
        && request
            .extensions()
            .get::<axum::extract::OriginalUri>()
            .is_some_and(|uri| {
                uri.0.path() == format!("/api/workspaces/{workspace_id}/git/status/refresh")
            });
    let admission = if mutating
        && !owner_stop
        && !remote_status_refresh
        && !request.uri().path().ends_with("/archive/confirm")
        && !request.uri().path().ends_with("/execution-host")
    {
        Some(
            services::services::integration_admission::MUTATIONS
                .lock()
                .await,
        )
    } else {
        None
    };
    // Shared with route-level tests: the handler is never entered on rejection.
    let workspace = match Workspace::find_by_id(&pool, workspace_id).await {
        Ok(Some(w)) => w,
        Ok(None) => {
            tracing::warn!("Workspace {} not found", workspace_id);
            return Err(StatusCode::NOT_FOUND);
        }
        Err(e) => {
            tracing::error!("Failed to fetch Workspace {}: {}", workspace_id, e);
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };

    // Read/log operations remain available. All Workspace mutations (Git,
    // branch, scripts, editor setup, files, lifecycle) share the reservation
    // gate, rather than relying on disabled buttons or an incomplete route list.
    if mutating && !request.uri().path().ends_with("/seen") {
        // Only manual archive bypasses the usage label. Its handlers check live
        // owners/processes before confirmation and again before physical deletion.
        // All other execution-only mutation restrictions remain in force.
        let original_path = request
            .extensions()
            .get::<axum::extract::OriginalUri>()
            .map(|uri| uri.0.path())
            .unwrap_or_else(|| request.uri().path());
        let manual_archive = request.method() == axum::http::Method::POST
            && (original_path == format!("/api/workspaces/{workspace_id}/archive/prepare")
                || original_path == format!("/api/workspaces/{workspace_id}/archive/confirm"));
        let location = original_path == format!("/api/workspaces/{workspace_id}/execution-host");
        let execution = original_path
            == format!("/api/workspaces/{workspace_id}/attachments/upload")
            || original_path.starts_with(&format!("/api/workspaces/{workspace_id}/execution/"))
            || original_path.starts_with(&format!(
                "/api/workspaces/{workspace_id}/managed-dev-server/"
            ));
        if execution
            && db::models::workspace_assignment::Assignment::is_remote(&pool, workspace_id)
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            && services::services::remote_workspace::active(&pool, workspace_id)
                .await
                .is_err()
        {
            return Err(StatusCode::CONFLICT);
        }
        let root = original_path.strip_prefix("/api").unwrap_or(original_path)
            == format!("/workspaces/{workspace_id}");
        let restore = root && workspace.archived && request.method() == axum::http::Method::PUT;
        let discard = root && request.method() == axum::http::Method::DELETE;
        let manual_archive = manual_archive
            || (!workspace.is_execution_only() && (restore || location || execution));
        let mut conn = pool
            .acquire()
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let check = if discard {
            crate::routes::workspaces::core::check_workspace_deletion(&mut conn, &workspace).await
        } else {
            check_workspace_mutation(&mut conn, &workspace, owner_stop, manual_archive).await
        };
        if let Err(error) = check {
            use axum::response::IntoResponse;
            return match error {
                crate::error::ApiError::Conflict(_) => Ok(error.into_response()),
                _ => Err(StatusCode::INTERNAL_SERVER_ERROR),
            };
        }
        if restore
            && db::models::workspace_assignment::Assignment::is_remote(&mut *conn, workspace_id)
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        {
            // Keep the admission lock with the restore, including after the
            // browser has disconnected. The handler also serves Remote MCP.
            drop(conn);
            request.extensions_mut().insert(workspace);
            return tokio::spawn(async move {
                let _admission = admission;
                next.run(request).await
            })
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR);
        }
    }
    // Insert the workspace into extensions
    request.extensions_mut().insert(workspace);

    // Continue on
    Ok(next.run(request).await)
}

pub(crate) async fn check_workspace_mutation(
    conn: &mut SqliteConnection,
    workspace: &Workspace,
    owner_stop: bool,
    manual_archive: bool,
) -> Result<(), crate::error::ApiError> {
    use crate::error::ApiError;
    if workspace.is_execution_only() && !owner_stop && !manual_archive {
        return Err(ApiError::Conflict(format!(
            "Workspace {} is reserved for an execution; inspect /api/workspaces/{}/usage and use its execution controls",
            workspace.id, workspace.id
        )));
    }
    if !manual_archive
        && db::models::workspace_assignment::Assignment::is_remote(&mut *conn, workspace.id).await?
    {
        return Err(ApiError::Conflict(
            "Remote Workspace is read-only on Main".into(),
        ));
    }
    if !(workspace.is_execution_only() && owner_stop)
        && let Some(run) = db::models::integration::workspace_owner(conn, workspace.id).await?
    {
        return Err(ApiError::Conflict(format!(
            "Workspace reserved by Integration {run}; use its Board progress/Cancel action"
        )));
    }
    Ok(())
}

pub async fn load_execution_process_middleware(
    State(deployment): State<DeploymentImpl>,
    Path(process_id): Path<Uuid>,
    mut request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    // Load the execution process from the database
    let execution_process =
        match ExecutionProcess::find_by_id(&deployment.db().pool, process_id).await {
            Ok(Some(process)) => process,
            Ok(None) => {
                tracing::warn!("ExecutionProcess {} not found", process_id);
                return Err(StatusCode::NOT_FOUND);
            }
            Err(e) => {
                tracing::error!("Failed to fetch execution process {}: {}", process_id, e);
                return Err(StatusCode::INTERNAL_SERVER_ERROR);
            }
        };

    // Inject the execution process into the request
    request.extensions_mut().insert(execution_process);

    // Continue to the next middleware/handler
    Ok(next.run(request).await)
}

// Middleware that loads and injects Tag based on the tag_id path parameter
pub async fn load_tag_middleware(
    State(deployment): State<DeploymentImpl>,
    Path(tag_id): Path<Uuid>,
    request: axum::extract::Request,
    next: Next,
) -> Result<Response, StatusCode> {
    // Load the tag from the database
    let tag = match Tag::find_by_id(&deployment.db().pool, tag_id).await {
        Ok(Some(tag)) => tag,
        Ok(None) => {
            tracing::warn!("Tag {} not found", tag_id);
            return Err(StatusCode::NOT_FOUND);
        }
        Err(e) => {
            tracing::error!("Failed to fetch tag {}: {}", tag_id, e);
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };

    // Insert the tag as an extension
    let mut request = request;
    request.extensions_mut().insert(tag);

    // Continue with the next middleware/handler
    Ok(next.run(request).await)
}

pub async fn load_session_middleware(
    State(deployment): State<DeploymentImpl>,
    Path(session_id): Path<Uuid>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    load_session_from_pool(
        State(deployment.db().pool.clone()),
        Path(session_id),
        request,
        next,
    )
    .await
}

async fn load_session_from_pool(
    State(pool): State<sqlx::SqlitePool>,
    Path(session_id): Path<Uuid>,
    mut request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let session = match Session::find_by_id(&pool, session_id).await {
        Ok(Some(session)) => session,
        Ok(None) => {
            tracing::warn!("Session {} not found", session_id);
            return Err(StatusCode::NOT_FOUND);
        }
        Err(e) => {
            tracing::error!("Failed to fetch session {}: {}", session_id, e);
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };

    if !matches!(
        *request.method(),
        axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
    ) && let Err(error) =
        db::models::workspace_usage::require_interactive(&pool, session.workspace_id).await
    {
        use axum::response::IntoResponse;
        return Ok(crate::error::ApiError::Conflict(error.to_string()).into_response());
    }
    if !matches!(
        *request.method(),
        axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
    ) && db::models::workspace_assignment::Assignment::is_remote(&pool, session.workspace_id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        && services::services::remote_workspace::active(&pool, session.workspace_id)
            .await
            .is_err()
    {
        return Err(StatusCode::CONFLICT);
    }
    request.extensions_mut().insert(session);
    Ok(next.run(request).await)
}

#[cfg(test)]
#[path = "model_loaders_tests.rs"]
mod usage_tests;
