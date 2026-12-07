//! Admission adapters for new Workspaces and the existing formal Integration.
use std::collections::HashSet;

use anyhow::ensure;
use async_trait::async_trait;
use db::models::{
    integration::{IntegrationRun, IntegrationSelection},
    repo::Repo,
    requests::{
        CreateAndStartWorkspaceRequest, CreateWorkspaceMode, LinkedIssueInfo, WorkspaceRepoInput,
    },
    workspace::Workspace,
    workspace_repo::WorkspaceRepo,
};
use deployment::Deployment;
use executors::profile::{ExecutionMode, ExecutorConfig};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use utils::mcp_error::Category;
use uuid::Uuid;

use super::{
    Remote,
    auth::Principal,
    read::{arguments, definition, page},
};
use crate::{
    DeploymentImpl,
    error::ApiError,
    routes::{integrations, issue_goal, local_remote, sessions, workspaces},
};

/// Engine selection creates a fresh native conversation; it never migrates one.
#[derive(Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Engine {
    Codex,
    ClaudeCode,
}
impl Engine {
    fn executor(self) -> executors::executors::BaseCodingAgent {
        match self {
            Self::Codex => executors::executors::BaseCodingAgent::Codex,
            Self::ClaudeCode => executors::executors::BaseCodingAgent::ClaudeCode,
        }
    }
}
fn select_engine(defaults: ExecutorConfig, engine: Option<Engine>) -> ExecutorConfig {
    match engine {
        None => defaults,
        Some(engine) if engine.executor() == defaults.executor => defaults,
        Some(engine) => ExecutorConfig::new(engine.executor()),
    }
}

