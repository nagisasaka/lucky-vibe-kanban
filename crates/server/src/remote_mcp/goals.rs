//! Goal and Run controls adapt the existing UI command/follow-up paths.
use anyhow::ensure;
use db::models::session::Session;
use deployment::Deployment;
use executors::{
    executors::BaseCodingAgent,
    profile::{ExecutionMode, ExecutorConfig},
    runtime::{AgentGoalStatus, AgentRunPortCommand, AgentRunStatus},
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqlitePool};
use utils::mcp_error::Category;
use uuid::Uuid;

use super::{
    Remote,
    auth::Principal,
    operations::{self, Observation},
    read::{arguments, definition},
    runtime_write::{Target, identity, validate_run},
};
use crate::{
    DeploymentImpl,
    error::ApiError,
    routes::{agent_runs, sessions},
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CancelArgs {
    #[serde(flatten)]
    target: Target,
    request_id: Uuid,
    reason: Option<String>,
    /// Default false. Only use true when get_run reports host.force_allowed.
    /// Stops this Attempt's Host. Process shutdown is confirmed separately.
    #[serde(default)]
    force: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WriteArgs {
    action: Action,
    #[serde(flatten)]
    target: Target,
    request_id: Uuid,
    /// Copy goal.revision from get_run; refresh after any concurrent Goal change.
    expected_revision: String,
}
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Action {
    Pause,
    Resume,
    Clear,
}
impl Action {
    pub(super) fn command(self) -> AgentRunPortCommand {
        match self {
            Self::Pause | Self::Resume => AgentRunPortCommand::GoalUpdate {
                objective: None,
                status: Some(if matches!(self, Self::Pause) {
                    AgentGoalStatus::Paused
                } else {
                    AgentGoalStatus::Active
                }),
                token_budget: None,
            },
            Self::Clear => AgentRunPortCommand::GoalClear,
        }
    }
}

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    let mut result = Vec::new();
    for tool in [
        definition::<WriteArgs>(
            "control_goal",
            "Pause, resume or clear a Goal. Returns the confirmed pause or clearance, or the admission result for resuming. A saved Goal can resume in the same Session after its Run ends. Waits up to 30 seconds after target and permission checks. Check get_operation and get_run if the outcome is unconfirmed.",
        ),
        definition::<CancelArgs>(
            "cancel_run",
            "Stop the current Run and report its termination outcome. The Goal is preserved in GOAL mode. Waits up to 30 seconds after target and permission checks. Check get_operation and get_run if the outcome is unconfirmed.",
        ),
    ] {
        let mut value = serde_json::to_value(tool).unwrap();
        value["annotations"] = json!({"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":false});
        value["_meta"] =
            json!({"securitySchemes":[{"type":"oauth2","scopes":["lvk:read","lvk:write"]}]});
        result.push(serde_json::from_value(value).expect("schema"));
    }
    result
}

pub(super) async fn observation(pool: &SqlitePool, target: &Target) -> Result<Value, ApiError> {
    let row = sqlx::query("SELECT r.status,r.projection_status,r.updated_at,r.provider_id,s.last_event_sequence,s.projection_status AS state_projection,json_extract(s.state_json,'$.goal.status') AS goal_status,json_extract(s.state_json,'$.goal.token_budget') AS budget,json_extract(s.state_json,'$.goal.tokens_used') AS tokens,json_extract(s.state_json,'$.goal.time_used_seconds') AS seconds,NOT EXISTS(SELECT 1 FROM agent_runs n WHERE n.session_id=r.session_id AND (n.created_at>r.created_at OR (n.created_at=r.created_at AND n.rowid>r.rowid))) AS current_run FROM agent_runs r JOIN sessions session ON session.id=r.session_id LEFT JOIN agent_run_state s ON s.agent_run_id=r.id WHERE r.id=? AND r.session_id=? AND r.workspace_id=? AND session.workspace_id=?")
        .bind(target.agent_run_id).bind(target.session_id).bind(target.workspace_id).bind(target.workspace_id).fetch_optional(pool).await?
        .ok_or_else(||ApiError::Conflict("Goal target does not belong to this Session and Workspace".into()))?;
    let status: AgentRunStatus = row.try_get("status")?;
    let goal: Option<String> = row.try_get("goal_status")?;
    let revision = format!(
        "{}:{}:{}",
        target.agent_run_id,
        row.try_get::<String, _>("updated_at")?,
        row.try_get::<Option<i64>, _>("last_event_sequence")?
            .unwrap_or(-1)
    );
    Ok(
        json!({"project_id":target.project(),"workspace_id":target.workspace_id,"session_id":target.session_id,"run_id":target.agent_run_id,
        "revision":revision,"is_current_run":row.try_get::<bool,_>("current_run")?,"run_status":status,"run_terminal":status.is_terminal(),
        "projection_status":row.try_get::<String,_>("projection_status")?,"state_projection_status":row.try_get::<Option<String>,_>("state_projection")?,"provider_id":row.try_get::<String,_>("provider_id")?,
        "goal_status":goal,"goal_complete":goal.as_deref()==Some("complete"),"goal_present":goal.is_some(),
        "token_budget":row.try_get::<Option<i64>,_>("budget")?,"tokens_used":row.try_get::<Option<i64>,_>("tokens")?,"time_used_seconds":row.try_get::<Option<i64>,_>("seconds")?,
        "observed_at":chrono::Utc::now(),"source":"persisted UI projection; absence is not proof of provider clearance or process termination"}),
    )
}

pub(super) async fn validate(
    pool: &SqlitePool,
    target: &Target,
    action: Action,
    revision: &str,
) -> Result<bool, ApiError> {
    let state = observation(pool, target).await?;
    let finished = state["run_terminal"] == true;
    if matches!(action, Action::Resume) && !finished {
        super::runtime_write::validate_live_goal_resume(pool, target).await?;
    } else {
        validate_run(pool, target, finished).await?;
    }
    let goal = state["goal_status"].as_str().unwrap_or("");
    let allowed = match action {
        Action::Pause => !finished && goal == "active",
        Action::Resume => {
            if finished {
                !goal.is_empty() && goal != "complete"
            } else {
                matches!(
                    goal,
                    "paused" | "blocked" | "usageLimited" | "budgetLimited"
                )
            }
        }
        Action::Clear => !finished && !goal.is_empty(),
    };
    if !allowed
        || state["revision"] != revision
        || state["provider_id"] != "codex"
        || state["projection_status"] != "current"
        || state["state_projection_status"] != "current"
    {
        return Err(ApiError::Conflict(
            "Goal state changed or this action is unavailable; refresh get_run".into(),
        ));
    }
    Ok(finished)
}

// Mirrors the saved-Goal UI request, preserving every unrelated override.
fn resume_config(mut config: ExecutorConfig) -> Result<ExecutorConfig, ApiError> {
    if config.executor != BaseCodingAgent::Codex {
        return Err(ApiError::Conflict(
            "Saved Goal resume requires Codex".into(),
        ));
    }
    config
        .validate_permission_policy()
        .map_err(|message| ApiError::Conflict(message.into()))?;
    config.execution_mode = Some(ExecutionMode::Goal);
    Ok(config)
}

pub(super) async fn dispatch(
    deployment: &DeploymentImpl,
    target: Target,
    operation: Uuid,
    action: Action,
    revision: String,
) -> Result<Value, ApiError> {
    let pool = &deployment.db().pool;
    let guard = deployment
        .queued_message_service()
        .lock_session(target.session_id)
        .await;
    let finished = validate(pool, &target, action, &revision).await?;
    if finished {
        // follow_up_checked takes this same lock and repeats latest/terminal and
        // queue admission. Two distinct resume requests cannot start two runs.
        drop(guard);
        let session = Session::find_by_id(pool, target.session_id)
            .await?
            .ok_or_else(|| ApiError::Conflict("Session missing".into()))?;
        let mut config = sessions::executor_config::read_executor_config(pool, session.id)
            .await?
            .ok_or_else(|| {
                ApiError::Conflict("Stored executor configuration unavailable".into())
            })?;
        config = resume_config(config)?;
        let result = sessions::follow_up_checked(
            deployment.clone(),
            session,
            sessions::CreateFollowUpAttempt {
                graph_snapshot_id: None,
                // Must remain the exact slash command; appending an operation marker
                // would change its parser semantics.
                prompt: "/goal resume".into(),
                selected_skills: None,
                executor_config: config,
                resume_session_id: None,
                resume_scope_path: None,
            },
            Some((target.agent_run_id, target.project())),
            None,
        )
        .await?
        .0
        .into_data()
        .ok_or_else(|| ApiError::Conflict("Resume receipt unavailable".into()))?;
        return Ok(
            json!({"run_id":result.agent_run_id,"session_id":target.session_id,"execution_accepted":true,"goal_transition_confirmed":false,"run_terminal":false}),
        );
    }
    let _ = agent_runs::dispatch_control(
        deployment,
        target.agent_run_id,
        identity(operation, format!("mcp:{operation}")),
        action.command(),
    )
    .await?;
    Ok(
        json!({"run_id":target.agent_run_id,"session_id":target.session_id,"command_id":operation,"instruction_accepted":true,"goal_transition_confirmed":false,"termination_confirmed":false}),
    )
}

// Follow the admitted Attempt even when a retry has already replaced it.
async fn run_end(
    pool: &SqlitePool,
    target: &Target,
    attempt: Uuid,
    command: Option<Uuid>,
) -> Observation {
    let mut value = json!({"run_id":target.agent_run_id,"session_id":target.session_id,
        "run_attempt_id":attempt,"command_id":command,"force":command.is_none(),"termination_confirmed":false});
    let Ok((status, delivery, current)) = sqlx::query_as::<_, (AgentRunStatus, Option<String>, bool)>(
        "SELECT a.status, c.delivery_status, r.projection_status='current' AND s.projection_status='current'
         FROM agent_run_attempts a JOIN agent_runs r ON r.id=a.agent_run_id
         JOIN agent_run_state s ON s.agent_run_id=r.id
         LEFT JOIN agent_run_commands c ON c.agent_run_id=r.id AND c.command_id=?
         WHERE a.id=? AND r.id=? AND r.session_id=? AND r.workspace_id=?")
        .bind(command).bind(attempt).bind(target.agent_run_id).bind(target.session_id)
        .bind(target.workspace_id).fetch_one(pool).await else {
        return Observation::Unconfirmed(value);
    };
    value["run_status"] = json!(status);
    value["command_delivery_status"] = json!(delivery);
    // Delivery can lose its acknowledgement, or race a natural exit. Only
    // the Attempt's persisted cancellation proves this instruction took effect.
    if command.is_some() {
        value["instruction_accepted"] = json!(matches!(
            status,
            AgentRunStatus::Cancelling | AgentRunStatus::Cancelled
        ));
    }
    if !current {
        return Observation::Unconfirmed(value);
    }
    if status.is_terminal() {
        value["termination_confirmed"] = json!(true);
        return Observation::Reached(value);
    }
    Observation::Pending(value)
}

async fn goal_transition(
    pool: &SqlitePool,
    target: &Target,
    action: Action,
    command: Uuid,
) -> Observation {
    let pause = matches!(action, Action::Pause);
    let mut value = json!({"run_id":target.agent_run_id,"session_id":target.session_id,
        "command_id":command,"action":if pause {"pause"} else {"clear"},
        "instruction_accepted":true,"goal_transition_confirmed":false});
    let Ok(state) = observation(pool, target).await else {
        return Observation::Unconfirmed(value);
    };
    if state["projection_status"] != "current" || state["state_projection_status"] != "current" {
        return Observation::Unconfirmed(value);
    }
    value["run_status"] = state["run_status"].clone();
    value["goal_status"] = state["goal_status"].clone();
    value["goal_present"] = state["goal_present"].clone();
    let reached = if pause {
        state["goal_status"] == "paused"
    } else {
        state["goal_present"] == false
    };
    if reached {
        value["goal_transition_confirmed"] = json!(true);
        Observation::Reached(value)
    } else {
        Observation::Pending(value)
    }
}

pub(super) async fn call(
    remote: &Remote,
    principal: &Principal,
    name: &str,
    input: Value,
) -> anyhow::Result<Value> {
    ensure!(
        principal.allows("lvk:read"),
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Permission,
            "Read permission required"
        )
    );
    ensure!(
        principal.allows("lvk:write"),
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Permission,
            "Read and write permissions required"
        )
    );
    if name == "cancel_run" {
        return cancel_run(remote, principal, input).await;
    }
    let WriteArgs {
        target,
        request_id,
        expected_revision: revision,
        action,
    } = arguments(input.clone())?;
    remote
        .require_runtime_workspace(target.project_id, target.workspace_id)
        .await?;
    let runtime = remote
        .runtime
        .clone()
        .ok_or_else(|| super::errors::rejection(Category::Unavailable))?;
    let pool = remote.pool.clone();
    remote.submit_confirmed(&remote.principal_key(principal),request_id,target.project(),name,input,json!({"workspace_id":target.workspace_id,"session_id":target.session_id,"agent_run_id":target.agent_run_id}),move |operation, deadline| async move {
        if validate(&pool,&target,action,&revision).await.is_err() {
            return ("failed",json!({"code":"goal_state_conflict","message":"Refresh get_run; target, revision or lifecycle changed"}));
        }
        match runtime.goal(target.clone(),operation,action,revision).await {
            Ok(_) if matches!(action, Action::Pause | Action::Clear) => {
                operations::confirm(deadline, || goal_transition(&pool, &target, action, operation)).await
            }
            Ok(mut value) => {
                value["action"] = json!("resume");
                ("succeeded",value)
            }
            Err(error) if super::errors::is_todo_run_rejection(&error) => super::errors::todo_run_rejection(),
            Err(_) => {
                ("uncertain",json!({"code":"dispatch_outcome_unavailable","message":"Read get_operation and get_run before a new request; delivery may already have occurred"}))
            }
        }
    }).await
}

