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
    pull_request::PullRequest,
    repo::Repo,
    session::{CreateSession, Session},
    workspace::Workspace,
    workspace_repo::{CreateWorkspaceRepo, WorkspaceRepo},
};
use deployment::Deployment;
use executors::{executors::BaseCodingAgent, profile::ExecutorConfig, runtime::AgentRunStatus};
use serde::Deserialize;
use services::services::{
    container::ContainerService,
    openwiki::{OpenWikiAdapter, completion::WriterPhase},
    repository_memory::{pending_events, recover_integrations, unresolved_integration},
};
use sha2::{Digest, Sha256};
use ts_rs::TS;
use utils::{
    repository_memory::{
        ReconciliationResult, RepositoryMemoryState, RepositoryWikiStatus, RepositoryWikiSyncScope,
        WikiReconciliationReceipt, reject_symlinks,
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

pub(crate) fn instructions_require_force(state: &RepositoryMemoryState) -> bool {
    matches!(
        state.active_sync_scope,
        RepositoryWikiSyncScope::PendingChanges
    ) && state.active_wiki_instructions.as_ref().is_some_and(|text| {
        match &state.applied_wiki_instructions_digest {
            Some(previous) => *previous != instructions_digest(text),
            None => state.wiki_instructions.is_some(),
        }
    })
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
        let pending = match &store {
            Some(store) => {
                unresolved_integration(store).await.map_err(api_error)?
                    || !pending_events(store, branch)
                        .await
                        .map_err(api_error)?
                        .is_empty()
            }
            None => false,
        };
        let source_matches = state
            .wiki_commit
            .as_deref()
            .or(state.source_commit.as_deref())
            == Some(&head);
        let exists = if state.generation_suppressed {
            !services::services::openwiki::management::generated_paths(&repo.path, &head)
                .map_err(api_error)?
                .is_empty()
        } else {
            services::services::openwiki::has_canonical_wiki(&repo.path, &head)
                .map_err(api_error)?
        };
        state.wiki_exists = exists;
        state.status = state.derived_status(
            exists,
            pending || state.wiki_instructions_pending,
            source_matches,
        );
        current_source = Some(head);
    }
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
    if state.active_run_id.is_some() || state.bootstrap.is_some() || state.file_operation.is_some()
    {
        return Err(api_error(
            "Repository maintenance is active; stop or finish that AgentRun before changing configuration",
        ));
    }
    let branch_changed = state.target_branch.as_deref() != Some(&request.target_branch);
    let changed = branch_changed || state.output_language != request.output_language;
    if branch_changed {
        state.source_commit = None;
        state.wiki_commit = None;
        state.last_success = None;
        state.unverified_before = None;
    }
    state.enabled = request.enabled;
    state.target_branch = Some(request.target_branch);
    state.output_language = request.output_language;
    if !state.enabled {
        state.status = RepositoryWikiStatus::Disabled;
    } else if state.last_success.is_none() {
        state.status = RepositoryWikiStatus::Uninitialized;
    } else if changed || state.status == RepositoryWikiStatus::Disabled {
        state.status = RepositoryWikiStatus::Stale;
    }
    if state.status != RepositoryWikiStatus::Error {
        state.error = None;
    }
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
    if state.active_run_id.is_some() || state.bootstrap.is_some() || state.file_operation.is_some()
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
    anyhow::ensure!(
        state.artifact_cleanup.is_none(),
        "Repository artifact cleanup is pending; let the existing monitor retry before new Wiki work"
    );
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
        bail!(
            "Auto-merge publication/semantic outbox is still being reconciled; source is retained"
        );
    }
    let store = RepositoryMemoryStore::for_repository(&deployment.db().pool, &repo.name, id)?;
    let _lock = store
        .try_lock()
        .context("Another repository maintainer is starting or publishing")?;
    let mut state = store.state().await?;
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
        state.status = RepositoryWikiStatus::Error;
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
    recover_integrations(store, &repo.path).await?;
    if unresolved_integration(store).await? {
        bail!(
            "A source integration has no confirmed outcome. Finish/retry that source merge before Wiki reconciliation; its semantic events have not been acknowledged."
        );
    }
    if deployment.git().is_remote_branch(&repo.path, &branch)? {
        bail!("Wiki publication requires a local integrated branch; fetch/integrate source first");
    }
    let source = source.to_owned();
    for integration in store
        .integrations()
        .await?
        .into_iter()
        .filter(|record| record.target_branch == branch)
    {
        let mut has_pending = false;
        for id in &integration.event_ids {
            if store
                .receipt(*id)
                .await?
                .is_none_or(|receipt| receipt.result == ReconciliationResult::Failed)
            {
                has_pending = true;
                break;
            }
        }
        if let Some(commit) = integration.integrated_commit
            && has_pending
            && !deployment
                .git()
                .is_ancestor(&repo.path, &commit, &source)
                .unwrap_or(false)
        {
            bail!(
                "A merged source change is not available on the selected local branch. Fetch and integrate that source before Sync Wiki; no model run was started."
            );
        }
    }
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
    let events = services::services::openwiki::sync_scope::select_events(
        &repo.path,
        &scope,
        pending_events(store, &branch).await?,
    )?;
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
        state.active_event_ids = events.iter().map(|event| event.event_id).collect();
        state.error = None;
        return crate::workflow_runtime::bootstrap::start(
            deployment, repo, store, state, &workspace, &root,
        )
        .await;
    }
    let (input_digest, hints) = services::services::openwiki::sync_input::prepare(
        store,
        repo.id,
        workspace.id,
        &source,
        &branch,
        &events,
        &state.active_sync_scope,
    )?;
    state.active_instructions_force = instructions_require_force(state);
    let prompt = OpenWikiAdapter::sync_prompt_with_force(&root, &state.output_language, &hints, &state.active_sync_scope, state.active_instructions_force);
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
    state.status = RepositoryWikiStatus::Reconciling;
    state.maintenance_workspace_id = Some(workspace.id);
    state.maintenance_session_id = Some(session.id);
    state.active_sync_input_digest = Some(input_digest);
    state.active_source_commit = Some(source.clone());
    state.active_event_ids = events.iter().map(|event| event.event_id).collect();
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
        }
    }
    preparation
}