fn apply_initial_settings(
    config: &mut ExecutorConfig,
    model_id: Option<&str>,
    reasoning_id: Option<&str>,
) -> anyhow::Result<()> {
    for value in [model_id, reasoning_id] {
        ensure!(
            value.is_none_or(|value| !value.trim().is_empty()),
            super::errors::rejection_with_message(
                Category::Validation,
                "model_id and reasoning_id must be nonempty; omit or use null for the existing default"
            )
        );
    }
    if let Some(model) = model_id {
        config.model_id = Some(model.to_owned());
    }
    if let Some(reasoning) = reasoning_id {
        config.reasoning_id = Some(reasoning.to_owned());
    }
    Ok(())
}
fn apply_mode(
    executor: &mut ExecutorConfig,
    execution_mode: Option<ExecutionMode>,
    goal_token_budget: Option<u32>,
) -> anyhow::Result<()> {
    if let Some(mode) = execution_mode {
        ensure!(
            mode.supported_by(executor.executor),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "Unsupported execution_mode for this engine. Claude Code supports CODE and REVIEW."
            )
        );
        executor.execution_mode = Some(mode);
        if mode != ExecutionMode::Goal {
            executor.goal_token_budget = None;
            executor.goal_max_concurrent_agents = None;
        }
    }
    if let Some(budget) = goal_token_budget {
        ensure!(
            budget > 0 && crate::routes::issue_goal::is_goal(executor),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "A positive token budget requires Goal mode"
            )
        );
        executor.goal_token_budget = Some(budget);
    }
    Ok(())
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StartSessionArgs {
    project_id: Option<Uuid>,
    name: Option<String>,
    workspace_id: Uuid,
    request_id: Uuid,
    /// Omit to use the configured default engine/profile. Changing engine starts a new native conversation.
    engine: Option<Engine>,
    /// Model for the first Run. Omit or null preserves the existing default; empty strings or surrounding whitespace are invalid.
    #[schemars(length(min = 1))]
    model_id: Option<String>,
    /// Reasoning depth for the first Run. Omit or null preserves the existing default; empty strings or surrounding whitespace are invalid.
    #[schemars(length(min = 1))]
    reasoning_id: Option<String>,
    /// First Run mode. Codex supports Code, Review, standalone Plan, and Goal. Claude Code supports Code and Review. Omit or null to preserve the default.
    execution_mode: Option<ExecutionMode>,
    /// Positive token budget for Goal.
    #[schemars(range(min = 1))]
    goal_token_budget: Option<u32>,
    /// Include the handoff purpose, decisions and remaining work. Native provider conversation is not transferred.
    #[schemars(length(min = 1, max = 256000))]
    prompt: String,
}
#[derive(Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RepositorySelection {
    repository_id: Uuid,
    target_branch: String,
}
#[derive(Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StartArgs {
    project_id: Option<Uuid>,
    issue_id: Option<Uuid>,
    /// Describe this Workspace's task or approach.
    name: String,
    /// Required for unlinked work. For an Issue, omission uses its saved instructions.
    prompt: Option<String>,
    request_id: Uuid,
    expected_revision: Option<String>,
    /// New Session engine; omitted preserves configured default selection.
    engine: Option<Engine>,
    /// Model for the first Run. Omit or null preserves the existing default; empty strings or surrounding whitespace are invalid.
    #[schemars(length(min = 1))]
    model_id: Option<String>,
    /// Reasoning depth for the first Run. Omit or null preserves the existing default; empty strings or surrounding whitespace are invalid.
    #[schemars(length(min = 1))]
    reasoning_id: Option<String>,
    #[schemars(length(min = 1, max = 10))]
    repositories: Option<Vec<RepositorySelection>>,
    /// Omit to preserve the default mode. Codex and Claude Code REVIEW use the existing execution path for bounded review/investigation: include target, scope and expected findings in the Issue. Report in conversation and stop; implementation requires a separate explicit instruction. Existing permissions still apply. Codex PLAN ends with a plan, and GOAL uses native controls.
    execution_mode: Option<ExecutionMode>,
    #[schemars(range(min = 1))]
    goal_token_budget: Option<u32>,
    /// Optional objective for Codex Goal. Null or omission uses the standard Issue Goal. LVK adds the live Issue reference and validates the final 4,000 Unicode-character limit.
    #[schemars(length(min = 1))]
    goal_objective: Option<String>,
}
#[derive(Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Selection {
    issue_id: Uuid,
    workspace_id: Uuid,
    expected_commit: String,
}
#[derive(Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MergeArgs {
    project_id: Uuid,
    request_id: Uuid,
    repository_id: Uuid,
    target_branch: String,
    expected_target_commit: String,
    #[schemars(length(min = 1, max = 100))]
    selections: Vec<Selection>,
    /// Optional user instruction to omit additional validation. The assigned agent records actual executions/skips and risk.
    /// This flag does not indicate whether validation evidence already exists.
    /// Omit or null to inherit the server integration_skip_validation preference.
    skip_validation: Option<bool>,
    instructions: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RepositoriesArgs {
    project_id: Uuid,
    #[serde(default = "super::default_limit")]
    #[schemars(range(min = 1, max = 50))]
    limit: u32,
    cursor: Option<Uuid>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BranchArgs {
    project_id: Uuid,
    repository_id: Uuid,
    #[serde(default = "super::default_limit")]
    #[schemars(range(min = 1, max = 50))]
    limit: u32,
    cursor: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CandidateArgs {
    project_id: Uuid,
    repository_id: Uuid,
    workspace_id: Uuid,
    target_branch: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ModelCandidatesArgs {
    project_id: Option<Uuid>,
    session_id: Option<Uuid>,
    /// Select exactly one repository or existing Workspace as discovery's working directory.
    repository_id: Option<Uuid>,
    workspace_id: Option<Uuid>,
    /// Omit to use the configured default engine/profile.
    engine: Option<Engine>,
}

#[async_trait]
pub(super) trait LaunchActions: Send + Sync {
    async fn validate_initial_config(
        &self,
        _config: &ExecutorConfig,
        _path: &std::path::Path,
    ) -> Result<(), ApiError> {
        Ok(())
    }
    async fn initial_model_capabilities(
        &self,
        _config: &ExecutorConfig,
        _path: &std::path::Path,
    ) -> Result<Value, ApiError> {
        Err(ApiError::BadRequest("Model discovery unavailable".into()))
    }
    async fn workflow(&self, _args: super::workflow::WorkflowArgs) -> anyhow::Result<Value> {
        Err(super::errors::rejection(Category::Unavailable))
    }
    async fn cancel_integration(&self, _id: Uuid) -> anyhow::Result<()> {
        return Err(super::errors::rejection(Category::Unavailable));
    }

    async fn wiki_status(&self, _repository: Uuid) -> anyhow::Result<Value> {
        return Err(super::errors::rejection(Category::Unavailable));
    }
    async fn wiki_sync(&self, _request: super::repository_wiki::SyncArgs) -> anyhow::Result<Value> {
        return Err(super::errors::rejection(Category::Unavailable));
    }
    async fn start_session(
        &self,
        _workspace_id: Uuid,
        _name: Option<String>,
        _prompt: String,
        _config: ExecutorConfig,
    ) -> Result<Value, ApiError> {
        Err(ApiError::BadRequest(
            "New Session launch unavailable".into(),
        ))
    }
    async fn defaults(&self) -> ExecutorConfig;
    async fn start(
        &self,
        request: CreateAndStartWorkspaceRequest,
        workspace_id: Uuid,
    ) -> Result<Value, ApiError>;
    async fn start_validated(
        &self,
        request: CreateAndStartWorkspaceRequest,
        workspace_id: Uuid,
        _validate_initial: bool,
    ) -> Result<Value, ApiError> {
        self.start(request, workspace_id).await
    }
    async fn integration(
        &self,
        request: integrations::CreateIntegrationRequest,
        expected_target: String,
    ) -> Result<Value, integrations::AdmissionFailure>;
}
pub(super) struct ExistingLaunch(pub DeploymentImpl);
#[async_trait]
impl LaunchActions for ExistingLaunch {
    async fn validate_initial_config(
        &self,
        config: &ExecutorConfig,
        path: &std::path::Path,
    ) -> Result<(), ApiError> {
        sessions::executor_config::validate_initial_config(config, path).await
    }
    async fn initial_model_capabilities(
        &self,
        config: &ExecutorConfig,
        path: &std::path::Path,
    ) -> Result<Value, ApiError> {
        let capabilities =
            sessions::executor_config::initial_model_capabilities(config, path).await?;
        serde_json::to_value(capabilities)
            .map_err(|_| ApiError::BadRequest("Model discovery unavailable".into()))
    }
    async fn workflow(&self, args: super::workflow::WorkflowArgs) -> anyhow::Result<Value> {
        super::workflow::execute(&self.0, args).await
    }
    async fn cancel_integration(&self, id: Uuid) -> anyhow::Result<()> {
        let _ = integrations::cancel(
            axum::extract::State(self.0.clone()),
            axum::extract::Path(id),
        )
        .await?;
        Ok(())
    }

    async fn wiki_status(&self, repository: Uuid) -> anyhow::Result<Value> {
        super::repository_wiki::status(&self.0, repository).await
    }
    async fn wiki_sync(&self, request: super::repository_wiki::SyncArgs) -> anyhow::Result<Value> {
        super::repository_wiki::sync(&self.0, request).await
    }
    async fn start_session(
        &self,
        workspace_id: Uuid,
        name: Option<String>,
        prompt: String,
        config: ExecutorConfig,
    ) -> Result<Value, ApiError> {
        let session = sessions::create_session(
            axum::extract::State(self.0.clone()),
            axum::Json(sessions::CreateSessionRequest {
                workspace_id,
                executor: Some(config.executor.to_string()),
                name,
            }),
        )
        .await?
        .0
        .into_data()
        .ok_or_else(|| ApiError::Conflict("Session receipt unavailable".into()))?;
        let run = match sessions::start_coding_agent_execution_for_session(
            &self.0,
            session.clone(),
            prompt,
            None,
            config.clone(),
            None,
            None,
        )
        .await
        {
            Ok(run) => run,
            Err(error) => {
                return Ok(
                    json!({"workspace_id":workspace_id,"session_id":session.id,"execution_accepted":false,"code":if super::errors::is_todo_run_rejection(&error) {"todo_run_rejected"} else {"initial_run_unconfirmed"},"message":"Inspect this Session’s runs before starting again."}),
                );
            }
        };
        Ok(
            json!({"workspace_id":workspace_id,"session_id":session.id,"agent_run_id":run.agent_run_id,"execution_accepted":true,"new_session":true,"native_conversation_inherited":false,"executor_config":config,"provider_settings_verified":false,"implementation_complete":false}),
        )
    }
    async fn defaults(&self) -> ExecutorConfig {
        self.0.config().read().await.executor_profile.clone().into()
    }
    async fn start(
        &self,
        request: CreateAndStartWorkspaceRequest,
        workspace_id: Uuid,
    ) -> Result<Value, ApiError> {
        self.start_validated(request, workspace_id, false).await
    }
    async fn start_validated(
        &self,
        request: CreateAndStartWorkspaceRequest,
        workspace_id: Uuid,
        validate_initial: bool,
    ) -> Result<Value, ApiError> {
        let executor_config = request.executor_config.clone();
        let result = workspaces::create::create_and_start_workspace_checked(
            self.0.clone(),
            request,
            Some(workspace_id),
            validate_initial,
        )
        .await?;
        let result = result
            .0
            .into_data()
            .ok_or_else(|| ApiError::Conflict("Workspace acceptance receipt unavailable".into()))?;
        Ok(
            json!({"workspace_id":result.workspace.id,"session_id":result.agent_run.state.session_id,"agent_run_id":result.agent_run.agent_run_id,"execution_accepted":true,"new_session":true,"native_conversation_inherited":false,"executor_config":executor_config,"provider_settings_verified":false,"implementation_complete":false}),
        )
    }
    async fn integration(
        &self,
        request: integrations::CreateIntegrationRequest,
        expected_target: String,
    ) -> Result<Value, integrations::AdmissionFailure> {
        let run =
            integrations::create_with_expected_target(&self.0, request, &expected_target).await?;
        Ok(integration_result(&run))
    }
}
pub(super) fn integration_result(run: &IntegrationRun) -> Value {
    json!({"integration_id":run.id,"status":run.status,"integration_accepted":true,"published":run.payload.published,"skip_validation":run.payload.skip_validation,"wiki":"not_verified","issue_id":run.payload.card_id,"workspace_id":run.workspace_id,"session_id":run.session_id,"agent_run_id":run.agent_run_id})
}

fn branch(value: &str) -> anyhow::Result<()> {
    ensure!(
        value.len() <= 1024
            && !value.starts_with("refs/")
            && git::GitService::new().is_branch_name_valid(value),
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Validation,
            "Select a valid local branch name"
        )
    );
    Ok(())
}
fn commit(value: &str) -> anyhow::Result<()> {
    ensure!(
        value.len() == 40 && value.bytes().all(|b| b.is_ascii_hexdigit()),
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Validation,
            "Expected a full commit ID from the current candidate"
        )
    );
    Ok(())
}

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    let mut start=serde_json::to_value(definition::<StartArgs>("start_workspace","Start a named Worktree Workspace. With an Issue, pin its revision; otherwise supply an initial prompt. TODO allows REVIEW only; choose Ready for agreed implementation. Uses the configured default executor profile unless engine is explicit. Optional model_id and reasoning_id select the first Run; omit or null each to retain existing defaults, and empty strings or surrounding whitespace are invalid. Use list_models to inspect provider options. This is distinct from changing the next Run of an existing Session. Engine selection starts a new Session and native conversation. Select repositories/branches from the current Project preset or use its defaults. Codex and Claude Code can run REVIEW to investigate the Issue scope, report and stop. REVIEW leaves the Issue in its current column. Goal uses native execution_mode. Returns existing execution admission IDs, not completion; use the original request_id after disconnection.")).unwrap();
    start["annotations"] = json!({"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":true});
    start["_meta"] =
        json!({"securitySchemes":[{"type":"oauth2","scopes":["lvk:read","lvk:write"]}]});
    let mut merge=serde_json::to_value(definition::<MergeArgs>("start_integration","Start Auto-merge for an explicitly frozen selection and target HEAD. Call this feature 自動マージ in Japanese and Auto-merge in English in explanations, start confirmations, progress and result reports. Requires merge permission; preserves existing validation, writer settlement, publication and Wiki rules. The assigned Codex starts immediately and continues in one normal conversation; validation may be run or skipped with reasons and risk recorded. Code merge and subsequent Wiki updates are separate outcomes. Does not directly merge branches or mark Issues Done.")).unwrap();
    merge["annotations"] = json!({"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":true});
    merge["_meta"] =
        json!({"securitySchemes":[{"type":"oauth2","scopes":["lvk:read","lvk:merge"]}]});
    vec![
        serde_json::from_value(start).unwrap(),
        {
            let mut tool = serde_json::to_value(definition::<StartSessionArgs>("start_session", "Start a new Session in the specified existing Workspace using its current code. Optional engine selects CODEX or CLAUDE_CODE; omitted uses configured defaults. Optional model_id and reasoning_id select the first Run; omit or null each to retain existing defaults, and empty strings or surrounding whitespace are invalid. Use list_models to inspect provider options. TODO allows REVIEW only. Claude Code supports CODE and REVIEW. Codex also supports PLAN and GOAL. This is distinct from changing the next Run of an existing Session. Include purpose, decisions and remaining work in prompt. This starts a new native conversation; it does not migrate or continue another Session. Returns admission IDs, not completion. Reuse request_id after disconnection.")).unwrap();
            tool["annotations"] = json!({"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":true});
            tool["_meta"] =
                json!({"securitySchemes":[{"type":"oauth2","scopes":["lvk:read","lvk:write"]}]});
            serde_json::from_value(tool).unwrap()
        },
        serde_json::from_value(merge).unwrap(),
        definition::<RepositoriesArgs>(
            "list_project_repositories",
            "List Project preset and linked Workspace repositories in bounded pages. creation_preset_member identifies choices permitted for new Issue Workspaces; removing a preset never invalidates existing Workspace repositories. Host paths are omitted. Auto-merge admission still uses the actual Workspace and recorded merge target.",
        ),
        definition::<BranchArgs>(
            "list_repository_branches",
            "List current local branches and exact commit IDs for a permitted repository in bounded pages. Use these names for Workspace creation and target selection; no remote branch fetch occurs.",
        ),
        definition::<CandidateArgs>(
            "get_integration_candidate",
            "Read exact source and target commit IDs for one linked Workspace/repository. This is selection evidence, not merge eligibility: formal admission still checks idle writers, cleanliness, manifests and all related Workspaces.",
        ),
        definition::<ModelCandidatesArgs>(
            "list_models",
            "Discover models and reasoning options for an engine in a Project repository or Workspace directory without starting a Session. Repository results are provisional for a new Workspace; its actual root is checked before starting the first Run.",
        ),
    ]
}

