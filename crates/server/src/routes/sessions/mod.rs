mod agent_run;
pub(crate) use agent_run::{AgentRunDispatch, has_active_agent_run_for_workspace};
pub(crate) mod executor_config;
mod native_history;
pub mod questions;
pub mod queue;
pub mod setup_gate;

use std::path::{Path, PathBuf};

use axum::{
    Extension, Json, Router,
    extract::{Query, State},
    middleware::from_fn_with_state,
    response::Json as ResponseJson,
    routing::{get, post},
};
use chrono::{Duration, Utc};
use db::models::{
    coding_agent_turn::ResumableAgentSession,
    execution_process::{ExecutionProcess, ExecutionProcessRunReason, ExecutionProcessView},
    requests::UpdateSession,
    session::{CreateSession, Session, SessionError},
    workspace::{Workspace, WorkspaceError},
    workspace_repo::WorkspaceRepo,
};
use deployment::Deployment;
use executors::{
    actions::SelectedSkill,
    profile::ExecutorConfig,
    runtime::{AgentRunIntent, AgentRunPortSnapshot, ProviderSessionReference, RunAttemptMode},
};
pub use native_history::{
    NativeAgentSessionPreview, NativeSessionDiscoveryState, NativeSessionPreviewEntry,
};
use serde::Deserialize;
use services::services::container::ContainerService;
use ts_rs::TS;
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{
    DeploymentImpl, error::ApiError, middleware::load_session_middleware,
    routes::workspaces::execution::RunScriptError,
};

#[derive(Debug, Deserialize)]
pub struct SessionQuery {
    pub workspace_id: Uuid,
}

