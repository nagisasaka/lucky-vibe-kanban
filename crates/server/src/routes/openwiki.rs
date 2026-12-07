//! Repository maintenance uses ordinary LVK workspace/session/AgentRun owners.
//! The shared durable pointer and OS lock fence writers across server restarts.
use db::models::repository_state::RepositoryMemoryStore;
pub(crate) mod completion;
pub mod management;
pub(crate) mod preparation;
mod project_context;
use std::{
    path::{Path as FsPath, PathBuf},
    time::Duration,
};

use anyhow::{Context, bail};
use axum::{
    Json,
    extract::{Path, State},
};
use db::models::{
    agent_runtime::AgentRunRecord,
    repo::Repo,
    session::{CreateSession, Session},
    workspace::Workspace,
    workspace_repo::{CreateWorkspaceRepo, WorkspaceRepo},
};
use deployment::Deployment;
use executors::{
    executors::BaseCodingAgent,
    profile::ExecutorConfig,
    runtime::{AgentRunPort, AgentRunPortError, AgentRunStatus},
};
use serde::Deserialize;
use services::services::{
    container::ContainerService,
    openwiki::{OpenWikiAdapter, completion::WriterPhase},
};
use sha2::{Digest, Sha256};
use ts_rs::TS;
use utils::{
    repository_memory::{
        RepositoryMemoryState, RepositoryWikiStatus, RepositoryWikiSyncScope, reject_symlinks,
    },
    response::ApiResponse,
};
use uuid::Uuid;

use crate::{DeploymentImpl, error::ApiError};

#[derive(Debug, Deserialize, TS)]
pub struct ConfigureRepositoryMemory {
    pub enabled: bool,
    pub target_branch: String,
    pub output_language: String,
}

#[derive(Debug, Default, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct SyncRepositoryMemory {
    /// Optional originating Project; omitted by repository-only and older clients.
    #[ts(optional)]
    pub project_id: Option<Uuid>,
    /// Review changes after this commit through the frozen integrated head.
    /// Omit to reconcile against the complete current source.
    pub from_commit: Option<String>,
    /// Explicit Initialize action; required to regenerate after user deletion.
    #[ts(optional)]
    pub initialize: Option<bool>,
}

fn api_error(error: impl std::fmt::Display) -> ApiError {
    ApiError::BadRequest(error.to_string())
}

pub(crate) fn instructions_digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

pub(crate) fn select_wiki_instructions(
    _root: &FsPath,
    saved: Option<&str>,
) -> anyhow::Result<String> {
    if let Some(saved) = saved {
        anyhow::ensure!(
            saved.len() <= 1024 * 1024,
            "OpenWiki instructions exceed size limit"
        );
        return Ok(saved.into());
    }
    Ok(include_str!("../../../../assets/openwiki-instructions.md").into())
}

pub(crate) fn validate_frozen_instructions(state: &RepositoryMemoryState) -> anyhow::Result<()> {
    match (
        &state.active_wiki_instructions,
        &state.active_wiki_instructions_digest,
    ) {
        (None, None) => Ok(()), // Legacy in-flight run.
        (Some(text), Some(digest)) if *digest == instructions_digest(text) => Ok(()),
        _ => anyhow::bail!("Frozen OpenWiki instructions do not match their checkpoint"),
    }
}

async fn repo(deployment: &DeploymentImpl, id: Uuid) -> Result<Repo, ApiError> {
    Repo::find_by_id(&deployment.db().pool, id)
        .await?
        .ok_or_else(|| api_error("Repository not found"))
}

pub async fn get_status(
    State(deployment): State<DeploymentImpl>,
    Path(id): Path<Uuid>,
) -> Result<Json<ApiResponse<RepositoryMemoryState>>, ApiError> {
    let (state, _) = status_snapshot(&deployment, id).await?;
    Ok(Json(ApiResponse::success(state)))
}

/// Keep the displayed freshness and the caller's source precondition tied to
/// the same observed HEAD. Reads never initialise or reconcile repository state.
pub(crate) async fn status_snapshot(
    deployment: &DeploymentImpl,
    id: Uuid,
) -> Result<(RepositoryMemoryState, Option<String>), ApiError> {
    let repo = repo(deployment, id).await?;
    let store = RepositoryMemoryStore::read_only_configured_for_repository(
        &deployment.db().pool,
        &repo.name,
        id,
    )
    .await?;
    let mut state = saved_state(&deployment.db().pool, &repo).await?;
    if let Some(store) = &store {
        state.coding_errors = store.coding_errors().await?;
    }
    let mut current_source = None;
    if let Some(branch) = &state.target_branch {
        let head = deployment.git().get_branch_oid(&repo.path, branch)?;
        let effective = select_wiki_instructions(&repo.path, state.wiki_instructions.as_deref())
            .map_err(api_error)?;
        state.wiki_instructions_pending = match &state.applied_wiki_instructions_digest {
            Some(digest) => *digest != instructions_digest(&effective),
            None => state.wiki_instructions.is_some(),
        };
        let exists = if state.generation_suppressed {
            !services::services::openwiki::management::generated_paths(&repo.path, &head)
                .map_err(api_error)?
                .is_empty()
        } else {
            services::services::openwiki::has_canonical_wiki(&repo.path, &head)
                .map_err(api_error)?
        };
        state.wiki_exists = exists;
        current_source = Some(head);
    }
    let pool = &deployment.db().pool;
    let result = match state.maintenance_workspace_id {
        Some(id) => Workspace::find_by_id(pool, id)
            .await?
            .and_then(|ws| ws.execution_owner)
            .and_then(|owner| owner.0.result),
        None => None,
    };
    let interrupted = match state.active_run_id {
        Some(id) => AgentRunRecord::find(pool, id)
            .await?
            .is_none_or(|run| run.status.is_terminal() || run.status == AgentRunStatus::Pending),
        None => {
            state.file_operation.is_some()
                || (state.active_source_commit.is_some() && state.bootstrap.is_none())
        }
    };
    state.status = if !state.enabled {
        RepositoryWikiStatus::Disabled
    } else if state.bootstrap.is_some() {
        RepositoryWikiStatus::Initializing
    } else if interrupted || (state.active_run_id.is_some() && state.error.is_some()) {
        RepositoryWikiStatus::Unconfirmed
    } else if state.active_run_id.is_some() {
        RepositoryWikiStatus::Reconciling
    } else if let Some(result) = result.filter(|result| result.error.is_some()) {
        state.error = result.error;
        RepositoryWikiStatus::Error
    } else if state.error.is_some() {
        RepositoryWikiStatus::Error
    } else if state.wiki_exists {
        RepositoryWikiStatus::Available
    } else {
        RepositoryWikiStatus::Uninitialized
    };
    Ok((state, current_source))
}

