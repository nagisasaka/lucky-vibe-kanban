//! Remote adapters for existing Session and AgentRun control paths. The trait
//! separates domain dispatch from MCP transport and permits isolated port tests.
use std::sync::Arc;

use anyhow::ensure;
use async_trait::async_trait;
use db::models::{agent_runtime::CommandTarget, session::Session, workspace::Workspace};
use deployment::Deployment;
use executors::{
    profile::NextRunOverrides,
    runtime::{AgentRunPortCommand, AgentRunStatus},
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
    questions::Kind,
    read::{arguments, definition},
};
use crate::{
    DeploymentImpl,
    error::ApiError,
    routes::{agent_runs, sessions},
};

#[derive(Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    pub project_id: Uuid,
    pub workspace_id: Uuid,
    pub session_id: Uuid,
    /// The explicitly selected latest run in this Session.
    pub agent_run_id: Uuid,
}
impl Target {
    // The existing runtime represents an unlinked target with nil. Its receipt
    // and URL use the actual nullable Project association.
    pub(super) fn project(&self) -> Option<Uuid> {
        (!self.project_id.is_nil()).then_some(self.project_id)
    }
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SteerArgs {
    #[serde(flatten)]
    target: Target,
    /// Check the receipt with get_operation. Receipt or delivery does not prove implementation completion. Keep the original key and input on retry.
    request_id: Uuid,
    /// Instruction to deliver to the selected Run while it is running.
    #[schemars(length(min = 1, max = 32000))]
    prompt: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ContinueArgs {
    #[serde(flatten)]
    target: Target,
    request_id: Uuid,
    #[schemars(length(min = 1, max = 32000))]
    prompt: String,
    /// Next-run settings. Null clears an override. Omitted fields keep their saved values,
    /// except omitted reasoning_id is cleared when the effective model changes. Explicit
    /// reasoning_id values are validated against the next Run's model.
    #[serde(default)]
    overrides: NextRunOverrides,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AnswerArgs {
    #[serde(flatten)]
    target: Target,
    /// Keep the original key and input on retry. Check get_operation after a lost response.
    request_id: Uuid,
    /// Pending specification question ID from get_question for this Run.
    question_id: String,
    /// Specification question kind returned by get_question.
    kind: Kind,
    /// Pass revision from get_question after reading the full question. An answered or changed question conflicts.
    expected_revision: String,
    /// Only for an explicit new response after a failed command. Pass retry_of from get_question. Unconfirmed delivery may be duplicated. Use a NEW request_id.
    retry_of: Option<Uuid>,
    /// Plain text for one question; for a native multi-question request use
    /// JSON {"answers":[{"question":"native question ID","answer":["selected label or text"]}]}.
    /// Include every question from get_question's provider_metadata.params.questions.
    #[schemars(length(min = 1, max = 32000))]
    answer: String,
}
#[derive(Clone)]
pub(super) enum Change {
    Steer,
    Continue(NextRunOverrides),
    PreparedContinue(
        executors::profile::ExecutorConfig,
        Option<Box<sessions::ModelContinuation>>,
    ),
}

#[async_trait]
pub(super) trait RuntimeActions: Send + Sync {
    fn deployment(&self) -> Option<&DeploymentImpl> {
        None
    }
    async fn decide_approval(
        &self,
        _target: Target,
        _operation: Uuid,
        _approval: String,
        _approved: bool,
        _reason: Option<String>,
        _event: CommandTarget,
    ) -> Result<Value, ApiError> {
        Err(ApiError::Conflict("Approval runtime unavailable".into()))
    }

    async fn dev_server_status(&self, _project: Uuid, _workspace: Uuid) -> Result<Value, ApiError> {
        Err(ApiError::Conflict("DevServer runtime unavailable".into()))
    }

    async fn dev_server(
        &self,
        _project: Uuid,
        _workspace: Uuid,
        _start: bool,
        _deadline: tokio::time::Instant,
    ) -> Result<(&'static str, Value), ApiError> {
        Err(ApiError::Conflict("DevServer runtime unavailable".into()))
    }

    async fn archive_scripts_settled(&self, _workspace: Uuid) -> Result<bool, ApiError> {
        Err(ApiError::Conflict("Archive runtime unavailable".into()))
    }

    async fn cancel(
        &self,
        run: Uuid,
        request: agent_runs::CancelAgentRunRequest,
    ) -> Result<(), ApiError>;

    async fn goal(
        &self,
        target: Target,
        operation: Uuid,
        action: super::goals::Action,
        revision: String,
    ) -> Result<Value, ApiError>;

    async fn prepare_change(&self, _target: &Target, kind: Change) -> Result<Change, ApiError> {
        Ok(kind)
    }

    async fn change(
        &self,
        target: Target,
        operation: Uuid,
        prompt: String,
        kind: Change,
    ) -> Result<Value, ApiError>;
    #[allow(
        clippy::too_many_arguments,
        reason = "Question delivery binds target, operation identity, actor and exact event evidence"
    )]
    async fn answer(
        &self,
        target: Target,
        operation: Uuid,
        question: String,
        answer: String,
        kind: Kind,
        actor: String,
        event: CommandTarget,
    ) -> Result<Value, ApiError>;
}
pub(super) struct ExistingRuntime(pub DeploymentImpl);

pub(super) async fn accepted_question_command(
    pool: &SqlitePool,
    target: &Target,
    question: &str,
) -> Result<Uuid, ApiError> {
    Ok(sqlx::query_scalar(concat!(
        include_str!("../../../db/src/models/question_commands.sql"),
        "SELECT command_id FROM question_commands
          WHERE agent_run_id=? AND question_id=? AND session_id=? AND delivery_status='delivered'
          ORDER BY command_row DESC LIMIT 1",
    ))
    .bind(target.agent_run_id)
    .bind(question)
    .bind(target.session_id)
    .fetch_one(pool)
    .await?)
}

pub(super) fn identity(operation: Uuid, key: String) -> agent_runs::AgentRunControlIdentity {
    agent_runs::AgentRunControlIdentity {
        command_id: operation,
        correlation_id: operation,
        idempotency_key: key,
        created_at: chrono::Utc::now(),
    }
}

#[async_trait]
impl RuntimeActions for ExistingRuntime {
    fn deployment(&self) -> Option<&DeploymentImpl> {
        Some(&self.0)
    }
    async fn decide_approval(
        &self,
        target: Target,
        operation: Uuid,
        approval: String,
        approved: bool,
        reason: Option<String>,
        event: CommandTarget,
    ) -> Result<Value, ApiError> {
        let state = agent_runs::dispatch_control_for_input(
            &self.0,
            target.agent_run_id,
            identity(operation, format!("mcp:{operation}")),
            AgentRunPortCommand::ResolveApproval {
                approval_id: approval,
                approved,
                reason,
            },
            event,
        )
        .await?
        .0
        .into_data();
        Ok(
            json!({"command_id":operation,"decision_accepted":true,"decision_confirmed":false,
            "tool_execution_complete":null,"tool_execution_status":"not_observed","state":state}),
        )
    }