async fn prepare_start(
    remote: &Remote,
    args: &StartArgs,
    executor: ExecutorConfig,
    workspace_id: Uuid,
) -> anyhow::Result<CreateAndStartWorkspaceRequest> {
    let mut executor = select_engine(executor, args.engine);
    apply_initial_settings(
        &mut executor,
        args.model_id.as_deref(),
        args.reasoning_id.as_deref(),
    )?;
    use db::models::scratch::{Scratch, ScratchPayload, ScratchType};
    let pool = &remote.pool;
    ensure!(
        !args.name.trim().is_empty() && args.name.chars().count() <= 500,
        "Supply a Workspace name of 1–500 characters"
    );
    apply_mode(&mut executor, args.execution_mode, args.goal_token_budget)?;
    let supplied = args.goal_objective.as_deref();
    issue_goal::check_explicit_mode(&executor, supplied)?;
    ensure!(
        supplied.is_none() || args.prompt.is_none(),
        "Supply a prompt or a Goal objective"
    );
    let issue = match args.issue_id {
        Some(id) => {
            let issue = issue_goal::IssueLaunchSpec::read(pool, id).await?;
            ensure!(
                Some(issue.project_id) == args.project_id,
                super::errors::rejection(Category::Permission)
            );
            ensure!(
                args.expected_revision.as_ref() == Some(&issue.revision),
                super::errors::rejection_with_message(
                    Category::Conflict,
                    "Issue changed; read its current revision"
                )
            );
            Some(issue)
        }
        None => {
            ensure!(
                args.expected_revision.is_none(),
                "An Issue revision requires issue_id"
            );
            None
        }
    };
    let prompt = match &issue {
        Some(i) if supplied.is_some() => i.objective(&executor, supplied, Some(workspace_id))?,
        Some(i) if args.prompt.is_none() && !issue_goal::is_goal(&executor) => {
            ensure!(
                i.description.as_ref().is_some_and(|d| !d.trim().is_empty()),
                "Issue needs agreed requirements"
            );
            format!(
                "{}\n\nLVK MCP operation: {workspace_id}",
                i.saved_prompt(&executor)
            )
        }
        Some(i) => i.workspace_prompt(
            &executor,
            args.prompt.as_deref().unwrap_or(""),
            args.prompt.is_none(),
            Some(workspace_id),
        )?,
        None => supplied.or(args.prompt.as_deref()).unwrap_or("").to_owned(),
    };
    ensure!(
        !prompt.trim().is_empty() && prompt.len() <= 256000,
        "Supply a nonempty initial prompt within the launch limit"
    );
    issue_goal::preflight(&executor, &prompt)?;
    let repositories = match &args.repositories {
        Some(repos) => repos.clone(),
        None => {
            let project = args.project_id.ok_or_else(|| {
                super::errors::rejection_with_message(
                    Category::Validation,
                    "Supply repositories and target branches for unlinked work",
                )
            })?;
            let defaults =
                Scratch::find_by_id(pool, project, &ScratchType::ProjectRepoDefaults).await?;
            match defaults.map(|s| s.payload) {
                Some(ScratchPayload::ProjectRepoDefaults(d))
                    if d.directory_path.as_deref().unwrap_or("").is_empty() =>
                {
                    d.repos
                        .into_iter()
                        .map(|r| RepositorySelection {
                            repository_id: r.repo_id,
                            target_branch: r.target_branch,
                        })
                        .collect()
                }
                _ => anyhow::bail!("Supply repositories with explicit target branches"),
            }
        }
    };
    ensure!(
        !repositories.is_empty() && repositories.len() <= 10,
        "Select 1–10 repositories"
    );
    let mut permitted = HashSet::new();
    for project in remote
        .config
        .project_ids
        .iter()
        .filter(|id| args.project_id.is_none_or(|p| p == **id))
    {
        permitted.extend(local_remote::project_creation_repository_ids(pool, *project).await?);
    }
    let mut seen = HashSet::new();
    for selection in &repositories {
        ensure!(
            seen.insert(selection.repository_id) && permitted.contains(&selection.repository_id),
            super::errors::rejection(Category::Permission)
        );
        branch(&selection.target_branch)?;
        let repo = Repo::find_by_id(pool, selection.repository_id)
            .await?
            .ok_or_else(|| super::errors::rejection(Category::NotFound))?;
        let target = selection.target_branch.clone();
        tokio::task::spawn_blocking(move || {
            git::GitService::new().get_branch_oid(&repo.path, &target)
        })
        .await?
        .map_err(|_| super::errors::rejection(Category::Unavailable))?;
    }
    Ok(CreateAndStartWorkspaceRequest {
        mode: CreateWorkspaceMode::Worktree,
        name: Some(args.name.clone()),
        repos: repositories
            .iter()
            .map(|r| WorkspaceRepoInput {
                repo_id: r.repository_id,
                target_branch: r.target_branch.clone(),
            })
            .collect(),
        directory_path: None,
        linked_issue: issue.map(|i| LinkedIssueInfo {
            remote_project_id: i.project_id,
            issue_id: i.issue_id,
        }),
        executor_config: executor,
        prompt,
        use_saved_issue_prompt: None,
        selected_skills: None,
        resume_session_id: None,
        resume_scope_path: None,
    })
}

