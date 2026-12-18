//! Execution location is a property of a Workspace, never a per-file host selector.
use axum::{Extension, Json, extract::State};
use db::models::{
    workspace::Workspace,
    workspace_assignment::{Assignment, Intent},
};
use deployment::Deployment;
use serde::Deserialize;
use serde_json::{Value, json};
use services::services::{
    container::ContainerService,
    remote_workspace::{self as remote, placement, schedule, transport},
};
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{DeploymentImpl, error::ApiError};

pub(crate) fn conflict(error: anyhow::Error) -> ApiError {
    ApiError::Conflict(format!("{error:#}"))
}

pub(crate) fn host_id(name: &str) -> Result<Option<Uuid>, ApiError> {
    if name == "main" {
        Ok(None)
    } else {
        Uuid::parse_str(name)
            .map(Some)
            .map_err(|_| ApiError::BadRequest("Invalid execution host".into()))
    }
}

pub(crate) async fn execution_path(
    deployment: &DeploymentImpl,
    workspace: &Workspace,
) -> Result<String, ApiError> {
    let pool = &deployment.db().pool;
    if Assignment::is_remote(pool, workspace.id).await? {
        remote::remote_path(pool, workspace.id)
            .await
            .map_err(conflict)
    } else {
        Ok(deployment
            .container()
            .ensure_container_exists(workspace)
            .await?)
    }
}