async fn recover_repository(deployment: &DeploymentImpl, repo: &Repo) -> anyhow::Result<()> {
    let Some(store) =
        RepositoryMemoryStore::existing_for_repository(&deployment.db().pool, &repo.name, repo.id)
            .await?
    else {
        return Ok(());
    };
    let Ok(_lock) = store.try_lock() else {
        return Ok(());
    };
    let mut state = store.state().await?;
    if state.file_operation.is_some() {
        return management::recover(deployment, repo, &store, &mut state).await;
    }
    observe_recorded_pr_integrations(deployment, repo, &store).await?;
    recover_integrations(&store, &repo.path).await?;
    if let Some(owner) = &state.bootstrap {
        let id = owner.workflow_run_id;
        let reserved: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workflow_runs WHERE id=?)")
                .bind(id)
                .fetch_one(&deployment.db().pool)
                .await?;
        if !reserved {
            return crate::workflow_runtime::bootstrap::cleanup(deployment, repo, &store).await;
        }
        return Ok(()); // Bootstrap progression/recovery belongs to the common Workflow watcher.
    }
    let Some(run_id) = state.active_run_id else {
        finish_artifact_cleanup(&store, &mut state).await?;
        // Recovery only resumes an already reserved owner. Source publication,
        // pending events and direct branch changes never admit new maintenance.
        return Ok(());
    };
    let run = AgentRunRecord::find(&deployment.db().pool, run_id)
        .await?
        .context("Maintenance AgentRun identity is missing; keep writer fenced")?;
    if !run.status.is_terminal() {
        // Reservation may have survived a server restart before activation.
        if run.status == AgentRunStatus::Pending {
            if let Some(instructions) = state.active_wiki_instructions.as_deref() {
                validate_frozen_instructions(&state)?;
                let placed = WorkspaceRepo::find_repo_for_workspace(
                    &deployment.db().pool,
                    run.workspace_id,
                    repo.id,
                )
                .await?
                .context("Maintenance repository missing")?;
                let root = placed.worktree_dir(&run.workspace_path);
                let source = state
                    .active_source_commit
                    .as_deref()
                    .context("Missing source checkpoint")?;
                anyhow::ensure!(
                    store.wiki_setup(run.workspace_id)?.is_some(),
                    "Missing writer setup journal"
                );
                services::services::openwiki::setup::prepare_with_instructions(
                    &store,
                    run.workspace_id,
                    &root,
                    source,
                    Some(instructions),
                )?;
            }
            super::sessions::launch_reserved_coding_agent_execution(deployment, run_id).await?;
        }
        return Ok(());
    }
    let result = finish_run(deployment, repo, &store, &state, &run).await;
    if let Some(error) = result.as_ref().err()
        && error
            .downcast_ref::<completion::MaintenanceFenced>()
            .is_some()
    {
        state.status = RepositoryWikiStatus::Error;
        state.error = Some(format!("{error:#}"));
        store.save_state(&state).await?;
        return Ok(());
    }
    if result.as_ref().err().is_some_and(|error| {
        error
            .downcast_ref::<completion::CompletionPending>()
            .is_some()
    }) {
        return Ok(());
    }
    if result
        .as_ref()
        .err()
        .and_then(|error| error.downcast_ref::<std::io::Error>())
        .is_some_and(|error| error.kind() == std::io::ErrorKind::WouldBlock)
    {
        // Another source merge holds the short publication lock. Keep the
        // successful host owner/checkpoint and retry; never pay for another run.
        return Ok(());
    }
    let outcome = db::models::workspace_usage::WorkspaceExecutionResult {
        status: match &result {
            Ok(_) => db::models::workspace_usage::WorkspaceExecutionTerminalStatus::Succeeded,
            Err(_) if run.status == AgentRunStatus::Cancelled => {
                db::models::workspace_usage::WorkspaceExecutionTerminalStatus::Cancelled
            }
            Err(_) => db::models::workspace_usage::WorkspaceExecutionTerminalStatus::Failed,
        },
        completed_at: chrono::Utc::now(),
        error: result.as_ref().err().map(|error| format!("{error:#}")),
        wiki_commit: result.as_ref().ok().and_then(|(commit, _)| commit.clone()),
        no_op: result.as_ref().ok().is_some_and(|(_, no_op)| *no_op),
    };
    let receipts = reconciliation_records(&mut state, result)?;
    let mut tx = deployment.db().pool.begin_with("BEGIN IMMEDIATE").await?;
    Workspace::save_execution_result_on(
        &mut tx,
        run.workspace_id,
        db::models::workspace_usage::OPENWIKI_SYNC,
        Some(run.id),
        &outcome,
    )
    .await?;
    store
        .save_reconciliation_on(&mut tx, &state, &receipts)
        .await?;
    db::ui_changes::commit(
        tx,
        &deployment.db().pool,
        db::ui_changes::UiChange::Workspaces,
    )
    .await?;
    finish_artifact_cleanup(&store, &mut state).await?;
    Ok(())
}