    async fn dev_server_status(&self, project: Uuid, workspace: Uuid) -> Result<Value, ApiError> {
        crate::routes::workspaces::dev_server::status(&self.0, project, workspace).await
    }

    async fn dev_server(
        &self,
        project: Uuid,
        workspace: Uuid,
        start: bool,
        deadline: tokio::time::Instant,
    ) -> Result<(&'static str, Value), ApiError> {
        use crate::routes::workspaces::dev_server::{Confirmation, request_change};
        let change = request_change(&self.0, project, workspace, start).await?;
        Ok(operations::confirm(deadline, || async {
            match change.observe(&self.0).await {
                (Confirmation::Reached, value) => Observation::Reached(value),
                (Confirmation::Pending, value) => Observation::Pending(value),
                (Confirmation::Unconfirmed, value) => Observation::Unconfirmed(value),
                (Confirmation::Failed, value) => Observation::Failed(value),
            }
        })
        .await)
    }

    async fn archive_scripts_settled(&self, workspace: Uuid) -> Result<bool, ApiError> {
        use services::services::container::ContainerService;
        Ok(self.0.container().scripts_settled(workspace).await?)
    }

    async fn cancel(
        &self,
        run: Uuid,
        request: agent_runs::CancelAgentRunRequest,
    ) -> Result<(), ApiError> {
        // Cancellation has its own Attempt fence and must not wait behind
        // pending approvals, answers or instructions on the Session lock.
        agent_runs::dispatch_cancel(&self.0, run, request).await
    }