/// Main-repository viewing follows canonical generation state. Preserved human
/// files and INSTRUCTIONS alone must not resurrect a deleted/uninitialised Wiki.
pub(crate) async fn canonical_snapshot(
    deployment: &DeploymentImpl,
    id: Uuid,
) -> Result<services::services::wiki::WikiSnapshot, ApiError> {
    let repo = repo(deployment, id).await?;
    let (state, _) = status_snapshot(deployment, id).await?;
    if !state.enabled {
        return Err(api_error("OpenWiki disabled"));
    }
    if !state.wiki_exists {
        return Ok(services::services::wiki::WikiSnapshot {
            quality_warnings: None,
            exists: false,
            config: None,
            index: None,
            pages: Vec::new(),
        });
    }
    let mut snapshot = tokio::task::spawn_blocking(move || {
        services::services::wiki::openwiki::load_snapshot(&repo.path)
    })
    .await
    .map_err(api_error)?
    .map_err(api_error)?;
    snapshot.quality_warnings = Some(state.quality_warnings);
    Ok(snapshot)
}

pub async fn configure(
    State(deployment): State<DeploymentImpl>,
    Path(id): Path<Uuid>,
    Json(request): Json<ConfigureRepositoryMemory>,
) -> Result<Json<ApiResponse<RepositoryMemoryState>>, ApiError> {
    configure_checked(&deployment, id, request, None).await?;
    get_status(State(deployment), Path(id)).await
}
pub(crate) async fn saved_state(
    pool: &sqlx::SqlitePool,
    repo: &Repo,
) -> Result<RepositoryMemoryState, ApiError> {
    Ok(
        RepositoryMemoryStore::state_on(&mut *pool.acquire().await?, repo.id)
            .await?
            .unwrap_or_else(|| {
                RepositoryMemoryState::enabled_defaults(
                    workspace_manager::shared_resources::default_memory_target_branch(repo),
                )
            }),
    )
}

pub(crate) fn settings_token(state: &RepositoryMemoryState) -> String {
    instructions_digest(
        &serde_json::json!([state.enabled, state.target_branch, state.output_language]).to_string(),
    )
}
pub(crate) async fn configure_checked(
    deployment: &DeploymentImpl,
    id: Uuid,
    request: ConfigureRepositoryMemory,
    expected: Option<&str>,
) -> Result<(), ApiError> {
    let repo = repo(&deployment, id).await?;
    deployment
        .git()
        .get_branch_oid(&repo.path, &request.target_branch)?;
    if !services::services::wiki::is_valid_language_tag(&request.output_language) {
        return Err(api_error("Use a valid BCP 47 language code"));
    }
    let store = RepositoryMemoryStore::for_repository(&deployment.db().pool, &repo.name, repo.id)?;
    let _lock = store.try_lock()?;
    let mut state = saved_state(&deployment.db().pool, &repo).await?;
    if expected.is_some_and(|v| v != settings_token(&state)) {
        return Err(ApiError::Conflict("Wiki settings changed; reload".into()));
    }
    confirm_interrupted(&deployment, &repo, &store, &mut state, false)
        .await
        .map_err(api_error)?;
    if state.active_run_id.is_some()
        || state.active_source_commit.is_some()
        || state.bootstrap.is_some()
        || state.file_operation.is_some()
    {
        return Err(api_error(
            "Repository maintenance is active; stop or finish that AgentRun before changing configuration",
        ));
    }
    let branch_changed = state.target_branch.as_deref() != Some(&request.target_branch);
    if branch_changed {
        state.unverified_before = None;
        state.quality_warnings.clear();
        state.maintenance_workspace_id = None;
    }
    state.enabled = request.enabled;
    state.target_branch = Some(request.target_branch);
    state.output_language = request.output_language;
    state.error = None;
    store.save_state(&state).await?;
    drop(_lock);
    Ok(())
}

pub async fn sync(
    State(deployment): State<DeploymentImpl>,
    Path(id): Path<Uuid>,
    body: axum::body::Bytes,
) -> Result<Json<ApiResponse<RepositoryMemoryState>>, ApiError> {
    // Older clients send an empty POST with application/json already set.
    let request = if body.is_empty() {
        SyncRepositoryMemory::default()
    } else {
        serde_json::from_slice(&body).map_err(api_error)?
    };
    start_reconciliation_request(&deployment, id, request, None)
        .await
        .map_err(api_error)?;
    get_status(State(deployment), Path(id)).await
}

pub async fn rebuild(
    State(deployment): State<DeploymentImpl>,
    Path(id): Path<Uuid>,
    Json(request): Json<management::RebuildRepositoryWiki>,
) -> Result<Json<ApiResponse<RepositoryMemoryState>>, ApiError> {
    start_request(
        &deployment,
        id,
        SyncRepositoryMemory {
            project_id: request.project_id,
            from_commit: None,
            initialize: None,
        },
        Some((&request.branch, &request.source)),
        true,
    )
    .await
    .map_err(api_error)?;
    get_status(State(deployment), Path(id)).await
}

/// MCP pins the observed saved configuration and source, but shares every UI
/// admission/publication guard. It cannot implicitly bootstrap a missing Wiki.
pub(crate) async fn sync_checked(
    deployment: &DeploymentImpl,
    id: Uuid,
    request: SyncRepositoryMemory,
    expected_branch: &str,
    expected_source: &str,
) -> anyhow::Result<RepositoryMemoryState> {
    start_reconciliation_request(
        deployment,
        id,
        request,
        Some((expected_branch, expected_source)),
    )
    .await
}

fn check_sync_available(state: &RepositoryMemoryState) -> anyhow::Result<()> {
    if !state.enabled {
        bail!("Enable OpenWiki first");
    }
    if state.active_run_id.is_some()
        || state.active_source_commit.is_some()
        || state.bootstrap.is_some()
        || state.file_operation.is_some()
    {
        bail!(
            "Repository maintenance already has an active AgentRun; inspect its workspace or wait for recovery"
        );
    }
    Ok(())
}

fn check_sync_target(
    state: &RepositoryMemoryState,
    source: &str,
    initial: bool,
    expected: Option<(&str, &str)>,
) -> anyhow::Result<()> {
    if let Some((branch, commit)) = expected {
        anyhow::ensure!(
            state.target_branch.as_deref() == Some(branch) && source == commit,
            "Wiki target changed; read get_wiki_status and confirm the current source before a new request"
        );
        anyhow::ensure!(
            !initial,
            "No existing Wiki on the selected source; initialize explicitly through Repository settings"
        );
    }
    Ok(())
}