/// Called with the repository lock after Git/DB publication has been confirmed.
/// The existing state row retains the exact cleanup identity across crashes.
pub(crate) async fn finish_artifact_cleanup(
    store: &RepositoryMemoryStore,
    state: &mut RepositoryMemoryState,
) -> anyhow::Result<()> {
    let Some(pending) = &state.artifact_cleanup else {
        return Ok(());
    };
    if let Err(error) = store.cleanup_wiki(pending.workspace_id, pending.bootstrap_run_id) {
        state.error = Some(format!("Artifact cleanup pending: {error}"));
        store.save_state(state).await?;
        return Err(error.into());
    }
    state.artifact_cleanup = None;
    state.error = None;
    store.save_state(state).await?;
    Ok(())
}

/// Shared receipt/freshness completion for the single-host Sync and the
/// Workflow-owned Bootstrap. Call only after publication or confirmed cleanup.
pub(crate) async fn record_reconciliation_result(
    store: &RepositoryMemoryStore,
    state: &mut RepositoryMemoryState,
    result: anyhow::Result<(Option<String>, bool)>,
) -> anyhow::Result<()> {
    let receipts = reconciliation_records(state, result)?;
    store.save_reconciliation(state, &receipts).await?;
    Ok(())
}

fn reconciliation_records(
    state: &mut RepositoryMemoryState,
    result: anyhow::Result<(Option<String>, bool)>,
) -> anyhow::Result<Vec<WikiReconciliationReceipt>> {
    let now = chrono::Utc::now();
    let mut receipts = Vec::new();
    match result {
        Ok((wiki_commit, no_op)) => {
            validate_frozen_instructions(state)?;
            if let Some(workspace_id) = state.maintenance_workspace_id {
                state.artifact_cleanup =
                    Some(utils::repository_memory::RepositoryArtifactCleanup {
                        workspace_id,
                        bootstrap_run_id: state
                            .bootstrap
                            .as_ref()
                            .map(|owner| owner.workflow_run_id),
                    });
            }
            for id in &state.active_event_ids {
                receipts.push(WikiReconciliationReceipt {
                    event_id: *id,
                    reconciled_at: now,
                    target_commit: state
                        .active_source_commit
                        .clone()
                        .context("missing source")?,
                    wiki_commit: wiki_commit.clone(),
                    result: if no_op {
                        ReconciliationResult::NoOp
                    } else {
                        ReconciliationResult::Updated
                    },
                    error: None,
                });
            }
            state.source_commit = state.active_source_commit.clone();
            state.wiki_commit = wiki_commit;
            match &state.active_sync_scope {
                RepositoryWikiSyncScope::CurrentSource => state.unverified_before = None,
                RepositoryWikiSyncScope::SinceCommit { base_commit } => {
                    // A previous success can predate the requested range; it
                    // does not prove that the intervening source was reviewed.
                    state.unverified_before = Some(base_commit.clone());
                }
                _ => {}
            }
            state.last_success = Some(now);
            if let Some(instructions) = &state.active_wiki_instructions {
                state.applied_wiki_instructions_digest = Some(instructions_digest(instructions));
                state.applied_wiki_instructions_override = state
                    .active_wiki_instructions_override
                    .then(|| instructions.clone());
            }
            state.generation_suppressed = false;
            state.status = RepositoryWikiStatus::Current;
            state.error = None;
        }
        Err(error) => {
            state.status = RepositoryWikiStatus::Error;
            state.error = Some(format!("{error:#}"));
            for id in &state.active_event_ids {
                receipts.push(WikiReconciliationReceipt {
                    event_id: *id,
                    reconciled_at: now,
                    target_commit: state
                        .active_source_commit
                        .clone()
                        .context("missing source")?,
                    wiki_commit: None,
                    result: ReconciliationResult::Failed,
                    error: state.error.clone(),
                });
            }
        }
    }
    state.active_run_id = None;
    state.bootstrap = None;
    state.active_event_ids.clear();
    state.active_sync_input_digest = None;
    state.active_source_commit = None;
    state.active_wiki_instructions = None;
    state.active_wiki_instructions_digest = None;
    state.active_wiki_instructions_override = false;
    state.active_instructions_force = false;
    state.active_sync_scope = RepositoryWikiSyncScope::default();
    Ok(receipts)
}