    async fn goal(
        &self,
        target: Target,
        operation: Uuid,
        action: super::goals::Action,
        revision: String,
    ) -> Result<Value, ApiError> {
        super::goals::dispatch(&self.0, target, operation, action, revision).await
    }

    async fn prepare_change(&self, target: &Target, kind: Change) -> Result<Change, ApiError> {
        if let Change::Continue(overrides) = &kind {
            let pool = &self.0.db().pool;
            let saved = sessions::executor_config::read_executor_config(pool, target.session_id)
                .await?
                .ok_or_else(|| {
                    ApiError::Conflict("Stored Session configuration unavailable".into())
                })?;
            let workspace = Workspace::find_by_id(pool, target.workspace_id)
                .await?
                .ok_or_else(|| ApiError::Conflict("Workspace missing".into()))?;
            let remote =
                db::models::workspace_assignment::Assignment::is_remote(pool, target.workspace_id)
                    .await?;
            let path = if remote {
                crate::routes::workspaces::remote::execution_path(&self.0, &workspace).await?
            } else {
                workspace
                    .container_ref
                    .ok_or_else(|| ApiError::Conflict("Workspace path unavailable".into()))?
            };
            let path = path.as_str();
            let model_continuation = if overrides.model_id.is_some() {
                Some(Box::new(
                    sessions::ModelContinuation::check(
                        pool,
                        target.session_id,
                        &saved,
                        std::path::Path::new(path),
                    )
                    .await?,
                ))
            } else {
                None
            };
            let config = if remote {
                sessions::executor_config::apply_remote_overrides(
                    pool,
                    target.workspace_id,
                    &saved,
                    overrides,
                )
                .await?
            } else {
                sessions::executor_config::apply_next_run_overrides(
                    &saved,
                    overrides,
                    std::path::Path::new(path),
                )
                .await?
            };
            let session = Session::find_by_id(pool, target.session_id)
                .await?
                .ok_or_else(|| ApiError::Conflict("Session missing".into()))?;
            sessions::validate_queued_follow_up_profile(pool, &session, &config, None)
                .await.map_err(|_| ApiError::BadRequest(
                    "The Session provider and runtime profile are fixed. A native-adopted Session supports mode-only changes supported by its provider; use a new Session to change other bound settings.".into()
                ))?;
            return Ok(Change::PreparedContinue(config, model_continuation));
        }
        Ok(kind)
    }

