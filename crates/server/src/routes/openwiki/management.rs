//! Explicit settings writes/deletion; no model execution or implicit generation.
use serde::Serialize;
use services::services::openwiki::{WikiPublicationRequest, management as files};
use utils::{path::reject_symlinks, repository_wiki::RepositoryWikiFileOperation};

use super::*;

#[derive(Debug, Serialize, TS)]
pub struct RepositoryWikiFile {
    pub path: String,
    pub content: String,
    pub default_content: String,
    pub exists: bool,
}

#[derive(Debug, Serialize, TS)]
pub struct RepositoryWikiFiles {
    pub repository_id: Uuid,
    pub branch: String,
    pub source: String,
    pub files: Vec<RepositoryWikiFile>,
}

#[derive(Debug, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct SaveRepositoryWikiFile {
    pub branch: String,
    pub source: String,
    pub path: String,
    pub content: String,
}

#[derive(Debug, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct DeleteRepositoryWiki {
    pub branch: String,
    pub source: String,
    pub confirmation: String,
}

#[derive(Debug, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct RebuildRepositoryWiki {
    pub branch: String,
    pub source: String,
    #[ts(optional)]
    pub project_id: Option<Uuid>,
}

/// The selected branch is authoritative; when its checkout is available, show
/// the actual user file as well, including edits that Git has not committed.
fn worktree_content(root: &FsPath, path: &str) -> anyhow::Result<Option<String>> {
    let path = root.join(path);
    reject_symlinks(&path)?;
    match std::fs::metadata(&path) {
        Ok(metadata) => {
            anyhow::ensure!(
                metadata.is_file() && metadata.len() <= 1024 * 1024,
                "Configuration is not a regular UTF-8 file within the size limit"
            );
            Ok(Some(std::fs::read_to_string(path)?))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn ensure_configuration_clean(
    deployment: &DeploymentImpl,
    repo: &Repo,
    source: &str,
    paths: &[&str],
) -> anyhow::Result<()> {
    if deployment.git().get_head_info(&repo.path)?.oid != source {
        return Ok(());
    }
    let snapshot = deployment.git().snapshot(&repo.path, source)?;
    let entries = snapshot.entries()?;
    for path in paths {
        let committed = entries
            .iter()
            .find(|entry| entry.path == *path)
            .map(|entry| snapshot.read_blob(entry, 1024 * 1024))
            .transpose()?
            .flatten();
        let actual = worktree_content(&repo.path, path)?.map(String::into_bytes);
        anyhow::ensure!(
            actual == committed,
            "{path} has uncommitted changes; commit or resolve them before repository settings save or Wiki generation. The actual file was preserved."
        );
    }
    Ok(())
}

pub async fn get_files(
    State(deployment): State<DeploymentImpl>,
    Path(id): Path<Uuid>,
) -> Result<Json<ApiResponse<RepositoryWikiFiles>>, ApiError> {
    let repo = repo(&deployment, id).await?;
    let (state, _) = status_snapshot(&deployment, id).await?;
    let branch = state
        .state
        .target_branch
        .context("Choose a target branch")
        .map_err(api_error)?;
    let source = deployment.git().get_branch_oid(&repo.path, &branch)?;
    let snapshot = deployment.git().snapshot(&repo.path, &source)?;
    let entries = snapshot.entries()?;
    let entry = entries.iter().find(|entry| entry.path == files::IGNORE);
    let actual = if deployment.git().get_head_info(&repo.path)?.oid == source {
        worktree_content(&repo.path, files::IGNORE).map_err(api_error)?
    } else {
        None
    };
    let exists = actual.is_some() || entry.is_some();
    let content = if let Some(actual) = actual {
        actual
    } else if let Some(entry) = entry {
        String::from_utf8(
            snapshot
                .read_blob(entry, 1024 * 1024)?
                .context("Configuration file too large")
                .map_err(api_error)?,
        )
        .map_err(api_error)?
    } else {
        files::DEFAULT_IGNORE.into()
    };
    Ok(Json(ApiResponse::success(RepositoryWikiFiles {
        repository_id: id,
        branch,
        source,
        files: vec![RepositoryWikiFile {
            path: files::IGNORE.into(),
            content,
            default_content: files::DEFAULT_IGNORE.into(),
            exists,
        }],
    })))
}

pub async fn save_file(
    State(deployment): State<DeploymentImpl>,
    Path(id): Path<Uuid>,
    Json(request): Json<SaveRepositoryWikiFile>,
) -> Result<Json<ApiResponse<RepositoryWikiFiles>>, ApiError> {
    if request.path != files::IGNORE || request.content.len() > 1024 * 1024 {
        return Err(api_error("Invalid OpenWiki configuration file or size"));
    }
    mutate(
        &deployment,
        id,
        &request.branch,
        &request.source,
        Some(&request.content),
        None,
    )
    .await
    .map_err(api_error)?;
    get_files(State(deployment), Path(id)).await
}

pub async fn delete_wiki(
    State(deployment): State<DeploymentImpl>,
    Path(id): Path<Uuid>,
    Json(request): Json<DeleteRepositoryWiki>,
) -> Result<Json<ApiResponse<RepositoryDocumentation>>, ApiError> {
    mutate(
        &deployment,
        id,
        &request.branch,
        &request.source,
        None,
        Some(&request.confirmation),
    )
    .await
    .map_err(api_error)?;
    get_status(State(deployment), Path(id)).await
}

async fn mutate(
    deployment: &DeploymentImpl,
    id: Uuid,
    branch: &str,
    source: &str,
    save: Option<&str>,
    confirmation: Option<&str>,
) -> anyhow::Result<()> {
    let _admission = services::services::integration_admission::MUTATIONS
        .lock()
        .await;
    let repo = repo(deployment, id).await?;
    if save.is_none() {
        anyhow::ensure!(
            confirmation == Some(format!("{}/openwiki", repo.name).as_str()),
            "Repository deletion confirmation does not match"
        );
    }
    services::services::repo::initialize_documentation(&deployment.db().pool, &repo).await?;
    let _lock = utils::repository_wiki::try_lock(repo.id)?;
    let mut state = repository_wiki::state(&deployment.db().pool, repo.id).await?;
    confirm_interrupted(deployment, &repo, &mut state, false).await?;
    anyhow::ensure!(
        state.active_run_id.is_none()
            && state.active_source_commit.is_none()
            && state.file_operation.is_none(),
        "Repository maintenance is active"
    );
    anyhow::ensure!(
        state.target_branch.as_deref() == Some(branch)
            && deployment.git().get_branch_oid(&repo.path, branch)? == source,
        "Repository target changed; reload settings before saving"
    );
    anyhow::ensure!(
        !deployment.git().is_remote_branch(&repo.path, branch)?,
        "Select a local integrated branch"
    );
    if save.is_some() {
        ensure_configuration_clean(deployment, &repo, source, &[files::IGNORE])?;
    }
    let storage = deployment
        .git()
        .storage_identity(&repo.path)?
        .to_string_lossy()
        .into_owned();
    let pending = integration_busy(&deployment.db().pool, &storage).await?;
    anyhow::ensure!(
        !pending,
        "Auto-merge is active; finish it before changing Wiki files"
    );
    let workspace = super::super::workspaces::create::create_workspace_record_with_owner(
        deployment,
        Some(format!("OpenWiki settings: {}", repo.display_name)),
        Some(&db::models::workspace_usage::WorkspaceExecutionOwner::new(
            db::models::workspace_usage::OPENWIKI_SYNC,
            repo.id,
            None,
        )),
    )
    .await?;
    let result = async {
        let preparation = preparation::begin(&deployment.db().pool, workspace.id).await?;
        WorkspaceRepo::create_many(
            &deployment.db().pool,
            workspace.id,
            &[CreateWorkspaceRepo {
                repo_id: id,
                target_branch: branch.into(),
            }],
        )
        .await?;
        let container = deployment
            .container()
            .ensure_container_exists(&workspace)
            .await?;
        let placed =
            WorkspaceRepo::find_repo_for_workspace(&deployment.db().pool, workspace.id, repo.id)
                .await?
                .context("Maintenance repository missing")?;
        let root = placed.worktree_dir(&container);
        anyhow::ensure!(
            deployment.git().get_head_info(&root)?.oid == source
                && deployment
                    .git()
                    .get_diff_file_paths(&root, &source.parse()?)?
                    .is_empty(),
            "Repository setup changed the maintenance snapshot"
        );
        let paths = if let Some(content) = save {
            let destination = root.join(files::IGNORE);
            reject_symlinks(&destination)?;
            std::fs::create_dir_all(
                destination
                    .parent()
                    .context("Missing configuration parent")?,
            )?;
            std::fs::write(destination, content)?;
            vec![files::IGNORE.into()]
        } else {
            let paths = files::remove_generated(&root, source)?;
            anyhow::ensure!(!paths.is_empty(), "No generated Wiki to delete");
            paths
        };
        // Persist ownership before any Git publication. Recovery replays only this
        // immutable candidate, never reruns deletion against a newer branch.
        state.file_operation = Some(RepositoryWikiFileOperation {
            id: Uuid::new_v4(),
            workspace_id: workspace.id,
            source: source.into(),
            branch: branch.into(),
            paths,
            delete: save.is_none(),
        });
        let operation = state.file_operation.as_ref().unwrap();
        Workspace::bind_execution_owner(
            &deployment.db().pool,
            workspace.id,
            db::models::workspace_usage::OPENWIKI_SYNC,
            operation.id,
        )
        .await?;
        state.maintenance_workspace_id = Some(workspace.id);
        state.maintenance_session_id = None;
        repository_wiki::save_state(&deployment.db().pool, repo.id, &state).await?;
        drop(preparation);
        finish_file_operation(deployment, &repo, &mut state, true).await
    }
    .await;
    if let Err(error) = &result
        && repository_wiki::state(&deployment.db().pool, repo.id)
            .await?
            .file_operation
            .is_none()
        && let Some(current) = Workspace::find_by_id(&deployment.db().pool, workspace.id).await?
        && let Some(owner) = current.execution_owner
        && owner.result.is_none()
    {
        Workspace::save_execution_result(
            &deployment.db().pool,
            workspace.id,
            db::models::workspace_usage::OPENWIKI_SYNC,
            owner.run_id,
            &db::models::workspace_usage::WorkspaceExecutionResult {
                status: db::models::workspace_usage::WorkspaceExecutionTerminalStatus::Failed,
                completed_at: chrono::Utc::now(),
                error: Some(format!("{error:#}")),
                wiki_commit: None,
                no_op: false,
            },
        )
        .await?;
        release_maintenance(deployment, workspace.id);
    }
    result
}

pub(super) async fn finish_file_operation(
    deployment: &DeploymentImpl,
    repo: &Repo,
    state: &mut DocumentationState,
    publish: bool,
) -> anyhow::Result<()> {
    let operation = state
        .file_operation
        .clone()
        .context("Missing file operation")?;
    let workspace = Workspace::find_by_id(&deployment.db().pool, operation.workspace_id)
        .await?
        .context("Maintenance workspace missing")?;
    let placed =
        WorkspaceRepo::find_repo_for_workspace(&deployment.db().pool, workspace.id, repo.id)
            .await?
            .context("Maintenance repository missing")?;
    let root = PathBuf::from(
        workspace
            .container_ref
            .as_ref()
            .context("Maintenance path missing")?,
    )
    .join(placed.worktree_name());
    let request = WikiPublicationRequest {
        repository_root: &repo.path,
        maintenance_root: &root,
        maintenance_branch: &workspace.branch,
        target_branch: &operation.branch,
        source_commit: &operation.source,
        run_id: operation.id,
        require_quickstart: false,
    };
    let mut result = Err(anyhow::anyhow!(
        "OpenWiki file operation interrupted before publication"
    ));
    if publish {
        result = services::services::openwiki::publish_repository_files(
            deployment.git(),
            &deployment.db().pool,
            repo.id,
            &request,
            Some(&operation.paths),
        )
        .await;
    }
    if result.is_err() {
        match services::services::openwiki::inspect_wiki_publication(
            deployment.git(),
            &deployment.db().pool,
            repo.id,
            &repo.path,
            &operation.branch,
            &operation.source,
            operation.id,
        )
        .await
        {
            Ok(Some(published)) => result = Ok(published),
            Ok(None) => {}
            Err(error) => {
                state.error = Some(format!("OpenWiki file publication unconfirmed: {error:#}"));
                repository_wiki::save_state(&deployment.db().pool, repo.id, state).await?;
                return Err(error);
            }
        }
    }
    use db::models::workspace_usage::{
        WorkspaceExecutionResult, WorkspaceExecutionTerminalStatus as Status,
    };
    let outcome = WorkspaceExecutionResult {
        status: if result.is_ok() {
            Status::Succeeded
        } else {
            Status::Failed
        },
        completed_at: chrono::Utc::now(),
        error: result.as_ref().err().map(|error| format!("{error:#}")),
        wiki_commit: result.as_ref().ok().and_then(|(commit, _)| commit.clone()),
        no_op: result.as_ref().is_ok_and(|(_, no_op)| *no_op),
    };
    if operation.delete && result.is_ok() {
        state.unverified_before = None;
        state.generation_suppressed = true;
        state.quality_warnings.clear();
    }
    state.file_operation = None;
    state.error = None;
    state.maintenance_session_id = None;
    let mut tx = deployment.db().pool.begin_with("BEGIN IMMEDIATE").await?;
    Workspace::save_execution_result_on(
        &mut tx,
        operation.workspace_id,
        db::models::workspace_usage::OPENWIKI_SYNC,
        Some(operation.id),
        &outcome,
    )
    .await?;
    repository_wiki::save_state_on(repo.id, &mut tx, state).await?;
    db::ui_changes::commit(
        tx,
        &deployment.db().pool,
        db::ui_changes::UiChange::Workspaces,
    )
    .await?;
    release_maintenance(deployment, operation.workspace_id);
    if publish {
        result?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(root: &FsPath, args: &[&str]) -> String {
        let result = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap().trim().into()
    }

    #[tokio::test]
    #[ignore = "requires a fresh task-owned lvk-openwiki-files-* LVK_INSTANCE_DIR; run alone"]
    async fn settings_and_deletion_use_isolated_publication_and_never_start_generation()
    -> anyhow::Result<()> {
        let instance = PathBuf::from(std::env::var("LVK_INSTANCE_DIR")?);
        anyhow::ensure!(
            instance.is_absolute()
                && instance
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("lvk-openwiki-files-")
        );
        anyhow::ensure!(!instance.join("data/db.v2.sqlite").exists());
        let shutdown = tokio_util::sync::CancellationToken::new();
        let deployment = DeploymentImpl::new(shutdown.clone()).await?;
        let result = exercise(&deployment, &instance).await;
        shutdown.cancel();
        result
    }

    async fn exercise(deployment: &DeploymentImpl, instance: &FsPath) -> anyhow::Result<()> {
        anyhow::ensure!(utils::assets::asset_dir().starts_with(instance));
        let root = instance.join("fixture");
        std::fs::create_dir_all(root.join("openwiki"))?;
        git(&root, &["init", "-b", "main"]);
        git(&root, &["config", "commit.gpgSign", "false"]);
        git(&root, &["config", "user.name", "Fixture"]);
        git(&root, &["config", "user.email", "fixture@example.invalid"]);
        std::fs::write(root.join("source"), "current implementation")?;
        std::fs::write(root.join("openwiki/index.md"), "# Generated index")?;
        std::fs::write(
            root.join("openwiki/old.md"),
            "---\ngenerated: { by: codex }\n---\n# Operational knowledge",
        )?;
        std::fs::write(
            root.join("openwiki/unmarked.md"),
            "markerless generated documentation",
        )?;
        std::fs::write(
            root.join("AGENTS.md"),
            "prefix\n<!-- OPENWIKI:START -->generated<!-- OPENWIKI:END -->\nsuffix  \n",
        )?;
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "fixture source"]);
        let repo = Repo::find_or_create(&deployment.db().pool, &root, "Fixture").await?;
        use utils::repository_wiki::DocumentationMode;
        let before = saved_state(&deployment.db().pool, &repo).await?;
        assert_eq!(before.documentation_mode, DocumentationMode::Disabled);
        let token = settings_token(&before);
        let request = |documentation_mode| ConfigureDocumentation {
            documentation_mode,
            target_branch: None,
            output_language: None,
        };
        configure_checked(
            deployment,
            repo.id,
            request(DocumentationMode::General),
            Some(&token),
        )
        .await?;
        assert!(matches!(
            configure_checked(
                deployment,
                repo.id,
                request(DocumentationMode::Disabled),
                Some(&token)
            )
            .await,
            Err(ApiError::Conflict(_))
        ));
        let general = saved_state(&deployment.db().pool, &repo).await?;
        assert_eq!(general.documentation_mode, DocumentationMode::General);
        assert_eq!(general.target_branch, before.target_branch);
        assert_eq!(general.output_language, before.output_language);
        let _ = configure(
            State(deployment.clone()),
            Path(repo.id),
            Json(ConfigureDocumentation {
                documentation_mode: DocumentationMode::OpenWiki,
                target_branch: Some("main".into()),
                output_language: Some("en".into()),
            }),
        )
        .await?;
        let Json(response) = get_files(State(deployment.clone()), Path(repo.id)).await?;
        let initial = response
            .into_data()
            .context("Missing configuration response")?;
        assert_eq!(initial.files.len(), 1);
        assert_eq!(initial.files[0].path, files::IGNORE);
        assert!(!initial.files[0].exists);
        assert!(initial.files[0].content.is_empty());
        assert!(!root.join(files::INSTRUCTIONS).exists());
        let request = |path: &str| SaveRepositoryWikiFile {
            branch: "main".into(),
            source: initial.source.clone(),
            path: path.into(),
            content: "replacement".into(),
        };
        assert!(
            save_file(
                State(deployment.clone()),
                Path(repo.id),
                Json(request(files::INSTRUCTIONS)),
            )
            .await
            .is_err()
        );
        assert_eq!(git(&root, &["rev-parse", "HEAD"]), initial.source);
        assert!(!root.join(files::INSTRUCTIONS).exists());
        std::fs::write(root.join(files::INSTRUCTIONS), "user instructions")?;
        git(&root, &["add", files::INSTRUCTIONS]);
        git(&root, &["commit", "-m", "user supplied instructions"]);
        let source = git(&root, &["rev-parse", "HEAD"]);
        assert!(
            save_file(
                State(deployment.clone()),
                Path(repo.id),
                Json(SaveRepositoryWikiFile {
                    source: source.clone(),
                    ..request(files::INSTRUCTIONS)
                }),
            )
            .await
            .is_err()
        );
        let Json(files) = get_files(State(deployment.clone()), Path(repo.id)).await?;
        let files = files.into_data().unwrap();
        assert_eq!(files.files.len(), 1);
        assert_eq!(files.files[0].path, files::IGNORE);
        assert_eq!(
            std::fs::read_to_string(root.join(files::INSTRUCTIONS))?,
            "user instructions"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("openwiki/old.md"))?,
            "---\ngenerated: { by: codex }\n---\n# Operational knowledge"
        );
        assert!(
            mutate(
                deployment,
                repo.id,
                "main",
                &initial.source,
                Some("secret/"),
                None
            )
            .await
            .is_err()
        );
        mutate(
            deployment,
            repo.id,
            "main",
            &source,
            Some("# saved exclusions\n"),
            None,
        )
        .await?;
        let source = git(&root, &["rev-parse", "HEAD"]);
        assert!(
            mutate(
                deployment,
                repo.id,
                "main",
                &source,
                None,
                Some("wrong/openwiki")
            )
            .await
            .is_err()
        );
        let mut state = repository_wiki::state(&deployment.db().pool, repo.id).await?;
        state.active_run_id = Some(Uuid::new_v4());
        repository_wiki::save_state(&deployment.db().pool, repo.id, &state).await?;
        let confirmation = format!("{}/openwiki", repo.name);
        assert!(
            mutate(
                deployment,
                repo.id,
                "main",
                &source,
                None,
                Some(&confirmation)
            )
            .await
            .is_err()
        );
        state.active_run_id = None;
        repository_wiki::save_state(&deployment.db().pool, repo.id, &state).await?;
        let local_file = root.join("untracked");
        std::fs::write(&local_file, "user data")?;
        let rejection = mutate(
            deployment,
            repo.id,
            "main",
            &source,
            None,
            Some(&confirmation),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            rejection.downcast_ref::<git::GitServiceError>(),
            Some(git::GitServiceError::WorktreeDirty(..))
        ));
        let rejected = repository_wiki::state(&deployment.db().pool, repo.id).await?;
        assert!(rejected.file_operation.is_none() && !rejected.generation_suppressed);
        assert_eq!(git(&root, &["rev-parse", "main"]), source);
        assert_eq!(std::fs::read_to_string(&local_file)?, "user data");
        std::fs::remove_file(local_file)?;
        // Pause the real deletion before its checkpoint. First wait for ownership,
        // then hold SQLite's writer while the detached publisher holds the target ref.
        let gate = deployment.git().try_publication_guard(&root)?;
        let deletion = tokio::spawn({
            let deployment = deployment.clone();
            let source = source.clone();
            let id = repo.id;
            async move { mutate(&deployment, id, "main", &source, None, Some(&confirmation)).await }
        });
        use tokio::time::{Duration, sleep, timeout};
        let op = timeout(Duration::from_secs(10), async {
            loop {
                if let Some(op) = repository_wiki::state(&deployment.db().pool, repo.id)
                    .await?
                    .file_operation
                {
                    return Ok::<_, anyhow::Error>(op);
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await??;
        let writer = deployment.db().pool.begin_with("BEGIN IMMEDIATE").await?;
        drop(gate);
        timeout(Duration::from_secs(5), async {
            while !root.join(".git/refs/heads/main.lock").exists() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        deletion.abort();
        assert!(deletion.await.unwrap_err().is_cancelled());
        assert!(
            repository_wiki::publication(&deployment.db().pool, repo.id, op.id)
                .await?
                .is_none()
        );
        // An absent checkpoint is still unconfirmed while the publisher is alive.
        let inspection = services::services::openwiki::inspect_wiki_publication(
            deployment.git(),
            &deployment.db().pool,
            repo.id,
            &root,
            "main",
            &source,
            op.id,
        );
        tokio::pin!(inspection);
        assert!(
            timeout(Duration::from_millis(150), &mut inspection)
                .await
                .is_err()
        );
        assert!(
            repository_wiki::state(&deployment.db().pool, repo.id)
                .await?
                .file_operation
                .is_some()
        );
        assert!(
            Workspace::find_by_id(&deployment.db().pool, op.workspace_id)
                .await?
                .unwrap()
                .execution_owner
                .unwrap()
                .result
                .is_none()
        );
        writer.rollback().await?;
        let published = inspection.await?.context("Expected completed deletion")?;
        assert_eq!(published, (Some(git(&root, &["rev-parse", "main"])), false));
        let _lock = utils::repository_wiki::try_lock(repo.id)?;
        let mut pending = repository_wiki::state(&deployment.db().pool, repo.id).await?;
        super::super::confirm_interrupted(deployment, &repo, &mut pending, false).await?;
        drop(_lock);
        let outcome = Workspace::find_by_id(&deployment.db().pool, op.workspace_id)
            .await?
            .unwrap()
            .execution_owner
            .unwrap()
            .0
            .result
            .unwrap();
        assert_eq!(
            outcome.status,
            db::models::workspace_usage::WorkspaceExecutionTerminalStatus::Succeeded
        );
        assert_eq!(outcome.wiki_commit, published.0);
        let (state, _) = status_snapshot(deployment, repo.id).await?;
        assert!(!state.wiki_exists && state.state.generation_suppressed);
        let ordinary_sync = sync(
            State(deployment.clone()),
            Path(repo.id),
            Json(Default::default()),
        )
        .await;
        assert!(ordinary_sync.is_err());
        assert!(
            ordinary_sync
                .unwrap_err()
                .to_string()
                .contains("explicit Initialize")
        );
        let visible = super::super::canonical_snapshot(deployment, repo.id).await?;
        assert!(!visible.exists && visible.index.is_none() && visible.pages.is_empty());
        assert_eq!(state.status, RepositoryWikiStatus::Uninitialized);
        assert!(state.state.file_operation.is_none());
        assert_eq!(
            std::fs::read_to_string(root.join(files::INSTRUCTIONS))?,
            "user instructions"
        );
        assert_eq!(
            std::fs::read_to_string(root.join(files::IGNORE))?,
            "# saved exclusions\n"
        );
        assert!(!root.join("openwiki/unmarked.md").exists());
        assert_eq!(
            std::fs::read_to_string(root.join("AGENTS.md"))?,
            "prefix\n<!-- OPENWIKI:START -->generated<!-- OPENWIKI:END -->\nsuffix  \n"
        );
        assert!(!root.join("openwiki/old.md").exists());
        assert!(
            git(&root, &["show", &format!("{source}:openwiki/old.md")])
                .contains("Operational knowledge")
        );
        let mut interrupted = repository_wiki::state(&deployment.db().pool, repo.id).await?;
        super::super::confirm_interrupted(deployment, &repo, &mut interrupted, false).await?;
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agent_runs")
            .fetch_one(&deployment.db().pool)
            .await?;
        assert_eq!(count, 0);
        Ok(())
    }
}