#[derive(Debug, Deserialize)]
pub struct ResumableAgentSessionQuery {
    pub scope_path: Option<String>,
    pub executor: String,
    pub days: Option<i64>,
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct NativeAgentSessionPreviewQuery {
    pub scope_path: Option<String>,
    pub executor: String,
    pub session_id: String,
    pub turns: Option<i64>,
}

#[derive(Debug, Deserialize, TS)]
pub struct CreateSessionRequest {
    pub workspace_id: Uuid,
    pub executor: Option<String>,
    pub name: Option<String>,
}

pub async fn get_sessions(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<SessionQuery>,
) -> Result<ResponseJson<ApiResponse<Vec<Session>>>, ApiError> {
    let pool = &deployment.db().pool;
    let sessions = Session::find_by_workspace_id(pool, query.workspace_id).await?;
    Ok(ResponseJson(ApiResponse::success(sessions)))
}

pub async fn get_session(
    Extension(session): Extension<Session>,
) -> Result<ResponseJson<ApiResponse<Session>>, ApiError> {
    Ok(ResponseJson(ApiResponse::success(session)))
}

pub async fn get_resumable_agent_sessions(
    Query(query): Query<ResumableAgentSessionQuery>,
) -> Result<ResponseJson<ApiResponse<Vec<ResumableAgentSession>>>, ApiError> {
    let days = query.days.unwrap_or(3).clamp(1, 30);
    let limit = query.limit.unwrap_or(10).clamp(1, 50);
    let since = Utc::now() - Duration::days(days);
    let executor = query.executor.trim();
    let Some(scope_path) = native_history_scope_path(query.scope_path.as_deref()) else {
        return Ok(ResponseJson(ApiResponse::success(Vec::new())));
    };

    // The resume picker intentionally reflects the agent's native history only.
    // The selected agent and its exact working directory are the complete
    // lookup context; Vibe workspace/session state must not affect the result.
    let sessions = native_history::list_native_resumable_agent_sessions(
        executor,
        since,
        limit as usize,
        &[scope_path],
        false,
    );

    Ok(ResponseJson(ApiResponse::success(sessions)))
}

pub async fn get_native_session_discovery_state(
    Query(query): Query<ResumableAgentSessionQuery>,
) -> Result<ResponseJson<ApiResponse<NativeSessionDiscoveryState>>, ApiError> {
    Ok(ResponseJson(ApiResponse::success(
        native_history::native_session_discovery_state(query.executor.trim()),
    )))
}

pub async fn get_native_agent_session_preview(
    Query(query): Query<NativeAgentSessionPreviewQuery>,
) -> Result<ResponseJson<ApiResponse<Option<NativeAgentSessionPreview>>>, ApiError> {
    let turn_limit = query
        .turns
        .unwrap_or(native_history::DEFAULT_NATIVE_SESSION_PREVIEW_TURNS as i64);
    let turn_limit = turn_limit.clamp(1, native_history::MAX_NATIVE_SESSION_PREVIEW_TURNS as i64);
    let Some(scope_path) = native_history_scope_path(query.scope_path.as_deref()) else {
        return Ok(ResponseJson(ApiResponse::success(None)));
    };

    let preview = native_history::get_native_agent_session_preview(
        query.executor.trim(),
        &query.session_id,
        turn_limit as usize,
        &[scope_path],
        false,
    );

    Ok(ResponseJson(ApiResponse::success(preview)))
}

fn native_history_scope_path(scope_path: Option<&str>) -> Option<PathBuf> {
    scope_path
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

pub async fn create_session(
    State(deployment): State<DeploymentImpl>,
    Json(payload): Json<CreateSessionRequest>,
) -> Result<ResponseJson<ApiResponse<Session>>, ApiError> {
    let pool = &deployment.db().pool;

    // Verify workspace exists
    let _workspace = Workspace::find_by_id(pool, payload.workspace_id)
        .await?
        .ok_or(ApiError::Workspace(WorkspaceError::ValidationError(
            "Workspace not found".to_string(),
        )))?;
    _workspace.require_interactive()?;
    if db::models::workspace_assignment::Assignment::is_remote(pool, payload.workspace_id).await? {
        services::services::remote_workspace::active(pool, payload.workspace_id)
            .await
            .map_err(crate::routes::workspaces::remote::conflict)?;
    }

    let session = Session::create(
        pool,
        &CreateSession {
            executor: payload.executor,
            name: payload.name,
        },
        Uuid::new_v4(),
        payload.workspace_id,
    )
    .await?;

    Ok(ResponseJson(ApiResponse::success(session)))
}

pub async fn update_session(
    Extension(session): Extension<Session>,
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<UpdateSession>,
) -> Result<ResponseJson<ApiResponse<Session>>, ApiError> {
    let pool = &deployment.db().pool;

    Session::update(pool, &session, request.name.as_deref()).await?;

    let updated = Session::find_by_id(pool, session.id)
        .await?
        .ok_or(ApiError::Session(SessionError::NotFound))?;

    Ok(ResponseJson(ApiResponse::success(updated)))
}

#[derive(Debug, Deserialize, TS)]
pub struct CreateFollowUpAttempt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub graph_snapshot_id: Option<String>,
    pub prompt: String,
    #[serde(default)]
    #[ts(optional)]
    pub selected_skills: Option<Vec<SelectedSkill>>,
    pub executor_config: ExecutorConfig,
    #[serde(default)]
    #[ts(optional)]
    pub resume_session_id: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub resume_scope_path: Option<String>,
}

pub(crate) async fn validate_queued_follow_up_profile(
    pool: &sqlx::SqlitePool,
    session: &Session,
    executor_config: &ExecutorConfig,
    selected_skills: Option<&Vec<SelectedSkill>>,
) -> Result<(), ApiError> {
    let provider = agent_run::direct_provider(executor_config)?;
    agent_run::validate_session_executor(pool, session, executor_config).await?;
    let runtime_profile_id = executor_config.profile_id().cache_key();
    agent_run::validate_session_provider_binding(
        pool,
        session.id,
        (provider, &runtime_profile_id),
        None,
        executor_config,
        selected_skills,
        None,
    )
    .await
}

pub async fn follow_up(
    Extension(session): Extension<Session>,
    State(deployment): State<DeploymentImpl>,
    Json(payload): Json<CreateFollowUpAttempt>,
) -> Result<ResponseJson<ApiResponse<AgentRunPortSnapshot>>, ApiError> {
    follow_up_checked(deployment, session, payload, None, None).await
}

pub(crate) const FOLLOW_UP_QUEUE_EXISTS: &str = "Resume or clear the follow-up queue first.";

#[derive(Clone)]
pub(crate) struct ModelContinuation {
    cwd: PathBuf,
    reference: ProviderSessionReference,
}

impl ModelContinuation {
    pub(crate) async fn check(
        pool: &sqlx::SqlitePool,
        session_id: Uuid,
        config: &ExecutorConfig,
        cwd: &Path,
    ) -> Result<Self, ApiError> {
        let provider = agent_run::direct_provider(config)?;
        let reference = agent_run::latest_provider_session(
            pool,
            session_id,
            provider,
            &config.profile_id().cache_key(),
        )
        .await?;
        let Some(reference) = reference.filter(|reference| {
            reference.provider_id == provider.id()
                && !agent_run::is_native_adopted(reference)
                && executors::executors::provider_adapter::validate_native_session_id(
                    provider,
                    &reference.provider_session_id,
                )
                .is_ok()
        }) else {
            return Err(ApiError::BadRequest(
                "Model overrides require an existing native conversation bound to this runtime profile. Native-adopted Sessions allow mode-only changes.".into(),
            ));
        };
        Ok(Self {
            cwd: cwd.to_path_buf(),
            reference,
        })
    }

