use std::collections::HashSet;

use anyhow::{Context, ensure};
use db::models::{
    integration::{
        IntegrationIssueSnapshot, IntegrationPayload, IntegrationRun, IntegrationSelection,
        IntegrationSource,
    },
    repo::Repo,
    repository_state::RepositoryMemoryStore,
    workspace::Workspace,
    workspace_repo::WorkspaceRepo,
};
use deployment::Deployment;
use executors::{executors::BaseCodingAgent, profile::ExecutorConfig};
use services::services::container::ContainerService;
use sqlx::{Row, SqlitePool};
use uuid::Uuid;

use super::CreateIntegrationRequest;
use crate::DeploymentImpl;

#[derive(Debug, thiserror::Error)]
pub(super) enum SelectionChanged {
    #[error(
        "TARGET_CHANGED: target HEAD changed since selection; inspect and explicitly reselect it"
    )]
    Target,
    #[error(
        "SOURCE_CHANGED: adopted Workspace HEAD changed since selection; explicitly reselect the observed commit"
    )]
    Source,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum AdmissionFailure {
    #[error("{message}")]
    Rejected {
        code: &'static str,
        message: &'static str,
    },
    #[error("Admission outcome unavailable; inspect the request before retrying")]
    Uncertain,
}

pub(super) async fn freeze_documentation(
    pool: &SqlitePool,
    repo: &Repo,
    payload: &mut IntegrationPayload,
) -> anyhow::Result<()> {
    payload.wiki_enabled =
        match RepositoryMemoryStore::read_only_configured_for_repository(pool, &repo.name, repo.id)
            .await?
        {
            Some(store) => {
                let state = store.state().await?;
                ensure!(
                    state.file_operation.is_none()
                        && state.active_source_commit.is_none()
                        && state.active_run_id.is_none(),
                    "Repository Wiki maintenance is active"
                );
                payload.documentation_mode = state.documentation_mode;
                state.openwiki_enabled() && !state.generation_suppressed
            }
            None => {
                payload.documentation_mode = Default::default();
                false
            }
        };
    Ok(())
}

pub(super) async fn idle(deployment: &DeploymentImpl, workspace: Uuid) -> anyhow::Result<()> {
    let pool = &deployment.db().pool;
    let active: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_runs WHERE workspace_id=? AND status NOT IN ('succeeded','failed','cancelled','crashed','audit_failed')) OR EXISTS(SELECT 1 FROM execution_processes p JOIN sessions s ON s.id=p.session_id WHERE s.workspace_id=? AND p.status='running') OR EXISTS(SELECT 1 FROM agent_process_registry p JOIN agent_run_attempts a ON a.id=p.run_attempt_id JOIN agent_runs r ON r.id=a.agent_run_id WHERE r.workspace_id=? AND (p.registry_status IN ('spawned','running','unreachable') OR (p.registry_status='reserved' AND (p.host_endpoint IS NOT NULL OR p.host_token IS NOT NULL OR p.host_pid IS NOT NULL OR p.pid IS NOT NULL))))")
        .bind(workspace).bind(workspace).bind(workspace).fetch_one(pool).await?;
    ensure!(
        !active,
        "Workspace {workspace} has an active or unconfirmed writer"
    );
    ensure!(
        deployment.container().scripts_settled(workspace).await?,
        "Workspace {workspace} has unfinished script finalisation/process cleanup"
    );
    Ok(())
}

/// Freeze only this Workspace's semantic records already contained in the
/// selected source commit. Later commits cannot enter a retry's event set.
pub(super) async fn selected_manifest_ids(
    store: &RepositoryMemoryStore,
    git: &git::GitService,
    repo: &Repo,
    workspace_id: Uuid,
    commit: &str,
) -> Vec<Uuid> {
    let mut event_ids = Vec::new();
    let mut after = None;
    loop {
        let page = match store.discover_events(repo.id, after.as_deref(), 100).await {
            Ok(page) => page,
            Err(error) => {
                tracing::warn!(%error, "Auto-merge memory discovery unavailable");
                break;
            }
        };
        for event in page.records {
            if event.workspace_id == workspace_id
                && git
                    .is_ancestor(&repo.path, &event.source_commit, commit)
                    .unwrap_or(false)
            {
                event_ids.push(event.event_id);
            }
        }
        after = page.next_after;
        if after.is_none() {
            break;
        }
    }
    event_ids.sort();
    event_ids
}

