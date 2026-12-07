//! Internal stdio authentication/input adapter. Shares mutations and durable
//! Operations with HTTP MCP; the common internal principal is NOT Run isolation.
#[cfg(all(target_os = "linux", feature = "developer-runtime"))]
use axum::Extension;
use axum::{Json, Router, extract::State, routing::post};
use deployment::Deployment;
#[cfg(all(target_os = "linux", feature = "developer-runtime"))]
use rmcp::model::{CallToolResult, Content};
#[cfg(all(target_os = "linux", feature = "developer-runtime"))]
use serde::Deserialize;
use serde_json::Value;
#[cfg(any(test, all(target_os = "linux", feature = "developer-runtime")))]
use serde_json::json;
#[cfg(all(target_os = "linux", feature = "developer-runtime"))]
use sqlx::SqlitePool;
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{DeploymentImpl, error::ApiError};

pub(super) fn router() -> Router<DeploymentImpl> {
    let router = Router::new().route("/mcp-stdio/workflow", post(workflow));
    #[cfg(all(target_os = "linux", feature = "developer-runtime"))]
    let router = router.route("/mcp-stdio/self-restart", post(self_restart));
    router
}

#[cfg(all(target_os = "linux", feature = "developer-runtime"))]
async fn self_restart(
    State(d): State<DeploymentImpl>,
    Extension(actor): Extension<server_access::Principal>,
    Json(args): Json<Restart>,
) -> Result<Json<ApiResponse<CallToolResult>>, ApiError> {
    owner(&actor, false)?;
    let pool = &d.db().pool;
    if !actor.scopes.contains("lvk:runtime:read")
        || !actor.scopes.contains("lvk:runtime:execute")
        || !super::environment_settings::load(pool)
            .await
            .map_err(|_| ApiError::BadRequest("Runtime settings unavailable".into()))?
            .2
            .execution_enabled
        || !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM projects WHERE id=?)")
            .bind(args.project_id)
            .fetch_one(pool)
            .await?
    {
        return Err(ApiError::Forbidden(
            "Developer restart permission required".into(),
        ));
    }
    if let Some(workspace) = args.workspace_id
        && project_for_workspace(pool, workspace, None).await? != Some(args.project_id)
    {
        return Err(ApiError::Forbidden(
            "Workspace is outside stdio Project".into(),
        ));
    }
    let result = match super::self_restart::start(args.bundle) {
        Ok(value) => CallToolResult::success(vec![Content::text(value.to_string())]),
        Err(error) => {
            let mut result =
                CallToolResult::error(vec![Content::text(super::errors::message(&error))]);
            result.structured_content =
                Some(json!({"error":super::errors::diagnostic(&error, true)}));
            result
        }
    };
    Ok(Json(ApiResponse::success(result)))
}