pub(super) async fn integration_busy(
    pool: &sqlx::SqlitePool,
    storage: &str,
) -> Result<bool, sqlx::Error> {
    // Use terminal states, not an invented generic "running" state: the existing
    // integration lifecycle includes preparing/integrating/validating/cancelling.
    // Recovery-required publication remains fenced until operator reconciliation.
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM integration_runs WHERE storage_identity=? AND status NOT IN ('succeeded','blocked','failed','cancelled'))")
        .bind(storage).fetch_one(pool).await
}

fn check_initialization_intent(
    state: &RepositoryMemoryState,
    initial: bool,
    initialize: Option<bool>,
) -> anyhow::Result<()> {
    if initial
        && initialize != Some(true)
        && (state.generation_suppressed || initialize == Some(false))
    {
        bail!(
            "No generated Wiki is available for Sync; use the explicit Initialize Wiki action. Sync does not regenerate a deleted Wiki"
        );
    }
    if !initial && initialize == Some(true) {
        bail!("Wiki already exists; reload settings and choose Sync or Rebuild");
    }
    Ok(())
}

async fn start_reconciliation_request(
    deployment: &DeploymentImpl,
    id: Uuid,
    request: SyncRepositoryMemory,
    expected: Option<(&str, &str)>,
) -> anyhow::Result<RepositoryMemoryState> {
    start_request(deployment, id, request, expected, false).await
}

async fn start_request(
    deployment: &DeploymentImpl,
    id: Uuid,
    request: SyncRepositoryMemory,
    expected: Option<(&str, &str)>,
    rebuild: bool,
) -> anyhow::Result<RepositoryMemoryState> {
    let _admission = services::services::integration_admission::MUTATIONS
        .lock()
        .await;
    let repo = repo(deployment, id).await?;
    let project_id = request.project_id;
    project_context::validate(&deployment.db().pool, id, project_id).await?;
    workspace_manager::shared_resources::ensure_repository_memory(&deployment.db().pool, &repo)
        .await?;
    let storage = deployment
        .git()
        .storage_identity(&repo.path)?
        .to_string_lossy()
        .into_owned();
    let pending = integration_busy(&deployment.db().pool, &storage).await?;
    if pending {
        bail!("Auto-merge publication is still being reconciled; source is retained");
    }
    let store = RepositoryMemoryStore::for_repository(&deployment.db().pool, &repo.name, id)?;
    let _lock = store
        .try_lock()
        .context("Another repository maintainer is starting or publishing")?;
    let mut state = store.state().await?;
    confirm_interrupted(deployment, &repo, &store, &mut state, false).await?;
    check_sync_available(&state)?;
    // Validate user input before reserving a writer or changing error/freshness state.
    let branch = state
        .target_branch
        .as_deref()
        .context("Choose an integration branch")?;
    let source = deployment.git().get_branch_oid(&repo.path, branch)?;
    let initial = if state.generation_suppressed {
        services::services::openwiki::management::generated_paths(&repo.path, &source)?.is_empty()
    } else {
        !services::services::openwiki::has_canonical_wiki(&repo.path, &source)?
    };
    check_sync_target(&state, &source, initial, expected)?;
    check_initialization_intent(&state, initial, request.initialize)?;
    management::ensure_configuration_clean(
        deployment,
        &repo,
        &source,
        &[
            services::services::openwiki::management::INSTRUCTIONS,
            services::services::openwiki::management::IGNORE,
        ],
    )?;
    if rebuild && initial {
        bail!("No existing Wiki to reconstruct");
    }
    // Explicit reinitialisation after deletion also uses the non-destructive
    // update plan: preserved human documents must survive upstream init.
    state.rebuild_reference = if rebuild || (initial && state.generation_suppressed) {
        Some(source.clone())
    } else {
        None
    };

    if initial && request.from_commit.is_some() {
        bail!(
            "No existing Wiki on the selected branch; use Initialize Wiki without a starting commit"
        );
    }
    let scope = services::services::openwiki::sync_scope::resolve(
        &repo.path,
        &source,
        request.from_commit.as_deref(),
    )?;
    let result = prepare_run(
        deployment,
        &repo,
        &store,
        &mut state,
        &source,
        initial || rebuild,
        scope,
        project_id,
    )
    .await;
    if let Err(error) = result {
        state = store.state().await?;
        state.error = Some(format!("{error:#}"));
        store.save_state(&state).await?;
        return Err(error);
    }
    Ok(store.state().await?)
}