pub(super) async fn source(
    deployment: &DeploymentImpl,
    request: &CreateIntegrationRequest,
    selected: &IntegrationSelection,
) -> anyhow::Result<IntegrationSource> {
    source_from_main(&deployment.db().pool, deployment.git(), request, selected).await
}

/// Resolve only immutable inputs available on Main. This step may run after
/// restart with no Worker connection or live Workspace.
pub(super) async fn source_from_main(
    pool: &SqlitePool,
    git: &git::GitService,
    request: &CreateIntegrationRequest,
    selected: &IntegrationSelection,
) -> anyhow::Result<IntegrationSource> {
    let row=sqlx::query("SELECT i.title,i.status_id,i.integration_revision,i.simple_id,v.id AS version_id,v.revision AS version_revision,v.description AS version_body,v.acceptance_criteria,v.acceptance_result FROM local_issues i JOIN issue_versions v ON v.id=i.current_version_id AND v.issue_id=i.id JOIN local_workspace_links l ON l.issue_id=i.id WHERE i.id=? AND i.project_id=? AND l.workspace_id=?")
        .bind(selected.card_id).bind(request.project_id).bind(selected.workspace_id).fetch_optional(pool).await?.context("Adopted Workspace must be currently linked to the selected local Card/project")?;
    let snapshot = IntegrationIssueSnapshot {
        issue_id: selected.card_id,
        simple_id: row.try_get("simple_id")?,
        title: row.try_get("title")?,
        version_id: row.try_get("version_id")?,
        version_revision: row.try_get("version_revision")?,
        body: row
            .try_get::<Option<String>, _>("version_body")?
            .unwrap_or_default(),
        acceptance_criteria: row.try_get("acceptance_criteria")?,
        acceptance_result: row.try_get("acceptance_result")?,
        frozen_at: chrono::Utc::now().to_rfc3339(),
    };
    let repo = Repo::find_by_id(pool, request.repository_id)
        .await?
        .context("Repository missing")?;
    let workspace = Workspace::find_by_id(pool, selected.workspace_id)
        .await?
        .context("Workspace missing")?;
    ensure!(
        !workspace.is_direct_folder(),
        "Direct folder workspaces do not support Auto-merge"
    );
    let membership = WorkspaceRepo::find_by_workspace_and_repo_id(pool, workspace.id, repo.id)
        .await?
        .context("Selected Workspace does not contain this repository")?;
    ensure!(
        membership.target_branch == request.target_branch.trim_start_matches("refs/heads/"),
        "Choose the merge target recorded by the Workspace"
    );
    let commit = match services::services::integration_admission::wiki_code_candidates(
        pool,
        &repo,
        &[workspace.id],
    )
    .await?
    .remove(&workspace.id)
    {
        Some(code) => {
            code.context("Wiki maintenance started but no stopped Code candidate can be confirmed")?
        }
        None => git.get_branch_oid(&repo.path, &workspace.branch)?,
    };
    #[cfg(target_os = "linux")]
    if let Some(assignment) =
        db::models::workspace_assignment::Assignment::find(pool, workspace.id).await?
    {
        let receipt =
            services::services::remote_workspace::verified_collection(pool, &assignment).await?;
        if receipt.heads.get(&repo.id) != Some(&commit) {
            return Err(SelectionChanged::Source.into());
        }
    }
    if commit != selected.expected_commit {
        return Err(SelectionChanged::Source.into());
    }
    // Only this immutable commit is selected. Uncommitted work, Goals, other
    // Workspaces and other repositories are not part of this operation.
    let event_ids = if let Some(store) =
        RepositoryMemoryStore::read_only_configured_for_repository(pool, &repo.name, repo.id)
            .await?
    {
        selected_manifest_ids(&store, git, &repo, workspace.id, &commit).await
    } else {
        Vec::new()
    };
    Ok(IntegrationSource {
        selection: selected.clone(),
        branch: workspace.branch,
        commit,
        title: row.try_get("title")?,
        description: None,
        issue_snapshot: Some(snapshot),
        retry_context: None,
        status_id: row.try_get("status_id")?,
        requirements_revision: row.try_get("integration_revision")?,
        event_ids,
        related_workspaces: vec![selected.workspace_id],
        done_result: None,
    })
}