/// Reuse the PR monitor's durable results, without new network requests. A PR
/// commit can be known before it is fetched; preparation separately verifies
/// that the local integrated branch contains it before launching a model.
async fn observe_recorded_pr_integrations(
    deployment: &DeploymentImpl,
    repo: &Repo,
    store: &RepositoryMemoryStore,
) -> anyhow::Result<()> {
    let prs: Vec<PullRequest> = sqlx::query_as("SELECT * FROM pull_requests WHERE repo_id = ? AND pr_status = 'merged' AND merge_commit_sha IS NOT NULL")
        .bind(repo.id).fetch_all(&deployment.db().pool).await?;
    for pr in prs {
        let id = Uuid::parse_str(&pr.id)?;
        let (Some(workspace_id), Some(merge_commit)) = (pr.workspace_id, pr.merge_commit_sha)
        else {
            continue;
        };
        services::services::repository_memory::observe_external_integration(
            store,
            &repo.path,
            id,
            workspace_id,
            &pr.target_branch_name,
            &merge_commit,
        )
        .await?;
    }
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
        bail!("Cannot restore OpenWiki instructions while its AgentRun is active");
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
            .await?
            .context("Maintenance repository missing")?;
    let root = placed.worktree_dir(&run.workspace_path);
    let source = state
        .active_source_commit
        .as_deref()
        .ok_or_else(|| completion::MaintenanceFenced("Missing source checkpoint".into()))?;
    // Wait for the host to exit before changing its fingerprinted source view.
    // Failed/cancelled hosts get their original instructions back too, but can
    // never publish their partial Wiki. A durable publication is already clean.
    if store.publication(run.id).await?.is_none() {
        let completion = if run.status == AgentRunStatus::Succeeded {
            let phase = if !state.active_instructions_force
                && matches!(
                    state.active_sync_scope,
                    RepositoryWikiSyncScope::PendingChanges
                ) {
                WriterPhase::Sync
            } else {
                WriterPhase::Reconcile
            };
            let proof = if state.active_wiki_instructions.is_some() {
                completion::resumable_writer_completion_proof(
                    &deployment.db().pool,
                    run,
                    &attempts,
                    run.workspace_id,
                    FsPath::new(&run.workspace_path),
                    &root,
                    phase,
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
                    phase,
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
    let result =
        services::services::openwiki::publish_validated_wiki(deployment.git(), store, &request)
            .await;
    if result.is_err() && store.publication(run.id).await?.is_some() {
        // Git may report failure after committing the target but before updating
        // its task ref. One bounded replay resolves that exact publication ID.
        return services::services::openwiki::publish_validated_wiki(
            deployment.git(),
            store,
            &request,
        )
        .await;
    }
    result
}

pub fn spawn_recovery_monitor(deployment: DeploymentImpl) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        loop {
            interval.tick().await;
            let repos = match Repo::list_all(&deployment.db().pool).await {
                Ok(repos) => repos,
                Err(error) => {
                    tracing::warn!(%error, "OpenWiki recovery repository lookup failed");
                    continue;
                }
            };
            for repo in repos {
                if let Err(error) = recover_repository(&deployment, &repo).await {
                    tracing::warn!(repository_id = %repo.id, %error, "OpenWiki recovery deferred");
                }
            }
            match services::services::workspace_usage::release_completed(&deployment.db().pool)
                .await
            {
                Ok(released) => {
                    for workspace in released {
                        super::local_remote::issue_archive::archive_generated(
                            &deployment,
                            workspace,
                        )
                        .await;
                    }
                }
                Err(error) => tracing::warn!(%error, "Completed workspace release deferred"),
            }
        }
    });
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
        state.status = RepositoryWikiStatus::Error;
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

    #[test]
    fn instruction_force_is_limited_to_pending_scope_with_changed_text() {
        let mut state = RepositoryMemoryState {
            active_wiki_instructions: Some("A".into()),
            applied_wiki_instructions_digest: Some(instructions_digest("A")),
            ..Default::default()
        };
        assert!(!instructions_require_force(&state));
        state.active_wiki_instructions = Some("B".into());
        assert!(instructions_require_force(&state));
        state.active_sync_scope = RepositoryWikiSyncScope::CurrentSource;
        assert!(!instructions_require_force(&state)); // Existing scope already requires force.
        state.active_sync_scope = RepositoryWikiSyncScope::PendingChanges;
        state.applied_wiki_instructions_digest = None;
        state.wiki_instructions = None;
        assert!(!instructions_require_force(&state));
        state.wiki_instructions = Some("B".into());
        assert!(instructions_require_force(&state)); // Legacy applied value is unknown.
        state.wiki_instructions = None;
        state.applied_wiki_instructions_digest = Some(instructions_digest("old Git instructions"));
        state.active_wiki_instructions =
            Some(include_str!("../../../../assets/openwiki-instructions.md").into());
        assert!(instructions_require_force(&state)); // Old Git digest must not skip an explicit update.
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
        assert_eq!(state.unverified_before, Some("a".repeat(40)));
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

#[cfg(test)]
mod recovery_tests;

#[cfg(test)]
mod artifact_cleanup_tests {
    use utils::repository_memory::{
        RepositoryArtifactCleanup, WikiSetupCheckpoint, WikiSetupPhase,
    };

    use super::*;

    #[tokio::test]
    async fn confirmed_cleanup_retries_from_db_identity_after_restoration_and_partial_failure() {
        let temp = tempfile::tempdir().unwrap();
        let store = RepositoryMemoryStore::at_artifacts(temp.path()).unwrap();
        let workspace = Uuid::new_v4();
        let mut setup = WikiSetupCheckpoint {
            version: 1,
            workspace_id: workspace,
            repository_path: temp.path().join("worktree"),
            source_commit: "a".repeat(40),
            phase: WikiSetupPhase::Prepared,
            files: vec![],
        };
        store.save_wiki_setup(&setup).unwrap();
        let mut state = RepositoryMemoryState {
            status: RepositoryWikiStatus::Current,
            artifact_cleanup: Some(RepositoryArtifactCleanup {
                workspace_id: workspace,
                bootstrap_run_id: None,
            }),
            ..Default::default()
        };
        store.save_state(&state).await.unwrap();
        assert!(finish_artifact_cleanup(&store, &mut state).await.is_err());
        assert!(store.state().await.unwrap().artifact_cleanup.is_some());
        assert!(store.wiki_setup(workspace).unwrap().is_some());
        setup.phase = WikiSetupPhase::Restored;
        store.save_wiki_setup(&setup).unwrap();
        #[cfg(unix)]
        {
            let user = temp.path().join("user-retained");
            std::fs::create_dir(&user).unwrap();
            std::fs::write(user.join("keep"), b"user artifact").unwrap();
            let path = store
                .sync_input_path(workspace, None)
                .parent()
                .unwrap()
                .to_path_buf();
            std::os::unix::fs::symlink(&user, &path).unwrap();
            // Journal deletion succeeds, then unsafe input cleanup fails. The exact
            // DB cleanup identity must survive this partial filesystem outcome.
            assert!(finish_artifact_cleanup(&store, &mut state).await.is_err());
            assert!(store.wiki_setup(workspace).unwrap().is_none());
            assert!(store.state().await.unwrap().artifact_cleanup.is_some());
            assert_eq!(std::fs::read(user.join("keep")).unwrap(), b"user artifact");
            std::fs::remove_file(path).unwrap();
        }
        // Simulate a server restart: reuse only committed DB state and retained files.
        let reopened = RepositoryMemoryStore::at_artifacts(temp.path()).unwrap();
        let mut state = reopened.state().await.unwrap();
        finish_artifact_cleanup(&reopened, &mut state)
            .await
            .unwrap();
        assert!(reopened.state().await.unwrap().artifact_cleanup.is_none());
        assert!(reopened.wiki_setup(workspace).unwrap().is_none());
        finish_artifact_cleanup(&reopened, &mut state)
            .await
            .unwrap();
    }
}