#[cfg(all(target_os = "linux", feature = "developer-runtime"))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Restart {
    project_id: Uuid,
    workspace_id: Option<Uuid>,
    bundle: std::path::PathBuf,
}
#[cfg(all(target_os = "linux", feature = "developer-runtime"))]
fn owner(actor: &server_access::Principal, write: bool) -> Result<String, ApiError> {
    if actor.channel != "internal"
        || !actor.scopes.contains("lvk:read")
        || (write && !actor.scopes.contains("lvk:write"))
    {
        return Err(ApiError::Forbidden(
            "Authenticated internal MCP actor required".into(),
        ));
    }
    Ok(json!([actor.issuer, actor.subject]).to_string())
}
#[cfg(all(target_os = "linux", feature = "developer-runtime"))]
async fn project_for_workspace(
    pool: &SqlitePool,
    workspace: Uuid,
    explicit: Option<Uuid>,
) -> Result<Option<Uuid>, ApiError> {
    let linked:Option<Uuid>=sqlx::query_scalar("SELECT l.project_id FROM local_workspace_links l JOIN local_issues i ON i.id=l.issue_id AND i.project_id=l.project_id WHERE l.workspace_id=?").bind(workspace).fetch_optional(pool).await?;
    if let (Some(a), Some(b)) = (explicit, linked)
        && a != b
    {
        return Err(ApiError::BadRequest("Workspace Project mismatch".into()));
    }
    Ok(linked.or(explicit))
}
async fn workflow(
    State(d): State<DeploymentImpl>,
    Json(value): Json<Value>,
) -> Result<Json<ApiResponse<Value>>, ApiError> {
    let actor = server_access::ACTOR
        .try_with(Clone::clone)
        .map_err(|_| ApiError::Forbidden("Authenticated actor required".into()))?;
    let args: super::workflow::WorkflowArgs =
        serde_json::from_value(value).map_err(|e| ApiError::BadRequest(e.to_string()))?;
    // Apply the same project/Issue/Workspace authorization as the remote adapter.
    let ids = sqlx::query_scalar::<_, Uuid>("SELECT id FROM projects")
        .fetch_all(&d.db().pool)
        .await?
        .into_iter()
        .collect();
    let principal = super::auth::Principal {
        subject: actor.subject.clone(),
        scopes: actor.scopes.clone(),
    };
    let remote = super::Remote {
        pool: d.db().pool.clone(),
        runtime: None,
        launch: Some(std::sync::Arc::new(super::launch::ExistingLaunch(d))),
        environment: None,
        process_instance: Uuid::new_v4(),
        config: std::sync::Arc::new(super::config::Config {
            public_base_url: String::new(),
            issuer: actor.issuer,
            #[cfg(test)]
            introspection_endpoint: String::new(),
            #[cfg(test)]
            introspection_client_id: String::new(),
            #[cfg(test)]
            introspection_secret_env: String::new(),
            #[cfg(test)]
            owner_subject: actor.subject,
            project_ids: ids,
        }),
    };
    let result = super::workflow::call(
        &remote,
        &principal,
        serde_json::to_value(args).map_err(|e| ApiError::BadRequest(e.to_string()))?,
    )
    .await
    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    Ok(Json(ApiResponse::success(result)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn worker_id_mixing_is_rejected_without_claiming_caller_run_authentication() {
        let (remote, _, _, target, _) = super::super::runtime_write_tests::fixture().await;
        // This fixture normally stores an intentionally minimal envelope. The
        // real worker reader deserializes the complete persisted request.
        let envelope = json!({"schema_version":1,"payload_version":1,"request_id":Uuid::new_v4(),"idempotency_key":"worker-fixture","session_id":target.session_id,"agent_run_id":target.agent_run_id,"turn_id":Uuid::new_v4(),"correlation_id":Uuid::new_v4(),"intent":"initial","runtime_profile_id":"CODEX:default","provider_id":"codex","workspace":{"workspace_id":target.workspace_id,"mode":"shared_workspace","path":"/fixture"},"input":{"message_id":Uuid::new_v4(),"role":"user","content":"fixture"},"created_at":chrono::Utc::now()});
        sqlx::query("UPDATE agent_runs SET request_envelope=? WHERE id=?")
            .bind(envelope.to_string())
            .bind(target.agent_run_id)
            .execute(&remote.pool)
            .await
            .unwrap();
        let agent =
            db::models::agent_runtime::AgentRunRecord::find(&remote.pool, target.agent_run_id)
                .await
                .unwrap()
                .unwrap();
        let check = crate::routes::integrations::conversation::require_worker_ids;
        assert!(
            check(
                &remote.pool,
                agent.workspace_id,
                agent.id,
                Some(agent.session_id),
                agent.correlation_id
            )
            .await
            .is_ok()
        );
        assert!(
            check(
                &remote.pool,
                Uuid::new_v4(),
                agent.id,
                Some(agent.session_id),
                agent.correlation_id
            )
            .await
            .is_err()
        );
        assert!(
            check(
                &remote.pool,
                agent.workspace_id,
                agent.id,
                Some(Uuid::new_v4()),
                agent.correlation_id
            )
            .await
            .is_err()
        );
        assert!(
            check(
                &remote.pool,
                agent.workspace_id,
                agent.id,
                Some(agent.session_id),
                Uuid::new_v4()
            )
            .await
            .is_err()
        );
        // A consistent tuple passes this guard; no caller-Run credential is checked.
        // This test does not claim rejection of a different caller using that tuple.
    }
}