pub(crate) async fn location(
    deployment: &DeploymentImpl,
    workspace: Uuid,
) -> Result<Value, ApiError> {
    let pool = &deployment.db().pool;
    let Some(a) = Assignment::find(pool, workspace).await? else {
        return Ok(
            json!({"execution_host_id":"main","generation":0,"sync_status":"local","connected":true,"last_synced_at":null,"collecting_attempt_id":null,"collection_error":null}),
        );
    };
    let connected = !a.revoked && transport::online(pool, a.worker_id).await;
    let latest:Option<(Uuid,bool,Option<String>,Option<String>)>=sqlx::query_as(
        "SELECT a.id,a.remote_terminal IS NOT NULL OR a.collecting,a.collection_error,a.sync_error FROM agent_run_attempts a JOIN agent_runs r ON r.id=a.agent_run_id
         WHERE r.workspace_id=? AND a.assignment_generation=? ORDER BY a.rowid DESC LIMIT 1")
        .bind(workspace).bind(a.generation).fetch_optional(pool).await?;
    let collecting = latest.as_ref().filter(|l| l.1).map(|l| l.0);
    let retry = latest
        .as_ref()
        .filter(|l| !l.1 && l.2.is_some())
        .map(|l| l.0);
    let lane = schedule::lane(workspace);
    let warning = lane.warning.lock().unwrap().clone();
    let sync = match a.pending {
        _ if a.revoked && a.last_synced_at.is_none() => "placement_failed",
        _ if a.revoked => "revoked",
        Some(Intent::Place { .. }) => "placing",
        Some(Intent::Move { .. }) => "moving",
        Some(Intent::Archive { .. }) => "archiving",
        None if !connected => "unsynced",
        None => schedule::lane(workspace).state().unwrap_or("unsynced"),
    };
    Ok(
        json!({"execution_host_id":a.worker_id,"generation":a.generation,"connected":connected,
        "last_synced_at":a.last_synced_at,"sync_status":sync,"collecting_attempt_id":collecting,"retry_attempt_id":retry,
        "sync_warning":warning,"final_sync_error":latest.as_ref().and_then(|l|l.3.as_ref()),
        "collection_error":latest.as_ref().filter(|l|!l.1).and_then(|l|l.2.as_ref())}),
    )
}

pub(super) async fn get(
    State(d): State<DeploymentImpl>,
    Extension(ws): Extension<Workspace>,
) -> Result<Json<ApiResponse<Value>>, ApiError> {
    Ok(Json(ApiResponse::success(location(&d, ws.id).await?)))
}

#[derive(Deserialize)]
pub(super) struct Operation {
    action: String,
    generation: i64,
    execution_host_id: Option<String>,
    attempt_id: Option<Uuid>,
    #[serde(default)]
    confirm_loss: bool,
}

pub(super) async fn post(
    State(d): State<DeploymentImpl>,
    Extension(ws): Extension<Workspace>,
    Extension(user): Extension<server_access::Principal>,
    Json(op): Json<Operation>,
) -> Result<Json<ApiResponse<Vec<String>>>, ApiError> {
    if op.confirm_loss
        && (op.action != "relocate" || !matches!(user.channel, "local" | "web" | "basic"))
    {
        return Err(ApiError::Forbidden(
            "Only a person in the UI can revoke a lost Worker".into(),
        ));
    }
    let warnings = tokio::spawn(async move {
        operate(
            &d,
            ws.id,
            &op.action,
            op.generation,
            op.execution_host_id.as_deref(),
            op.attempt_id,
            op.confirm_loss,
        )
        .await
    })
    .await
    .map_err(|e| ApiError::Conflict(e.to_string()))??;
    Ok(Json(ApiResponse::success(warnings)))
}

pub(crate) async fn operate(
    d: &DeploymentImpl,
    workspace: Uuid,
    action: &str,
    generation: i64,
    destination: Option<&str>,
    attempt: Option<Uuid>,
    rescue: bool,
) -> Result<Vec<String>, ApiError> {
    let pool = &d.db().pool;
    let assignment = Assignment::find(pool, workspace).await?;
    if assignment.as_ref().map_or(0, |a| a.generation) != generation {
        return Err(ApiError::Conflict("Workspace location changed".into()));
    }
    let ws = Workspace::find_by_id(pool, workspace)
        .await?
        .ok_or(ApiError::BadRequest("Workspace missing".into()))?;
    ws.require_interactive()?;
    if ws.archived || ws.worktree_deleted {
        return Err(ApiError::Conflict("Archived Workspace".into()));
    }
    let mut warnings = vec![];
    if action == "relocate" {
        let destination =
            host_id(destination.ok_or(ApiError::BadRequest("Choose destination".into()))?)?;

        if rescue {
            let a = assignment.ok_or(ApiError::BadRequest("Cannot rescue Main".into()))?;
            if a.pending.is_some()
                || a.last_synced_at.is_none()
                || destination == Some(a.worker_id)
                || (!a.revoked && transport::online(pool, a.worker_id).await)
            {
                return Err(ApiError::Conflict(
                    "Rescue requires a lost Worker and a different destination".into(),
                ));
            }
            if let Some(worker) = destination
                && !transport::online(pool, worker).await
            {
                return Err(ApiError::Conflict("Destination disconnected".into()));
            }
            if !a.revoked {
                let lane = schedule::lane(workspace);
                let _lane = lane.lock.lock().await;
                let _guard = services::services::workspace_lifecycle::lock(workspace).await;
                if transport::online(pool, a.worker_id).await || a.check(pool).await.is_err() {
                    return Err(ApiError::Conflict(
                        "Worker reconnected or no synchronized content".into(),
                    ));
                }
                a.revoke(pool).await?;
            }
            d.agent_run_port()
                .abandon_remote(workspace, generation)
                .await
                .map_err(conflict)?;
        }
        warnings = placement::relocate(d.container(), workspace, generation, destination, rescue)
            .await
            .map_err(conflict)?;
    } else {
        let a = assignment.ok_or(ApiError::BadRequest("Local Workspace".into()))?;
        if !transport::online(pool, a.worker_id).await {
            return Err(ApiError::Conflict("Worker disconnected".into()));
        }
        match action {
            "sync" => {
                if !remote::progress(pool, &a).await.map_err(conflict)? {
                    return Ok(warnings);
                }
            }
            "refresh-base" => placement::refresh_base(pool, &a).await.map_err(conflict)?,
            "collect" => d
                .agent_run_port()
                .retry_collection(
                    workspace,
                    attempt.ok_or(ApiError::BadRequest("Choose Attempt".into()))?,
                )
                .await
                .map_err(conflict)?,
            _ => return Err(ApiError::BadRequest("Unknown Workspace operation".into())),
        }
    }
    d.refresh_published_workspace_diff(workspace);
    Ok(warnings)
}

pub(crate) async fn reconnect(
    deployment: DeploymentImpl,
    worker: Uuid,
    closed: tokio_util::sync::CancellationToken,
) {
    let notifier = deployment.clone();
    schedule::start(
        deployment.db().pool.clone(),
        worker,
        move |id| notifier.refresh_published_workspace_diff(id),
        closed,
    );
    deployment.agent_run_port().resume_remote(worker).await;
    if let Err(error) =
        crate::routes::sessions::setup_gate::reconcile_setup_launch_gates(&deployment).await
    {
        tracing::warn!(%error,%worker,"Workspace setup recovery failed");
    }
    if let Err(error) = super::archive::recover_remote(&deployment.db().pool, worker).await {
        tracing::warn!(%error,%worker,"Workspace archive recovery failed");
    }
}