async fn cancel_run(remote: &Remote, principal: &Principal, input: Value) -> anyhow::Result<Value> {
    let CancelArgs {
        target,
        request_id,
        reason,
        force,
    } = arguments(input.clone())?;
    remote
        .require_runtime_workspace(target.project_id, target.workspace_id)
        .await?;
    let runtime = remote
        .runtime
        .clone()
        .ok_or_else(|| super::errors::rejection(Category::Unavailable))?;
    let pool = remote.pool.clone();
    // Bind the request before the receipt can be queued. The command service
    // checks this against the current reservation again in its transaction.
    let attempt: Uuid = sqlx::query_scalar("SELECT id FROM agent_run_attempts WHERE agent_run_id=? ORDER BY attempt_number DESC LIMIT 1")
        .bind(target.agent_run_id).fetch_one(&pool).await?;
    remote.submit_confirmed(
        &remote.principal_key(principal), request_id, target.project(), "cancel_run", input,
        json!({"workspace_id":target.workspace_id,"session_id":target.session_id,"agent_run_id":target.agent_run_id,"run_attempt_id":attempt}),
        move |operation, deadline| async move {
            if super::runtime_write::validate_cancel(&pool, &target, force).await.is_err() {
                return ("failed", json!({"code":"state_conflict","message":"Refresh get_run before cancelling this Attempt"}));
            }
            let request = agent_runs::CancelAgentRunRequest {
                identity: identity(operation,format!("mcp:{operation}")),
                reason: reason.unwrap_or_else(||"Explicit MCP run cancellation".into()),
                run_attempt_id: Some(attempt), force,
            };
            let observe = || run_end(&pool, &target, attempt, (!force).then_some(operation));
            match runtime.cancel(target.agent_run_id, request).await {
                Ok(()) => operations::confirm(deadline, observe).await,
                Err(ApiError::BadRequest(_) | ApiError::Conflict(_)) if force =>
                    ("failed", json!({"code":"force_stop_rejected","message":"Force stop is unavailable for this Attempt. Check get_run."})),
                Err(_) => {
                    match operations::wait_before_deadline(deadline, observe()).await {
                        Some(Observation::Reached(value)) => ("succeeded", value),
                        Some(Observation::Pending(value)) if value["instruction_accepted"] == true =>
                            operations::confirm(deadline, observe).await,
                        _ => ("uncertain",json!({"code":"dispatch_outcome_unavailable","message":"Read get_operation and get_run before a new request. Delivery may already have occurred."})),
                    }
                }
            }
        }
    ).await
}

#[cfg(test)]
mod tests;