    fn matches(&self, cwd: &Path, reference: Option<&ProviderSessionReference>) -> bool {
        self.cwd == cwd
            && reference.is_some_and(|reference| {
                reference.provider_session_id == self.reference.provider_session_id
                    && reference.provider_id == self.reference.provider_id
                    && reference.runtime_profile_id == self.reference.runtime_profile_id
                    && !agent_run::is_native_adopted(reference)
            })
    }
}

/// The remote caller pins the terminal run it intends to continue. Verify that
/// selection under the existing lock shared with direct UI follow-ups.
pub(crate) async fn follow_up_checked(
    deployment: DeploymentImpl,
    session: Session,
    payload: CreateFollowUpAttempt,
    expected_run: Option<(Uuid, Option<Uuid>)>,
    model_continuation: Option<ModelContinuation>,
) -> Result<ResponseJson<ApiResponse<AgentRunPortSnapshot>>, ApiError> {
    let _queue_lock = deployment
        .queued_message_service()
        .lock_session(session.id)
        .await;
    if deployment.queued_message_service().has_queued(session.id) {
        return Err(ApiError::FollowUpRejected(FOLLOW_UP_QUEUE_EXISTS));
    }
    if let Some((expected, project)) = expected_run {
        if let Some(project) = project {
            let belongs: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM local_workspace_links l JOIN local_issues i ON i.id=l.issue_id AND i.project_id=l.project_id WHERE l.workspace_id=? AND l.project_id=?)").bind(session.workspace_id).bind(project).fetch_one(&deployment.db().pool).await?;
            if !belongs {
                return Err(ApiError::FollowUpRejected(
                    "Workspace is no longer in this Project",
                ));
            }
        }
        let latest: Option<(Uuid, String)> = sqlx::query_as("SELECT id,status FROM agent_runs WHERE session_id=? ORDER BY created_at DESC,rowid DESC LIMIT 1")
            .bind(session.id).fetch_optional(&deployment.db().pool).await?;
        if !latest.is_some_and(|(id, status)| {
            id == expected
                && matches!(
                    status.as_str(),
                    "succeeded" | "failed" | "cancelled" | "crashed" | "audit_failed"
                )
        }) {
            return Err(ApiError::FollowUpRejected(
                "Session changed; select its latest finished run before continuing",
            ));
        }
    }
    let agent_run = prepare_coding_agent_execution_for_session(
        &deployment,
        session,
        payload,
        agent_run::AgentRunDispatch::Immediate,
        model_continuation,
        false,
    )
    .await?;

    Ok(ResponseJson(ApiResponse::success(agent_run)))
}

pub async fn start_coding_agent_execution_for_session(
    deployment: &DeploymentImpl,
    session: Session,
    prompt: String,
    selected_skills: Option<Vec<SelectedSkill>>,
    executor_config: ExecutorConfig,
    resume_session_id: Option<String>,
    resume_scope_path: Option<String>,
) -> Result<AgentRunPortSnapshot, ApiError> {
    prepare_coding_agent_execution_for_session(
        deployment,
        session,
        CreateFollowUpAttempt {
            graph_snapshot_id: None,
            prompt,
            selected_skills,
            executor_config,
            resume_session_id,
            resume_scope_path,
        },
        agent_run::AgentRunDispatch::Immediate,
        None,
        false,
    )
    .await
}

pub(crate) async fn reserve_coding_agent_execution_for_session(
    deployment: &DeploymentImpl,
    session: Session,
    prompt: String,
    selected_skills: Option<Vec<SelectedSkill>>,
    executor_config: ExecutorConfig,
    resume_session_id: Option<String>,
    resume_scope_path: Option<String>,
) -> Result<AgentRunPortSnapshot, ApiError> {
    prepare_coding_agent_execution_for_session(
        deployment,
        session,
        CreateFollowUpAttempt {
            graph_snapshot_id: None,
            prompt,
            selected_skills,
            executor_config,
            resume_session_id,
            resume_scope_path,
        },
        agent_run::AgentRunDispatch::Reserved,
        None,
        false,
    )
    .await
}