#[allow(clippy::too_many_arguments)]
async fn prepare_run(
    deployment: &DeploymentImpl,
    repo: &Repo,
    store: &RepositoryMemoryStore,
    state: &mut RepositoryMemoryState,
    source: &str,
    initial: bool,
    scope: RepositoryWikiSyncScope,
    project_id: Option<Uuid>,
) -> anyhow::Result<()> {
    let branch = state
        .target_branch
        .clone()
        .context("Choose an integration branch")?;
    if deployment.git().is_remote_branch(&repo.path, &branch)? {
        bail!("Wiki publication requires a local integrated branch; fetch/integrate source first");
    }
    let source = source.to_owned();
    OpenWikiAdapter::default()
        .verify_version(&repo.path)
        .await?;
    let owner_kind = if initial {
        db::models::workspace_usage::OPENWIKI_BOOTSTRAP
    } else {
        db::models::workspace_usage::OPENWIKI_SYNC
    };
    let workspace = super::workspaces::create::create_workspace_record_with_owner(
        deployment,
        Some(format!("OpenWiki: {}", repo.display_name)),
        Some(&db::models::workspace_usage::WorkspaceExecutionOwner::new(
            owner_kind, repo.id, None,
        )),
    )
    .await?;
    let preparation = async {
    let _preparation = preparation::begin(&deployment.db().pool, workspace.id).await?;
    project_context::link(&deployment.db().pool, &workspace, project_id).await?;
    WorkspaceRepo::create_many(
        &deployment.db().pool,
        workspace.id,
        &[CreateWorkspaceRepo {
            repo_id: repo.id,
            target_branch: branch.clone(),
        }],
    )
    .await?;
    let container = deployment
        .container()
        .ensure_container_exists(&workspace)
        .await?;
    let placed = WorkspaceRepo::find_repo_for_workspace(&deployment.db().pool, workspace.id, repo.id).await?.context("Maintenance repository missing")?;
    let root = placed.worktree_dir(&container);
    if deployment.git().get_head_info(&root)?.oid != source {
        bail!("Integrated source advanced during maintenance preparation; retry");
    }
    if !deployment
        .git()
        .get_diff_file_paths(&root, &source.parse()?)?
        .is_empty()
    {
        bail!(
            "Maintenance setup changed repository files before OpenWiki started. Inspect startup/copy settings; no model run was started."
        );
    }
    let project_scope = OpenWikiAdapter::requires_project_scope();
    services::services::openwiki::setup::preflight(&root)?;
    OpenWikiAdapter::default()
        .prepare_codex(&root, project_scope)
        .await?;
    reject_symlinks(&root.join("openwiki/INSTRUCTIONS.md"))?;
    std::fs::create_dir_all(root.join("openwiki"))?;
    let instructions = select_wiki_instructions(&root, state.wiki_instructions.as_deref())?;
    state.active_wiki_instructions_digest = Some(instructions_digest(&instructions));
    state.active_wiki_instructions_override = state.wiki_instructions.is_some();
    state.active_wiki_instructions = Some(instructions);
    state.active_sync_scope = if initial { RepositoryWikiSyncScope::CurrentSource } else { scope };

    if state.rebuild_reference.is_some() {
        // Objects are reachable from the pinned source commit in this same Git
        // repository throughout all phases, independently of worktree rewrites.
        deployment.git().snapshot(&root, &source)?.entries()?;
        services::services::openwiki::management::remove_generated(&root, &source)?;
    }

    // First bootstrap is explicit init; subsequent sync preserves existing Wiki.
    if initial {
        state.active_sync_input_digest = None;
        state.active_source_commit = Some(source.clone());
        state.error = None;
        return crate::workflow_runtime::bootstrap::start(
            deployment, repo, store, state, &workspace, &root,
        )
        .await;
    }
    let events = services::services::openwiki::sync_scope::manifest_hints(
        store, &repo.path, &source, &state.active_sync_scope,
    ).await;
    let (input_digest, hints) = services::services::openwiki::sync_input::prepare(
        store,
        repo.id,
        workspace.id,
        &source,
        &branch,
        &events,
        &state.active_sync_scope,
    )?;
    let prompt = OpenWikiAdapter::sync_prompt(&root, &state.output_language, &hints);
    let skill_path = OpenWikiAdapter::installed_skill_path(&root, project_scope)?;
    let session = Session::create(
        &deployment.db().pool,
        &CreateSession {
            executor: Some("CODEX".into()),
            name: Some("OpenWiki repository reconciliation".into()),
        },
        Uuid::new_v4(),
        workspace.id,
    )
    .await?;
    state.maintenance_workspace_id = Some(workspace.id);
    state.maintenance_session_id = Some(session.id);
    state.active_sync_input_digest = Some(input_digest);
    state.active_source_commit = Some(source.clone());
    state.error = None;
    store.save_state(state).await?;
    if let Err(error) =
        services::services::openwiki::setup::prepare_with_instructions(store, workspace.id, &root, &source, state.active_wiki_instructions.as_deref())
    {
        // No AgentRun has been reserved yet. A partially materialised snapshot
        // can be restored safely; never do this once a provider may be running.
        services::services::openwiki::setup::restore(store, workspace.id, &root, &source)
            .context("OpenWiki pre-launch instruction restoration failed")?;
        return Err(error);
    }
    let snapshot = super::sessions::reserve_coding_agent_execution_for_session(
        deployment,
        session,
        prompt,
        Some(vec![executors::actions::SelectedSkill {
            name: "openwiki".into(),
            path: skill_path,
        }]),
        ExecutorConfig::new(BaseCodingAgent::Codex),
        None,
        None,
    )
    .await;
    let snapshot = match snapshot {
        Ok(snapshot) => snapshot,
        Err(error) => {
            services::services::openwiki::setup::restore(store, workspace.id, &root, &source)
                .context("OpenWiki reservation failed and instructions could not be restored")?;
            return Err(error.into());
        }
    };
    state.active_run_id = Some(snapshot.agent_run_id);
    store.save_state(state).await?;
    Workspace::bind_execution_owner(&deployment.db().pool, workspace.id, owner_kind, snapshot.agent_run_id).await?;
    watch_sync_completion(deployment, repo.id, snapshot.agent_run_id).await?;
    super::sessions::launch_reserved_coding_agent_execution(deployment, snapshot.agent_run_id)
        .await?;
    Ok::<(), anyhow::Error>(())
    }.await;
    if let Err(error) = &preparation {
        // Keep the environment inspectable even when preparation never produced
        // a run. Do not infer completion or undo a possibly active owner here.
        let current = Workspace::find_by_id(&deployment.db().pool, workspace.id).await?;
        if let Some(owner) = current.as_ref().and_then(|ws| ws.execution_owner.as_ref())
            && owner.run_id.is_none()
            && owner.result.is_none()
        {
            Workspace::save_execution_result(
                &deployment.db().pool,
                workspace.id,
                owner_kind,
                None,
                &db::models::workspace_usage::WorkspaceExecutionResult {
                    status: db::models::workspace_usage::WorkspaceExecutionTerminalStatus::Failed,
                    completed_at: chrono::Utc::now(),
                    error: Some(format!("Preparation failed: {error:#}")),
                    wiki_commit: None,
                    no_op: false,
                },
            )
            .await?;
            release_maintenance(deployment, workspace.id);
        }
    }
    preparation
}

pub(crate) async fn watch_sync_completion(
    deployment: &DeploymentImpl,
    repo_id: Uuid,
    run_id: Uuid,
) -> anyhow::Result<()> {
    use futures_util::StreamExt;
    // Register while admission/startup still holds the Wiki lock. Keep
    // ownership through the short waits between terminal completion attempts.
    let Some(subscription) = preparation::subscribe_sync(run_id) else {
        return Ok(());
    };
    let mut events = services::services::orchestration::OrchestrationService::new(
        deployment.db().pool.clone(),
        std::sync::Arc::new(deployment.agent_run_port().clone()),
    )
    .subscribe_agent_run(run_id)
    .await?;
    let deployment = deployment.clone();
    tokio::spawn(async move {
        let _subscription = subscription;
        while let Some(event) = events.next().await {
            if matches!(event.payload, executors::runtime::AgentEventPayload::LifecycleChanged { status } if status.is_terminal())
            {
                // Startup replay can include a terminal event from an older attempt.
                let snapshot = match deployment.agent_run_port().query(run_id).await {
                    Ok(snapshot) => snapshot,
                    Err(error) => {
                        tracing::warn!(%run_id, %error, "OpenWiki terminal event remains unconfirmed");
                        break;
                    }
                };
                if snapshot.state.last_run_attempt_id != Some(event.run_attempt_id)
                    || !snapshot.state.status.is_terminal()
                {
                    continue;
                }
                for attempt in 0..20 {
                    match complete_sync(&deployment, repo_id, run_id).await {
                        Ok(()) => break,
                        Err(error) if attempt < 19 && retryable_completion(&error) => {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                        Err(error) => {
                            tracing::warn!(%run_id, %error, "OpenWiki completion remains unconfirmed");
                            break;
                        }
                    }
                }
                break;
            }
        }
    });
    Ok(())
}

pub(crate) fn retryable_completion(error: &anyhow::Error) -> bool {
    error.is::<completion::CompletionPending>()
        || error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::WouldBlock)
        || matches!(error.downcast_ref::<git::GitServiceError>(),
            Some(git::GitServiceError::IoError(error))
              if error.kind() == std::io::ErrorKind::WouldBlock)
}