impl Remote {
    async fn repositories(&self, args: RepositoriesArgs) -> anyhow::Result<Value> {
        self.require_project(args.project_id).await?;
        ensure!(
            (1..=50).contains(&args.limit),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "limit must be between 1 and 50"
            )
        );
        let mut ids =
            local_remote::project_associated_repository_ids(&self.pool, args.project_id).await?;
        ids.sort();
        if let Some(cursor) = args.cursor {
            ensure!(
                ids.contains(&cursor),
                super::errors::rejection_with_message(
                    utils::mcp_error::Category::Conflict,
                    "Stale or foreign repository cursor; restart listing"
                )
            );
        }
        let preset_ids =
            local_remote::project_creation_repository_ids(&self.pool, args.project_id).await?;
        let integration_ids =
            integrations::project_repository_ids(&self.pool, args.project_id).await?;
        let mut items = Vec::new();
        for id in ids
            .into_iter()
            .filter(|id| args.cursor.is_none_or(|cursor| *id > cursor))
            .take(args.limit as usize + 1)
        {
            if let Some(repo) = Repo::find_by_id(&self.pool, id).await? {
                items.push(json!({"id":repo.id,"name":repo.display_name.chars().take(500).collect::<String>(),"name_truncated":repo.display_name.chars().count()>500,"default_target_branch":repo.default_target_branch,"integration_member":integration_ids.contains(&id),"creation_preset_member":preset_ids.contains(&id),"url":self.config.project_url(args.project_id)}));
            }
        }
        Ok(page(items, args.limit))
    }
    async fn branches(&self, args: BranchArgs) -> anyhow::Result<Value> {
        self.require_project(args.project_id).await?;
        ensure!(
            (1..=50).contains(&args.limit),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "limit must be between 1 and 50"
            )
        );
        ensure!(
            local_remote::project_associated_repository_ids(&self.pool, args.project_id)
                .await?
                .contains(&args.repository_id),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Permission,
                "Repository is not in this Project"
            )
        );
        let repo = Repo::find_by_id(&self.pool, args.repository_id)
            .await?
            .ok_or_else(|| super::errors::rejection(Category::NotFound))?;
        let prefix = format!("{}:", args.repository_id);
        let after = args
            .cursor
            .as_deref()
            .map(|cursor| {
                cursor
                    .strip_prefix(&prefix)
                    .map(str::to_owned)
                    .ok_or_else(|| super::errors::rejection(Category::Validation))
            })
            .transpose()?;
        let items = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<Value>> {
            let git = git::GitService::new();
            let mut branches = git.get_all_branches(&repo.path).map_err(|_|super::errors::rejection(Category::Unavailable))?;
            branches.retain(|b| !b.is_remote); branches.sort_by(|a,b|a.name.cmp(&b.name));
            ensure!(after.as_ref().is_none_or(|name|branches.iter().any(|b| &b.name == name)), super::errors::rejection_with_message(utils::mcp_error::Category::Conflict, "Stale branch cursor; restart listing"));
            branches.into_iter().filter(|b|after.as_ref().is_none_or(|after|b.name > *after)).take(args.limit as usize+1).map(|b| {
                let head=git.get_branch_oid(&repo.path,&b.name).map_err(|_|super::errors::rejection(Category::Conflict))?;
                Ok(json!({"id":format!("{prefix}{}",b.name),"name":b.name,"commit":head,"is_current":b.is_current}))
            }).collect()
        }).await??;
        Ok(page(items, args.limit))
    }

    async fn candidate(&self, args: CandidateArgs) -> anyhow::Result<Value> {
        let issue = self
            .require_workspace(args.project_id, args.workspace_id)
            .await?;
        branch(&args.target_branch)?;
        let workspace = Workspace::find_by_id(&self.pool, args.workspace_id)
            .await?
            .ok_or_else(|| super::errors::rejection(Category::NotFound))?;
        ensure!(
            !workspace.is_direct_folder(),
            super::errors::rejection_with_message(
                Category::Validation,
                "Direct folders do not support Auto-merge"
            )
        );
        let membership = WorkspaceRepo::find_by_workspace_and_repo_id(
            &self.pool,
            args.workspace_id,
            args.repository_id,
        )
        .await?
        .ok_or_else(|| super::errors::rejection(Category::Permission))?;
        ensure!(
            membership.target_branch == args.target_branch.trim_start_matches("refs/heads/"),
            super::errors::rejection_with_message(
                Category::Validation,
                "Select the merge target recorded by this Workspace"
            )
        );
        let repo = Repo::find_by_id(&self.pool, args.repository_id)
            .await?
            .ok_or_else(|| super::errors::rejection(Category::NotFound))?;
        let target = args.target_branch.clone();
        let (head, target_head) = tokio::task::spawn_blocking(move || {
            let git = git::GitService::new();
            Ok::<_, git::GitServiceError>((
                git.get_branch_oid(&repo.path, &workspace.branch)?,
                git.get_branch_oid(&repo.path, &target)?,
            ))
        })
        .await?
        .map_err(|_| super::errors::rejection(Category::Unavailable))?;
        Ok(
            json!({"project_id":args.project_id,"issue_id":issue,"workspace_id":args.workspace_id,"repository_id":args.repository_id,"source_commit":head,"target_branch":args.target_branch,"target_commit":target_head,"eligibility":"not_validated","formal_validation_on_start":true,"url":self.config.workspace_url(args.project_id,issue,args.workspace_id)}),
        )
    }
}
pub(super) fn goal_validation_failure(error: ApiError) -> (&'static str, Value) {
    match error {
        ApiError::BadRequest(message) => (
            "failed",
            json!({"code":"admission_validation_failed","message":message,
                "error":utils::mcp_error::Diagnostic::new(Category::Validation, utils::mcp_error::Outcome::Failed).value()
            }),
        ),
        other => validation_error(other.into()),
    }
}