    async fn change(
        &self,
        target: Target,
        operation: Uuid,
        prompt: String,
        kind: Change,
    ) -> Result<Value, ApiError> {
        let pool = &self.0.db().pool;
        match kind {
            Change::Steer => {
                let _guard = self
                    .0
                    .queued_message_service()
                    .lock_session(target.session_id)
                    .await;
                validate_run(pool, &target, false).await?;
                let _ = agent_runs::dispatch_control(
                    &self.0,
                    target.agent_run_id,
                    identity(operation, format!("mcp:{operation}")),
                    AgentRunPortCommand::Steer { content: prompt },
                )
                .await?;
                Ok(
                    json!({"run_id":target.agent_run_id,"session_id":target.session_id,"command_id":operation,"instruction_accepted":true}),
                )
            }
            Change::Continue(_) => Err(ApiError::BadRequest(
                "Continuation settings were not prepared".into(),
            )),
            Change::PreparedContinue(executor_config, model_continuation) => {
                let session = Session::find_by_id(pool, target.session_id)
                    .await?
                    .ok_or_else(|| ApiError::Conflict("Session missing".into()))?;
                let accepted_config = executor_config.clone();
                let result = sessions::follow_up_checked(
                    self.0.clone(),
                    session,
                    sessions::CreateFollowUpAttempt {
                        graph_snapshot_id: None,
                        prompt,
                        selected_skills: None,
                        executor_config,
                        resume_session_id: None,
                        resume_scope_path: None,
                    },
                    Some((
                        target.agent_run_id,
                        (!target.project_id.is_nil()).then_some(target.project_id),
                    )),
                    model_continuation.map(|prepared| *prepared),
                )
                .await?
                .0
                .into_data()
                .ok_or_else(|| ApiError::Conflict("Continuation receipt unavailable".into()))?;
                Ok(
                    json!({"run_id":result.agent_run_id,"session_id":target.session_id,"execution_accepted":true,"conversation":"existing_session","executor_config":accepted_config,"provider_settings_verified":false}),
                )
            }
        }
    }
    async fn answer(
        &self,
        target: Target,
        operation: Uuid,
        question: String,
        answer: String,
        kind: Kind,
        actor: String,
        event: CommandTarget,
    ) -> Result<Value, ApiError> {
        let accepted_command = match kind {
            Kind::AsyncSpecification => {
                let session = Session::find_by_id(&self.0.db().pool, target.session_id)
                    .await?
                    .ok_or_else(|| ApiError::Conflict("Session missing".into()))?;
                sessions::questions::answer(
                    &self.0,
                    session,
                    sessions::questions::AnswerAgentQuestion {
                        request_id: operation,
                        question_id: question.clone(),
                        answer,
                        retry_of: event.retry_of,
                    },
                    &actor,
                )
                .await?;
                // A direct UI answer can win the race with identical content.
                // Report its actual durable command, not this remote receipt ID.
                accepted_question_command(&self.0.db().pool, &target, &question).await?
            }
            Kind::BlockingSpecification => {
                // dispatch_control owns the same lock and unanswered-state check
                // for both direct UI input and MCP input.
                let _ = agent_runs::dispatch_control_for_input(
                    &self.0,
                    target.agent_run_id,
                    identity(operation, format!("mcp:{operation}")),
                    AgentRunPortCommand::SubmitInput {
                        input_id: question,
                        content: answer,
                    },
                    event,
                )
                .await?;
                operation
            }
            Kind::Approval => {
                return Err(ApiError::Forbidden(
                    "Use decide_approval for execution decisions".into(),
                ));
            }
        };
        Ok(
            json!({"run_id":target.agent_run_id,"session_id":target.session_id,"command_id":accepted_command,"reused_answer":accepted_command!=operation,"answer_accepted":true}),
        )
    }
}

/// Verify parent IDs and current lifecycle without invoking a model. The real
/// dispatch adapter repeats this under its existing Session lock.
pub(super) async fn validate_run(
    pool: &SqlitePool,
    target: &Target,
    terminal: bool,
) -> Result<(), ApiError> {
    validate_target(pool, target, terminal, ControlTarget::Interactive).await
}

pub(super) async fn validate_approval_target(
    pool: &SqlitePool,
    target: &Target,
) -> Result<(), ApiError> {
    // Execution-only workspaces have legitimate provider approvals too. The
    // shared UI dispatcher validates the live execution owner before dispatch.
    validate_target(pool, target, false, ControlTarget::Approval).await
}

pub(super) async fn validate_live_goal_resume(
    pool: &SqlitePool,
    target: &Target,
) -> Result<(), ApiError> {
    validate_target(pool, target, false, ControlTarget::ResumeGoal).await
}

pub(super) async fn validate_cancel(
    pool: &SqlitePool,
    target: &Target,
    force: bool,
) -> Result<(), ApiError> {
    validate_target(pool, target, false, ControlTarget::Cancel { force }).await
}

enum ControlTarget {
    Cancel { force: bool },
    Interactive,
    Approval,
    ResumeGoal,
}

async fn validate_target(
    pool: &SqlitePool,
    target: &Target,
    terminal: bool,
    control: ControlTarget,
) -> Result<(), ApiError> {
    let owners:Vec<Uuid>=sqlx::query_scalar("SELECT l.project_id FROM local_workspace_links l JOIN local_issues i ON i.id=l.issue_id AND i.project_id=l.project_id WHERE l.workspace_id=?1 UNION SELECT project_id FROM integration_runs WHERE workspace_id=?1")
        .bind(target.workspace_id).fetch_all(pool).await?;
    if owners.as_slice() != target.project().as_slice() {
        return Err(ApiError::Conflict("Workspace membership changed".into()));
    }
    let row=sqlx::query("SELECT r.id,r.workspace_id,r.status,s.workspace_id AS session_workspace FROM agent_runs r JOIN sessions s ON s.id=r.session_id WHERE r.session_id=? ORDER BY r.created_at DESC,r.rowid DESC LIMIT 1")
        .bind(target.session_id).fetch_optional(pool).await?.ok_or_else(||ApiError::Conflict("Session has no current run".into()))?;
    if row.try_get::<Uuid, _>("id")? != target.agent_run_id
        || row.try_get::<Uuid, _>("workspace_id")? != target.workspace_id
        || row.try_get::<Uuid, _>("session_workspace")? != target.workspace_id
    {
        return Err(ApiError::Conflict(
            "Run selection is stale or does not belong to this Session and Workspace".into(),
        ));
    }
    services::services::remote_workspace::check_command(pool, target.agent_run_id)
        .await
        .map_err(crate::routes::workspaces::remote::conflict)?;
    let status: AgentRunStatus = row.try_get("status")?;
    if status.is_terminal() != terminal
        || (status == AgentRunStatus::Cancelling
            && !matches!(control, ControlTarget::Cancel { .. }))
    {
        return Err(ApiError::Conflict(
            "Run lifecycle changed; refresh before choosing steering or continuation".into(),
        ));
    }
    let workspace = Workspace::find_by_id(pool, target.workspace_id)
        .await?
        .ok_or_else(|| ApiError::Conflict("Workspace missing".into()))?;
    match control {
        // Execution owners retain ordinary stop admission. Force only acts on
        // a Host after its exact Attempt's cancellation was already accepted.
        ControlTarget::Approval | ControlTarget::Cancel { force: true } => {}
        ControlTarget::ResumeGoal if workspace.is_execution_only() => {
            let run = db::models::agent_runtime::AgentRunRecord::find(pool, target.agent_run_id)
                .await?
                .ok_or_else(|| ApiError::Conflict("Run missing".into()))?;
            if !services::services::workspace_usage::allows_wiki_control(
                pool,
                &workspace,
                &run.request_envelope,
                &super::goals::Action::Resume.command(),
            )
            .await
            .map_err(|e| ApiError::Conflict(e.to_string()))?
            {
                workspace.require_interactive()?;
            }
        }
        _ => workspace.require_interactive()?,
    }
    if workspace.archived {
        return Err(ApiError::Conflict("Workspace is archived".into()));
    }
    Ok(())
}

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    let mut tools = vec![
        definition::<SteerArgs>(
            "steer_run",
            "Give additional instructions to a running Run. Use answer_question to answer a specification question.",
        ),
        definition::<ContinueArgs>(
            "continue_session",
            "Continue the latest finished Run in the same Session and native conversation. Where supported, change the model, reasoning depth, or execution mode. Use start_session to change engines. TODO Issues allow REVIEW only. The response waits up to 30 seconds for the admission outcome and returns the next Run ID on acceptance. The Run completes separately. If unconfirmed, use get_operation with the original request_id and inspect the Session.",
        ),
        definition::<AnswerArgs>(
            "answer_question",
            "Answer a specification question retrieved with get_question. Use decide_approval for an execution approval request.",
        ),
    ];
    for tool in &mut tools {
        let mut value = serde_json::to_value(&*tool).expect("tool schema");
        value["annotations"] = json!({"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":true});
        value["_meta"] =
            json!({"securitySchemes":[{"type":"oauth2","scopes":["lvk:read","lvk:write"]}]});
        *tool = serde_json::from_value(value).expect("runtime tool schema");
    }
    tools
}
fn failure(error: ApiError) -> (&'static str, Value) {
    // validate_run has not dispatched a command. Its failure is terminal even
    // when the cause is a database outage rather than a state conflict.
    let diagnostic = super::errors::diagnostic(&error.into(), false);
    let code = match diagnostic.category {
        utils::mcp_error::Category::Conflict => "state_conflict",
        utils::mcp_error::Category::Permission => "permission_denied",
        _ => "target_validation_failed",
    };
    (
        "failed",
        json!({"code":code,"message":diagnostic.message,"error":diagnostic.value()}),
    )
}
fn follow_up_failure(message: &'static str) -> (&'static str, Value) {
    let error = super::errors::rejection_with_message(Category::Conflict, message);
    let diagnostic = super::errors::diagnostic(&error, false);
    (
        "failed",
        json!({"code":"follow_up_rejected","message":diagnostic.message,
            "error":diagnostic.value(),"execution_accepted":false}),
    )
}