async fn complete_sync(
    deployment: &DeploymentImpl,
    repo_id: Uuid,
    run_id: Uuid,
) -> anyhow::Result<()> {
    let pool = &deployment.db().pool;
    let repo = repo(deployment, repo_id).await?;
    let store = RepositoryMemoryStore::for_repository(pool, &repo.name, repo.id)?;
    let _lock = store.try_lock()?;
    let mut state = store.state().await?;
    if state.active_run_id != Some(run_id) {
        return Ok(());
    }
    let run = AgentRunRecord::find(pool, run_id)
        .await?
        .context("Missing Wiki AgentRun")?;
    let owner = Workspace::find_by_id(pool, run.workspace_id)
        .await?
        .and_then(|workspace| workspace.execution_owner)
        .context("Missing Wiki Workspace owner")?;
    anyhow::ensure!(
        owner.kind == db::models::workspace_usage::OPENWIKI_SYNC
            && owner.repository_id == Some(repo_id)
            && owner.run_id == Some(run_id),
        "Wiki completion owner mismatch"
    );
    let result = finish_run(deployment, &repo, &store, &state, &run).await;
    if result.as_ref().err().is_some_and(retryable_completion) {
        return result.map(|_| ());
    }
    if let Some(error) = result.as_ref().err()
        && error.is::<completion::MaintenanceFenced>()
    {
        state.error = Some(format!("{error:#}"));
        store.save_state(&state).await?;
        return Ok(());
    }
    settle_sync(
        deployment,
        &store,
        &mut state,
        run.workspace_id,
        Some(run.id),
        run.status,
        result,
    )
    .await
}

pub(crate) async fn confirm_interrupted(
    deployment: &DeploymentImpl,
    repo: &Repo,
    store: &RepositoryMemoryStore,
    state: &mut RepositoryMemoryState,
    reattach: bool,
) -> anyhow::Result<()> {
    let pool = &deployment.db().pool;
    if state.file_operation.is_some() {
        return management::finish_file_operation(deployment, repo, store, state, false).await;
    }
    if let Some(owner) = &state.bootstrap {
        let registered: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workflow_runs WHERE id=?)")
                .bind(owner.workflow_run_id)
                .fetch_one(pool)
                .await?;
        if !registered {
            crate::workflow_runtime::bootstrap::cleanup(deployment, repo, store).await?;
            *state = store.state().await?;
        }
        return Ok(());
    }
    let Some(workspace_id) = state.maintenance_workspace_id else {
        return Ok(());
    };
    if preparation::is_active(workspace_id) {
        return Ok(());
    }
    let workspace = Workspace::find_by_id(pool, workspace_id).await?;
    if state.active_source_commit.is_none() {
        let bootstrap = workspace
            .as_ref()
            .and_then(|workspace| workspace.execution_owner.as_ref())
            .filter(|owner| owner.kind == db::models::workspace_usage::OPENWIKI_BOOTSTRAP)
            .and_then(|owner| owner.run_id);
        cleanup_artifacts(store, workspace_id, bootstrap);
        return Ok(());
    }
    let ws = workspace.context("Missing Wiki Workspace")?;
    let owner = ws
        .execution_owner
        .as_ref()
        .context("Missing Wiki Workspace owner")?;
    anyhow::ensure!(
        owner.kind == db::models::workspace_usage::OPENWIKI_SYNC
            && owner.repository_id == Some(repo.id),
        "Wiki Workspace owner mismatch"
    );
    let reserved_id = match (state.active_run_id, state.maintenance_session_id) {
        (Some(id), _) => Some(id),
        (None, Some(session)) => sqlx::query_scalar("SELECT id FROM agent_runs WHERE session_id=? ORDER BY created_at DESC,rowid DESC LIMIT 1")
            .bind(session).fetch_optional(pool).await?,
        _ => None,
    };
    anyhow::ensure!(
        owner.run_id.is_none() || owner.run_id == reserved_id,
        "Wiki Run binding mismatch"
    );
    let status = if let Some(id) = reserved_id {
        if preparation::is_sync_subscribed(id) {
            return Ok(());
        }
        let mut run = AgentRunRecord::find(pool, id)
            .await?
            .context("Missing Wiki AgentRun")?;
        anyhow::ensure!(
            run.workspace_id == workspace_id
                && Some(run.session_id) == state.maintenance_session_id,
            "Wiki Run owner mismatch"
        );
        if matches!(
            run.status,
            AgentRunStatus::Pending | AgentRunStatus::Starting
        ) {
            match deployment
                .agent_run_port()
                .fail_reserved(
                    id,
                    "OpenWiki reservation was interrupted before launch".into(),
                )
                .await
            {
                Ok(snapshot) => run.status = snapshot.state.status,
                Err(AgentRunPortError::Rejected(_)) => {} // It may already have a host.
                Err(error) => return Err(error.into()),
            }
        }
        if !run.status.is_terminal() {
            if reattach
                && owner.run_id == Some(id)
                && state.active_run_id == Some(id)
                && state.active_sync_scope != RepositoryWikiSyncScope::PendingChanges
            {
                watch_sync_completion(deployment, repo.id, id).await?;
            }
            return Ok(());
        }
        completion::ensure_processes_exited(pool, &run).await?;
        run.status
    } else {
        AgentRunStatus::Failed
    };
    let source = state
        .active_source_commit
        .as_deref()
        .context("Missing Wiki source")?;
    let branch = state
        .target_branch
        .as_deref()
        .context("Missing Wiki target")?;
    let placed = WorkspaceRepo::find_repo_for_workspace(pool, workspace_id, repo.id)
        .await?
        .context("Missing maintenance repository")?;
    let path = ws
        .container_ref
        .as_deref()
        .context("Missing maintenance worktree")?;
    let root = placed.worktree_dir(path);
    let published = match reserved_id {
        Some(id) => {
            services::services::openwiki::inspect_wiki_publication(
                deployment.git(),
                store,
                &repo.path,
                branch,
                source,
                id,
            )
            .await?
        }
        None => None,
    };
    let result = if let Some(published) = published {
        Ok(published)
    } else {
        if store.wiki_setup(workspace_id)?.is_some_and(|journal| {
            journal.phase != utils::repository_memory::WikiSetupPhase::Restored
        }) {
            services::services::openwiki::setup::restore(store, workspace_id, &root, source)?;
        }
        Err(anyhow::anyhow!(state.error.clone().unwrap_or_else(|| {
            "OpenWiki was interrupted before publication; retry with an explicit Sync".into()
        })))
    };
    settle_sync(
        deployment,
        store,
        state,
        workspace_id,
        owner.run_id,
        status,
        result,
    )
    .await
}