/// Capture the local target used by the formal frozen candidate. The caller
/// holds the existing admission mutation lock; publication rechecks it later.
pub(super) fn observe_target(
    git: &git::GitService,
    repository: &std::path::Path,
    branch: &str,
    expected: Option<&str>,
) -> anyhow::Result<String> {
    let observed = git.get_branch_oid(repository, branch)?;
    if expected.is_some_and(|expected| expected != observed) {
        return Err(SelectionChanged::Target.into());
    }
    Ok(observed)
}

/// Each retry selects a repair commit. Keep its original inputs flat, replacing
/// intermediate generated Issues with their already frozen source material.
pub(super) fn original_inputs(previous: &IntegrationRun) -> serde_json::Value {
    use serde_json::{Value, json};

    let references = previous
        .payload
        .reference_materials
        .as_ref()
        .unwrap_or(&Value::Null);
    let mut sources = Vec::new();
    let mut manifests = Vec::new();
    // Two repairs can share the same frozen ancestor. Deduplicate by reference
    // before copying potentially long snapshots into the next payload.
    let mut seen_sources = HashSet::new();
    let mut seen_manifests = HashSet::new();
    for source in &previous.payload.sources {
        let workspace = source.selection.workspace_id.to_string();
        let prior = &references["prior_integrations"][&workspace];
        if let Some(originals) = prior["sources"].as_array() {
            sources.extend(
                originals
                    .iter()
                    .filter(|item| seen_sources.insert(*item))
                    .cloned(),
            );
            if let Some(records) = prior["change_manifests"].as_array() {
                manifests.extend(records.iter().filter(|item| seen_manifests.insert(*item)));
            }
        } else {
            sources.push(json!({
                "issue_id":source.selection.card_id,"workspace_id":workspace,
                "commit":source.commit,"title":source.title,"issue":source.issue_snapshot,
            }));
            if let Some(record) = references["public_manifests"]
                .as_array()
                .and_then(|records| {
                    records
                        .iter()
                        .find(|record| record["workspace_id"] == workspace)
                })
            {
                manifests.push(record);
            }
        }
    }
    json!({
        "integration_id":previous.id,"base_commit":previous.payload.observed_target,
        "sources":sources,"change_manifests":manifests,
    })
}

pub(super) async fn submit(
    deployment: &DeploymentImpl,
    request: CreateIntegrationRequest,
) -> anyhow::Result<IntegrationRun> {
    submit_with_expected_target(deployment, request, None).await
}

