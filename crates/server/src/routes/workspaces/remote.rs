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
    let pending:Option<(Uuid,Option<String>)>=sqlx::query_as(
        "SELECT a.id,a.collection_error FROM agent_run_attempts a JOIN agent_runs r ON r.id=a.agent_run_id
         WHERE r.workspace_id=? AND a.assignment_generation=? AND a.remote_terminal IS NOT NULL")
        .bind(workspace).bind(a.generation).fetch_optional(pool).await?;
    let (attempt, error) = pending.unzip();
    let sync = match a.pending {
        _ if a.revoked => "revoked",
        Some(Intent::Place { .. }) => "placing",
        Some(Intent::Move { .. }) => "moving",
        Some(Intent::Archive { .. }) => "archiving",
        None if !connected => "unsynced",
        None => schedule::lane(workspace).state().unwrap_or("unsynced"),
    };
    Ok(
        json!({"execution_host_id":a.worker_id,"generation":a.generation,"connected":connected,
        "last_synced_at":a.last_synced_at,"sync_status":sync,"collecting_attempt_id":attempt,"collection_error":error}),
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
) -> Result<Json<ApiResponse<()>>, ApiError> {
    if op.action == "rescue"
        && (!op.confirm_loss || !matches!(user.channel, "local" | "web" | "basic"))
    {
        return Err(ApiError::Forbidden(
            "Only a person in the UI can revoke a lost Worker".into(),
        ));
    }
    tokio::spawn(async move {
        operate(
            &d,
            ws.id,
            &op.action,
            op.generation,
            op.execution_host_id.as_deref(),
            op.attempt_id,
        )
        .await
    })
    .await
    .map_err(|e| ApiError::Conflict(e.to_string()))??;
    Ok(Json(ApiResponse::success(())))
}

pub(crate) async fn operate(
    d: &DeploymentImpl,
    workspace: Uuid,
    action: &str,
    generation: i64,
    destination: Option<&str>,
    attempt: Option<Uuid>,
) -> Result<(), ApiError> {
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
    if matches!(action, "relocate" | "rescue") {
        let destination =
            host_id(destination.ok_or(ApiError::BadRequest("Choose destination".into()))?)?;
        let rescue = action == "rescue";
        if rescue {
            let a = assignment.ok_or(ApiError::BadRequest("Cannot rescue Main".into()))?;
            if destination == Some(a.worker_id)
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
                if transport::online(pool, a.worker_id).await || a.last_synced_at.is_none() {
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
        placement::relocate(d.container(), workspace, generation, destination, rescue)
            .await
            .map_err(conflict)?;
    } else {
        let a = assignment.ok_or(ApiError::BadRequest("Local Workspace".into()))?;
        if !transport::online(pool, a.worker_id).await {
            return Err(ApiError::Conflict("Worker disconnected".into()));
        }
        match action {
            "sync" if matches!(a.pending, Some(Intent::Move { .. })) && !a.revoked => {
                let Some(Intent::Move { destination, .. }) = a.pending else {
                    unreachable!()
                };
                placement::relocate(d.container(), workspace, generation, destination, false)
                    .await
                    .map_err(conflict)?;
            }
            "sync" if matches!(a.pending, Some(Intent::Place { .. })) => {
                placement::initial(d.container(), &ws, a.worker_id)
                    .await
                    .map_err(conflict)?;
            }
            "sync" => {
                if !remote::progress(pool, &a).await.map_err(conflict)? {
                    return Ok(());
                }
            }
            "refresh-base" => return placement::refresh_base(pool, &a).await.map_err(conflict),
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
    Ok(())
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
    let pool = &deployment.db().pool;
    if let Ok(active)=sqlx::query_as::<_,Assignment>("SELECT a.* FROM workspace_assignments a JOIN workspaces w ON w.id=a.workspace_id WHERE a.worker_id=? AND a.revoked=0 AND a.pending IS NULL AND w.archived=0 AND w.worktree_deleted=0")
        .bind(worker).fetch_all(pool).await{
        for a in active{
            let d=deployment.clone();
            tokio::spawn(async move{
                match remote::progress(&d.db().pool,&a).await{
                    Ok(true)=>d.refresh_published_workspace_diff(a.workspace_id),
                    Ok(false)=>{},
                    Err(error)=>tracing::warn!(%error,workspace=%a.workspace_id,"Workspace synchronization deferred"),
                }
            });
        }
    }
    if let Err(error) = super::archive::recover_remote(&deployment.db().pool, worker).await {
        tracing::warn!(%error,%worker,"Workspace archive recovery failed");
    }
}
