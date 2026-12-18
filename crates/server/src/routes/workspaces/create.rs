use std::path::Path;

use axum::{Json, extract::State, response::Json as ResponseJson};
use db::models::{
    execution_process::ExecutionProcessRunReason,
    requests::{
        CreateAndStartWorkspaceRequest, CreateAndStartWorkspaceResponse, CreateWorkspaceApiRequest,
        CreateWorkspaceMode,
    },
    session::{CreateSession, Session},
    workspace::{CreateWorkspace, Workspace},
    workspace_repo::WorkspaceRepo,
    workspace_usage::WorkspaceExecutionOwner,
};
use deployment::Deployment;
use services::services::container::ContainerService;
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{
    DeploymentImpl,
    error::ApiError,
    routes::{
        filesystem::validate_directory_path, sessions,
        workspaces::links::link_new_workspace_to_issue,
    },
};

pub(crate) async fn create_workspace_record(
    deployment: &DeploymentImpl,
    name: Option<String>,
) -> Result<Workspace, ApiError> {
    create_workspace_record_with_owner(deployment, name, None).await
}

/// Only product admission paths supply ownership, never a public request body.
pub(crate) async fn create_workspace_record_with_owner(
    deployment: &DeploymentImpl,
    name: Option<String>,
    owner: Option<&WorkspaceExecutionOwner>,
) -> Result<Workspace, ApiError> {
    create_workspace_record_with_identity(deployment, name, owner, Uuid::new_v4()).await
}

pub(crate) async fn create_workspace_record_with_identity(
    deployment: &DeploymentImpl,
    name: Option<String>,
    owner: Option<&WorkspaceExecutionOwner>,
    workspace_id: Uuid,
) -> Result<Workspace, ApiError> {
    create_at(deployment, name, owner, workspace_id, None).await
}

async fn create_at(
    deployment: &DeploymentImpl,
    name: Option<String>,
    owner: Option<&WorkspaceExecutionOwner>,
    workspace_id: Uuid,
    worker: Option<Uuid>,
) -> Result<Workspace, ApiError> {
    let branch_label = name
        .as_deref()
        .filter(|branch_label| !branch_label.is_empty())
        .unwrap_or("workspace");
    let git_branch_name = deployment
        .container()
        .git_branch_from_workspace(&workspace_id, branch_label)
        .await;

    let workspace = Workspace::create_with_initial_assignment(
        &deployment.db().pool,
        &CreateWorkspace {
            branch: git_branch_name,
            name: name.filter(|workspace_name| !workspace_name.is_empty()),
        },
        workspace_id,
        owner,
        worker,
    )
    .await?;

    Ok(workspace)
}

pub async fn create_workspace(
    State(deployment): State<DeploymentImpl>,
    Json(payload): Json<CreateWorkspaceApiRequest>,
) -> Result<ResponseJson<ApiResponse<Workspace>>, ApiError> {
    let workspace = create_workspace_record(&deployment, payload.name).await?;

    Ok(ResponseJson(ApiResponse::success(workspace)))
}

fn path_to_api_string(path: &Path) -> String {
    path.to_string_lossy().to_string()
}

async fn validate_direct_folder_path(
    deployment: &DeploymentImpl,
    directory_path: Option<String>,
) -> Result<std::path::PathBuf, ApiError> {
    let raw_path = directory_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| {
            ApiError::BadRequest(
                "A directory path is required for direct folder workspaces.".to_string(),
            )
        })?;

    validate_directory_path(deployment, raw_path).await
}