pub(crate) fn release_maintenance(deployment: &DeploymentImpl, workspace_id: Uuid) {
    let deployment = deployment.clone();
    tokio::spawn(async move {
        super::local_remote::issue_archive::release_generated(&deployment, workspace_id).await;
    });
}

async fn settle_sync(
    deployment: &DeploymentImpl,
    store: &RepositoryMemoryStore,
    state: &mut RepositoryMemoryState,
    workspace_id: Uuid,
    run_id: Option<Uuid>,
    agent_status: AgentRunStatus,
    result: anyhow::Result<(Option<String>, bool)>,
) -> anyhow::Result<()> {
    use db::models::workspace_usage::{
        OPENWIKI_SYNC, WorkspaceExecutionResult, WorkspaceExecutionTerminalStatus as Status,
    };
    let outcome = WorkspaceExecutionResult {
        status: match &result {
            Ok(_) => Status::Succeeded,
            Err(_) if agent_status == AgentRunStatus::Cancelled => Status::Cancelled,
            Err(_) => Status::Failed,
        },
        completed_at: chrono::Utc::now(),
        error: result.as_ref().err().map(|error| format!("{error:#}")),
        wiki_commit: result.as_ref().ok().and_then(|(commit, _)| commit.clone()),
        no_op: result.as_ref().is_ok_and(|(_, no_op)| *no_op),
    };
    finish_state(state, result.is_ok())?;
    let pool = &deployment.db().pool;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    Workspace::save_execution_result_on(&mut tx, workspace_id, OPENWIKI_SYNC, run_id, &outcome)
        .await?;
    store.save_state_on(&mut tx, state).await?;
    db::ui_changes::commit(tx, pool, db::ui_changes::UiChange::Workspaces).await?;
    cleanup_artifacts(store, workspace_id, None);
    release_maintenance(deployment, workspace_id);
    Ok(())
}

pub(crate) fn cleanup_artifacts(
    store: &RepositoryMemoryStore,
    workspace: Uuid,
    bootstrap: Option<Uuid>,
) {
    if let Err(error) = store.cleanup_wiki(workspace, bootstrap) {
        tracing::warn!(%workspace, %error, "OpenWiki artifacts retained");
    }
}

pub(crate) async fn record_reconciliation_result(
    store: &RepositoryMemoryStore,
    state: &mut RepositoryMemoryState,
    result: anyhow::Result<(Option<String>, bool)>,
) -> anyhow::Result<()> {
    finish_state(state, result.is_ok())?;
    state.error = result.err().map(|error| format!("{error:#}"));
    store.save_state(state).await?;
    Ok(())
}

fn finish_state(state: &mut RepositoryMemoryState, succeeded: bool) -> anyhow::Result<()> {
    if succeeded {
        validate_frozen_instructions(state)?;
        match &state.active_sync_scope {
            RepositoryWikiSyncScope::CurrentSource => state.unverified_before = None,
            RepositoryWikiSyncScope::SinceCommit { base_commit } => {
                state.unverified_before = Some(base_commit.clone())
            }
            RepositoryWikiSyncScope::PendingChanges => {}
        }
        if let Some(instructions) = state.active_wiki_instructions.as_ref() {
            state.applied_wiki_instructions_digest = Some(instructions_digest(instructions));
            state.applied_wiki_instructions_override = state
                .active_wiki_instructions_override
                .then(|| instructions.clone());
        }
        state.generation_suppressed = false;
    }
    state.active_run_id = None;
    state.bootstrap = None;
    state.active_sync_input_digest = None;
    state.active_source_commit = None;
    state.maintenance_session_id = None;
    state.active_wiki_instructions = None;
    state.active_wiki_instructions_digest = None;
    state.active_wiki_instructions_override = false;
    state.active_sync_scope = RepositoryWikiSyncScope::default();
    state.rebuild_reference = None;
    state.error = None;
    Ok(())
}