pub(super) async fn submit_with_expected_target(
    deployment: &DeploymentImpl,
    request: CreateIntegrationRequest,
    expected_target: Option<&str>,
) -> anyhow::Result<IntegrationRun> {
    let _admission = services::services::integration_admission::MUTATIONS
        .lock()
        .await;
    let pool = &deployment.db().pool;
    ensure!(
        !request.selections.is_empty() && request.selections.len() <= 100,
        "Select one or more Cards (request safety bound exceeded)"
    );
    let cards: HashSet<_> = request.selections.iter().map(|s| s.card_id).collect();
    let workspaces: HashSet<_> = request.selections.iter().map(|s| s.workspace_id).collect();
    ensure!(
        cards.len() == request.selections.len() && workspaces.len() == cards.len(),
        "Use exactly one adopted Workspace per Card"
    );
    ensure!(
        request
            .executor_config
            .as_ref()
            .is_none_or(|c| c.executor == BaseCodingAgent::Codex),
        "Auto-merge requires the assigned Codex"
    );
    let target = request
        .target_branch
        .strip_prefix("refs/heads/")
        .unwrap_or(&request.target_branch);
    ensure!(
        !target.starts_with("refs/") && !target.starts_with('-'),
        "Choose a local target branch"
    );
    let target_ref = format!("refs/heads/{target}");
    let key = request.request_id.to_string();
    if let Some(run) =
        sqlx::query_as::<_, IntegrationRun>("SELECT * FROM integration_runs WHERE request_key=?")
            .bind(&key)
            .fetch_optional(pool)
            .await?
    {
        matches_request(&run, &request, &target_ref, expected_target)?;
        return Ok(run);
    }
    let repo = Repo::find_by_id(pool, request.repository_id)
        .await?
        .context("Repository missing")?;
    let config = request
        .executor_config
        .clone()
        .unwrap_or_else(|| ExecutorConfig::new(BaseCodingAgent::Codex));
    super::support::require_code_mode(&config)?;
    let project_repositories = super::project_repository_ids(pool, request.project_id).await?;
    ensure!(
        project_repositories.contains(&repo.id),
        "Repository must belong to this local project"
    );
    let observed_target = observe_target(deployment.git(), &repo.path, target, expected_target)?;
    let storage = deployment
        .git()
        .storage_identity(&repo.path)?
        .to_string_lossy()
        .into_owned();
    let mut prior = serde_json::Map::new();
    let mut sources = Vec::new();
    for selection in &request.selections {
        let selected = source(deployment, &request, selection).await?;
        // Carry frozen source attribution only. Never include previous reports,
        // instructions, private conversation or historical verification decisions.
        if let Some(previous)=sqlx::query_as::<_,IntegrationRun>(
            "SELECT * FROM integration_runs WHERE workspace_id=? AND repository_id=? AND project_id=? AND status IN ('blocked','cancelled','failed')")
            .bind(selection.workspace_id).bind(repo.id).bind(request.project_id).fetch_optional(pool).await? {
            prior.insert(selection.workspace_id.to_string(), original_inputs(&previous));
        }
        sources.push(selected);
    }
    let id = Uuid::new_v4();
    let card_id = Uuid::new_v4();
    let workspace_id = Uuid::new_v4();
    let name = format!(
        "Auto-merge: {} → {}",
        sources
            .iter()
            .map(|s| s.title.as_str())
            .collect::<Vec<_>>()
            .join(" · "),
        target
    );
    let branch = deployment
        .container()
        .git_branch_from_workspace(&workspace_id, &name)
        .await;
    let issue_archive_enabled = deployment.config().read().await.issue_archive_enabled;
    let mut issue_archive_repository_roots = std::collections::BTreeMap::new();
    if issue_archive_enabled {
        issue_archive_repository_roots.insert(repo.id, repo.path.clone());
        for other in Repo::find_by_ids(pool, &project_repositories).await? {
            issue_archive_repository_roots
                .entry(other.id)
                .or_insert(other.path);
        }
    }
    let mut payload = IntegrationPayload {
        issue_archive_enabled,
        issue_archive_repository_roots,
        issue_archive_public_origin: super::issue_archive::public_origin(
            std::env::var("LVK_PUBLIC_URL").ok().as_deref(),
        ),
        sources,
        reference_materials: (!prior.is_empty())
            .then(|| serde_json::json!({"prior_integrations":prior})),
        observed_target,
        card_id: Some(card_id),

        skip_validation: request
            .resolved_skip_validation(deployment.config().read().await.integration_skip_validation),
        executor_config: Some(serde_json::to_value(config)?),
        ..Default::default()
    };
    // Suggested commands are context, not a host-owned mandatory workflow.
    (
        payload.validation_settings_revision,
        payload.validation_suggestions,
    ) = super::support::validation_suggestions(&deployment.db().pool, repo.id)
        .await
        .unwrap_or_default();
    payload.instructions = request.instructions.clone().unwrap_or_default();
    freeze_documentation(&deployment.db().pool, &repo, &mut payload).await?;
    let run = IntegrationRun {
        id,
        request_key: key,
        project_id: request.project_id,
        repository_id: repo.id,
        storage_identity: storage,
        target_ref,
        status: "queued".into(),
        workspace_id: Some(workspace_id),
        session_id: None,
        agent_run_id: None,
        payload: sqlx::types::Json(payload),
        cancel_requested: false,
        error: None,
        created_at: String::new(),
        updated_at: String::new(),
    };
    run.create_with_card(pool, &branch, &name).await?;
    Ok(IntegrationRun::find(pool, id).await?)
}

