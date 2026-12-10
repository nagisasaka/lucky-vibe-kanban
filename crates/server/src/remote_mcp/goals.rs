//! Goal and Run controls adapt the existing UI command/follow-up paths.
use std::sync::{Arc, Mutex};

use anyhow::ensure;
use db::models::session::Session;
use deployment::Deployment;
use executors::{
    executors::BaseCodingAgent,
    model_selector::PermissionPolicy,
    profile::{ExecutionMode, ExecutorConfig},
    runtime::{AgentGoalStatus, AgentRunPortCommand},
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
#[serde(rename_all = "snake_case")]
enum GoalAction {
    Pause,
    Resume,
    Clear,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CancelArgs {
    #[serde(flatten)]
    target: Target,
    request_id: Uuid,
    reason: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WriteArgs {
    action: GoalAction,
    #[serde(flatten)]
    target: Target,
    request_id: Uuid,
    /// Copy revision from get_run; refresh after any concurrent Goal change.
    expected_revision: String,
}
#[derive(Clone, Copy, Debug)]
pub(super) enum Action {
    Pause,
    Resume,
    Cancel,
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
            Self::Cancel => AgentRunPortCommand::Cancel {
                reason: "Explicit MCP run cancellation".into(),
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

fn terminal(status: &str) -> bool {
    matches!(
        status,
        "succeeded" | "failed" | "cancelled" | "crashed" | "audit_failed"
    )
}

pub(super) async fn observation(
    pool: &SqlitePool,
    target: &Target,
    command: Option<Uuid>,
) -> Result<Value, ApiError> {
    let row = sqlx::query("SELECT r.status,r.projection_status,r.updated_at,r.provider_id,s.last_event_sequence,s.projection_status AS state_projection,json_extract(s.state_json,'$.goal.status') AS goal_status,json_extract(s.state_json,'$.goal.token_budget') AS budget,json_extract(s.state_json,'$.goal.tokens_used') AS tokens,json_extract(s.state_json,'$.goal.time_used_seconds') AS seconds,NOT EXISTS(SELECT 1 FROM agent_runs n WHERE n.session_id=r.session_id AND (n.created_at>r.created_at OR (n.created_at=r.created_at AND n.rowid>r.rowid))) AS current_run FROM agent_runs r JOIN sessions session ON session.id=r.session_id LEFT JOIN agent_run_state s ON s.agent_run_id=r.id WHERE r.id=? AND r.session_id=? AND r.workspace_id=? AND session.workspace_id=?")
        .bind(target.agent_run_id).bind(target.session_id).bind(target.workspace_id).bind(target.workspace_id).fetch_optional(pool).await?
        .ok_or_else(||ApiError::Conflict("Goal target does not belong to this Session and Workspace".into()))?;
    let status: String = row.try_get("status")?;
    let goal: Option<String> = row.try_get("goal_status")?;
    let revision = format!(
        "{}:{}:{}",
        target.agent_run_id,
        row.try_get::<String, _>("updated_at")?,
        row.try_get::<Option<i64>, _>("last_event_sequence")?
            .unwrap_or(-1)
    );
    let delivery: Option<String> = if let Some(command) = command {
        sqlx::query_scalar(
            "SELECT delivery_status FROM agent_run_commands WHERE command_id=? AND agent_run_id=?",
        )
        .bind(command)
        .bind(target.agent_run_id)
        .fetch_optional(pool)
        .await?
    } else {
        None
    };
    Ok(
        json!({"project_id":target.project(),"workspace_id":target.workspace_id,"session_id":target.session_id,"run_id":target.agent_run_id,
        "revision":revision,"is_current_run":row.try_get::<bool,_>("current_run")?,"run_status":status,"run_terminal":terminal(&status),
        "projection_status":row.try_get::<String,_>("projection_status")?,"state_projection_status":row.try_get::<Option<String>,_>("state_projection")?,"provider_id":row.try_get::<String,_>("provider_id")?,
        "goal_status":goal,"goal_complete":goal.as_deref()==Some("complete"),"goal_present":goal.is_some(),
        "token_budget":row.try_get::<Option<i64>,_>("budget")?,"tokens_used":row.try_get::<Option<i64>,_>("tokens")?,"time_used_seconds":row.try_get::<Option<i64>,_>("seconds")?,
        "command_id":command,"command_delivery_status":delivery,"observed_at":chrono::Utc::now(),"source":"persisted UI projection; absence is not proof of provider clearance or process termination"}),
    )
}

pub(super) async fn validate(
    pool: &SqlitePool,
    target: &Target,
    action: Action,
    revision: &str,
) -> Result<bool, ApiError> {
    if matches!(action, Action::Cancel) {
        validate_run(pool, target, false).await?;
        return Ok(false);
    }
    let state = observation(pool, target, None).await?;
    let finished = state["run_terminal"] == true;
    validate_run(pool, target, finished).await?;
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
        Action::Cancel | Action::Clear => !finished && !goal.is_empty(),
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
    config.execution_mode = Some(ExecutionMode::Goal);
    if config.permission_policy == Some(PermissionPolicy::Plan) {
        config.permission_policy = Some(PermissionPolicy::Supervised);
    }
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
                // Must remain the exact slash command; appending an operation marker
                // would change its parser semantics.
                prompt: "/goal resume".into(),
                selected_skills: None,
                executor_config: config,
                resume_session_id: None,
                resume_scope_path: None,
            },
            Some((target.agent_run_id, target.project())),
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
        if matches!(action, Action::Cancel) && !revision.is_empty() {
            AgentRunPortCommand::Cancel { reason: revision }
        } else {
            action.command()
        },
    )
    .await?;
    Ok(
        json!({"run_id":target.agent_run_id,"session_id":target.session_id,"command_id":operation,"instruction_accepted":true,"goal_transition_confirmed":false,"termination_confirmed":false}),
    )
}

async fn run_end(pool: &SqlitePool, target: &Target, command: Uuid) -> Observation {
    let mut value = json!({"run_id":target.agent_run_id,"session_id":target.session_id,
        "command_id":command,"termination_confirmed":false});
    let Ok(state) = observation(pool, target, Some(command)).await else {
        return Observation::Unconfirmed(value);
    };
    value["run_status"] = state["run_status"].clone();
    value["command_delivery_status"] = state["command_delivery_status"].clone();
    if state["command_delivery_status"] == "delivered" {
        value["instruction_accepted"] = json!(true);
    }
    if state["projection_status"] != "current" || state["state_projection_status"] != "current" {
        return Observation::Unconfirmed(value);
    }
    if state["run_terminal"] == true {
        value["termination_confirmed"] = json!(true);
        return Observation::Reached(value);
    }
    Observation::Pending(value)
}

#[derive(Clone, Copy, sqlx::FromRow)]
struct GoalCursor {
    last_run_attempt_id: Uuid,
    last_event_sequence: i64,
}

async fn goal_transition(
    pool: &SqlitePool,
    target: &Target,
    cursor: GoalCursor,
    action: Action,
    command: Uuid,
) -> Observation {
    let pause = matches!(action, Action::Pause);
    let mut value = json!({"run_id":target.agent_run_id,"session_id":target.session_id,
        "command_id":command,"action":if pause {"pause"} else {"clear"},
        "instruction_accepted":true,"goal_transition_confirmed":false});
    let row = sqlx::query(
        "SELECT r.status, json_extract(s.state_json,'$.goal.status') AS goal_status,
           json_type(s.state_json,'$.goal') = 'object' AS goal_present,
           (r.projection_status='current' AND s.projection_status='current') AS projection_current,
           EXISTS(SELECT 1 FROM agent_events e WHERE e.agent_run_id=r.id
             AND e.run_attempt_id=? AND e.sequence>? AND e.sequence<=s.last_event_sequence
             AND json_extract(e.event_envelope,'$.payload.type')=?
             AND (?=0 OR json_extract(e.event_envelope,'$.payload.data.goal.status')='paused')) AS evidence
         FROM agent_runs r JOIN agent_run_state s ON s.agent_run_id=r.id
         WHERE r.id=? AND s.last_run_attempt_id=?",
    )
    .bind(cursor.last_run_attempt_id)
    .bind(cursor.last_event_sequence)
    .bind(if pause { "goal_updated" } else { "goal_cleared" })
    .bind(pause)
    .bind(target.agent_run_id)
    .bind(cursor.last_run_attempt_id)
    .fetch_optional(pool)
    .await;
    let Ok(Some(row)) = row else {
        return Observation::Unconfirmed(value);
    };
    let Ok(true) = row.try_get::<bool, _>("projection_current") else {
        return Observation::Unconfirmed(value);
    };
    let goal_status = row.get::<Option<String>, _>("goal_status");
    let goal_present = row.get::<Option<bool>, _>("goal_present").unwrap_or(false);
    value["run_status"] = json!(row.get::<String, _>("status"));
    value["goal_status"] = json!(goal_status);
    value["goal_present"] = json!(goal_present);
    let reached = if pause {
        goal_status.as_deref() == Some("paused")
    } else {
        !goal_present
    };
    if reached && row.get::<bool, _>("evidence") {
        value["goal_transition_confirmed"] = json!(true);
        Observation::Reached(value)
    } else if reached {
        Observation::Unconfirmed(value)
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
    let (target, request_id, action, revision) = if name == "cancel_run" {
        let args: CancelArgs = arguments(input.clone())?;
        (
            args.target,
            args.request_id,
            Action::Cancel,
            args.reason.unwrap_or_default(),
        )
    } else {
        let args: WriteArgs = arguments(input.clone())?;
        let action = match args.action {
            GoalAction::Pause => Action::Pause,
            GoalAction::Resume => Action::Resume,
            GoalAction::Clear => Action::Clear,
        };
        (args.target, args.request_id, action, args.expected_revision)
    };
    remote
        .require_runtime_workspace(target.project_id, target.workspace_id)
        .await?;
    let runtime = remote
        .runtime
        .clone()
        .ok_or_else(|| super::errors::rejection(Category::Unavailable))?;
    let pool = remote.pool.clone();
    let pending = matches!(action, Action::Cancel).then(|| Arc::new(Mutex::new(None)));
    let pending_in_operation = pending.clone();
    let mut response = remote.submit_confirmed(&remote.principal_key(principal),request_id,target.project(),name,input,json!({"workspace_id":target.workspace_id,"session_id":target.session_id,"agent_run_id":target.agent_run_id}),move |operation, deadline| async move {
        if validate(&pool,&target,action,&revision).await.is_err() {
            return ("failed",json!({"code":"goal_state_conflict","message":"Refresh get_run; target, revision or lifecycle changed"}));
        }
        let cursor = if matches!(action, Action::Pause | Action::Clear) {
            let cursor = sqlx::query_as::<_, GoalCursor>("SELECT last_run_attempt_id,last_event_sequence FROM agent_run_state WHERE agent_run_id=? AND last_run_attempt_id IS NOT NULL")
                .bind(target.agent_run_id).fetch_optional(&pool).await;
            let Ok(Some(cursor)) = cursor else {
                return ("failed",json!({"code":"goal_projection_unavailable"}));
            };
            Some(cursor)
        } else {
            None
        };
        match runtime.goal(target.clone(),operation,action,revision).await {
            Ok(_) if matches!(action, Action::Cancel) => {
                operations::confirm_with_pending(
                    deadline, || run_end(&pool, &target, operation), pending_in_operation.as_deref(),
                ).await
            }
            Ok(mut value) => {
                if let Some(cursor) = cursor {
                    return operations::confirm(deadline, || goal_transition(&pool, &target, cursor, action, operation)).await;
                }
                value["action"] = json!("resume");
                ("succeeded",value)
            }
            Err(error) if super::errors::is_todo_run_rejection(&error) => super::errors::todo_run_rejection(),
            Err(_) => {
                // A natural exit can win between validation and command delivery.
                if matches!(action, Action::Cancel) && tokio::time::Instant::now() < deadline
                    && let Ok(Observation::Reached(value)) = tokio::time::timeout_at(
                        deadline, run_end(&pool, &target, operation),
                    ).await
                {
                    return ("succeeded", value);
                }
                ("uncertain",json!({"code":"dispatch_outcome_unavailable","message":"Read get_operation and get_run before a new request; delivery may already have occurred"}))
            }
        }
    }).await?;
    if let Some(pending) = pending {
        operations::include_pending_at_timeout(&mut response, &pending);
    }
    Ok(response)
}

#[cfg(test)]
mod tests;