pub(crate) async fn finish_run(
    deployment: &DeploymentImpl,
    repo: &Repo,
    store: &RepositoryMemoryStore,
    state: &RepositoryMemoryState,
    run: &AgentRunRecord,
) -> anyhow::Result<(Option<String>, bool)> {
    if !run.status.is_terminal() {
        return Err(completion::CompletionPending.into());
    }
    if state.active_run_id != Some(run.id)
        || state.maintenance_workspace_id != Some(run.workspace_id)
        || state.maintenance_session_id != Some(run.session_id)
        || state.bootstrap.is_some()
    {
        return Err(completion::MaintenanceFenced("Sync ownership mismatch".into()).into());
    }
    validate_frozen_instructions(state).map_err(|error| {
        completion::MaintenanceFenced(format!("Frozen instruction checkpoint invalid: {error:#}"))
    })?;
    let attempts = completion::ensure_processes_exited(&deployment.db().pool, run)
        .await
        .map_err(|error| {
            if error
                .downcast_ref::<completion::CompletionPending>()
                .is_some()
            {
                error
            } else {
                completion::MaintenanceFenced(format!("{error:#}")).into()
            }
        })?;
    let placed =
        WorkspaceRepo::find_repo_for_workspace(&deployment.db().pool, run.workspace_id, repo.id)
            .await
            .map_err(|error| completion::MaintenanceFenced(error.to_string()))?
            .ok_or_else(|| {
                completion::MaintenanceFenced("Maintenance repository missing".into())
            })?;
    let root = placed.worktree_dir(&run.workspace_path);
    let source = state
        .active_source_commit
        .as_deref()
        .ok_or_else(|| completion::MaintenanceFenced("Missing source checkpoint".into()))?;
    // Wait for the host to exit before changing its fingerprinted source view.
    // Failed/cancelled hosts get their original instructions back too, but can
    // never publish their partial Wiki. A durable publication is already clean.
    let publication = store.publication(run.id).await.map_err(|error| {
        completion::MaintenanceFenced(format!(
            "Cannot read the Wiki publication checkpoint: {error:#}"
        ))
    })?;
    if publication.is_none() {
        let completion = if run.status == AgentRunStatus::Succeeded {
            let proof = if state.active_wiki_instructions.is_some() {
                completion::resumable_writer_completion_proof(
                    &deployment.db().pool,
                    run,
                    &attempts,
                    run.workspace_id,
                    FsPath::new(&run.workspace_path),
                    &root,
                    WriterPhase::Reconcile,
                )
                .await
            } else {
                completion::writer_completion_proof(
                    &deployment.db().pool,
                    run,
                    &attempts,
                    run.workspace_id,
                    FsPath::new(&run.workspace_path),
                    &root,
                    WriterPhase::Reconcile,
                )
                .await
            };
            proof.and_then(|_| {
                services::services::openwiki::sync_input::validate(store, repo.id, state)
            })
        } else {
            Err(anyhow::anyhow!(
                "OpenWiki AgentRun ended {:?}; generated files remain in its workspace for inspection",
                run.status
            ))
        };
        if completion.as_ref().err().is_some_and(|error| {
            error
                .downcast_ref::<completion::CompletionPending>()
                .is_some()
        }) {
            return completion.map(|_| (None, false));
        }
        let provenance = if completion.is_ok() {
            services::services::openwiki::setup::validate_provenance(
                store,
                run.workspace_id,
                &root,
                source,
            )
        } else {
            Ok(())
        };
        services::services::openwiki::setup::restore(store, run.workspace_id, &root, source)
            .map_err(|error| {
                completion::MaintenanceFenced(format!("Instruction restoration failed: {error:#}"))
            })?;
        completion?;
        provenance?;
        services::services::openwiki::setup::validate_provenance(
            store,
            run.workspace_id,
            &root,
            source,
        )?;
    } else if run.status != AgentRunStatus::Succeeded {
        bail!("A failed AgentRun cannot publish an OpenWiki checkpoint");
    }
    let branch = state
        .target_branch
        .as_deref()
        .context("Missing target branch")?;
    let workspace = Workspace::find_by_id(&deployment.db().pool, run.workspace_id)
        .await?
        .context("Maintenance workspace missing")?;
    let request = services::services::openwiki::WikiPublicationRequest {
        repository_root: &repo.path,
        maintenance_root: &root,
        maintenance_branch: &workspace.branch,
        target_branch: branch,
        source_commit: source,
        run_id: run.id,
    };
    let error = match services::services::openwiki::publish_validated_wiki(
        deployment.git(),
        store,
        &request,
    )
    .await
    {
        Ok(published) => return Ok(published),
        Err(error) if error.is::<services::services::openwiki::PublicationBusy>() => {
            return Err(completion::MaintenanceFenced(error.to_string()).into());
        }
        Err(error) => error,
    };
    match services::services::openwiki::inspect_wiki_publication(
        deployment.git(),
        store,
        &repo.path,
        branch,
        source,
        run.id,
    )
    .await
    {
        Ok(Some(published)) => Ok(published),
        Ok(None) => Err(anyhow::anyhow!(
            "Wiki publication was not applied: {error:#}"
        )),
        Err(error) if retryable_completion(&error) => Err(error),
        Err(error) => Err(completion::MaintenanceFenced(format!("{error:#}")).into()),
    }
}

pub async fn confirm_startup(deployment: &DeploymentImpl) -> anyhow::Result<()> {
    let pool = &deployment.db().pool;
    let repos: Vec<Uuid> = sqlx::query_scalar(
        "SELECT repository_id FROM repository_wiki_state
         WHERE json_extract(payload,'$.active_source_commit') IS NOT NULL
            OR json_extract(payload,'$.bootstrap') IS NOT NULL
            OR json_extract(payload,'$.file_operation') IS NOT NULL",
    )
    .fetch_all(pool)
    .await?;
    for id in repos {
        let result = async {
            let repo = repo(deployment, id).await?;
            let store = RepositoryMemoryStore::for_repository(pool, &repo.name, id)?;
            let _lock = store.try_lock()?;
            let mut state = store.state().await?;
            confirm_interrupted(deployment, &repo, &store, &mut state, true).await
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(repository_id = %id, %error, "Wiki operation remains unconfirmed");
        }
    }
    match services::services::workspace_usage::release_completed(pool).await {
        Ok(workspaces) => {
            for workspace in workspaces {
                super::local_remote::issue_archive::archive_generated(deployment, workspace).await;
            }
        }
        Err(error) => tracing::warn!(%error, "Completed Workspace cleanup deferred at startup"),
    }
    Ok(())
}

#[cfg(test)]
mod adoption_tests {
    use super::*;

    #[tokio::test]
    async fn all_active_integration_phases_and_recovery_fence_wiki_maintenance() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE integration_runs(storage_identity TEXT NOT NULL,status TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        for (status, busy) in [
            ("queued", true),
            ("preparing", true),
            ("integrating", true),
            ("validating", true),
            ("publishing", true),
            ("post_processing", true),
            ("cancelling", true),
            ("recovery_required", true),
            ("succeeded", false),
            ("blocked", false),
            ("failed", false),
            ("cancelled", false),
        ] {
            sqlx::query("DELETE FROM integration_runs")
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("INSERT INTO integration_runs VALUES('fixture',?)")
                .bind(status)
                .execute(&pool)
                .await
                .unwrap();
            assert_eq!(
                integration_busy(&pool, "fixture").await.unwrap(),
                busy,
                "{status}"
            );
            assert!(!integration_busy(&pool, "other").await.unwrap());
        }
    }

    #[test]
    fn explicit_initialization_is_required_after_deletion_and_never_overwrites_existing_wiki() {
        let mut state = RepositoryMemoryState::enabled_defaults(Some("main".into()));
        assert!(check_initialization_intent(&state, true, None).is_ok());
        state.generation_suppressed = true;
        for intent in [None, Some(false)] {
            assert!(check_initialization_intent(&state, true, intent).is_err());
        }
        assert!(check_initialization_intent(&state, true, Some(true)).is_ok());
        assert!(check_initialization_intent(&state, false, Some(true)).is_err());
        assert!(check_initialization_intent(&state, false, None).is_ok());
    }