fn validation_error(error: anyhow::Error) -> (&'static str, Value) {
    let message = super::errors::message(&error);
    (
        "failed",
        json!({"code":"admission_validation_failed","message":message,"error":super::errors::diagnostic(&error, false).value()}),
    )
}
fn initial_validation_error(error: ApiError) -> (&'static str, Value) {
    let diagnostic = match error {
        ApiError::BadRequest(ref message)
            if message == "Codex model discovery timed out"
                || message == "Unable to verify Codex model discovery"
                || message == "Unable to verify Claude Code CLI --effort support"
                || message == "Model discovery is unavailable for this provider"
                || message == "Runtime profile does not exist" =>
        {
            super::errors::rejection_with_message(
                Category::Unavailable,
                "Provider model discovery or profile is unavailable; check the selected CLI and profile",
            )
        }
        ApiError::BadRequest(_) => super::errors::rejection_with_message(
            Category::Validation,
            "The requested model and reasoning combination is unsupported or invalid; inspect list_models",
        ),
        _ => super::errors::rejection(Category::Unavailable),
    };
    validation_error(diagnostic)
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
    match name {
        "list_project_repositories" => return remote.repositories(arguments(input)?).await,
        "get_integration_candidate" => return remote.candidate(arguments(input)?).await,
        "list_repository_branches" => return remote.branches(arguments(input)?).await,
        "list_models" => {
            let args: ModelCandidatesArgs = arguments(input)?;
            if let Some(session) = args.session_id {
                ensure!(
                    args.workspace_id.is_none() && args.repository_id.is_none(),
                    super::errors::rejection(Category::Validation)
                );
                let workspace: Uuid =
                    sqlx::query_scalar("SELECT workspace_id FROM sessions WHERE id=?")
                        .bind(session)
                        .fetch_optional(&remote.pool)
                        .await?
                        .ok_or_else(|| super::errors::rejection(Category::NotFound))?;
                let (owner, _) = remote.workspace_membership(workspace).await?;
                ensure!(
                    args.project_id.is_none() || owner == args.project_id,
                    super::errors::rejection(Category::Permission)
                );
                let settings = crate::routes::sessions::executor_config::read_execution_settings(
                    &remote.pool,
                    session,
                )
                .await?;
                if let Some(engine) = args.engine {
                    ensure!(
                        settings["executor_config"]["executor"] == json!(engine.executor()),
                        super::errors::rejection(Category::Conflict)
                    );
                }
                return Ok(settings);
            }
            let path = match (args.repository_id, args.workspace_id) {
                (Some(id), None) => {
                    let mut permitted = false;
                    for project in remote
                        .config
                        .project_ids
                        .iter()
                        .filter(|p| args.project_id.is_none_or(|id| id == **p))
                    {
                        if local_remote::project_associated_repository_ids(&remote.pool, *project)
                            .await?
                            .contains(&id)
                        {
                            permitted = true;
                            break;
                        }
                    }
                    ensure!(permitted, super::errors::rejection(Category::Permission));
                    Repo::find_by_id(&remote.pool, id)
                        .await?
                        .ok_or_else(|| super::errors::rejection(Category::NotFound))?
                        .path
                }
                (None, Some(id)) => {
                    let (project, _) = remote.workspace_membership(id).await?;
                    ensure!(
                        args.project_id.is_none() || project == args.project_id,
                        super::errors::rejection(Category::Permission)
                    );
                    let workspace = Workspace::find_by_id(&remote.pool, id)
                        .await?
                        .ok_or_else(|| super::errors::rejection(Category::NotFound))?;
                    workspace
                        .container_ref
                        .map(std::path::PathBuf::from)
                        .ok_or_else(|| super::errors::rejection(Category::Unavailable))?
                }
                _ => {
                    return Err(super::errors::rejection_with_message(
                        Category::Validation,
                        "Select exactly one repository_id or workspace_id for discovery",
                    ));
                }
            };
            let launch = remote
                .launch
                .as_ref()
                .ok_or_else(|| super::errors::rejection(Category::Unavailable))?;
            let config = select_engine(launch.defaults().await, args.engine);
            return launch
                .initial_model_capabilities(&config, &path)
                .await
                .map_err(|_| {
                    super::errors::rejection_with_message(
                        Category::Unavailable,
                        "Model discovery unavailable; check the selected provider CLI",
                    )
                });
        }
        _ => {}
    }
    let required = if name == "start_integration" {
        "lvk:merge"
    } else {
        "lvk:write"
    };
    ensure!(
        principal.allows(required),
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Permission,
            "Required operation scope is missing"
        )
    );
    let launch = remote
        .launch
        .clone()
        .ok_or_else(|| super::errors::rejection(Category::Unavailable))?;
    let owned = remote.clone();
    let actor = remote.principal_key(principal);
    let receipt = match name {
        "start_session" => {
            let args: StartSessionArgs = arguments(input.clone())?;
            ensure!(
                remote.workspace_membership(args.workspace_id).await?.0 == args.project_id,
                super::errors::rejection(Category::NotFound)
            );
            ensure!(
                !args.prompt.trim().is_empty() && args.prompt.len() <= 256000,
                super::errors::rejection_with_message(
                    Category::Validation,
                    "Provide a nonempty prompt of at most 256000 bytes"
                )
            );
            remote.operations().submit_and_wait(actor,args.request_id,args.project_id,name.into(),input,json!({"workspace_id":args.workspace_id}),move|_|async move {
                let issue = match owned.workspace_membership(args.workspace_id).await { Ok((project,issue)) if project==args.project_id=>issue,_=>return ("failed",json!({"code":"workspace_scope_changed"})) };
                let mut config = select_engine(launch.defaults().await, args.engine);
                if let Err(error) = apply_initial_settings(&mut config, args.model_id.as_deref(), args.reasoning_id.as_deref()).and_then(|()| apply_mode(&mut config, args.execution_mode, args.goal_token_budget)) { return validation_error(error); }
                if let Err(error) = issue_goal::preflight(&config, &args.prompt) {
                    return goal_validation_failure(error);
                }
                if args.model_id.is_some() || args.reasoning_id.is_some() {
                    let path = match Workspace::find_by_id(&owned.pool, args.workspace_id).await { Ok(Some(workspace)) => workspace.container_ref, _ => None };
                    let Some(path) = path else { return validation_error(super::errors::rejection_with_message(Category::Unavailable, "Workspace path unavailable for model discovery")); };
                    if let Err(error) = launch.validate_initial_config(&config, std::path::Path::new(&path)).await { return initial_validation_error(error); }
                }
                let url=owned.workspace_link(args.project_id,issue,args.workspace_id);
                match launch.start_session(args.workspace_id,args.name,args.prompt,config).await {
                    Ok(mut value)=>{value["url"]=json!(url);(if value["execution_accepted"]==false {if value["code"]=="todo_run_rejected" {"failed"} else {"uncertain"}} else {"succeeded"},value)},
                    Err(error) if super::errors::is_todo_run_rejection(&error) => super::errors::todo_run_rejection(),
                    Err(_)=>("uncertain",json!({"workspace_id":args.workspace_id,"url":url,"message":"Inspect Workspace Sessions and runs before any new start request; Session creation or execution may have completed"})),
                }
            }).await?
        }
        "start_workspace" => {
            let args: StartArgs = arguments(input.clone())?;

            if let Some(p) = args.project_id {
                remote.require_project(p).await?;
            }
            if let Some((p, i)) = args.project_id.zip(args.issue_id) {
                remote.require_issue(p, i).await?;
            }
            remote.operations().submit_and_wait(actor,args.request_id,args.project_id,name.into(),input,json!({"issue_id":args.issue_id}),move|operation|async move {
                let request=match prepare_start(&owned,&args,launch.defaults().await,operation).await {Ok(request)=>request,Err(error)=>return match error.downcast::<ApiError>() {
                    Ok(error) => goal_validation_failure(error),
                    Err(error) => validation_error(error),
                }};
                let url=owned.workspace_link(args.project_id,args.issue_id,operation);
                match launch.start_validated(request,operation,args.model_id.is_some() || args.reasoning_id.is_some()).await {
                    Ok(mut value)=>{value["url"]=json!(url);("succeeded",value)},
                    Err(error) if super::errors::is_todo_run_rejection(&error) => super::errors::todo_run_rejection(),
                    Err(ApiError::InitialConfigurationRejected(message)) => ("failed",json!({"code":"configuration_rejected","message":message,"workspace_id":operation,"execution_accepted":false})),
                    Err(_)=>("uncertain",json!({"workspace_id":operation,"url":url,"message":"Inspect this Workspace and its runs before any new start request"})),
                }
            }).await?
        }
        "start_integration" => {
            let args: MergeArgs = arguments(input.clone())?;
            remote.require_project(args.project_id).await?;
            branch(&args.target_branch)?;
            commit(&args.expected_target_commit)?;
            ensure!(
                !args.selections.is_empty() && args.selections.len() <= 100,
                super::errors::rejection_with_message(
                    utils::mcp_error::Category::Validation,
                    "Select 1–100 Issue/Workspace pairs"
                )
            );
            let mut issues = HashSet::new();
            let mut workspaces = HashSet::new();
            for selection in &args.selections {
                commit(&selection.expected_commit)?;
                ensure!(
                    issues.insert(selection.issue_id) && workspaces.insert(selection.workspace_id),
                    super::errors::rejection_with_message(
                        utils::mcp_error::Category::Validation,
                        "Select exactly one adopted Workspace per Issue"
                    )
                );
            }
            remote.operations().submit_and_wait(actor,args.request_id,args.project_id,name.into(),input,json!({"repository_id":args.repository_id,"workspace_ids":args.selections.iter().map(|s|s.workspace_id).collect::<Vec<_>>()}),move|operation|async move {
                let permitted = integrations::project_repository_ids(&owned.pool,args.project_id).await;
                if !permitted.is_ok_and(|ids|ids.contains(&args.repository_id)) {return ("failed",json!({"code":"repository_scope_changed"}));}
                for selection in &args.selections {
                    if !WorkspaceRepo::find_by_workspace_and_repo_id(&owned.pool,selection.workspace_id,args.repository_id).await.is_ok_and(|repo|repo.is_some()) {return ("failed",json!({"code":"workspace_repository_changed"}));}
                    match owned.require_workspace(args.project_id,selection.workspace_id).await {Ok(issue) if issue==selection.issue_id=>{},_=>return ("failed",json!({"code":"selection_scope_changed"}))}
                }
                let request=integrations::CreateIntegrationRequest {request_id:operation,project_id:args.project_id,repository_id:args.repository_id,target_branch:args.target_branch,selections:args.selections.into_iter().map(|s|IntegrationSelection {card_id:s.issue_id,workspace_id:s.workspace_id,expected_commit:s.expected_commit}).collect(),instructions: args.instructions, executor_config:None,skip_validation:args.skip_validation};
                let url=owned.config.project_url(args.project_id);
                match launch.integration(request,args.expected_target_commit).await {
                    Ok(mut value)=>{value["url"]=json!(url);("succeeded",value)},
                    Err(integrations::AdmissionFailure::Rejected {code,message})=>("failed",json!({"code":code,"message":message,"integration_request_id":operation,"integration_accepted":false,"url":url})),
                    Err(integrations::AdmissionFailure::Uncertain)=>("uncertain",json!({"integration_request_id":operation,"url":url,"message":"Inspect Auto-merge records before any new request; admission may have completed"})),
                }
            }).await?
        }
        _ => return Err(super::errors::rejection(Category::Validation)),
    };
    Ok(remote.receipt_value(receipt))
}