pub(crate) async fn prepare_coding_agent_execution_for_session(
    deployment: &DeploymentImpl,
    session: Session,
    payload: CreateFollowUpAttempt,
    dispatch: agent_run::AgentRunDispatch,
    model_continuation: Option<ModelContinuation>,
    literal_goal: bool,
) -> Result<AgentRunPortSnapshot, ApiError> {
    let CreateFollowUpAttempt {
        graph_snapshot_id,
        prompt,
        selected_skills,
        executor_config,
        resume_session_id,
        resume_scope_path,
    } = payload;
    if let Some(id) = &graph_snapshot_id {
        services::services::graph_consultation::snapshot_path(
            &deployment.db().pool,
            session.workspace_id,
            &executor_config,
            id,
        )
        .await
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    }
    let literal_input =
        executors::env::is_literal_input(literal_goal, graph_snapshot_id.as_deref(), None);
    executors::executors::provider_adapter::validate_goal_prompt(
        &executor_config,
        &prompt,
        literal_input.then_some(prompt.as_str()),
    )
    .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let pool = &deployment.db().pool;

    let workspace = Workspace::find_by_id(pool, session.workspace_id)
        .await?
        .ok_or(ApiError::Workspace(WorkspaceError::ValidationError(
            "Workspace not found".to_string(),
        )))?;

    tracing::info!("{:?}", workspace);

    if agent_run::has_active_agent_run_for_session(pool, session.id).await? {
        return Err(ApiError::BadRequest(
            "A coding agent is already running for this session. Queue the follow-up instead."
                .to_string(),
        ));
    }

    let provider = agent_run::direct_provider(&executor_config)?;
    let workspace_path =
        crate::routes::workspaces::remote::execution_path(deployment, &workspace).await?;

    agent_run::validate_session_executor(pool, &session, &executor_config).await?;
    let runtime_profile_id = executor_config.profile_id().cache_key();
    let resume_scope_path = resume_scope_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    let has_explicit_resume = resume_session_id
        .as_deref()
        .is_some_and(|session_id| !session_id.trim().is_empty());
    if has_explicit_resume && resume_scope_path.is_none() {
        return Err(ApiError::BadRequest(
            "Native session adoption requires the exact working directory scope".to_string(),
        ));
    }
    if let (Some(session_id), Some(scope_path)) =
        (resume_session_id.as_deref(), resume_scope_path.as_deref())
    {
        agent_run::validate_native_resume_identity(provider, session_id, scope_path)?;
    }
    let explicit_provider_session = agent_run::explicit_provider_session(
        provider,
        &runtime_profile_id,
        resume_session_id.as_deref(),
        Utc::now(),
    )
    .map(|reference| {
        agent_run::native_adoption_reference(
            reference,
            &executor_config,
            selected_skills.as_ref(),
            Path::new(&workspace_path),
            resume_scope_path.as_deref(),
        )
    });
    agent_run::validate_session_provider_binding(
        pool,
        session.id,
        (provider, &runtime_profile_id),
        explicit_provider_session.as_ref(),
        &executor_config,
        selected_skills.as_ref(),
        Some(Path::new(&workspace_path)),
    )
    .await?;
    let provider_session = match explicit_provider_session {
        Some(reference) => Some(reference),
        None => {
            agent_run::latest_provider_session(pool, session.id, provider, &runtime_profile_id)
                .await?
        }
    };

    if let Some(expected) = model_continuation
        && !expected.matches(Path::new(&workspace_path), provider_session.as_ref())
    {
        return Err(ApiError::FollowUpRejected(
            "Workspace path or native conversation changed; inspect the Session before continuing",
        ));
    }

    // The saved-Goal UI action and MCP adapter both use this exact command.
    // Never silently start a fresh provider thread when its binding is missing.
    if !literal_input && prompt.trim() == "/goal resume" && provider_session.is_none() {
        return Err(ApiError::Conflict(
            "Saved Goal resume requires an existing provider session binding".into(),
        ));
    }

    if has_explicit_resume && let Some(reference) = provider_session.as_ref() {
        agent_run::bind_provider_session(pool, session.id, reference).await?;
    }

    let (intent, mode) = if provider_session.is_some() {
        (
            AgentRunIntent::FollowUp,
            if resume_session_id
                .as_deref()
                .is_some_and(|session_id| !session_id.trim().is_empty())
            {
                RunAttemptMode::Resume
            } else {
                RunAttemptMode::Launch
            },
        )
    } else {
        (AgentRunIntent::Initial, RunAttemptMode::Launch)
    };
    let agent_run = agent_run::create_agent_run(
        deployment,
        &session,
        &workspace,
        workspace_path,
        agent_run::AgentRunLaunch {
            graph_snapshot_id,
            literal_goal,
            intent,
            mode,
            prompt,
            selected_skills,
            executor_config,
            provider_session,
        },
        dispatch,
    )
    .await?;

    // The composer acknowledges only the submitted draft snapshot. A delayed
    // launch must not delete a newer draft written while this request ran.

    Ok(agent_run)
}