    #[test]
    fn checked_sync_rejects_stale_target_missing_wiki_and_existing_owner() {
        let mut state = RepositoryMemoryState::enabled_defaults(Some("main".into()));
        let source = "a".repeat(40);
        assert!(check_sync_available(&state).is_ok());
        assert!(check_sync_target(&state, &source, false, Some(("main", &source))).is_ok());
        assert!(check_sync_target(&state, &source, false, Some(("other", &source))).is_err());
        assert!(
            check_sync_target(&state, &source, false, Some(("main", &"b".repeat(40)))).is_err()
        );
        assert!(check_sync_target(&state, &source, true, Some(("main", &source))).is_err());
        // UI bootstrap behavior is unchanged.
        assert!(check_sync_target(&state, &source, true, None).is_ok());
        state.active_run_id = Some(Uuid::new_v4());
        assert!(check_sync_available(&state).is_err());
        state.active_run_id = None;
        state.active_source_commit = Some(source);
        assert!(check_sync_available(&state).is_err());
        state.active_source_commit = None;
        state.error = Some("retained failure".into());
        assert!(check_sync_available(&state).is_ok());
        assert_eq!(state.error.as_deref(), Some("retained failure"));
        state.enabled = false;
        assert!(check_sync_available(&state).is_err());
    }

    #[test]
    fn instruction_selection_is_single_value_with_explicit_fallback() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("openwiki")).unwrap();
        let default = include_str!("../../../../assets/openwiki-instructions.md");
        assert_eq!(
            select_wiki_instructions(temp.path(), None).unwrap(),
            default
        );
        std::fs::write(temp.path().join("openwiki/INSTRUCTIONS.md"), "repo\n").unwrap();
        assert_eq!(
            select_wiki_instructions(temp.path(), None).unwrap(),
            include_str!("../../../../assets/openwiki-instructions.md")
        );
        assert_eq!(
            select_wiki_instructions(temp.path(), Some("db\n")).unwrap(),
            "db\n"
        );
        assert_eq!(select_wiki_instructions(temp.path(), Some("")).unwrap(), "");
    }

    #[tokio::test]
    async fn instruction_checkpoint_advances_only_on_success() {
        let temp = tempfile::tempdir().unwrap();
        let store = RepositoryMemoryStore::at_artifacts(temp.path()).unwrap();
        let mut state = RepositoryMemoryState {
            active_source_commit: Some("b".repeat(40)),
            wiki_instructions: Some("B".into()),
            active_wiki_instructions: Some("A".into()),
            active_wiki_instructions_digest: Some(instructions_digest("A")),
            active_wiki_instructions_override: true,
            applied_wiki_instructions_digest: Some(instructions_digest("old")),
            applied_wiki_instructions_override: Some("old".into()),
            ..RepositoryMemoryState::enabled_defaults(Some("main".into()))
        };
        assert!(validate_frozen_instructions(&state).is_ok());
        state.active_wiki_instructions_digest = Some(instructions_digest("tampered"));
        assert!(validate_frozen_instructions(&state).is_err());
        state.active_wiki_instructions_digest = Some(instructions_digest("A"));
        record_reconciliation_result(&store, &mut state, Err(anyhow::anyhow!("failed")))
            .await
            .unwrap();
        assert_eq!(
            state.applied_wiki_instructions_digest,
            Some(instructions_digest("old"))
        );
        assert_eq!(
            state.applied_wiki_instructions_override.as_deref(),
            Some("old")
        );
        state.active_source_commit = Some("b".repeat(40));
        state.active_wiki_instructions = Some("A".into());
        state.active_wiki_instructions_digest = Some(instructions_digest("A"));
        state.active_wiki_instructions_override = true;
        record_reconciliation_result(&store, &mut state, Ok((None, true)))
            .await
            .unwrap();
        assert_eq!(
            state.applied_wiki_instructions_digest,
            Some(instructions_digest("A"))
        );
        assert_eq!(
            state.applied_wiki_instructions_override.as_deref(),
            Some("A")
        );
        assert_eq!(state.wiki_instructions.as_deref(), Some("B"));
        assert_ne!(
            state.applied_wiki_instructions_digest,
            Some(instructions_digest("B"))
        );
        state.wiki_instructions = None;
        state.active_source_commit = Some("b".repeat(40));
        state.active_wiki_instructions = Some("repo".into());
        state.active_wiki_instructions_digest = Some(instructions_digest("repo"));
        state.active_wiki_instructions_override = false;
        record_reconciliation_result(&store, &mut state, Ok((None, true)))
            .await
            .unwrap();
        assert_eq!(
            state.applied_wiki_instructions_digest,
            Some(instructions_digest("repo"))
        );
        assert_eq!(state.applied_wiki_instructions_override, None);
    }

    #[tokio::test]
    async fn scoped_coverage_survives_repeated_sync_and_failed_full_review() {
        let temp = tempfile::tempdir().unwrap();
        let store = RepositoryMemoryStore::at_artifacts(temp.path()).unwrap();
        let mut state = RepositoryMemoryState {
            active_source_commit: Some("b".repeat(40)),
            active_sync_scope: RepositoryWikiSyncScope::SinceCommit {
                base_commit: "a".repeat(40),
            },
            ..RepositoryMemoryState::enabled_defaults(Some("main".into()))
        };
        record_reconciliation_result(&store, &mut state, Ok((None, true)))
            .await
            .unwrap();
        assert_eq!(state.unverified_before, Some("a".repeat(40)));
        state.active_source_commit = Some("c".repeat(40));
        record_reconciliation_result(&store, &mut state, Ok((None, true)))
            .await
            .unwrap();
        assert!(state.unverified_before.is_none());
        // A later manual range can leave a gap after the previous successful
        // source. Its own boundary replaces the older coverage claim.
        state.active_source_commit = Some("e".repeat(40));
        state.active_sync_scope = RepositoryWikiSyncScope::SinceCommit {
            base_commit: "d".repeat(40),
        };
        record_reconciliation_result(&store, &mut state, Ok((None, true)))
            .await
            .unwrap();
        assert_eq!(state.unverified_before, Some("d".repeat(40)));
        state.active_sync_scope = RepositoryWikiSyncScope::CurrentSource;
        record_reconciliation_result(&store, &mut state, Err(anyhow::anyhow!("review failed")))
            .await
            .unwrap();
        assert_eq!(state.unverified_before, Some("d".repeat(40)));
        state.active_source_commit = Some("c".repeat(40));
        state.active_sync_scope = RepositoryWikiSyncScope::CurrentSource;
        record_reconciliation_result(&store, &mut state, Ok((None, true)))
            .await
            .unwrap();
        assert!(state.unverified_before.is_none());
    }
}