pub(super) async fn verify_sources(
    deployment: &DeploymentImpl,
    run: &IntegrationRun,
) -> anyhow::Result<()> {
    let repo = Repo::find_by_id(&deployment.db().pool, run.repository_id)
        .await?
        .context("Repository missing")?;
    for frozen in &run.payload.sources {
        ensure!(
            deployment
                .git()
                .is_ancestor(&repo.path, &frozen.commit, &frozen.commit)?,
            "Selected commit is unavailable"
        );
    }
    Ok(())
}

pub(super) async fn release(pool: &SqlitePool, id: Uuid) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM integration_reservations WHERE run_id=?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

fn matches_request(
    run: &IntegrationRun,
    request: &CreateIntegrationRequest,
    target_ref: &str,
    expected_target: Option<&str>,
) -> anyhow::Result<()> {
    ensure!(
        run.payload.instructions == request.instructions.clone().unwrap_or_default(),
        "Idempotency conflict: instructions changed"
    );
    ensure!(
        run.project_id == request.project_id
            && run.repository_id == request.repository_id
            && run.target_ref == target_ref
            && request
                .skip_validation
                .is_none_or(|choice| run.payload.skip_validation == choice)
            && expected_target.is_none_or(|expected| expected == run.payload.observed_target)
            && run.payload.executor_config
                == Some(serde_json::to_value(
                    request
                        .executor_config
                        .clone()
                        .unwrap_or_else(|| ExecutorConfig::new(BaseCodingAgent::Codex))
                )?)
            && run.payload.sources.len() == request.selections.len()
            && run
                .payload
                .sources
                .iter()
                .zip(&request.selections)
                .all(|(s, r)| s.selection.card_id == r.card_id
                    && s.selection.workspace_id == r.workspace_id
                    && s.selection.expected_commit == r.expected_commit),
        "Idempotency conflict: explicit selection changed"
    );
    Ok(())
}

/// Called only after synchronous admission has returned an error. No admission
/// task remains running behind that return. Recheck its durable reservation under
/// the same mutation lock before distinguishing rejection from lost acknowledgement.
pub(super) async fn reconcile_failed_admission(
    pool: &SqlitePool,
    request: &CreateIntegrationRequest,
    expected_target: &str,
    error: &anyhow::Error,
) -> Result<IntegrationRun, AdmissionFailure> {
    let _admission = services::services::integration_admission::MUTATIONS
        .lock()
        .await;
    let record =
        sqlx::query_as::<_, IntegrationRun>("SELECT * FROM integration_runs WHERE request_key=?")
            .bind(request.request_id.to_string())
            .fetch_optional(pool)
            .await
            .map_err(|_| AdmissionFailure::Uncertain)?;
    if let Some(run) = record {
        let target = request
            .target_branch
            .strip_prefix("refs/heads/")
            .unwrap_or(&request.target_branch);
        matches_request(
            &run,
            request,
            &format!("refs/heads/{target}"),
            Some(expected_target),
        )
        .map_err(|_| AdmissionFailure::Uncertain)?;
        return Ok(run);
    }
    let (code, message) = match error.downcast_ref::<SelectionChanged>() {
        Some(SelectionChanged::Target) => (
            "target_changed",
            "Target HEAD changed; refresh candidates and explicitly reselect the target",
        ),
        Some(SelectionChanged::Source) => (
            "source_changed",
            "Source HEAD changed; refresh and explicitly reselect the adopted Workspace",
        ),
        None if matches!(
            error.downcast_ref::<git::GitServiceError>(),
            Some(git::GitServiceError::WorktreeDirty(..))
        ) =>
        {
            (
                "source_dirty",
                "Source has uncommitted changes; finish the work before Auto-merge",
            )
        }
        None => (
            "integration_not_admitted",
            "Auto-merge was not admitted; inspect source readiness, writer state and the selected target before a new request",
        ),
    };
    Err(AdmissionFailure::Rejected { code, message })
}