async fn create_direct_folder_workspace_record(
    deployment: &DeploymentImpl,
    name: Option<String>,
    directory_path: Option<String>,
) -> Result<Workspace, ApiError> {
    let selected_dir = validate_direct_folder_path(deployment, directory_path).await?;
    let selected_dir_str = path_to_api_string(&selected_dir);
    let workspace_id = Uuid::new_v4();
    let workspace_name = name.filter(|workspace_name| !workspace_name.is_empty());
    if deployment.git().is_inside_repository(&selected_dir) {
        return Err(ApiError::BadRequest("Choose a directory outside a Git repository, or use Git worktree development. Repository subdirectories are also Git workspaces.".into()));
    }
    Workspace::create_direct_folder(
        &deployment.db().pool,
        &CreateWorkspace {
            branch: "direct-folder".into(),
            name: workspace_name,
        },
        workspace_id,
        &selected_dir_str,
    )
    .await
    .map_err(ApiError::from)
}

pub async fn create_and_start_workspace(
    State(deployment): State<DeploymentImpl>,
    Json(mut payload): Json<CreateAndStartWorkspaceRequest>,
) -> Result<ResponseJson<ApiResponse<CreateAndStartWorkspaceResponse>>, ApiError> {
    crate::routes::issue_goal::prepare_workspace_prompt(&deployment.db().pool, &mut payload)
        .await?;
    create_and_start_workspace_admitted(deployment, payload, None).await
}

/// An internal admission receipt may supply a stable Workspace identity. The
/// ordinary UI request schema and creation flow are unchanged.
pub(crate) async fn create_and_start_workspace_admitted(
    deployment: DeploymentImpl,
    payload: CreateAndStartWorkspaceRequest,
    workspace_id: Option<Uuid>,
) -> Result<ResponseJson<ApiResponse<CreateAndStartWorkspaceResponse>>, ApiError> {
    create_and_start_workspace_checked(deployment, payload, workspace_id, false).await
}