pub(crate) async fn launch_reserved_coding_agent_execution(
    deployment: &DeploymentImpl,
    agent_run_id: Uuid,
) -> Result<AgentRunPortSnapshot, ApiError> {
    deployment
        .agent_run_port()
        .launch_reserved(agent_run_id)
        .await
        .map_err(agent_run::agent_run_port_error)
}

pub(crate) async fn fail_reserved_coding_agent_execution(
    deployment: &DeploymentImpl,
    agent_run_id: Uuid,
    message: String,
) -> Result<AgentRunPortSnapshot, ApiError> {
    deployment
        .agent_run_port()
        .fail_reserved(agent_run_id, message)
        .await
        .map_err(agent_run::agent_run_port_error)
}

pub async fn run_setup_script(
    Extension(session): Extension<Session>,
    State(deployment): State<DeploymentImpl>,
) -> Result<ResponseJson<ApiResponse<ExecutionProcessView, RunScriptError>>, ApiError> {
    let pool = &deployment.db().pool;

    let workspace = Workspace::find_by_id(pool, session.workspace_id)
        .await?
        .ok_or(ApiError::Workspace(WorkspaceError::ValidationError(
            "Workspace not found".to_string(),
        )))?;

    if ExecutionProcess::has_running_non_dev_server_processes_for_workspace(pool, workspace.id)
        .await?
    {
        return Ok(ResponseJson(ApiResponse::error_with_data(
            RunScriptError::ProcessAlreadyRunning,
        )));
    }

    crate::routes::workspaces::remote::execution_path(&deployment, &workspace).await?;

    let repos = WorkspaceRepo::find_repos_for_workspace(pool, workspace.id).await?;
    let executor_action = match deployment.container().setup_actions_for_repos(&repos) {
        Some(action) => action,
        None => {
            return Ok(ResponseJson(ApiResponse::error_with_data(
                RunScriptError::NoScriptConfigured,
            )));
        }
    };

    let execution_process = deployment
        .container()
        .start_execution(
            &workspace,
            &session,
            &executor_action,
            &ExecutionProcessRunReason::SetupScript,
        )
        .await?;

    Ok(ResponseJson(ApiResponse::success(
        ExecutionProcessView::from_process(execution_process),
    )))
}

pub fn router(deployment: &DeploymentImpl) -> Router<DeploymentImpl> {
    let session_id_router = Router::new()
        .route("/", get(get_session).put(update_session))
        .route(
            "/executor-config",
            get(executor_config::get_executor_config),
        )
        .route("/follow-up", post(follow_up))
        .route("/questions", get(questions::list))
        .route("/questions/answer", post(questions::submit))
        .route("/setup", post(run_setup_script))
        .layer(from_fn_with_state(
            deployment.clone(),
            load_session_middleware,
        ));

    let sessions_router = Router::new()
        .route("/", get(get_sessions).post(create_session))
        .route("/resumable", get(get_resumable_agent_sessions))
        .route("/resumable-status", get(get_native_session_discovery_state))
        .route("/native-preview", get(get_native_agent_session_preview))
        .nest("/{session_id}", session_id_router)
        .nest("/{session_id}/queue", queue::router(deployment));

    Router::new().nest("/sessions", sessions_router)
}

#[cfg(test)]
mod tests {
    use super::native_history_scope_path;

    #[test]
    fn native_history_scope_uses_only_the_explicit_working_directory() {
        let path = native_history_scope_path(Some("  F:/repo  ")).expect("scope path");

        assert_eq!(path.to_string_lossy(), "F:/repo");
    }

    #[test]
    fn native_history_scope_rejects_missing_or_blank_working_directory() {
        assert!(native_history_scope_path(None).is_none());
        assert!(native_history_scope_path(Some("  ")).is_none());
    }
}