fn dispatch_failure() -> (&'static str, Value) {
    // The domain may have accepted a command before a later state read failed.
    // A typed API error alone does not prove that no side effect occurred.
    (
        "uncertain",
        json!({"code":"dispatch_outcome_unavailable","message":"Inspect the operation, Session and command delivery before any new request"}),
    )
}
fn text(value: &str) -> anyhow::Result<()> {
    ensure!(
        !value.trim().is_empty() && value.len() <= 32000,
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Validation,
            "Instruction or answer must contain 1–32000 bytes"
        )
    );
    Ok(())
}
fn runtime(remote: &Remote) -> anyhow::Result<Arc<dyn RuntimeActions>> {
    remote
        .runtime
        .clone()
        .ok_or_else(|| super::errors::rejection(Category::Unavailable))
}

pub(super) async fn call(
    remote: &Remote,
    principal: &Principal,
    name: &str,
    input: Value,
) -> anyhow::Result<Value> {
    ensure!(
        principal.allows("lvk:read") && principal.allows("lvk:write"),
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Permission,
            "Read and write permissions required"
        )
    );
    let dispatch = runtime(remote)?;
    let owned = remote.clone();
    let actor = remote.principal_key(principal);
    let receipt = if name == "answer_question" {
        let args: AnswerArgs = arguments(input.clone())?;
        text(&args.answer)?;
        ensure!(
            args.kind != Kind::Approval,
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Permission,
                "Specification answers cannot grant execution permission; use decide_approval"
            )
        );
        ensure!(
            !args.question_id.is_empty() && args.question_id.len() <= 1000,
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "Invalid question ID"
            )
        );
        remote
            .require_runtime_workspace(args.target.project_id, args.target.workspace_id)
            .await?;
        remote.operations().submit(actor.clone(),args.request_id,args.target.project(),name.into(),input,json!({"workspace_id":args.target.workspace_id,"session_id":args.target.session_id,"agent_run_id":args.target.agent_run_id,"question_id":args.question_id}),move |operation| async move {
            if let Err(error)=validate_run(&owned.pool,&args.target,false).await {return failure(error);}
            let pending=owned.pending_questions(args.target.project_id,args.target.workspace_id,args.target.session_id).await;
            let Ok((issue,questions))=pending else {return ("failed",json!({"code":"question_state_unavailable"}));};
            let question = questions.iter().find(|q|q.id==args.question_id && q.run==args.target.agent_run_id && q.kind==args.kind && q.revision()==args.expected_revision && q.retry_of==args.retry_of && q.delivery_status.as_deref()!=Some("in_progress"));
            let Some(question) = question else {
                return ("failed",json!({"code":"question_conflict","message":"Question changed, in progress, delivered or expired. Refresh get_question and check delivery before explicitly retrying with retry_of."}));
            };
            if args.kind == Kind::BlockingSpecification && question.event_id.is_none() {
                return ("failed",json!({"code":"question_identity_unavailable"}));
            }
            let event = CommandTarget{event:question.event_id,retry_of:args.retry_of,..Default::default()};
            let url=owned.workspace_link(args.target.project(),issue,args.target.workspace_id);
            match dispatch.answer(args.target,operation,args.question_id,args.answer,args.kind,format!("mcp:{actor}"),event).await {
                Ok(mut value)=>{value["url"]=json!(url);("succeeded",value)},
                // A provider rejection can also surface as BadRequest. Only
                // classify validation errors before durable admission.
                Err(error) => match sqlx::query_scalar::<_,bool>(
                    "SELECT EXISTS(SELECT 1 FROM agent_run_commands WHERE command_id=? AND delivery_attempts>0)"
                ).bind(operation).fetch_one(&owned.pool).await {
                    Ok(true) => ("uncertain",json!({"code":"answer_delivery_unconfirmed","command_id":operation,"message":"Delivery unconfirmed. Repeating may duplicate delivery. Inspect get_question and the Session first."})),
                    Ok(false) => match error {
                        ApiError::Conflict(_) => ("failed",json!({"code":"question_conflict","message":"Response rejected. Refresh get_question to check the current request and previous delivery."})),
                        ApiError::BadRequest(_) => ("failed",json!({"code":"target_validation_failed","message":"Invalid answer. Check the format and include an answer for every question in get_question."})),
                        other => failure(other),
                    },
                    Err(_) => dispatch_failure(),
                },
            }
        }).await?
    } else {
        let (target, request_id, prompt, kind) = match name {
            "steer_run" => {
                let args: SteerArgs = arguments(input.clone())?;
                (args.target, args.request_id, args.prompt, Change::Steer)
            }
            "continue_session" => {
                let args: ContinueArgs = arguments(input.clone())?;
                (
                    args.target,
                    args.request_id,
                    args.prompt,
                    Change::Continue(args.overrides),
                )
            }
            _ => return Err(super::errors::rejection(Category::Validation)),
        };
        text(&prompt)?;
        let issue = remote
            .require_runtime_workspace(target.project_id, target.workspace_id)
            .await?;
        let project = target.project();
        let targets = json!({"workspace_id":target.workspace_id,"session_id":target.session_id,"agent_run_id":target.agent_run_id});
        let execute = move |operation| async move {
            if let Err(error) =
                validate_run(&owned.pool, &target, matches!(kind, Change::Continue(_))).await
            {
                return failure(error);
            }
            let kind = match dispatch.prepare_change(&target, kind).await {
                Ok(kind) => kind,
                Err(error) => {
                    let message = match &error {
                        ApiError::BadRequest(message) => message.as_str(),
                        _ => {
                            "Settings validation unavailable; inspect Session settings before retrying"
                        }
                    };
                    return (
                        "failed",
                        json!({"code":"configuration_rejected","message":message,"execution_accepted":false}),
                    );
                }
            };
            let url = owned.workspace_link(target.project(), issue, target.workspace_id);
            match dispatch.change(target, operation, prompt, kind).await {
                Ok(mut value) => {
                    value["url"] = json!(url);
                    ("succeeded", value)
                }
                Err(error) if super::errors::is_todo_run_rejection(&error) => {
                    super::errors::todo_run_rejection()
                }
                Err(ApiError::FollowUpRejected(rejection)) => follow_up_failure(rejection),
                Err(_error) => dispatch_failure(),
            }
        };
        if name == "continue_session" {
            return remote
                .submit_confirmed(
                    &actor,
                    request_id,
                    project,
                    name,
                    input,
                    targets,
                    move |id, _| execute(id),
                )
                .await;
        }
        remote
            .operations()
            .submit(
                actor,
                request_id,
                project,
                name.into(),
                input,
                targets,
                execute,
            )
            .await?
    };
    Ok(remote.receipt_value(receipt))
}