#[cfg(test)]
mod engine_tests {
    use super::*;

    #[test]
    fn omitted_or_same_engine_preserves_default_profile() {
        let mut config = ExecutorConfig::new(executors::executors::BaseCodingAgent::Codex);
        config.variant = Some("SAVED".into());
        config.model_id = Some("saved-model".into());
        for engine in [None, Some(Engine::Codex)] {
            assert_eq!(
                serde_json::to_value(select_engine(config.clone(), engine)).unwrap(),
                serde_json::to_value(&config).unwrap()
            );
        }
    }

    #[test]
    fn switching_engine_uses_new_provider_profile_without_foreign_overrides() {
        let mut config = ExecutorConfig::new(executors::executors::BaseCodingAgent::Codex);
        config.variant = Some("SAVED".into());
        config.execution_mode = Some(ExecutionMode::Review);
        config.model_id = Some("codex-model".into());
        let selected = select_engine(config, Some(Engine::ClaudeCode));
        assert_eq!(
            serde_json::to_value(selected).unwrap(),
            serde_json::to_value(ExecutorConfig::new(
                executors::executors::BaseCodingAgent::ClaudeCode
            ))
            .unwrap()
        );
    }

    #[test]
    fn engine_contract_rejects_unknown_engines_and_existing_session_target() {
        assert!(serde_json::from_value::<Engine>(json!("OTHER")).is_err());
        assert!(
            serde_json::from_value::<StartSessionArgs>(json!({
                "project_id":Uuid::new_v4(), "workspace_id":Uuid::new_v4(),
                "request_id":Uuid::new_v4(), "prompt":"handoff", "session_id":Uuid::new_v4()
            }))
            .is_err()
        );
    }

    #[test]
    fn initial_settings_preserve_unspecified_values_and_reject_blank() {
        let mut config = ExecutorConfig::new(executors::executors::BaseCodingAgent::Codex);
        config.model_id = Some("default-model".into());
        config.reasoning_id = Some("default-depth".into());
        apply_initial_settings(&mut config, Some("other-model"), None).unwrap();
        assert_eq!(config.model_id.as_deref(), Some("other-model"));
        assert_eq!(config.reasoning_id.as_deref(), Some("default-depth"));
        apply_initial_settings(&mut config, None, Some("high")).unwrap();
        assert_eq!(config.model_id.as_deref(), Some("other-model"));
        assert_eq!(config.reasoning_id.as_deref(), Some("high"));
        assert!(apply_initial_settings(&mut config, Some("  "), None).is_err());
        assert!(apply_initial_settings(&mut config, None, Some("")).is_err());
    }
}