pub(crate) async fn create_and_start_workspace_checked(
    deployment: DeploymentImpl,
    payload: CreateAndStartWorkspaceRequest,
    workspace_id: Option<Uuid>,
    validate_initial: bool,
) -> Result<ResponseJson<ApiResponse<CreateAndStartWorkspaceResponse>>, ApiError> {
    if workspace_id.is_some() && !matches!(payload.mode, CreateWorkspaceMode::Worktree) {
        return Err(ApiError::BadRequest(
            "Admitted Workspace identity requires Worktree mode".into(),
        ));
    }
    let CreateAndStartWorkspaceRequest {
        execution_host_id,
        literal_goal,
        mode,
        name,
        repos,
        directory_path,
        linked_issue,
        executor_config,
        prompt,
        use_saved_issue_prompt: _,
        selected_skills,
        resume_session_id,
        resume_scope_path,
    } = payload;

    let worker = super::remote::host_id(execution_host_id.as_deref().unwrap_or("main"))?;
    if let Some(worker) = worker {
        if !matches!(mode, CreateWorkspaceMode::Worktree)
            || resume_session_id.is_some()
            || resume_scope_path.is_some()
        {
            return Err(ApiError::BadRequest(
                "Remote execution requires a managed Workspace and a new Session".into(),
            ));
        }
        if !services::services::remote_workspace::transport::online(&deployment.db().pool, worker)
            .await
        {
            return Err(ApiError::Conflict("Worker disconnected".into()));
        }
    }
    if let Some(issue) = &linked_issue {
        use db::models::agent_runtime::{
            AgentRuntimePersistenceError, RunIssue, check_issue_run_mode,
        };
        use executors::executors::provider_adapter::resolve_execution_mode;
        check_issue_run_mode(
            &mut *deployment.db().pool.acquire().await?,
            RunIssue::Explicit {
                project_id: issue.remote_project_id,
                issue_id: issue.issue_id,
            },
            resolve_execution_mode(&executor_config),
        )
        .await
        .map_err(|error| match error {
            AgentRuntimePersistenceError::TodoRequiresReview => {
                ApiError::BadRequest(error.to_string())
            }
            AgentRuntimePersistenceError::Database(error) => ApiError::Database(error),
            other => ApiError::BadRequest(other.to_string()),
        })?;
    }

    if prompt.trim().is_empty() {
        return Err(ApiError::BadRequest(
            "A workspace prompt is required. Provide a non-empty `prompt`.".to_string(),
        ));
    }
    // The native objective must match the text validated at admission, including
    // leading/trailing whitespace now that Issue metadata is delivered separately.
    let workspace_prompt = if crate::routes::issue_goal::is_goal(&executor_config) {
        prompt
    } else {
        prompt.trim().to_owned()
    };
    if literal_goal {
        crate::routes::issue_goal::check_explicit_mode(&executor_config, Some(&workspace_prompt))?;
    } else {
        crate::routes::issue_goal::preflight(&executor_config, &workspace_prompt)?;
    }
    let resume_session_id = resume_session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(ToOwned::to_owned);
    let resume_scope_path = resume_scope_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(ToOwned::to_owned);

    let _issue_creation_guard = if let Some(link) = &linked_issue {
        Some(crate::routes::local_remote::issue_archive::lock_issue(link.issue_id).await)
    } else {
        None
    };
    if let Some(link) = &linked_issue {
        crate::routes::local_remote::issue_archive::require_unarchived(
            &deployment.db().pool,
            link.remote_project_id,
            link.issue_id,
        )
        .await?;
    }

    if matches!(mode, CreateWorkspaceMode::Worktree) {
        let unique: std::collections::HashSet<_> = repos.iter().map(|r| r.repo_id).collect();
        if unique.len() != repos.len() {
            return Err(ApiError::BadRequest(
                "Select each repository only once".into(),
            ));
        }
        for selected in &repos {
            let repo = db::models::repo::Repo::find_by_id(&deployment.db().pool, selected.repo_id)
                .await?
                .ok_or_else(|| ApiError::BadRequest("Repository not found".into()))?;
            if !deployment
                .git()
                .check_branch_exists(&repo.path, &selected.target_branch)?
            {
                return Err(ApiError::BadRequest(format!(
                    "Base branch '{}' is unavailable in '{}'",
                    selected.target_branch, repo.display_name
                )));
            }
        }
        if let Some(link) = &linked_issue {
            let preset = crate::routes::local_remote::project_creation_repository_ids(
                &deployment.db().pool,
                link.remote_project_id,
            )
            .await
            .map_err(|e| ApiError::BadRequest(e.to_string()))?;
            if repos.iter().any(|r| !preset.contains(&r.repo_id)) {
                return Err(ApiError::BadRequest("Choose repositories from this Project preset. Existing Workspace links do not change their repositories.".into()));
            }
        }
    }

    let id = workspace_id.unwrap_or_else(Uuid::new_v4);
    let record = match mode {
        CreateWorkspaceMode::Worktree => {
            if repos.is_empty() {
                return Err(ApiError::BadRequest(
                    "At least one repository is required".into(),
                ));
            }
            create_at(&deployment, name, None, id, worker).await?
        }
        CreateWorkspaceMode::DirectFolder => {
            create_direct_folder_workspace_record(&deployment, name, directory_path).await?
        }
    };
    let placement = async {
        let mut managed_workspace = deployment
            .workspace_manager()
            .load_managed_workspace(record)
            .await?;
        if matches!(mode, CreateWorkspaceMode::Worktree) {
            managed_workspace
                .add_repositories(&repos, deployment.git())
                .await
                .map_err(ApiError::from)?;
        }
        let workspace = managed_workspace.workspace.clone();
        tracing::info!("Created workspace {}", workspace.id);

        if let Some(linked_issue) = &linked_issue {
            link_new_workspace_to_issue(
                &deployment.db().pool,
                &workspace,
                linked_issue.remote_project_id,
                linked_issue.issue_id,
            )
            .await?;
        }

        let path = if let Some(worker) = worker {
            let path = services::services::remote_workspace::placement::initial(
                deployment.container(),
                &workspace,
                worker,
            )
            .await
            .map_err(super::remote::conflict)?;
            deployment.refresh_published_workspace_diff(workspace.id);
            path
        } else {
            deployment.container().create(&workspace).await?
        };
        Ok::<_, ApiError>((workspace, path))
    }
    .await;
    if placement.is_err() && worker.is_some() {
        services::services::remote_workspace::placement::fail_initial(&deployment.db().pool, id)
            .await?;
    }
    let (workspace, path) = placement?;
    let workspace = Workspace::find_by_id(&deployment.db().pool, workspace.id)
        .await?
        .ok_or_else(|| ApiError::BadRequest("Created workspace was not found".to_string()))?;
    if worker.is_some() {
        sessions::executor_config::validate_remote_config(
            &deployment.db().pool,
            workspace.id,
            &executor_config,
        )
        .await
        .map_err(|e| ApiError::InitialConfigurationRejected(e.to_string()))?;
    } else if validate_initial {
        let root = workspace.container_ref.as_deref().ok_or_else(|| {
            ApiError::InitialConfigurationRejected("Workspace root is missing".into())
        })?;
        crate::routes::sessions::executor_config::validate_initial_config(
            &executor_config,
            Path::new(root),
        )
        .await
        .map_err(|error| ApiError::InitialConfigurationRejected(error.to_string()))?;
    }
    let session = Session::create(
        &deployment.db().pool,
        &CreateSession {
            executor: Some(executor_config.executor.to_string()),
            name: None,
        },
        Uuid::new_v4(),
        workspace.id,
    )
    .await?;
    let workspace_repos =
        WorkspaceRepo::find_repos_for_workspace(&deployment.db().pool, workspace.id).await?;
    let mut selected_skills = selected_skills;
    if !workspace.is_direct_folder()
        && let Some(skills) = selected_skills.as_mut()
    {
        let root = Path::new(&path);
        let mappings: Vec<_> = workspace_repos
            .iter()
            .map(|repo| (repo.path.clone(), repo.worktree_dir(root)))
            .collect();
        executors::repo_skills::retarget_selected_skills(skills, &mappings);
    }
    let repos_with_setup = if workspace.is_direct_folder() {
        Vec::new()
    } else {
        workspace_repos
            .iter()
            .filter(|repo| repo.setup_script.is_some())
            .collect::<Vec<_>>()
    };

    let launch = sessions::CreateFollowUpAttempt {
        graph_snapshot_id: None,
        prompt: workspace_prompt,
        selected_skills,
        executor_config,
        resume_session_id,
        resume_scope_path,
    };
    let agent_run = if repos_with_setup
        .iter()
        .all(|repo| repo.parallel_setup_script)
    {
        for repo in repos_with_setup {
            if let Some(setup_action) = deployment
                .container()
                .setup_actions_for_repos(std::slice::from_ref(repo))
                && let Err(error) = deployment
                    .container()
                    .start_execution(
                        &workspace,
                        &session,
                        &setup_action,
                        &ExecutionProcessRunReason::SetupScript,
                    )
                    .await
            {
                tracing::warn!(
                    workspace_id = %workspace.id,
                    repo_id = %repo.id,
                    "failed to start parallel workspace setup script: {error:#}"
                );
            }
        }
        sessions::prepare_coding_agent_execution_for_session(
            &deployment,
            session,
            launch,
            sessions::AgentRunDispatch::Immediate,
            None,
            literal_goal,
        )
        .await?
    } else {
        let setup_action = deployment
            .container()
            .setup_actions_for_repos(&workspace_repos)
            .ok_or_else(|| {
                ApiError::BadRequest(
                    "Workspace setup configuration did not produce a setup action".to_string(),
                )
            })?;
        let reserved = sessions::prepare_coding_agent_execution_for_session(
            &deployment,
            session,
            launch,
            sessions::AgentRunDispatch::Reserved,
            None,
            literal_goal,
        )
        .await?;
        sessions::setup_gate::start_reserved_after_setup(
            &deployment,
            reserved.agent_run_id,
            &setup_action,
        )
        .await?;
        reserved
    };

    Ok(ResponseJson(ApiResponse::success(
        CreateAndStartWorkspaceResponse {
            workspace,
            agent_run,
        },
    )))
}
