pub mod account_read;
pub mod client;
pub use crate::goal::{
    CODEX_OBJECTIVE_MAX_CHARS as GOAL_OBJECTIVE_MAX_CHARS,
    concurrency_constraint as goal_concurrency_constraint,
    validate_codex_objective as validate_goal_objective,
};

fn goal_skill_context(skills: &[SelectedSkill]) -> Option<String> {
    if skills.is_empty() {
        return None;
    }
    // Goal activation has no UserInput array. Make the same skill references
    // available before activation, without starting an extra turn or inflating
    // the persistent 4,000-character objective. References are data, not commands.
    let references = serde_json::to_string(skills).expect("skill references serialize");
    Some(format!(
        "Available selected skills (JSON name/path references): {references}\nRead the referenced SKILL.md before using a relevant skill. Choose skills according to the current task; availability does not require invoking a skill."
    ))
}

fn add_goal_skill_context(params: &mut ThreadStartParams, skills: &[SelectedSkill]) {
    let Some(context) = goal_skill_context(skills) else {
        return;
    };
    params.developer_instructions = Some(match params.developer_instructions.take() {
        Some(existing) => format!("{existing}\n\n{context}"),
        None => context,
    });
}
pub mod agent_scope;
mod goal_lifecycle;

pub mod jsonrpc;
pub mod normalize_logs;
pub mod review;
pub mod slash_commands;
use std::{
    borrow::Cow,
    collections::HashMap,
    env,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};

/// Returns the Codex home directory.
///
/// Checks the `CODEX_HOME` environment variable first, then falls back to `~/.codex`.
/// This allows users to configure a custom location for Codex configuration and state.
pub fn codex_home() -> Option<PathBuf> {
    if let Ok(codex_home) = env::var("CODEX_HOME")
        && !codex_home.trim().is_empty()
    {
        return Some(PathBuf::from(codex_home));
    }
    dirs::home_dir().map(|home| home.join(".codex"))
}

pub fn resolve_model(model: Option<&str>) -> (Option<&str>, bool) {
    match model.and_then(|m| m.strip_suffix("-fast")) {
        Some(base) => (Some(base), true),
        None => (model, false),
    }
}

pub(crate) fn resume_params_from(
    thread_id: String,
    params: ThreadStartParams,
) -> ThreadResumeParams {
    ThreadResumeParams {
        thread_id,
        model: params.model,
        model_provider: params.model_provider,
        service_tier: params.service_tier,
        cwd: params.cwd,
        runtime_workspace_roots: params.runtime_workspace_roots,
        approval_policy: params.approval_policy,
        approvals_reviewer: params.approvals_reviewer,
        sandbox: params.sandbox,
        permissions: params.permissions,
        config: params.config,
        base_instructions: params.base_instructions,
        developer_instructions: params.developer_instructions,
        personality: params.personality,
        ..Default::default()
    }
}

const SKILLS_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);
const MODELS_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);

use async_trait::async_trait;
use codex_app_server_protocol::{
    AskForApproval as V2AskForApproval, ModelListResponse, ReviewTarget,
    SandboxMode as V2SandboxMode, SkillScope, SkillsListResponse, ThreadResumeParams,
    ThreadStartParams, UserInput,
};
use codex_protocol::{
    config_types::ServiceTier, openai_models::ReasoningEffort as ProtocolReasoningEffort,
};
use derivative::Derivative;
use futures::StreamExt;
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use strum_macros::AsRefStr;
use tokio::process::Command;
use ts_rs::TS;
use workspace_utils::{command_ext::GroupSpawnNoWindowExt, msg_store::MsgStore};

use self::{
    client::{AppServerClient, LogWriter},
    jsonrpc::{ExitSignalSender, JsonRpcPeer},
    normalize_logs::{Error, normalize_logs},
};

pub mod command_adapter;
use crate::{
    actions::SelectedSkill,
    approvals::ExecutorApprovalService,
    command::{CmdOverrides, CommandBuildError, CommandBuilder, CommandParts},
    env::{ExecutionEnv, RepoContext},
    executor_discovery::{CodexSkillDescription, CodexSkillLoadError, ExecutorDiscoveredOptions},
    executors::{
        AppendPrompt, AvailabilityInfo, BaseCodingAgent, ExecutorControl, ExecutorError,
        ExecutorExitResult, SpawnedChild, StandardCodingAgentExecutor,
    },
    logs::utils::patch,
    model_selector::{ModelInfo, ModelSelectorConfig, PermissionPolicy, ReasoningOption},
    profile::{ExecutionMode, ExecutorConfig},
    stdout_dup::create_stdout_pipe_writer,
};

#[derive(Debug)]
struct DeferredCodexControl {
    client: Arc<OnceLock<Arc<AppServerClient>>>,
}

#[async_trait]
impl ExecutorControl for DeferredCodexControl {
    async fn send(
        &self,
        control: crate::executors::provider_adapter::DirectControl,
    ) -> Result<Vec<u8>, ExecutorError> {
        for _ in 0..100 {
            if let Some(client) = self.client.get() {
                return client.send_direct_control(control).await;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Err(ExecutorError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "Codex app-server control peer was not initialized",
        )))
    }
}

/// Sandbox policy modes for Codex
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS, JsonSchema, AsRefStr)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum SandboxMode {
    Auto,
    ReadOnly,
    WorkspaceWrite,
    DangerFullAccess,
}

/// Determines when the user is consulted to approve Codex actions.
///
/// - `UnlessTrusted`: Read-only commands are auto-approved. Everything else will
///   ask the user to approve.
/// - `OnRequest`: The model decides when to ask the user for approval.
/// - `Never`: Commands never ask for approval. Commands that fail in the
///   restricted sandbox are not retried.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS, JsonSchema, AsRefStr)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum AskForApproval {
    UnlessTrusted,
    OnRequest,
    Never,
}

/// Reasoning effort for the underlying model.
#[derive(Debug, Clone, PartialEq, Eq, TS)]
#[ts(type = "string")]
pub struct ReasoningEffort(String);

impl ReasoningEffort {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn to_protocol(&self) -> ProtocolReasoningEffort {
        self.as_str()
            .parse()
            .expect("local Codex reasoning effort is always non-empty")
    }
}

impl std::fmt::Display for ReasoningEffort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for ReasoningEffort {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.is_empty() {
            Err("reasoning effort must not be empty".to_string())
        } else {
            Ok(Self(value.to_string()))
        }
    }
}

impl Serialize for ReasoningEffort {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ReasoningEffort {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        value.parse().map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for ReasoningEffort {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("ReasoningEffort")
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        schemars::json_schema!({
            "type": "string",
            "description": "A non-empty reasoning effort value advertised by Codex model discovery or supplied by the user.",
            "minLength": 1,
        })
    }
}

/// Model reasoning summary style
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS, JsonSchema, AsRefStr)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum ReasoningSummary {
    Auto,
    Concise,
    Detailed,
    None,
}

/// Format for model reasoning summaries
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS, JsonSchema, AsRefStr)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum ReasoningSummaryFormat {
    None,
    Experimental,
}

enum CodexSessionAction {
    Chat {
        prompt: String,
        selected_skills: Vec<SelectedSkill>,
    },
    Review {
        target: ReviewTarget,
    },
}

#[derive(Derivative, Clone, Serialize, Deserialize, TS, JsonSchema)]
#[derivative(Debug, PartialEq)]
pub struct Codex {
    #[serde(default)]
    pub append_prompt: AppendPrompt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<SandboxMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_for_approval: Option<AskForApproval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oss: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_reasoning_effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_reasoning_summary: Option<ReasoningSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_reasoning_summary_format: Option<ReasoningSummaryFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_apply_patch_tool: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub developer_instructions: Option<String>,
    #[serde(default)]
    pub plan: bool,
    #[serde(default)]
    pub execution_mode: ExecutionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_token_budget: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(title = "Goal Native Subagent Limit")]
    pub goal_max_concurrent_agents: Option<u16>,
    #[serde(flatten)]
    pub cmd: CmdOverrides,

    #[serde(skip)]
    #[ts(skip)]
    #[derivative(Debug = "ignore", PartialEq = "ignore")]
    approvals: Option<Arc<dyn ExecutorApprovalService>>,
}

#[async_trait]
impl StandardCodingAgentExecutor for Codex {
    fn apply_overrides(&mut self, executor_config: &ExecutorConfig) {
        self.apply_direct_overrides(executor_config);
    }

    fn use_approvals(&mut self, approvals: Arc<dyn ExecutorApprovalService>) {
        self.use_direct_approvals(approvals);
    }

    async fn spawn(
        &self,
        current_dir: &Path,
        prompt: &str,
        env: &ExecutionEnv,
    ) -> Result<SpawnedChild, ExecutorError> {
        self.spawn_slash_command(current_dir, prompt, None, vec![], env)
            .await
    }

    async fn spawn_with_selected_skills(
        &self,
        current_dir: &Path,
        prompt: &str,
        selected_skills: &[SelectedSkill],
        env: &ExecutionEnv,
    ) -> Result<SpawnedChild, ExecutorError> {
        self.spawn_slash_command(current_dir, prompt, None, selected_skills.to_vec(), env)
            .await
    }

    async fn spawn_follow_up(
        &self,
        current_dir: &Path,
        prompt: &str,
        session_id: &str,
        _reset_to_message_id: Option<&str>,
        env: &ExecutionEnv,
    ) -> Result<SpawnedChild, ExecutorError> {
        self.spawn_slash_command(current_dir, prompt, Some(session_id), vec![], env)
            .await
    }

    async fn spawn_follow_up_with_selected_skills(
        &self,
        current_dir: &Path,
        prompt: &str,
        session_id: &str,
        _reset_to_message_id: Option<&str>,
        selected_skills: &[SelectedSkill],
        env: &ExecutionEnv,
    ) -> Result<SpawnedChild, ExecutorError> {
        self.spawn_slash_command(
            current_dir,
            prompt,
            Some(session_id),
            selected_skills.to_vec(),
            env,
        )
        .await
    }

    fn normalize_logs(
        &self,
        msg_store: Arc<MsgStore>,
        worktree_path: &Path,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        normalize_logs(msg_store, worktree_path)
    }

    fn default_mcp_config_path(&self) -> Option<PathBuf> {
        codex_home().map(|home| home.join("config.toml"))
    }

    fn get_availability_info(&self) -> AvailabilityInfo {
        if !crate::command::is_command_installed(
            crate::command::CODEX_DEFAULT_BASE_COMMAND,
            &self.cmd,
        ) {
            return AvailabilityInfo::NotFound;
        }
        if let Some(timestamp) = codex_home()
            .and_then(|home| std::fs::metadata(home.join("auth.json")).ok())
            .and_then(|m| m.modified().ok())
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
        {
            return AvailabilityInfo::LoginDetected {
                last_auth_timestamp: timestamp,
            };
        }

        AvailabilityInfo::InstallationFound
    }

    fn get_preset_options(&self) -> ExecutorConfig {
        use crate::model_selector::*;
        let permission_policy = match self.ask_for_approval {
            None => None,
            Some(AskForApproval::Never) => Some(PermissionPolicy::Auto),
            Some(AskForApproval::UnlessTrusted) => Some(PermissionPolicy::Supervised),
            Some(AskForApproval::OnRequest) => Some(PermissionPolicy::OnRequest),
        };

        ExecutorConfig {
            executor: BaseCodingAgent::Codex,
            variant: None,
            model_id: self.model.clone(),
            agent_id: None,
            reasoning_id: self
                .model_reasoning_effort
                .as_ref()
                .map(|e| e.as_str().to_string()),
            permission_policy,
            execution_mode: Some(
                if self.plan && self.execution_mode != ExecutionMode::Review {
                    ExecutionMode::Plan
                } else {
                    self.execution_mode
                },
            ),
            goal_token_budget: self.goal_token_budget,
            goal_max_concurrent_agents: self.goal_max_concurrent_agents,
        }
    }

    async fn discover_options(
        &self,
        workdir: Option<&std::path::Path>,
        repo_path: Option<&std::path::Path>,
        repository_roots: &[PathBuf],
    ) -> Result<futures::stream::BoxStream<'static, json_patch::Patch>, ExecutorError> {
        let extra_roots = crate::repo_skills::codex_roots(repository_roots);
        let skills_cwd = workdir.or(repo_path).map(Path::to_path_buf);
        let mut options = ExecutorDiscoveredOptions {
            model_selector: ModelSelectorConfig {
                models: fallback_models(),
                permissions: vec![
                    PermissionPolicy::Auto,
                    PermissionPolicy::OnRequest,
                    PermissionPolicy::Supervised,
                    PermissionPolicy::Plan,
                ],
                ..Default::default()
            },
            slash_commands: slash_commands::supported_slash_commands(),
            ..Default::default()
        };
        options.loading_models = true;
        options.loading_slash_commands = true;
        options.loading_skills = skills_cwd.is_some();
        let initial_patch = patch::executor_discovered_options(options);

        let this = self.clone();
        let models_cwd = skills_cwd.clone();
        let discovery_stream = async_stream::stream! {
            let slash_commands = slash_commands::supported_slash_commands();
            yield patch::update_slash_commands(slash_commands);
            yield patch::slash_commands_loaded();

            // Models: prefer the live `model/list` over the hardcoded fallback so
            // new Codex models appear automatically. Run against the resolved cwd
            // (config like model providers can be workspace-scoped).
            let model_dir = models_cwd
                .clone()
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
            let models_result = tokio::time::timeout(
                MODELS_DISCOVERY_TIMEOUT,
                async {
                    if models_cwd.is_some() {
                        this.discover_run_defaults(model_dir).await
                    } else {
                        // Candidate discovery has no Run cwd; do not present the
                        // server process configuration as this Run's defaults.
                        this.discover_models(model_dir).await
                            .map(|models| (models, Default::default()))
                    }
                },
            )
            .await;
            match models_result {
                Ok(Ok((models, defaults))) => {
                    if models.is_empty() {
                        tracing::warn!("Codex model/list returned no models; keeping fallback list");
                    } else {
                        yield patch::unsupported_reasoning_models(models.iter()
                            .filter(|m| m.reasoning_options.is_empty()).map(|m| m.id.clone()).collect());
                        yield patch::update_models(models);
                    }
                    yield patch::update_run_defaults(defaults);
                }
                Ok(Err(err)) => {
                    tracing::warn!("Failed to discover Codex models: {err}; keeping fallback list");
                }
                Err(_) => {
                    tracing::warn!("Timed out discovering Codex models; keeping fallback list");
                }
            }
            yield patch::models_loaded();

            let Some(skills_cwd) = skills_cwd else {
                return;
            };
            let result = tokio::time::timeout(
                SKILLS_DISCOVERY_TIMEOUT,
                this.discover_skills(skills_cwd, extra_roots),
            )
            .await;

            match result {
                Ok(Ok((skills, errors))) => {
                    let mut slash_commands = slash_commands::supported_slash_commands();
                    slash_commands.extend(slash_commands::skill_slash_commands(&skills));
                    yield patch::update_slash_commands(slash_commands);
                    yield patch::update_skills(skills);
                    yield patch::update_skill_errors(errors);
                }
                Ok(Err(err)) => {
                    tracing::warn!("Failed to discover Codex skills: {err}");
                    yield patch::update_skill_errors(vec![CodexSkillLoadError {
                        path: PathBuf::new(),
                        message: format!("Failed to discover Codex skills: {err}"),
                    }]);
                }
                Err(_) => {
                    yield patch::update_skill_errors(vec![CodexSkillLoadError {
                        path: PathBuf::new(),
                        message: "Timed out discovering Codex skills".to_string(),
                    }]);
                }
            }
            yield patch::skills_loaded();
        };

        Ok(Box::pin(
            futures::stream::once(async move { initial_patch }).chain(discovery_stream),
        ))
    }

    async fn spawn_review(
        &self,
        current_dir: &Path,
        prompt: &str,
        session_id: Option<&str>,
        env: &ExecutionEnv,
    ) -> Result<SpawnedChild, ExecutorError> {
        let review_target = ReviewTarget::Custom {
            instructions: prompt.to_string(),
        };
        self.spawn_review_target(current_dir, review_target, session_id, env)
            .await
    }
}

impl Codex {
    pub(crate) fn effective_execution_mode(&self) -> ExecutionMode {
        if self.plan && self.execution_mode == ExecutionMode::Code {
            ExecutionMode::Plan
        } else {
            self.execution_mode
        }
    }

    pub(crate) fn prepare_execution_prompt(&self, prompt: &str) -> String {
        crate::goal::compose_prompt(
            prompt,
            self.append_prompt.0.as_deref(),
            self.goal_max_concurrent_agents,
        )
    }

    /// V1 direct-runtime metadata and decoder entry point.
    pub const DIRECT_PROVIDER: super::provider_adapter::DirectProvider =
        super::provider_adapter::DirectProvider::Codex;

    pub fn direct_versions() -> super::provider_adapter::DirectAdapterVersions {
        Self::DIRECT_PROVIDER.versions()
    }

    pub fn direct_capabilities(
        runtime_profile_id: impl Into<String>,
    ) -> crate::runtime::CapabilitySnapshot {
        Self::DIRECT_PROVIDER.capabilities(runtime_profile_id)
    }

    pub fn decode_native_frame(
        frame: &crate::runtime::NativeAuditFrame,
    ) -> Result<super::provider_adapter::DecodedProviderEvent, crate::runtime::NativeAuditError>
    {
        Self::DIRECT_PROVIDER.decode_native_frame(frame)
    }

    pub fn direct_mapper() -> super::provider_adapter::DirectProviderMapper {
        Self::DIRECT_PROVIDER.mapper()
    }

    pub(crate) fn apply_direct_overrides(&mut self, executor_config: &ExecutorConfig) {
        // Preserve legacy Plan presets before applying independent permissions.
        self.execution_mode = self.effective_execution_mode();
        if let Some(model_id) = &executor_config.model_id {
            if self.model.as_ref() != Some(model_id) && executor_config.reasoning_id.is_none() {
                self.model_reasoning_effort = None;
            }
            self.model = Some(model_id.clone());
        }
        if let Some(reasoning_id) = &executor_config.reasoning_id
            && let Ok(reasoning_effort) = reasoning_id.parse()
        {
            self.model_reasoning_effort = Some(reasoning_effort)
        }
        if let Some(permission_policy) = &executor_config.permission_policy {
            match permission_policy {
                crate::model_selector::PermissionPolicy::Auto => {
                    self.ask_for_approval = Some(AskForApproval::Never);
                    self.plan = false;
                }
                crate::model_selector::PermissionPolicy::Supervised => {
                    self.ask_for_approval = Some(AskForApproval::UnlessTrusted);
                    self.plan = false;
                }
                crate::model_selector::PermissionPolicy::OnRequest => {
                    self.ask_for_approval = Some(AskForApproval::OnRequest);
                    self.plan = false;
                }
                crate::model_selector::PermissionPolicy::Plan => {
                    self.plan = true;
                    if executor_config.execution_mode.is_none() {
                        self.execution_mode = ExecutionMode::Plan;
                    }
                }
            }
        }
        if let Some(execution_mode) = executor_config.execution_mode {
            self.execution_mode = execution_mode;
            self.plan = execution_mode == ExecutionMode::Plan;
        }
        self.goal_token_budget = executor_config.goal_token_budget;
        self.goal_max_concurrent_agents = executor_config.goal_max_concurrent_agents;
    }

    fn auto_approve_tool_requests(&self) -> bool {
        matches!(
            (&self.sandbox, &self.ask_for_approval),
            (
                Some(SandboxMode::DangerFullAccess),
                Some(AskForApproval::Never)
            )
        )
    }

    pub(crate) fn use_direct_approvals(&mut self, approvals: Arc<dyn ExecutorApprovalService>) {
        self.approvals = Some(approvals);
    }

    pub(crate) async fn launch_direct(
        &self,
        intent: super::provider_adapter::DirectIntent,
        current_dir: &Path,
        prompt: &str,
        session_id: Option<&str>,
        selected_skills: &[SelectedSkill],
        env: &ExecutionEnv,
    ) -> Result<SpawnedChild, ExecutorError> {
        match intent {
            super::provider_adapter::DirectIntent::Initial => {
                self.spawn_slash_command(current_dir, prompt, None, selected_skills.to_vec(), env)
                    .await
            }
            super::provider_adapter::DirectIntent::FollowUp
            | super::provider_adapter::DirectIntent::Resume => {
                self.spawn_slash_command(
                    current_dir,
                    prompt,
                    session_id,
                    selected_skills.to_vec(),
                    env,
                )
                .await
            }
            super::provider_adapter::DirectIntent::Review => {
                self.spawn_review_target(
                    current_dir,
                    ReviewTarget::Custom {
                        instructions: prompt.to_string(),
                    },
                    session_id,
                    env,
                )
                .await
            }
        }
    }

    async fn spawn_review_target(
        &self,
        current_dir: &Path,
        review_target: ReviewTarget,
        session_id: Option<&str>,
        env: &ExecutionEnv,
    ) -> Result<SpawnedChild, ExecutorError> {
        let command_parts = self.build_command_builder()?.build_initial()?;
        let action = CodexSessionAction::Review {
            target: review_target,
        };
        self.spawn_inner(current_dir, command_parts, action, session_id, env)
            .await
    }
}

impl Codex {
    pub const DEFAULT_BASE_COMMAND: &'static str = "codex";
    const DISABLE_NATIVE_MEMORY_ARGS: [&'static str; 6] = [
        "-c",
        "features.memories=false",
        "-c",
        "memories.generate_memories=false",
        "-c",
        "memories.use_memories=false",
    ];

    /// Resolve the user's locally installed Codex executable from PATH.
    ///
    /// The app-server protocol crate is a compile-time type dependency; it
    /// does not authorize replacing the user's runtime with a pinned npm
    /// binary. Explicit command overrides remain supported by `CmdOverrides`.
    pub fn base_command() -> String {
        Self::DEFAULT_BASE_COMMAND.to_string()
    }

    fn launch_context(&self, program_path: &Path, args: &[String], current_dir: &Path) -> String {
        let codex_config = codex_home()
            .map(|home| home.join("config.toml").display().to_string())
            .unwrap_or_else(|| "<unresolved>".to_string());

        let mut lines = vec![
            format!(
                "base command: {}",
                self.cmd
                    .base_command_override
                    .clone()
                    .unwrap_or_else(Self::base_command)
            ),
            format!(
                "base_command_override: {}",
                if self.cmd.base_command_override.is_some() {
                    "set"
                } else {
                    "not set"
                }
            ),
            format!("resolved executable: {}", program_path.display()),
            format!("args: {args:?}"),
            format!("cwd: {}", current_dir.display()),
            format!("codex config: {codex_config}"),
        ];

        if let Some(model) = &self.model {
            lines.push(format!("model: {model}"));
        }
        if let Some(model_provider) = &self.model_provider {
            lines.push(format!("model_provider: {model_provider}"));
        }
        if let Some(profile) = &self.profile {
            lines.push(format!("profile: {profile}"));
        }
        if let Some(additional_params) = &self.cmd.additional_params {
            lines.push(format!("additional_params: {additional_params:?}"));
        }

        lines.join("\n")
    }

    fn build_command_builder(&self) -> Result<CommandBuilder, CommandBuildError> {
        command_adapter::CodexCommandAdapter::new(self).build()
    }

    async fn discover_skills(
        &self,
        cwd: PathBuf,
        extra_roots: Vec<PathBuf>,
    ) -> Result<(Vec<CodexSkillDescription>, Vec<CodexSkillLoadError>), ExecutorError> {
        let request_cwd = cwd.clone();
        let response = self
            .with_discovery_app_server(&cwd, move |client| async move {
                client.set_skill_extra_roots(extra_roots).await?;
                client.skills_list(request_cwd).await
            })
            .await?;
        Ok(skills_list_response_to_discovery(response))
    }

    /// With no model override, resume retains the native thread model. Advertise only
    /// efforts common to every live-discovered model rather than guess that model.
    pub async fn discover_next_run_reasoning(
        &self,
        cwd: PathBuf,
    ) -> Result<(Option<String>, Vec<ReasoningOption>), ExecutorError> {
        let models = self.discover_models(cwd).await?;
        Ok(next_run_reasoning_options(self.model.as_deref(), &models))
    }

    /// Live picker data and configured defaults for a new session. Unlike the
    /// resume helper, a new session can use the provider's advertised default.
    pub async fn discover_initial_models(
        &self,
        cwd: PathBuf,
    ) -> Result<(Vec<ModelInfo>, Option<String>, Option<String>), ExecutorError> {
        let (models, defaults) = self.discover_run_defaults(cwd).await?;
        Ok((models, defaults.model, defaults.reasoning))
    }

    async fn discover_run_defaults(
        &self,
        cwd: PathBuf,
    ) -> Result<(Vec<ModelInfo>, crate::model_selector::RunDefaults), ExecutorError> {
        let request_cwd = cwd.clone();
        self.with_discovery_app_server(&cwd, move |client| async move {
            Ok(read_run_defaults(&client, Some(request_cwd.to_string_lossy().into_owned())).await)
        })
        .await
    }

    async fn discover_models(&self, cwd: PathBuf) -> Result<Vec<ModelInfo>, ExecutorError> {
        let response = self
            .with_discovery_app_server(&cwd, move |client| async move { client.model_list().await })
            .await?;
        Ok(model_list_response_to_model_infos(response))
    }

    async fn with_discovery_app_server<T, F, Fut>(
        &self,
        current_dir: &Path,
        task: F,
    ) -> Result<T, ExecutorError>
    where
        T: Send + 'static,
        F: FnOnce(Arc<AppServerClient>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T, ExecutorError>> + Send + 'static,
    {
        self.with_information_app_server(current_dir, task, None)
            .await
    }

    pub(super) async fn with_information_app_server<T, F, Fut>(
        &self,
        current_dir: &Path,
        task: F,
        passive_permit: Option<(
            tokio::sync::OwnedSemaphorePermit,
            tempfile::TempDir,
            tokio::time::Instant,
        )>,
    ) -> Result<T, ExecutorError>
    where
        T: Send + 'static,
        F: FnOnce(Arc<AppServerClient>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T, ExecutorError>> + Send + 'static,
    {
        let passive = passive_permit.is_some();
        let deadline = passive_permit.as_ref().map(|(_, _, deadline)| *deadline);
        let command_parts = self.build_command_builder()?.build_initial()?;
        let (program_path, args) = if passive {
            command_parts.into_resolved_passive().await?
        } else {
            command_parts.into_resolved().await?
        };

        let mut process = Command::new(&program_path);
        process
            .kill_on_drop(true)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .current_dir(current_dir)
            .env("NPM_CONFIG_LOGLEVEL", "error")
            .env("NODE_NO_WARNINGS", "1")
            .env("NO_COLOR", "1")
            .env("RUST_LOG", "error")
            .args(&args);

        ExecutionEnv::new(RepoContext::default())
            .with_profile(&self.cmd)
            .apply_to_command(&mut process);

        // The caller may be a timed discovery stream or a disconnected WebSocket.
        // Dropping it requests cleanup; it must not drop the process owner task.
        let caller_cancel = tokio_util::sync::CancellationToken::new();
        let _cancel_on_drop = caller_cancel.clone().drop_guard();
        tokio::spawn(async move {
            // Keep admission until the owned process and RPC reader are reaped,
            // including when the HTTP caller disconnects.
            let _permit = passive_permit;
            if caller_cancel.is_cancelled() || deadline.is_some_and(|deadline|deadline<=tokio::time::Instant::now()) {
                return Err(ExecutorError::Io(std::io::Error::new(std::io::ErrorKind::Interrupted,"Account startup cancelled or timed out")));
            }
            let mut child = process.group_spawn_no_window().map_err(|err| {
                ExecutorError::Io(std::io::Error::other(format!(
                    "failed to spawn Codex app-server for discovery: {err}"
                )))
            })?;

            let mut ownership = match workspace_utils::process::OwnedProcessGroup::capture(&mut child, "codex-discovery") {
                Ok(owner)=>owner,
                Err(error)=> {
                    if passive { account_read::poison_admission(); }
                    // The group leader is still owned and unreaped. Attempt
                    // bounded cleanup, but never reopen passive admission when
                    // verified ownership could not be established.
                    let _=workspace_utils::process::kill_process_group(&mut child).await;
                    return Err(ExecutorError::Io(error));
                }
            };
            let cancel = tokio_util::sync::CancellationToken::new();
            let mut reader_task = None;
            use futures::FutureExt;
            let result = std::panic::AssertUnwindSafe(async {
                let child_stdout = child.inner().stdout.take().ok_or_else(|| {
                    ExecutorError::Io(std::io::Error::other("Codex app server missing stdout"))
                })?;
                let child_stdin = child.inner().stdin.take().ok_or_else(|| {
                    ExecutorError::Io(std::io::Error::other("Codex app server missing stdin"))
                })?;

                let (exit_signal_tx, _exit_signal_rx) = tokio::sync::oneshot::channel();
                let exit_signal_tx = ExitSignalSender::new(exit_signal_tx);
                let client = AppServerClient::new(
                    LogWriter::new(tokio::io::sink()),
                    None,
                    false,
                    ExecutionMode::Code,
                    None,
                    None,
                    cancel.clone());
                let callbacks: Arc<dyn jsonrpc::JsonRpcCallbacks> = if passive {
                    Arc::new(account_read::PassiveCallbacks)
                } else {
                    client.clone()
                };
                let (rpc_peer, reader) = JsonRpcPeer::spawn_tracked_with_limit(
                    child_stdin,
                    child_stdout,
                    callbacks,
                    exit_signal_tx,
                    cancel.clone(),
                    if passive {2*1024*1024} else {u64::MAX},
                );
                reader_task = Some(reader);
                client.connect(rpc_peer);

                tokio::select! {
                    _ = caller_cancel.cancelled() => Err(ExecutorError::Io(std::io::Error::new(
                        std::io::ErrorKind::Interrupted, "Codex discovery caller disconnected"))),
                    result = async {
                        if passive {
                            tokio::time::timeout_at(deadline.expect("passive deadline"), async {
                                client.initialize_passive().await?;
                                task(client).await
                            }).await.map_err(|_| ExecutorError::Io(std::io::Error::new(
                                std::io::ErrorKind::TimedOut, "Account initialization/read timed out")))?
                        } else {
                            client.initialize().await?;
                            task(client).await
                        }
                    } => result,
                }
            }).catch_unwind().await.unwrap_or_else(|_| Err(ExecutorError::Io(
                std::io::Error::other("Codex discovery task panicked"))));

            cancel.cancel();
            let process_result = ownership.terminate(&mut child).await;
            let rpc_result = async {
                if let Some(mut reader) = reader_task {
                    match tokio::time::timeout(std::time::Duration::from_secs(5), &mut reader).await {
                        Ok(result) => result.map_err(std::io::Error::other)?,
                        Err(_) => {
                            reader.abort();
                            let stopped = tokio::time::timeout(std::time::Duration::from_secs(1), reader).await
                                .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "Codex RPC abort did not settle"))?;
                            if let Err(error) = stopped && !error.is_cancelled() {
                                return Err(std::io::Error::other(error));
                            }
                            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "Codex discovery RPC cleanup timed out"));
                        }
                    }
                }
                Ok::<(), std::io::Error>(())
            }.await;
            if let Err(error) = &rpc_result {
                tracing::error!(purpose = "codex-discovery", %error, "RPC cleanup failed");
            }
            if passive && (process_result.is_err() || rpc_result.is_err()) {
                account_read::poison_admission();
            }
            process_result?;
            rpc_result?;
            result
        }).await.map_err(|error| ExecutorError::Io(std::io::Error::other(error)))?
    }

    fn build_thread_start_params_with_resources(
        &self,
        cwd: &Path,
        env: &ExecutionEnv,
    ) -> ThreadStartParams {
        let mut params = self.build_thread_start_params(cwd);
        // A loaded thread may already own an active Goal. Keep it saved, but
        // prevent its native runtime from creating turns during other modes.
        if self.effective_execution_mode() != ExecutionMode::Goal {
            params
                .config
                .get_or_insert_with(HashMap::new)
                .insert("features.goals".into(), Value::Bool(false));
        }
        let reviewer = env
            .get("LVK_OPENWIKI_REVIEWER")
            .is_some_and(|value| value == "1");
        let workflow_read_only = env.get(crate::source_protection::ROOTS).is_some();
        if reviewer || workflow_read_only {
            // A trusted server role, not a prompt or user profile preference.
            // Overrides apply to this fresh thread only; inherited user/project
            // MCP and Skill installation remains untouched for other workspaces.
            // Wiki reviews use disposable copies with ordinary provider
            // permissions. Generic reporting presets retain source protection.
            if workflow_read_only {
                params.sandbox = Some(codex_app_server_protocol::SandboxMode::ReadOnly);
                params.approval_policy = Some(V2AskForApproval::Never);
                params.permissions = None;
                params.runtime_workspace_roots = None;
            }
            let config = params.config.get_or_insert_with(HashMap::new);
            if workflow_read_only {
                if let Ok(Some(protected)) = crate::source_protection::roots(env) {
                    let name = format!("lvk-reporting-{}", uuid::Uuid::new_v4().simple());
                    let mut profiles = serde_json::Map::new();
                    profiles.insert(name.clone(),serde_json::json!({"extends":":read-only","filesystem":crate::source_protection::codex_filesystem(env,&protected)}));
                    params.sandbox = None;
                    params.permissions = Some(name);
                    config.insert("permissions".into(), Value::Object(profiles));
                }
                config.insert("features.multi_agent".into(), Value::Bool(false));
                config.insert("include_apply_patch_tool".into(), Value::Bool(false));
            }
            config.insert("mcp_servers.openwiki.enabled".into(), Value::Bool(false));
            config.insert(
                "skills.config".into(),
                serde_json::json!([{"name":"openwiki", "enabled":false}]),
            );
        } else if env
            .get("LVK_OPENWIKI_MAINTENANCE")
            .is_some_and(|value| value == "1")
        {
            // Public Codex MCP configuration, scoped to this maintenance
            // thread. This also works with custom CODEX_HOME and a parent
            // workspace cwd, where project-level discovery alone is insufficient.
            let config = params.config.get_or_insert_with(HashMap::new);
            // Writer tools are a prerequisite, not an optional integration.
            // Codex may omit slow optional servers from its initial tool catalog.
            // Keep this thread-local; never enable writer tools for the reviewer.
            config.insert("mcp_servers.openwiki.enabled".into(), Value::Bool(true));
            config.insert("mcp_servers.openwiki.required".into(), Value::Bool(true));
            config.insert(
                "mcp_servers.openwiki.startup_timeout_sec".into(),
                Value::from(client::openwiki::STARTUP_TIMEOUT.as_secs()),
            );
            // Starting maintenance authorizes six lifecycle and four retrieval tools. Codex
            // otherwise requests MCP approval even for this host-owned writer,
            // and our unsupported elicitation handler cancels that request.
            // Keep authorization per-tool and thread-local, not a global MCP
            // default. Reviewers and ordinary coding threads never enter here.
            for tool in client::openwiki::REQUIRED_TOOLS {
                config.insert(
                    format!("mcp_servers.openwiki.tools.{tool}.approval_mode"),
                    Value::String("approve".into()),
                );
            }
            config.insert(
                "mcp_servers.openwiki.command".into(),
                Value::String("openwiki".into()),
            );
            config.insert(
                "mcp_servers.openwiki.args".into(),
                serde_json::json!(["mcp", "--host", "codex"]),
            );
            // Honour the user's public OpenWiki registry location. Codex's MCP
            // default environment filter otherwise drops this optional variable.
            // This selects no new location and does not isolate production runs.
            config.insert(
                "mcp_servers.openwiki.env_vars".into(),
                serde_json::json!(["OPENWIKI_CONFIG_DIR"]),
            );
            config.insert(
                "mcp_servers.openwiki.env".into(),
                serde_json::json!({"OPENWIKI_TELEMETRY_DISABLED":"1"}),
            );
        }
        if !reviewer
            && env
                .get("LVK_OPENWIKI_MAINTENANCE")
                .is_none_or(|value| value != "1")
        {
            params
                .config
                .get_or_insert_with(HashMap::new)
                .insert("mcp_servers.openwiki.enabled".into(), Value::Bool(false));
        }
        if env.get("LVK_INTEGRATION_WORKER").is_some_and(|v| v == "1")
            && let Some(agent) = env.get("VK_AGENT_RUN_ID")
        {
            let config = params.config.get_or_insert_with(HashMap::new);
            config.insert("mcp_servers.vibe_kanban.enabled".into(), Value::Bool(true));
            config.insert("mcp_servers.vibe_kanban.required".into(), Value::Bool(true));
            config.insert(
                "mcp_servers.vibe_kanban.command".into(),
                Value::String(
                    env.get("LVK_INTEGRATION_MCP_COMMAND")
                        .cloned()
                        .unwrap_or_else(|| "vibe-kanban-mcp".into()),
                ),
            );
            // MCP stdio has its own environment allowlist: inherited host bindings
            // must be explicit, without replacing user env_vars or other servers.
            for key in [
                workspace_utils::mcp_connection::BACKEND_URL_ENV,
                workspace_utils::mcp_connection::TOKEN_FILE_ENV,
            ] {
                if let Some(value) = env.get(key) {
                    config.insert(
                        format!("mcp_servers.vibe_kanban.env.{key}"),
                        Value::String(value.clone()),
                    );
                }
            }
            if let Some(url) = env.get(workspace_utils::mcp_connection::BACKEND_URL_ENV) {
                // Integration targets this LVK even if a native MCP definition
                // has explicit overrides for a different deployment.
                config.insert(
                    "mcp_servers.vibe_kanban.env.VIBE_BACKEND_URL".into(),
                    Value::String(url.clone()),
                );
            }
            config.insert(
                "mcp_servers.vibe_kanban.env.VK_AGENT_RUN_ID".into(),
                Value::String(agent.clone()),
            );
            config.insert(
                "mcp_servers.vibe_kanban.tools.integration_action.approval_mode".into(),
                Value::String("approve".into()),
            );
        }
        if let Some(memory) = env.repository_memory_instructions() {
            params.developer_instructions = Some(match params.developer_instructions.take() {
                Some(existing) => format!("{existing}\n\n{memory}"),
                None => memory,
            });
        }
        let roots = env.shared_resource_roots();
        if !reviewer && !roots.is_empty() {
            params.runtime_workspace_roots = Some(
                std::iter::once(cwd.to_path_buf())
                    .chain(roots)
                    .filter_map(|path| path.try_into().ok())
                    .collect(),
            );
        }
        params
    }

    fn build_thread_start_params(&self, cwd: &Path) -> ThreadStartParams {
        let sandbox = match self.sandbox.as_ref() {
            None | Some(SandboxMode::Auto) => Some(V2SandboxMode::WorkspaceWrite), // match the Auto preset in codex
            Some(SandboxMode::ReadOnly) => Some(V2SandboxMode::ReadOnly),
            Some(SandboxMode::WorkspaceWrite) => Some(V2SandboxMode::WorkspaceWrite),
            Some(SandboxMode::DangerFullAccess) => Some(V2SandboxMode::DangerFullAccess),
        };

        let approval_policy = match self.ask_for_approval.as_ref() {
            None => None,
            Some(AskForApproval::UnlessTrusted) => Some(V2AskForApproval::UnlessTrusted),
            Some(AskForApproval::OnRequest) => Some(V2AskForApproval::OnRequest),
            Some(AskForApproval::Never) => Some(V2AskForApproval::Never),
        };

        let mut config = self.build_config_overrides();
        // V1 top-level params that moved into config overrides in v2
        if let Some(profile) = &self.profile {
            config
                .get_or_insert_with(HashMap::new)
                .insert("profile".to_string(), Value::String(profile.clone()));
        }
        if let Some(include) = self.include_apply_patch_tool {
            config
                .get_or_insert_with(HashMap::new)
                .insert("include_apply_patch_tool".to_string(), Value::Bool(include));
        }
        if let Some(compact) = &self.compact_prompt {
            config
                .get_or_insert_with(HashMap::new)
                .insert("compact_prompt".to_string(), Value::String(compact.clone()));
        }
        let (model, is_fast) = resolve_model(self.model.as_deref());
        let service_tier = if is_fast {
            Some(Some(ServiceTier::Fast.request_value().to_string()))
        } else {
            None
        };

        ThreadStartParams {
            model: model.map(|m| m.to_string()),
            cwd: Some(cwd.to_string_lossy().to_string()),
            approval_policy,
            sandbox,
            config,
            base_instructions: self.base_instructions.clone(),
            model_provider: self.model_provider.clone(),
            developer_instructions: Some(
                self.developer_instructions
                    .iter()
                    .cloned()
                    .chain(std::iter::once(
                        crate::instruction_delivery::mode_instructions(
                            self.effective_execution_mode(),
                        ),
                    ))
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            ),
            service_tier,
            ..Default::default()
        }
    }

    fn build_config_overrides(&self) -> Option<HashMap<String, Value>> {
        let mut overrides = HashMap::new();

        match self.goal_max_concurrent_agents {
            Some(0) => {
                overrides.insert("agents.enabled".to_string(), Value::Bool(false));
            }
            Some(limit) => {
                overrides.insert("agents.enabled".to_string(), Value::Bool(true));
                overrides.insert(
                    "agents.max_concurrent_threads_per_session".to_string(),
                    Value::from(limit),
                );
            }
            None => {}
        }

        if let Some(effort) = &self.model_reasoning_effort {
            overrides.insert(
                "model_reasoning_effort".to_string(),
                Value::String(effort.as_str().to_string()),
            );
        }

        // The canonical conversation can only display reasoning that Codex
        // deliberately publishes as a summary. Ask for the provider's safe
        // automatic summary unless the profile explicitly selects another
        // mode (including `none`).
        let summary = self
            .model_reasoning_summary
            .as_ref()
            .unwrap_or(&ReasoningSummary::Auto);
        overrides.insert(
            "model_reasoning_summary".to_string(),
            Value::String(summary.as_ref().to_string()),
        );

        if let Some(format) = &self.model_reasoning_summary_format
            && format != &ReasoningSummaryFormat::None
        {
            overrides.insert(
                "model_reasoning_summary_format".to_string(),
                Value::String(format.as_ref().to_string()),
            );
        }

        if overrides.is_empty() {
            None
        } else {
            Some(overrides)
        }
    }

    fn resume_instruction_context(
        &self,
        env: &ExecutionEnv,
    ) -> Option<crate::instruction_delivery::ResumeInstructions> {
        let profile_contract = format!(
            "{}\n{}",
            self.developer_instructions.as_deref().unwrap_or(""),
            self.base_instructions.as_deref().unwrap_or(""),
        );
        env.resume_instructions_for_mode(&profile_contract, self.effective_execution_mode())
            .map(|mut context| {
                context.allow_reduction = self.cmd.base_command_override.is_none()
                    && self
                        .cmd
                        .additional_params
                        .as_ref()
                        .is_none_or(Vec::is_empty);
                context
            })
    }

    fn invalidate_untracked_instruction_resume(
        &self,
        env: &ExecutionEnv,
        session: Option<&str>,
        context: &Option<crate::instruction_delivery::ResumeInstructions>,
    ) -> Result<(), ExecutorError> {
        if context.is_none()
            && let Some(session) = session
        {
            crate::instruction_delivery::ResumeInstructions::new(
                &env.repo_context.workspace_root,
                "",
                String::new(),
            )
            .invalidate_if_present(session)?;
        }
        Ok(())
    }

    async fn spawn_inner(
        &self,
        current_dir: &Path,
        command_parts: CommandParts,
        action: CodexSessionAction,
        resume_session: Option<&str>,
        env: &ExecutionEnv,
    ) -> Result<SpawnedChild, ExecutorError> {
        let extra_roots = crate::repo_skills::codex_roots(&env.repository_roots());
        let mut params = self.build_thread_start_params_with_resources(current_dir, env);
        let mode = self.effective_execution_mode();
        let mut resume_instructions = self.resume_instruction_context(env);
        if mode == ExecutionMode::Goal
            && let CodexSessionAction::Chat {
                selected_skills, ..
            } = &action
            && let Some(context) = &mut resume_instructions
            && let Some(skills) = goal_skill_context(selected_skills)
        {
            context.current.push_str("\n\n");
            context.current.push_str(&skills);
        }
        self.invalidate_untracked_instruction_resume(env, resume_session, &resume_instructions)?;
        let workflow_read_only = crate::source_protection::roots(env)?.is_some();
        if workflow_read_only {
            crate::source_protection::validate_launcher(&self.cmd, false)?;
        }
        let resume_session = resume_session.map(|s| s.to_string());
        let additional_user_input = self.append_prompt.get();
        let native_mcp = env.native_mcp();
        let lvk_mcp = if env.get("LVK_INTEGRATION_WORKER").is_none() && !workflow_read_only {
            use workspace_utils::mcp_connection::{BACKEND_URL_ENV, TOKEN_FILE_ENV};
            env.get(BACKEND_URL_ENV)
                .cloned()
                .zip(env.get(TOKEN_FILE_ENV).cloned())
        } else {
            None
        };

        self.spawn_app_server(
            current_dir,
            command_parts,
            env,
            move |client, _| async move {
                client.set_additional_user_input(additional_user_input);
                if let Some(instructions) = resume_instructions {
                    client.set_resume_instructions(instructions);
                }
                client.set_skill_extra_roots(extra_roots).await?;
                let disable_openwiki = params.config.as_ref().is_some_and(|config| {
                    config.get("mcp_servers.openwiki.enabled") == Some(&Value::Bool(false))
                });
                if disable_openwiki || lvk_mcp.is_some() {
                    // Discover the effective inherited configuration before
                    // disabling each MCP/plugin for this thread only. Empty
                    // tables alone would not remove layered configuration.
                    let effective =
                        serde_json::to_value(client.config_read(params.cwd.clone()).await?.config)
                            .map_err(|e| ExecutorError::Io(std::io::Error::other(e)))?;
                    let config = params.config.get_or_insert_with(HashMap::new);
                    if disable_openwiki {
                        omit_absent_openwiki_disable(config, &effective);
                    }
                    if let Some((url, token_file)) = &lvk_mcp {
                        bind_configured_lvk_mcp(config, &effective, url, token_file);
                    }
                    if let Some(native) = &native_mcp {
                        bind_native_mcp(config, &effective, native)?;
                    }
                    if workflow_read_only {
                        for section in ["mcp_servers", "plugins"] {
                            if let Some(entries) = effective.get(section).and_then(Value::as_object)
                            {
                                let disabled = entries
                                .keys()
                                .map(|name| {
                                    (
                                        name.clone(),
                                        if section == "mcp_servers" {
                                            serde_json::json!({"enabled":false,"required":false})
                                        } else {
                                            serde_json::json!({"enabled":false})
                                        },
                                    )
                                })
                                .collect::<serde_json::Map<_, _>>();
                                config.insert(section.into(), Value::Object(disabled));
                            }
                        }
                    }
                }
                // Native resume may retain the previous model/effort. Ordinary Runs
                // resolve the same next-Run values as discovery, on this connection.
                if !workflow_read_only {
                    let (models, defaults) = read_run_defaults(&client, params.cwd.clone()).await;
                    apply_next_run_defaults(&mut params, &models, &defaults);
                }
                match action {
                    CodexSessionAction::Chat {
                        prompt,
                        selected_skills,
                    } => {
                        Self::launch_codex_agent(
                            params,
                            resume_session,
                            prompt,
                            selected_skills,
                            client,
                        )
                        .await
                    }
                    CodexSessionAction::Review { target } => {
                        review::launch_codex_review(params, resume_session, target, client).await
                    }
                }
            },
        )
        .await
    }

    async fn launch_codex_agent(
        mut thread_start_params: ThreadStartParams,
        resume_session: Option<String>,
        combined_prompt: String,
        selected_skills: Vec<SelectedSkill>,
        client: Arc<AppServerClient>,
    ) -> Result<(), ExecutorError> {
        let requires_openwiki = thread_start_params.config.as_ref().is_some_and(|config| {
            config.get("mcp_servers.openwiki.required") == Some(&Value::Bool(true))
                && config.get("mcp_servers.openwiki.enabled") != Some(&Value::Bool(false))
        });
        if client.execution_mode() == ExecutionMode::Goal {
            add_goal_skill_context(&mut thread_start_params, &selected_skills);
        }
        let account = client.get_account().await?;
        if account.requires_openai_auth && account.account.is_none() {
            return Err(ExecutorError::AuthRequired(
                "Codex authentication required".to_string(),
            ));
        }

        let (thread_id, resumed) = match resume_session {
            None => {
                let response = client.thread_start(thread_start_params).await?;
                (response.thread.id, None)
            }
            Some(session_id) => {
                if client.execution_mode() == ExecutionMode::Goal {
                    client.pause_goal_before_replacement(&session_id).await?;
                }
                let response = client
                    .thread_resume(resume_params_from(session_id, thread_start_params))
                    .await?;
                tracing::debug!("resumed thread, thread_id={}", response.thread.id);
                (response.thread.id.clone(), Some(response))
            }
        };

        client.register_session(&thread_id).await?;
        if requires_openwiki {
            // A configured/ready server is not proof that the required tools
            // are exposed. Check before either a normal turn or Goal activation.
            client.ensure_openwiki_tools().await?;
        }
        if client.execution_mode() == ExecutionMode::Goal {
            if let Some(resumed) = resumed {
                client.prepare_goal_after_resume(&resumed).await?;
            }
            client.start_goal(thread_id, combined_prompt).await?;
            return Ok(());
        }
        let collaboration_mode = client.initial_collaboration_mode()?;
        let input = build_chat_input(combined_prompt, selected_skills);
        client
            .turn_start_with_mode(thread_id, input, Some(collaboration_mode))
            .await?;

        Ok(())
    }

    /// Common boilerplate for spawning a Codex app server process
    /// Handles process spawning, stdout/stderr piping, exit signal handling, client initialization, and error logging.
    /// Delegates the actual Codex session logic to the provided `task` closure.
    async fn spawn_app_server<F, Fut>(
        &self,
        current_dir: &Path,
        command_parts: CommandParts,
        env: &ExecutionEnv,
        task: F,
    ) -> Result<SpawnedChild, ExecutorError>
    where
        F: FnOnce(Arc<AppServerClient>, ExitSignalSender) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(), ExecutorError>> + Send + 'static,
    {
        let (program_path, args) = command_parts.into_resolved().await?;
        let launch_context = self.launch_context(&program_path, &args, current_dir);
        tracing::debug!("Launching Codex app-server:\n{}", launch_context);

        let mut process = Command::new(&program_path);
        process
            .kill_on_drop(true)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .current_dir(current_dir)
            .env("NPM_CONFIG_LOGLEVEL", "error")
            .env("NODE_NO_WARNINGS", "1")
            .env("NO_COLOR", "1")
            .env("RUST_LOG", "error")
            .args(&args);

        env.clone()
            .with_profile(&self.cmd)
            .apply_to_command(&mut process);

        let spawn_error_context = launch_context.clone();
        let mut child = process.group_spawn_no_window().map_err(|err| {
            ExecutorError::Io(std::io::Error::other(format!(
                "failed to spawn Codex app-server: {err}\n\nCodex launch context:\n{}",
                spawn_error_context
            )))
        })?;

        let child_stdout = child.inner().stdout.take().ok_or_else(|| {
            ExecutorError::Io(std::io::Error::other("Codex app server missing stdout"))
        })?;
        let child_stdin = child.inner().stdin.take().ok_or_else(|| {
            ExecutorError::Io(std::io::Error::other("Codex app server missing stdin"))
        })?;

        let new_stdout = create_stdout_pipe_writer(&mut child)?;
        let (exit_signal_tx, exit_signal_rx) = tokio::sync::oneshot::channel();
        let cancel = tokio_util::sync::CancellationToken::new();

        let auto_approve = self.auto_approve_tool_requests();
        let execution_mode = self.effective_execution_mode();
        let goal_token_budget = self.goal_token_budget.map(i64::from);
        let reasoning_effort = self
            .model_reasoning_effort
            .as_ref()
            .map(ReasoningEffort::to_protocol);
        let approvals = self.approvals.clone();
        let cancel_for_task = cancel.clone();
        let client_slot = Arc::new(OnceLock::new());
        let control = Arc::new(DeferredCodexControl {
            client: client_slot.clone(),
        });

        tokio::spawn(async move {
            let exit_signal_tx = ExitSignalSender::new(exit_signal_tx);
            let log_writer = LogWriter::new(new_stdout);

            // Initialize the AppServerClient
            let client = AppServerClient::new(
                log_writer.clone(),
                approvals,
                auto_approve,
                execution_mode,
                goal_token_budget,
                reasoning_effort,
                cancel_for_task.clone(),
            );
            let rpc_peer = JsonRpcPeer::spawn(
                child_stdin,
                child_stdout,
                client.clone(),
                exit_signal_tx.clone(),
                cancel_for_task,
            );
            client.connect(rpc_peer.clone());
            // Do not expose the control peer until it owns a connected RPC
            // transport.  The process host can send cancellation immediately
            // after launch, before the initialization request has completed.
            let _ = client_slot.set(client.clone());

            let result = async {
                client.initialize().await?;
                task(client, exit_signal_tx.clone()).await
            }
            .await;

            if let Err(err) = result {
                match &err {
                    ExecutorError::Io(io_err)
                        if io_err.kind() == std::io::ErrorKind::BrokenPipe =>
                    {
                        // Transport failure cannot be treated as successful startup.
                        rpc_peer.request_exit(ExecutorExitResult::Failure);
                        return;
                    }
                    ExecutorError::AuthRequired(message) => {
                        log_writer
                            .log_raw(&Error::auth_required(message.clone()).raw())
                            .await
                            .ok();
                        rpc_peer.request_exit(ExecutorExitResult::Failure);
                        return;
                    }
                    _ => {
                        tracing::error!("Codex spawn error: {}", err);
                        let error = format!("{}\n\nCodex launch context:\n{}", err, launch_context);
                        log_writer
                            .log_raw(&Error::launch_error(error).raw())
                            .await
                            .ok();
                    }
                }
                rpc_peer.request_exit(ExecutorExitResult::Failure);
            }
        });

        Ok(SpawnedChild {
            child,
            exit_signal: Some(exit_signal_rx),
            cancel: Some(cancel),
            control: Some(control),
        })
    }
}

fn build_chat_input(
    combined_prompt: String,
    selected_skills: Vec<SelectedSkill>,
) -> Vec<UserInput> {
    let mut input = selected_skills
        .into_iter()
        .map(|skill| UserInput::Skill {
            name: skill.name,
            path: skill.path,
        })
        .collect::<Vec<_>>();
    input.push(UserInput::Text {
        text: combined_prompt,
        text_elements: vec![],
    });
    input
}

fn skills_list_response_to_discovery(
    response: SkillsListResponse,
) -> (Vec<CodexSkillDescription>, Vec<CodexSkillLoadError>) {
    let mut skills = Vec::new();
    let mut errors = Vec::new();

    for entry in response.data {
        for skill in entry.skills {
            skills.push(CodexSkillDescription {
                name: skill.name,
                description: skill.description,
                short_description: skill
                    .interface
                    .and_then(|interface| interface.short_description)
                    .or(skill.short_description),
                path: skill.path.to_path_buf(),
                scope: skill_scope_to_string(skill.scope).to_string(),
                enabled: skill.enabled,
            });
        }

        for error in entry.errors {
            errors.push(CodexSkillLoadError {
                path: error.path,
                message: error.message,
            });
        }
    }

    skills.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.path.cmp(&b.path)));
    // A source cwd and extra root can discover the same physical entry. Keep
    // same-name skills in different repositories; only identical paths collapse.
    let mut seen_paths = std::collections::HashSet::new();
    skills.retain(|skill| seen_paths.insert(skill.path.clone()));
    errors.sort_by(|a, b| a.path.cmp(&b.path));
    (skills, errors)
}

fn skill_scope_to_string(scope: SkillScope) -> &'static str {
    match scope {
        SkillScope::User => "user",
        SkillScope::Repo => "repo",
        SkillScope::System => "system",
        SkillScope::Admin => "admin",
    }
}

/// Keep configured launch values distinct from provider-advertised defaults.
// Keep independently successful reads, including when the other method times out.
async fn read_run_defaults(
    client: &AppServerClient,
    cwd: Option<String>,
) -> (Vec<ModelInfo>, crate::model_selector::RunDefaults) {
    let (config, models) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(4), client.config_read(cwd)),
        tokio::time::timeout(Duration::from_secs(4), client.model_list()),
    );
    let config = config.ok().and_then(Result::ok).map(|r| r.config);
    let models = models.ok().and_then(Result::ok).unwrap_or_else(|| {
        serde_json::from_value(serde_json::json!({"data":[],"nextCursor":null}))
            .expect("empty model list")
    });
    let Some(config) = config else {
        // A catalog default cannot prove which configuration would override it.
        // Retain capabilities, but do not override a possibly configured native
        // launch value after a failed settings read.
        let mut models = model_list_response_to_model_infos(models);
        for model in &mut models {
            for option in &mut model.reasoning_options {
                option.is_default = false;
            }
        }
        return (models, Default::default());
    };
    run_defaults_from_config(config, models)
}

/// Resolve ephemeral launch parameters only; never save them as Run/profile overrides.
fn apply_next_run_defaults(
    params: &mut ThreadStartParams,
    models: &[ModelInfo],
    defaults: &crate::model_selector::RunDefaults,
) {
    if params.model.is_none() {
        params.model = defaults.model.clone();
    }
    let config = params.config.get_or_insert_with(HashMap::new);
    if !config.contains_key("model_reasoning_effort") {
        let effort = if defaults.reasoning_source.as_deref() == Some("configured")
            || params.model == defaults.model
        {
            defaults.reasoning.clone()
        } else {
            models
                .iter()
                .find(|m| Some(&m.id) == params.model.as_ref())
                .and_then(|m| m.reasoning_options.iter().find(|r| r.is_default))
                .map(|r| r.id.clone())
        };
        if let Some(effort) = effort {
            config.insert("model_reasoning_effort".into(), effort.into());
        }
    }
}

fn run_defaults_from_config(
    config: codex_app_server_protocol::Config,
    response: ModelListResponse,
) -> (Vec<ModelInfo>, crate::model_selector::RunDefaults) {
    let model_source = if config.model.is_some() {
        "configured"
    } else {
        "provider"
    };
    let model = config.model.or_else(|| {
        response
            .data
            .iter()
            .find(|m| m.is_default && !m.hidden)
            .map(|m| m.id.clone())
    });
    let mut models = model_list_response_to_model_infos(response);
    // Native config effort applies to the selected model too. Keep it separate
    // from the LVK profile's old-model effort, which model changes clear.
    if let Some(effort) = &config.model_reasoning_effort {
        let id = effort.to_string();
        for model in &mut models {
            if !model.reasoning_options.is_empty() {
                for option in &mut model.reasoning_options {
                    option.is_default = option.id == id;
                }
                if !model.reasoning_options.iter().any(|r| r.id == id) {
                    model
                        .reasoning_options
                        .extend(ReasoningOption::from_names_with_default(
                            [id.clone()],
                            Some(&id),
                        ));
                }
            }
        }
    }
    let reasoning_source = if config.model_reasoning_effort.is_some() {
        "configured"
    } else {
        "provider"
    };
    let reasoning = config
        .model_reasoning_effort
        .map(|v| v.to_string())
        .or_else(|| {
            models
                .iter()
                .find(|m| Some(&m.id) == model.as_ref())
                .and_then(|m| m.reasoning_options.iter().find(|r| r.is_default))
                .map(|r| r.id.clone())
        });
    let approval = serde_json::to_value(config.approval_policy)
        .ok()
        .and_then(|v| {
            if v.is_null() {
                None
            } else {
                Some(
                    v.as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| v.to_string()),
                )
            }
        });
    let model_source = model.as_ref().map(|_| model_source.into());
    let reasoning_source = reasoning.as_ref().map(|_| reasoning_source.into());
    (
        models,
        crate::model_selector::RunDefaults {
            model,
            reasoning,
            approval,
            model_source,
            reasoning_source,
        },
    )
}

/// Convert live candidates, dropping models hidden from the default picker.
fn model_list_response_to_model_infos(response: ModelListResponse) -> Vec<ModelInfo> {
    response
        .data
        .into_iter()
        .filter(|model| !model.hidden)
        .map(|model| {
            let default_reasoning_effort = model.default_reasoning_effort.to_string();
            let reasoning_options = ReasoningOption::from_names_with_default(
                model
                    .supported_reasoning_efforts
                    .iter()
                    .map(|option| option.reasoning_effort.to_string()),
                Some(&default_reasoning_effort),
            );
            ModelInfo {
                id: model.id,
                name: model.display_name,
                provider_id: None,
                reasoning_options,
            }
        })
        .collect()
}

fn next_run_reasoning_options(
    model: Option<&str>,
    models: &[ModelInfo],
) -> (Option<String>, Vec<ReasoningOption>) {
    let (model, _) = resolve_model(model);
    if let Some(id) = model {
        return (
            Some(id.to_owned()),
            models
                .iter()
                .find(|model| model.id == id)
                .map(|model| model.reasoning_options.clone())
                .unwrap_or_default(),
        );
    }
    let Some(first) = models.first() else {
        return (None, vec![]);
    };
    let mut common = first.reasoning_options.clone();
    common.retain(|option| {
        models.iter().all(|model| {
            model
                .reasoning_options
                .iter()
                .any(|candidate| candidate.id == option.id)
        })
    });
    // A provider default effort may depend on the model; unknown native model means no default claim.
    for option in &mut common {
        option.is_default = false;
    }
    (None, common)
}

/// Static model list used before/instead of a live `model/list` response
/// (discovery failure, timeout, or empty result).
fn fallback_models() -> Vec<ModelInfo> {
    let xhigh_reasoning_options =
        ReasoningOption::from_names(["none", "minimal", "low", "medium", "high", "xhigh"]);
    let max_reasoning_options =
        ReasoningOption::from_names(["low", "medium", "high", "xhigh", "max"]);
    let ultra_reasoning_options =
        ReasoningOption::from_names(["low", "medium", "high", "xhigh", "max", "ultra"]);

    let mut models = [
        ("gpt-5.5", "GPT-5.5"),
        ("gpt-5.5-fast", "GPT-5.5 Fast"),
        ("gpt-5.4", "GPT-5.4"),
        ("gpt-5.4-fast", "GPT-5.4 Fast"),
        ("gpt-5.4-mini", "GPT-5.4 Mini"),
        ("gpt-5.3-codex", "GPT-5.3 Codex"),
        ("gpt-5.3-codex-spark", "GPT-5.3 Codex Spark"),
        ("gpt-5.2", "GPT-5.2"),
    ]
    .into_iter()
    .map(|(id, name)| ModelInfo {
        id: id.to_string(),
        name: name.to_string(),
        provider_id: None,
        reasoning_options: xhigh_reasoning_options.clone(),
    })
    .collect::<Vec<_>>();
    models.splice(
        0..0,
        [
            ModelInfo {
                id: "gpt-5.6-sol".to_string(),
                name: "GPT-5.6-Sol".to_string(),
                provider_id: None,
                reasoning_options: ultra_reasoning_options.clone(),
            },
            ModelInfo {
                id: "gpt-5.6-terra".to_string(),
                name: "GPT-5.6-Terra".to_string(),
                provider_id: None,
                reasoning_options: ultra_reasoning_options,
            },
            ModelInfo {
                id: "gpt-5.6-luna".to_string(),
                name: "GPT-5.6-Luna".to_string(),
                provider_id: None,
                reasoning_options: max_reasoning_options,
            },
        ],
    );
    models
}

fn bind_native_mcp(
    config: &mut HashMap<String, Value>,
    effective: &Value,
    native: &Value,
) -> Result<(), ExecutorError> {
    if let Some(servers) = effective.get("mcp_servers").and_then(Value::as_object) {
        for (name, entry) in servers {
            if name == "lvk" {
                if entry.get("enabled") == Some(&Value::Bool(false)) {
                    return Ok(());
                }
                if entry.get("command") != native.get("command")
                    || entry.get("url").is_some_and(|v| !v.is_null())
                    || entry
                        .get("args")
                        .and_then(Value::as_array)
                        .is_some_and(|v| !v.is_empty())
                {
                    return Err(std::io::Error::other(
                        "Reserved MCP name lvk conflicts with an existing configuration",
                    )
                    .into());
                }
            } else if entry.get("command") == native.get("command") {
                return Err(std::io::Error::other(
                    "Native LVK MCP is already configured under another name",
                )
                .into());
            }
        }
    }
    if effective.pointer("/mcp_servers/lvk").is_none() {
        config.insert("mcp_servers.lvk.required".into(), Value::Bool(true));
    }
    config.insert("mcp_servers.lvk.command".into(), native["command"].clone());
    for (key, value) in native["env"].as_object().expect("native stdio env").iter() {
        if effective
            .pointer("/mcp_servers/lvk/env")
            .and_then(|env| env.get(key))
            .is_some_and(|existing| existing != value)
        {
            return Err(std::io::Error::other(
                "Reserved MCP name lvk has conflicting connection context",
            )
            .into());
        }
        config.insert(format!("mcp_servers.lvk.env.{key}"), value.clone());
    }
    Ok(())
}

fn bind_configured_lvk_mcp(
    config: &mut HashMap<String, Value>,
    effective: &Value,
    url: &str,
    token_file: &str,
) {
    use workspace_utils::mcp_connection::{BACKEND_URL_ENV, TOKEN_FILE_ENV};

    let Some(servers) = effective.get("mcp_servers").and_then(Value::as_object) else {
        return;
    };
    for (name, server) in servers {
        let command = server.get("command").and_then(Value::as_str).map(Path::new);
        if command
            .and_then(Path::file_name)
            .is_none_or(|binary| binary != "vibe-kanban-mcp" && binary != "vibe-kanban-mcp.exe")
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            continue;
        }
        for (key, value) in [(BACKEND_URL_ENV, url), (TOKEN_FILE_ENV, token_file)] {
            if server.get("env").and_then(|env| env.get(key)).is_none() {
                config.insert(
                    format!("mcp_servers.{name}.env.{key}"),
                    Value::String(value.into()),
                );
            }
        }
    }
}

// A disabled MCP entry still needs a transport in Codex. Do not create an
// incomplete server merely to disable one that was never configured.
fn omit_absent_openwiki_disable(config: &mut HashMap<String, Value>, effective: &Value) {
    if config.get("mcp_servers.openwiki.enabled") == Some(&Value::Bool(false))
        && effective
            .get("mcp_servers")
            .and_then(|servers| servers.get("openwiki"))
            .is_none()
    {
        config.remove("mcp_servers.openwiki.enabled");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn native_binding_respects_provider_settings_and_rejects_collisions() {
        use serde_json::json;
        let native = json!({"command":"/managed/lvk-mcp","args":[],"env":{"LVK_MCP_BACKEND_URL":"http://127.0.0.1:4011"}});
        for existing in [
            json!({"lvk":{"command":"other"}}),
            json!({"custom":{"command":"/managed/lvk-mcp"}}),
            json!({"lvk":{"command":"/managed/lvk-mcp","env":{"LVK_MCP_BACKEND_URL":"http://127.0.0.1:4022"}}}),
        ] {
            assert!(
                super::bind_native_mcp(
                    &mut Default::default(),
                    &json!({"mcp_servers":existing}),
                    &native
                )
                .is_err()
            );
        }
        let mut config = super::HashMap::new();
        super::bind_native_mcp(
            &mut config,
            &json!({"mcp_servers":{"lvk":{"enabled":false}}}),
            &native,
        )
        .unwrap();
        assert!(config.is_empty());
        super::bind_native_mcp(&mut config,&json!({"mcp_servers":{"lvk":{"command":"/managed/lvk-mcp","disabled_tools":["get_issue"],"tools":{"get_issue":{"approval_mode":"approve"}}},"external":{"command":"other"}}}),&native).unwrap();
        assert!(config.keys().all(|key| key == "mcp_servers.lvk.command"
            || key == "mcp_servers.lvk.env.LVK_MCP_BACKEND_URL"));
    }

    #[test]
    fn workspace_stdio_binding_only_applies_to_existing_lvk_mcp() {
        use super::{HashMap, Value, bind_configured_lvk_mcp};
        let mut config = HashMap::new();
        let effective = serde_json::json!({
            "mcp_servers": {
                "local_lvk": {"command": "/fixture/vibe-kanban-mcp", "env": {"LVK_MCP_TOKEN_FILE": "/explicit"}},
                "other": {"command": "other"},
                "remote": {"url": "https://example.invalid/mcp"}
            }
        });
        bind_configured_lvk_mcp(
            &mut config,
            &effective,
            "http://127.0.0.1:3000",
            "/fixture/token",
        );
        assert_eq!(
            config,
            HashMap::from([(
                "mcp_servers.local_lvk.env.LVK_MCP_BACKEND_URL".into(),
                Value::String("http://127.0.0.1:3000".into())
            )])
        );
    }

    #[test]
    fn openwiki_disable_does_not_create_a_transportless_server() {
        for effective in [serde_json::json!({}), serde_json::json!({"mcp_servers":{}})] {
            let mut config = std::collections::HashMap::from([
                (
                    "mcp_servers.openwiki.enabled".into(),
                    serde_json::json!(false),
                ),
                ("model".into(), serde_json::json!("test-model")),
            ]);
            super::omit_absent_openwiki_disable(&mut config, &effective);
            assert!(!config.contains_key("mcp_servers.openwiki.enabled"));
            assert_eq!(config["model"], "test-model");
        }
    }

    #[test]
    fn openwiki_disable_preserves_inherited_transports_and_maintenance() {
        for server in [
            serde_json::json!({"command":"openwiki","args":["mcp"]}),
            serde_json::json!({"url":"https://example.invalid/mcp"}),
        ] {
            let mut config = std::collections::HashMap::from([(
                "mcp_servers.openwiki.enabled".into(),
                serde_json::json!(false),
            )]);
            let before = config.clone();
            super::omit_absent_openwiki_disable(
                &mut config,
                &serde_json::json!({"mcp_servers":{"openwiki":server}}),
            );
            assert_eq!(config, before);
        }
        let mut maintenance = std::collections::HashMap::from([
            (
                "mcp_servers.openwiki.enabled".into(),
                serde_json::json!(true),
            ),
            (
                "mcp_servers.openwiki.command".into(),
                serde_json::json!("openwiki"),
            ),
        ]);
        let before = maintenance.clone();
        super::omit_absent_openwiki_disable(&mut maintenance, &serde_json::json!({}));
        assert_eq!(maintenance, before);
    }
    #[test]
    fn goal_length_counts_unicode_characters_not_utf8_bytes() {
        assert!(super::validate_goal_objective(&"😀".repeat(4000)).is_ok());
        assert!(
            super::validate_goal_objective(&"あ".repeat(4001))
                .unwrap_err()
                .to_string()
                .contains("4001")
        );
    }
    use std::path::{Path, PathBuf};

    use codex_app_server_protocol::{Model, ModelListResponse, ReasoningEffortOption, UserInput};
    use codex_protocol::openai_models::ReasoningEffort as ProtocolReasoningEffort;
    use serde_json::json;

    use super::{
        AskForApproval, Codex, ReasoningEffort, ReasoningSummary, build_chat_input,
        fallback_models, model_list_response_to_model_infos, resolve_model, resume_params_from,
    };
    use crate::{
        actions::SelectedSkill,
        executors::{BaseCodingAgent, StandardCodingAgentExecutor},
        profile::{ExecutionMode, ExecutorConfig},
    };

    #[test]
    fn skill_discovery_deduplicates_paths_but_preserves_repository_homonyms() {
        let skill = |path: &str| json!({"name":"audit","description":"Scoped audit","path":path,"scope":"repo","enabled":true});
        let a = "/fixture/a/.agents/skills/audit/SKILL.md";
        let b = "/fixture/b/.agents/skills/audit/SKILL.md";
        let response = serde_json::from_value(
            json!({"data":[{"cwd":"/fixture","skills":[skill(a),skill(a),skill(b)],"errors":[]}]}),
        )
        .unwrap();
        let (skills, _) = super::skills_list_response_to_discovery(response);
        assert_eq!(
            skills.iter().map(|s| s.path.as_path()).collect::<Vec<_>>(),
            vec![Path::new(a), Path::new(b)]
        );
    }

    fn test_executor() -> Codex {
        serde_json::from_value(json!({})).expect("empty Codex config should deserialize")
    }

    // These exercise the actual discovery owner/RPC tasks without Codex or a provider.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn discovery_cleanup_normal_timeout_drop_abort() {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        struct FixtureProcess(OwnedFd);
        impl FixtureProcess {
            fn open(pid: u32) -> Self {
                let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
                assert!(fd >= 0);
                Self(unsafe { OwnedFd::from_raw_fd(fd as i32) })
            }
            fn exited(&self) -> bool {
                let mut poll = libc::pollfd {
                    fd: self.0.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                assert!(unsafe { libc::poll(&mut poll, 1, 0) } >= 0);
                poll.revents & libc::POLLIN != 0
            }
        }
        impl Drop for FixtureProcess {
            fn drop(&mut self) {
                // Failure cleanup uses only the fixture's pinned process identity.
                unsafe {
                    libc::syscall(
                        libc::SYS_pidfd_send_signal,
                        self.0.as_raw_fd(),
                        libc::SIGKILL,
                        std::ptr::null::<libc::siginfo_t>(),
                        0,
                    );
                }
            }
        }
        for mode in ["normal", "timeout", "stream-drop", "abort"] {
            let root = tempfile::tempdir().unwrap();
            let record = root.path().join("pids.json");
            let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/codex-process-cleanup/fake_app_server.py");
            let mut agent = test_executor();
            agent.cmd.base_command_override = Some(format!(
                "python3 '{}' '{}' '{}'",
                fixture.display(),
                if mode == "normal" { "normal" } else { "stall" },
                record.display()
            ));
            let cwd = root.path().to_path_buf();
            // Pin fixture identities before allowing successful discovery to clean them.
            let (finish_tx, finish_rx) = tokio::sync::oneshot::channel::<()>();
            let mut call = Box::pin(async move {
                agent
                    .with_discovery_app_server(&cwd, move |_| async move {
                        let _ = finish_rx.await;
                        Ok(())
                    })
                    .await
            });
            let mut unrelated = tokio::process::Command::new("sleep")
                .arg("60")
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            tokio::select! {
                result = &mut call => panic!("discovery returned before fixture ready: {result:?}"),
                result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    while !record.exists() { tokio::time::sleep(std::time::Duration::from_millis(10)).await; }
                }) => result.unwrap(),
            }
            let pids: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
            let wrapper = FixtureProcess::open(pids["wrapper"].as_u64().unwrap() as u32);
            let native = FixtureProcess::open(pids["native"].as_u64().unwrap() as u32);
            match mode {
                "normal" => {
                    finish_tx.send(()).unwrap();
                    call.await.unwrap();
                }
                "timeout" => {
                    assert!(
                        tokio::time::timeout(std::time::Duration::from_millis(20), call)
                            .await
                            .is_err()
                    );
                }
                "stream-drop" => drop(call),
                "abort" => {
                    let task = tokio::spawn(call);
                    task.abort();
                    assert!(task.await.unwrap_err().is_cancelled());
                }
                _ => unreachable!(),
            }
            let settled = tokio::time::timeout(std::time::Duration::from_secs(15), async {
                // Kernel exit alone is not completion: wait for the owner's reap too.
                while !wrapper.exited()
                    || !native.exited()
                    || std::path::Path::new(&format!("/proc/{}", pids["wrapper"].as_u64().unwrap()))
                        .exists()
                {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await;
            let unrelated_alive = unrelated.try_wait().unwrap().is_none();
            unrelated.kill().await.unwrap();
            settled.expect(mode);
            assert!(unrelated_alive, "{mode}");
        }
    }

    fn config_with_reasoning(reasoning_id: &str) -> ExecutorConfig {
        ExecutorConfig {
            executor: BaseCodingAgent::Codex,
            variant: None,
            model_id: None,
            agent_id: None,
            reasoning_id: Some(reasoning_id.to_string()),
            permission_policy: None,
            execution_mode: None,
            goal_token_budget: None,
            goal_max_concurrent_agents: None,
        }
    }

    fn expected_memory_policy_args() -> Vec<String> {
        [
            "app-server",
            "-c",
            "features.memories=false",
            "-c",
            "memories.generate_memories=false",
            "-c",
            "memories.use_memories=false",
        ]
        .into_iter()
        .map(str::to_string)
        .collect()
    }

    #[test]
    fn app_server_uses_the_users_local_codex_command() {
        assert_eq!(Codex::base_command(), Codex::DEFAULT_BASE_COMMAND);
    }

    #[test]
    fn app_server_disables_native_memory_for_discovery_and_runtime() {
        let builder = test_executor()
            .build_command_builder()
            .expect("Codex app-server command should build");

        assert_eq!(builder.params, Some(expected_memory_policy_args()));
    }

    #[test]
    fn additional_params_can_explicitly_override_native_memory_policy() {
        let mut executor = test_executor();
        executor.cmd.additional_params = Some(vec![
            "-c".to_string(),
            "features.memories=true".to_string(),
            "-c".to_string(),
            "memories.generate_memories=true".to_string(),
            "-c".to_string(),
            "memories.use_memories=true".to_string(),
        ]);

        let params = executor
            .build_command_builder()
            .expect("Codex app-server command should build")
            .params
            .expect("Codex app-server command should have parameters");

        let expected_prefix = expected_memory_policy_args();
        assert_eq!(&params[..expected_prefix.len()], expected_prefix.as_slice());
        assert_eq!(
            &params[expected_prefix.len()..],
            [
                "-c",
                "features.memories=true",
                "-c",
                "memories.generate_memories=true",
                "-c",
                "memories.use_memories=true",
            ]
        );
    }

    #[test]
    fn resolve_model_detects_fast_suffix() {
        assert_eq!(resolve_model(Some("gpt-5.5-fast")), (Some("gpt-5.5"), true));
        assert_eq!(resolve_model(Some("gpt-5.4-fast")), (Some("gpt-5.4"), true));
    }

    #[test]
    fn resolve_model_leaves_non_fast_models_unchanged() {
        assert_eq!(resolve_model(Some("gpt-5.5")), (Some("gpt-5.5"), false));
        assert_eq!(
            resolve_model(Some("gpt-5.4-mini")),
            (Some("gpt-5.4-mini"), false)
        );
        assert_eq!(resolve_model(None), (None, false));
    }

    #[test]
    fn apply_overrides_preserves_codex_protocol_reasoning_values() {
        let mut executor = test_executor();
        executor.apply_overrides(&config_with_reasoning("minimal"));

        let overrides = executor
            .build_config_overrides()
            .expect("reasoning override should produce config");
        assert_eq!(
            overrides.get("model_reasoning_effort"),
            Some(&json!("minimal"))
        );
    }

    #[test]
    fn initial_config_reaches_thread_start_parameters() {
        let mut executor = test_executor();
        let mut config = config_with_reasoning("high");
        config.model_id = Some("example-model".into());
        executor.apply_overrides(&config);
        let params = executor.build_thread_start_params(Path::new("/tmp/test-worktree"));
        assert_eq!(params.model.as_deref(), Some("example-model"));
        assert_eq!(
            params
                .config
                .as_ref()
                .and_then(|values| values.get("model_reasoning_effort")),
            Some(&json!("high"))
        );
    }

    #[test]
    fn approval_inheritance_and_explicit_policies_round_trip_without_coercion() {
        use super::V2AskForApproval;
        use crate::model_selector::PermissionPolicy;
        for (approval, policy, expected) in [
            (None, None, None),
            (
                Some(AskForApproval::Never),
                Some(PermissionPolicy::Auto),
                Some(V2AskForApproval::Never),
            ),
            (
                Some(AskForApproval::UnlessTrusted),
                Some(PermissionPolicy::Supervised),
                Some(V2AskForApproval::UnlessTrusted),
            ),
            (
                Some(AskForApproval::OnRequest),
                Some(PermissionPolicy::OnRequest),
                Some(V2AskForApproval::OnRequest),
            ),
        ] {
            for mode in [
                ExecutionMode::Code,
                ExecutionMode::Review,
                ExecutionMode::Plan,
                ExecutionMode::Goal,
            ] {
                for sandbox in [
                    None,
                    Some(super::SandboxMode::Auto),
                    Some(super::SandboxMode::WorkspaceWrite),
                    Some(super::SandboxMode::DangerFullAccess),
                ] {
                    let mut executor = test_executor();
                    executor.ask_for_approval = approval.clone();
                    executor.sandbox = sandbox;
                    assert_eq!(executor.get_preset_options().permission_policy, policy);
                    let mut config = ExecutorConfig::new(BaseCodingAgent::Codex);
                    config.execution_mode = Some(mode);
                    executor.apply_direct_overrides(&config);
                    assert_eq!(executor.get_preset_options().permission_policy, policy);
                    assert_eq!(executor.get_preset_options().execution_mode, Some(mode));
                    let params = executor.build_thread_start_params(Path::new("/workspace"));
                    assert_eq!(params.approval_policy, expected);
                    let resumed = super::resume_params_from("thread-1".into(), params);
                    assert_eq!(resumed.approval_policy, expected);
                }
            }
            if let Some(policy) = policy {
                let mut executor = test_executor();
                executor.ask_for_approval = Some(AskForApproval::OnRequest);
                let mut config = ExecutorConfig::new(BaseCodingAgent::Codex);
                config.permission_policy = Some(policy.clone());
                executor.apply_direct_overrides(&config);
                assert_eq!(
                    executor.get_preset_options().permission_policy,
                    Some(policy)
                );
                assert_eq!(
                    executor
                        .build_thread_start_params(Path::new("/workspace"))
                        .approval_policy,
                    expected
                );
            }
        }
    }

    #[test]
    fn model_change_clears_inherited_reasoning_but_preserves_explicit_effort() {
        let mut executor = test_executor();
        executor.model = Some("original".into());
        executor.model_reasoning_effort = Some("high".parse().unwrap());
        let mut config = ExecutorConfig::new(BaseCodingAgent::Codex);
        config.model_id = Some("original".into());
        executor.apply_direct_overrides(&config);
        assert!(executor.model_reasoning_effort.is_some());
        config.model_id = Some("different".into());
        executor.apply_direct_overrides(&config);
        assert!(executor.model_reasoning_effort.is_none());
        config.model_id = Some("third".into());
        config.reasoning_id = Some("low".into());
        executor.apply_direct_overrides(&config);
        assert_eq!(executor.model_reasoning_effort.unwrap().as_str(), "low");
    }

    #[test]
    fn supervised_waits_but_full_access_auto_keeps_its_permission_contract() {
        let mut executor = test_executor();
        executor.sandbox = Some(super::SandboxMode::DangerFullAccess);
        executor.ask_for_approval = None;
        assert!(!executor.auto_approve_tool_requests());
        let mut config = ExecutorConfig::new(BaseCodingAgent::Codex);
        config.permission_policy = Some(crate::model_selector::PermissionPolicy::Supervised);
        executor.apply_direct_overrides(&config);
        assert!(!executor.auto_approve_tool_requests());
        assert!(matches!(
            executor.ask_for_approval,
            Some(AskForApproval::UnlessTrusted)
        ));
        config.permission_policy = Some(crate::model_selector::PermissionPolicy::Auto);
        executor.apply_direct_overrides(&config);
        assert!(executor.auto_approve_tool_requests());
        executor.sandbox = Some(super::SandboxMode::WorkspaceWrite);
        assert!(!executor.auto_approve_tool_requests());
    }

    #[test]
    fn legacy_plan_preset_survives_independent_permission_overrides() {
        for policy in [
            crate::model_selector::PermissionPolicy::Auto,
            crate::model_selector::PermissionPolicy::Supervised,
        ] {
            let mut executor = test_executor();
            executor.plan = true;
            let mut config = ExecutorConfig::new(BaseCodingAgent::Codex);
            config.permission_policy = Some(policy);
            executor.apply_direct_overrides(&config);
            assert_eq!(executor.effective_execution_mode(), ExecutionMode::Plan);
            // An explicit mode selection still wins over the legacy preset.
            config.execution_mode = Some(ExecutionMode::Code);
            executor.apply_direct_overrides(&config);
            assert_eq!(executor.effective_execution_mode(), ExecutionMode::Code);
        }
    }

    #[test]
    fn review_preserves_code_permissions_and_instructions_on_start_and_resume() {
        for sandbox in [
            super::SandboxMode::WorkspaceWrite,
            super::SandboxMode::DangerFullAccess,
            super::SandboxMode::ReadOnly,
        ] {
            for approval in [
                AskForApproval::OnRequest,
                AskForApproval::UnlessTrusted,
                AskForApproval::Never,
            ] {
                let mut executor = test_executor();
                executor.sandbox = Some(sandbox.clone());
                executor.ask_for_approval = Some(approval.clone());
                executor.developer_instructions = Some("Existing project instructions".into());
                let code = executor.build_thread_start_params(Path::new("/workspace"));
                let auto_approve = executor.auto_approve_tool_requests();
                // Explicit Review overrides a legacy Plan preset without changing permissions.
                executor.plan = true;
                let mut config = ExecutorConfig::new(BaseCodingAgent::Codex);
                config.execution_mode = Some(ExecutionMode::Review);
                executor.apply_direct_overrides(&config);
                assert!(!executor.plan);
                assert_eq!(
                    executor.get_preset_options().execution_mode,
                    Some(ExecutionMode::Review)
                );
                assert_eq!(executor.auto_approve_tool_requests(), auto_approve);
                let review = executor.build_thread_start_params(Path::new("/workspace"));
                assert_eq!(review.sandbox, code.sandbox);
                assert_eq!(review.approval_policy, code.approval_policy);
                assert_eq!(review.config, code.config);
                let instructions = review.developer_instructions.clone().unwrap();
                assert!(instructions.starts_with("Existing project instructions"));
                assert!(instructions.contains(crate::instruction_delivery::REVIEW_INSTRUCTIONS));
                let resumed = super::resume_params_from("thread-1".into(), review);
                assert_eq!(
                    resumed.developer_instructions.as_deref(),
                    Some(instructions.as_str())
                );
                config.execution_mode = Some(ExecutionMode::Code);
                executor.apply_direct_overrides(&config);
                assert_eq!(
                    executor
                        .build_thread_start_params(Path::new("/workspace"))
                        .developer_instructions,
                    code.developer_instructions
                );
            }
        }
    }

    #[test]
    fn code_declares_current_mode_and_expires_prior_mode_instructions() {
        let mut executor = test_executor();
        let path = Path::new("/workspace");
        let env = crate::env::ExecutionEnv::new(crate::env::RepoContext::new(
            path.to_path_buf(),
            Vec::new(),
        ));
        for instructions in [None, Some("Existing project instructions".to_string())] {
            executor.developer_instructions = instructions.clone();
            let params = executor.build_thread_start_params_with_resources(path, &env);
            let resumed = super::resume_params_from("same-thread".into(), params);
            let delivered = resumed.developer_instructions.unwrap();
            if let Some(instructions) = instructions {
                assert!(delivered.starts_with(&instructions));
            }
            assert!(delivered.contains("The effective LVK mode for this Run is CODE."));
            assert!(delivered.contains("instructions for other modes have expired"));
            assert!(!delivered.contains(crate::instruction_delivery::REVIEW_INSTRUCTIONS));
            assert_eq!(resumed.thread_id, "same-thread");
        }
    }

    #[test]
    fn goal_overrides_are_scoped_to_the_app_server_thread() {
        let mut executor = test_executor();
        let mut config = ExecutorConfig::new(BaseCodingAgent::Codex);
        config.execution_mode = Some(ExecutionMode::Goal);
        config.goal_token_budget = Some(50_000);
        executor.apply_direct_overrides(&config);
        let auto_overrides = executor.build_config_overrides().unwrap();
        assert!(!auto_overrides.contains_key("agents.enabled"));
        assert!(!auto_overrides.contains_key("agents.max_concurrent_threads_per_session"));

        config.goal_max_concurrent_agents = Some(4);

        executor.apply_direct_overrides(&config);

        assert_eq!(executor.effective_execution_mode(), ExecutionMode::Goal);
        assert_eq!(executor.goal_token_budget, Some(50_000));
        let overrides = executor.build_config_overrides().unwrap();
        assert_eq!(overrides.get("agents.enabled"), Some(&json!(true)));
        assert_eq!(
            overrides.get("agents.max_concurrent_threads_per_session"),
            Some(&json!(4))
        );
    }

    #[test]
    fn parallel_agents_off_adds_config_and_objective_guardrails() {
        let mut executor = test_executor();
        let mut config = ExecutorConfig::new(BaseCodingAgent::Codex);
        config.execution_mode = Some(ExecutionMode::Goal);
        config.goal_max_concurrent_agents = Some(0);
        executor.apply_direct_overrides(&config);

        assert_eq!(
            executor
                .build_config_overrides()
                .unwrap()
                .get("agents.enabled"),
            Some(&json!(false))
        );
        assert!(
            executor
                .prepare_execution_prompt("Implement it")
                .contains("do not spawn or delegate to subagents")
        );
    }

    #[test]
    fn missing_reasoning_override_enables_safe_automatic_summaries() {
        let executor = test_executor();

        let overrides = executor
            .build_config_overrides()
            .expect("automatic summary should produce a config override");

        assert_eq!(overrides.get("model_reasoning_effort"), None);
        assert_eq!(
            overrides.get("model_reasoning_summary"),
            Some(&json!("auto"))
        );
    }

    #[test]
    fn explicit_none_disables_reasoning_summaries() {
        let mut executor = test_executor();
        executor.model_reasoning_summary = Some(ReasoningSummary::None);

        let overrides = executor
            .build_config_overrides()
            .expect("explicit summary setting should produce a config override");

        assert_eq!(
            overrides.get("model_reasoning_summary"),
            Some(&json!("none"))
        );
    }

    #[test]
    fn apply_overrides_preserves_custom_reasoning_values() {
        let mut executor = test_executor();
        executor.apply_overrides(&config_with_reasoning("max"));

        let overrides = executor
            .build_config_overrides()
            .expect("reasoning override should produce config");
        assert_eq!(overrides.get("model_reasoning_effort"), Some(&json!("max")));
    }

    #[test]
    fn reasoning_effort_maps_to_codex_protocol_values() {
        let xhigh = "xhigh"
            .parse::<ReasoningEffort>()
            .expect("xhigh is a valid reasoning effort");
        assert_eq!(xhigh.to_protocol(), ProtocolReasoningEffort::XHigh);

        let max = "max"
            .parse::<ReasoningEffort>()
            .expect("max is a valid reasoning effort");
        assert_eq!(max.to_protocol(), ProtocolReasoningEffort::Max);

        let ultra = "ultra"
            .parse::<ReasoningEffort>()
            .expect("ultra is a valid reasoning effort");
        assert_eq!(ultra.to_protocol(), ProtocolReasoningEffort::Ultra);

        let custom = "max-plus"
            .parse::<ReasoningEffort>()
            .expect("custom non-empty efforts are valid");
        assert_eq!(
            custom.to_protocol(),
            ProtocolReasoningEffort::Custom("max-plus".to_string())
        );
    }

    #[test]
    fn removed_on_failure_approval_policy_is_rejected() {
        assert!(serde_json::from_str::<AskForApproval>(r#""on-failure""#).is_err());
    }

    #[test]
    fn new_threads_use_supported_default_history_without_model_fallback() {
        let params = test_executor().build_thread_start_params(Path::new("/tmp/test-worktree"));

        assert!(params.history_mode.is_none());
        assert!(!params.allow_provider_model_fallback);
    }

    #[test]
    fn shared_resources_are_thread_scoped_and_preserved_on_resume() {
        use crate::env::{ExecutionEnv, RepoContext};

        let cwd = std::env::current_dir().unwrap();
        let shared = cwd.join("shared-test/persistent");
        let mut env = ExecutionEnv::new(RepoContext::default());
        let mut executor = test_executor();
        assert!(
            executor
                .build_thread_start_params_with_resources(&cwd, &env)
                .runtime_workspace_roots
                .is_none()
        );
        env.insert("LVK_PROJECT_SHARED", "1");
        env.insert(
            "LVK_SHARED_RESOURCE_ROOTS",
            serde_json::to_string(&vec![&shared]).unwrap(),
        );
        executor.sandbox = Some(super::SandboxMode::ReadOnly);
        let params = executor.build_thread_start_params_with_resources(&cwd, &env);
        let json = serde_json::to_value(&params).unwrap();
        assert_eq!(json["runtimeWorkspaceRoots"], json!([cwd, shared]));
        assert_eq!(json["sandbox"], "read-only");
        let instructions = params.developer_instructions.as_deref().unwrap();
        assert!(instructions.contains(crate::env::OPENWIKI_READ_ONLY_GUIDANCE));
        assert!(instructions.contains(".lvk/shared/cache/"));
        assert!(instructions.contains("survives Workspace deletion"));
        assert!(instructions.contains("change/delete shared data being used by other work"));
        assert!(instructions.contains("persistent for user-retained data"));
        let resume =
            serde_json::to_value(resume_params_from("thread-shared".into(), params)).unwrap();
        assert_eq!(
            resume["runtimeWorkspaceRoots"],
            json["runtimeWorkspaceRoots"]
        );
        assert_eq!(resume["sandbox"], "read-only");
        assert_eq!(
            resume["developerInstructions"],
            json["developerInstructions"]
        );
    }

    #[test]
    fn resumed_threads_keep_the_same_id_and_start_overrides() {
        let start = test_executor().build_thread_start_params(Path::new("/tmp/test-worktree"));
        let expected_model = start.model.clone();
        let expected_cwd = start.cwd.clone();
        let expected_service_tier = start.service_tier.clone();

        let resume = resume_params_from("thread-1".to_string(), start);

        assert_eq!(resume.thread_id, "thread-1");
        assert_eq!(resume.model, expected_model);
        assert_eq!(resume.cwd, expected_cwd);
        assert_eq!(resume.service_tier, expected_service_tier);
        assert!(resume.path.is_none());
        assert!(resume.history.is_none());
    }

    #[test]
    fn discovery_defaults_preserve_configured_and_special_values() {
        let (_, absent) = super::run_defaults_from_config(
            serde_json::from_value(json!({})).unwrap(),
            ModelListResponse {
                data: vec![],
                next_cursor: None,
            },
        );
        assert!(absent.model.is_none());
        assert!(absent.reasoning.is_none());
        assert!(absent.model_source.is_none());
        assert!(absent.reasoning_source.is_none());
        let response: ModelListResponse = serde_json::from_value(json!({"data":[{
            "id":"candidate", "model":"candidate", "displayName":"Candidate", "description":"test",
            "hidden":false, "isDefault":true, "supportedReasoningEfforts":[{"reasoningEffort":"high","description":"High"}],
            "defaultReasoningEffort":"high", "inputModalities":[], "supportsPersonality":false,
            "additionalSpeedTiers":[], "serviceTiers":[]
        }], "nextCursor":null})).unwrap();
        let config = serde_json::from_value(json!({})).unwrap();
        let (_, defaults) = super::run_defaults_from_config(config, response.clone());
        assert_eq!(defaults.model.as_deref(), Some("candidate"));
        assert_eq!(defaults.reasoning.as_deref(), Some("high"));
        assert_eq!(defaults.model_source.as_deref(), Some("provider"));
        assert!(defaults.approval.is_none());
        let granular = json!({"granular":{"sandbox_approval":true,"rules":false,"skill_approval":false,"request_permissions":false,"mcp_elicitations":true}});
        let config = serde_json::from_value(json!({"model":"unlisted-model", "model_reasoning_effort":"max-plus", "approval_policy":granular})).unwrap();
        let (_, defaults) = super::run_defaults_from_config(config, response);
        assert_eq!(defaults.model.as_deref(), Some("unlisted-model"));
        assert_eq!(defaults.reasoning.as_deref(), Some("max-plus"));
        assert_eq!(defaults.model_source.as_deref(), Some("configured"));
        assert_eq!(defaults.reasoning_source.as_deref(), Some("configured"));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&defaults.approval.unwrap()).unwrap(),
            granular
        );
    }

    #[test]
    fn model_list_uses_codex_default_reasoning_effort() {
        let response = ModelListResponse {
            data: vec![Model {
                id: "gpt-test".to_string(),
                model: "gpt-test".to_string(),
                upgrade: None,
                upgrade_info: None,
                availability_nux: None,
                display_name: "GPT Test".to_string(),
                description: "test model".to_string(),
                hidden: false,
                supported_reasoning_efforts: vec![
                    ReasoningEffortOption {
                        reasoning_effort: ProtocolReasoningEffort::High,
                        description: "High".to_string(),
                    },
                    ReasoningEffortOption {
                        reasoning_effort: ProtocolReasoningEffort::Minimal,
                        description: "Minimal".to_string(),
                    },
                ],
                default_reasoning_effort: ProtocolReasoningEffort::Minimal,
                input_modalities: vec![],
                supports_personality: false,
                additional_speed_tiers: vec![],
                service_tiers: vec![],
                default_service_tier: None,
                is_default: false,
            }],
            next_cursor: None,
        };

        let models = model_list_response_to_model_infos(response);

        assert_eq!(models.len(), 1);
        let reasoning_options = &models[0].reasoning_options;
        assert_eq!(
            reasoning_options
                .iter()
                .find(|option| option.is_default)
                .map(|option| option.id.as_str()),
            Some("minimal")
        );
    }

    #[test]
    fn model_list_preserves_gpt_5_6_max_and_ultra_reasoning_efforts() {
        let response = ModelListResponse {
            data: vec![Model {
                id: "gpt-5.6-sol".to_string(),
                model: "gpt-5.6-sol".to_string(),
                upgrade: None,
                upgrade_info: None,
                availability_nux: None,
                display_name: "GPT-5.6-Sol".to_string(),
                description: "Latest frontier agentic coding model.".to_string(),
                hidden: false,
                supported_reasoning_efforts: vec![
                    ReasoningEffortOption {
                        reasoning_effort: ProtocolReasoningEffort::Max,
                        description: "Maximum reasoning depth".to_string(),
                    },
                    ReasoningEffortOption {
                        reasoning_effort: ProtocolReasoningEffort::Ultra,
                        description: "Maximum reasoning with delegation".to_string(),
                    },
                ],
                default_reasoning_effort: ProtocolReasoningEffort::Max,
                input_modalities: vec![],
                supports_personality: false,
                additional_speed_tiers: vec![],
                service_tiers: vec![],
                default_service_tier: None,
                is_default: true,
            }],
            next_cursor: None,
        };

        let models = model_list_response_to_model_infos(response);
        let ids = models[0]
            .reasoning_options
            .iter()
            .map(|option| option.id.as_str())
            .collect::<Vec<_>>();

        assert_eq!(ids, vec!["max", "ultra"]);
        assert!(models[0].reasoning_options[0].is_default);
    }

    #[test]
    fn fallback_models_include_gpt_5_6_catalog() {
        let models = fallback_models();

        assert_eq!(
            models
                .iter()
                .take(3)
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            vec!["gpt-5.6-sol", "gpt-5.6-terra", "gpt-5.6-luna"]
        );
        let sol = &models[0];
        assert!(
            sol.reasoning_options
                .iter()
                .any(|option| option.id == "max")
        );
        assert!(
            sol.reasoning_options
                .iter()
                .any(|option| option.id == "ultra")
        );
    }

    #[test]
    fn build_chat_input_places_selected_skills_before_text() {
        let skill_path = PathBuf::from("/tmp/skills/review/SKILL.md");
        let input = build_chat_input(
            "review this change".to_string(),
            vec![SelectedSkill {
                name: "code-review".to_string(),
                path: skill_path.clone(),
            }],
        );

        assert_eq!(input.len(), 2);
        match &input[0] {
            UserInput::Skill { name, path } => {
                assert_eq!(name, "code-review");
                assert_eq!(path, &skill_path);
            }
            other => panic!("expected skill input first, got {other:?}"),
        }
        match &input[1] {
            UserInput::Text {
                text,
                text_elements,
            } => {
                assert_eq!(text, "review this change");
                assert!(text_elements.is_empty());
            }
            other => panic!("expected text input second, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod goal_skill_tests {
    use super::*;

    #[test]
    fn bootstrap_reviewer_preserves_permissions_without_writer_tools_or_history() {
        let codex: Codex = serde_json::from_value(
            serde_json::json!({"sandbox":"danger-full-access", "execution_mode":"goal"}),
        )
        .unwrap();
        assert_eq!(codex.effective_execution_mode(), ExecutionMode::Goal);
        let mut env = ExecutionEnv::new(RepoContext::default());
        env.insert("LVK_OPENWIKI_REVIEWER", "1");
        env.insert("LVK_OPENWIKI_MAINTENANCE", "1");
        let full_role =
            "Trusted independent review instructions: pinned source, incomplete schema. "
                .repeat(100);
        assert!(full_role.chars().count() > 4000);
        env.insert("LVK_REPOSITORY_MEMORY_INSTRUCTIONS", full_role.clone());
        env.insert("LVK_PROJECT_SHARED", "1");
        env.insert("LVK_SHARED_RESOURCE_ROOTS", r#"["/shared/writable"]"#);
        let params = codex.build_thread_start_params_with_resources(Path::new("/workspace"), &env);
        let ordinary = codex.build_thread_start_params(Path::new("/workspace"));
        assert_eq!(params.sandbox, ordinary.sandbox);
        assert_eq!(params.approval_policy, ordinary.approval_policy);
        assert_eq!(params.permissions, ordinary.permissions);
        assert!(params.runtime_workspace_roots.is_none());
        assert!(
            params
                .developer_instructions
                .unwrap_or_default()
                .contains(&full_role)
        );
        let config = params.config.unwrap();
        assert_eq!(config["mcp_servers.openwiki.enabled"], false);
        assert!(!config.contains_key("mcp_servers.openwiki.command"));
        assert_eq!(
            config["skills.config"],
            serde_json::json!([{"name":"openwiki","enabled":false}])
        );
    }

    #[test]
    fn normal_profile_without_lvk_mcp_has_file_guide_on_start_and_resume() {
        let codex: Codex = serde_json::from_value(serde_json::json!({})).unwrap();
        let root = tempfile::tempdir().unwrap();
        let mut env = ExecutionEnv::new(RepoContext::new(root.path().into(), vec![]));
        env.prepare_runtime_guide().unwrap();
        let path = env.get("LVK_EXECUTION_GUIDE").unwrap();
        let params = codex.build_thread_start_params_with_resources(root.path(), &env);
        assert!(
            params
                .developer_instructions
                .as_ref()
                .unwrap()
                .contains(path)
        );
        assert!(
            std::fs::read_to_string(path)
                .unwrap()
                .contains("Draft schema:")
        );
        let resumed = resume_params_from("same-thread".into(), params);
        assert!(resumed.developer_instructions.unwrap().contains(path));
        assert_eq!(resumed.thread_id, "same-thread");
    }

    #[test]
    fn manifest_guidance_is_persistent_for_initial_and_resumed_threads() {
        let codex: Codex = serde_json::from_value(serde_json::json!({})).unwrap();
        let mut env = ExecutionEnv::new(RepoContext::default());
        env.insert("LVK_REPOSITORY_MEMORY_INSTRUCTIONS", "Re-read repository instructions after context compaction. Write the current source Change Manifest draft; canonical openwiki/ is read-only.");
        let params = codex.build_thread_start_params_with_resources(Path::new("/workspace"), &env);
        assert!(
            params
                .developer_instructions
                .as_deref()
                .unwrap()
                .contains("after context compaction")
        );
        assert!(
            params
                .developer_instructions
                .as_deref()
                .unwrap()
                .contains(crate::env::OPENWIKI_READ_ONLY_GUIDANCE)
        );
        assert_eq!(
            params.config.as_ref().unwrap()["mcp_servers.openwiki.enabled"],
            false
        );
        assert_eq!(
            params
                .developer_instructions
                .as_deref()
                .unwrap()
                .matches(crate::env::OPENWIKI_READ_ONLY_GUIDANCE)
                .count(),
            1
        );
        let resumed = resume_params_from("existing".into(), params.clone());
        assert_eq!(
            params.developer_instructions,
            resumed.developer_instructions
        );
        assert!(
            !params
                .config
                .as_ref()
                .is_some_and(|config| config.contains_key("mcp_servers.openwiki.command"))
        );
        env.insert("LVK_OPENWIKI_MAINTENANCE", "1");
        let maintenance =
            codex.build_thread_start_params_with_resources(Path::new("/workspace"), &env);
        assert_eq!(
            maintenance.config.unwrap()["mcp_servers.openwiki.args"],
            serde_json::json!(["mcp", "--host", "codex"])
        );
    }

    #[test]
    fn goal_skills_are_available_before_initial_or_resumed_activation() {
        let mut params = ThreadStartParams {
            developer_instructions: Some("existing rules".into()),
            ..Default::default()
        };
        let selected = vec![SelectedSkill {
            name: "sample-skill".into(),
            path: PathBuf::from("/skills/sample-skill/SKILL.md"),
        }];
        add_goal_skill_context(&mut params, &selected);
        let instructions = params.developer_instructions.as_deref().unwrap();
        assert!(instructions.starts_with("existing rules"));
        assert!(instructions.contains("sample-skill/SKILL.md"));
        assert!(instructions.contains("does not require invoking"));
        let resumed = resume_params_from("existing-thread".into(), params.clone());
        assert_eq!(
            params.developer_instructions,
            resumed.developer_instructions
        );
        let mut none = ThreadStartParams::default();
        add_goal_skill_context(&mut none, &[]);
        assert!(none.developer_instructions.is_none());
    }
}

#[cfg(test)]
mod integration_worker_tests {
    use super::*;
    #[test]
    fn approval_overrides_match_for_fresh_normal_and_integration_threads() {
        for (profile, expected) in [
            (serde_json::json!({}), None),
            (
                serde_json::json!({"ask_for_approval":"never"}),
                Some(V2AskForApproval::Never),
            ),
            (
                serde_json::json!({"ask_for_approval":"on-request"}),
                Some(V2AskForApproval::OnRequest),
            ),
            (serde_json::json!({"sandbox":"workspace-write"}), None),
            (serde_json::json!({"sandbox":"danger-full-access"}), None),
            (serde_json::json!({"profile":"native-profile"}), None),
        ] {
            let codex: Codex = serde_json::from_value(profile).unwrap();
            let mut env = ExecutionEnv::new(RepoContext::default());
            env.insert("VK_AGENT_RUN_ID", "fixture");
            let normal =
                codex.build_thread_start_params_with_resources(Path::new("/fixture"), &env);
            env.insert("LVK_INTEGRATION_WORKER", "1");
            let worker =
                codex.build_thread_start_params_with_resources(Path::new("/fixture"), &env);
            assert_eq!(normal.approval_policy, expected);
            assert_eq!(worker.approval_policy, expected);
            let config = worker.config.unwrap();
            assert!(
                !config.contains_key("mcp_servers.vibe_kanban.tools.get_context.approval_mode")
            );
            assert!(
                !config
                    .contains_key("mcp_servers.vibe_kanban.tools.delete_workspace.approval_mode")
            );
        }
    }

    #[test]
    fn worker_stdio_binding_is_thread_scoped_and_retained_on_resume() {
        let codex: Codex = serde_json::from_value(serde_json::json!({
            "profile": "worker-profile"
        }))
        .unwrap();
        let mut env = ExecutionEnv::new(RepoContext::default());
        env.insert("VK_AGENT_RUN_ID", "worker");
        let normal = codex.build_thread_start_params_with_resources(Path::new("/workspace"), &env);
        assert!(
            normal
                .config
                .as_ref()
                .is_none_or(|c| !c.contains_key("mcp_servers.vibe_kanban.required"))
        );
        env.insert(
            "LVK_INTEGRATION_MCP_COMMAND",
            "/runtime release/vibe-kanban-mcp",
        );
        env.insert("LVK_MCP_BACKEND_URL", "http://127.0.0.1:4020");
        env.insert("LVK_MCP_TOKEN_FILE", "/instance/data/access-internal.token");
        let still_normal =
            codex.build_thread_start_params_with_resources(Path::new("/workspace"), &env);
        assert_eq!(normal.config, still_normal.config);
        env.insert("LVK_INTEGRATION_WORKER", "1");
        let worker = codex.build_thread_start_params_with_resources(Path::new("/workspace"), &env);
        assert_eq!(
            worker.config.as_ref().unwrap()["mcp_servers.vibe_kanban.env.VK_AGENT_RUN_ID"],
            "worker"
        );
        assert_eq!(
            worker.config.as_ref().unwrap()["mcp_servers.vibe_kanban.required"],
            true
        );
        let config = worker.config.as_ref().unwrap();
        assert_eq!(
            config["mcp_servers.vibe_kanban.command"],
            "/runtime release/vibe-kanban-mcp"
        );
        assert_eq!(
            config["mcp_servers.vibe_kanban.env.LVK_MCP_TOKEN_FILE"],
            "/instance/data/access-internal.token"
        );
        assert_eq!(
            config["mcp_servers.vibe_kanban.env.LVK_MCP_BACKEND_URL"],
            "http://127.0.0.1:4020"
        );
        assert_eq!(
            config["mcp_servers.vibe_kanban.env.VIBE_BACKEND_URL"],
            "http://127.0.0.1:4020"
        );
        assert!(!config.contains_key("mcp_servers.vibe_kanban.env.LVK_INSTANCE_DIR"));
        assert!(!config.contains_key("mcp_servers.vibe_kanban.env_vars"));
        assert!(!config.contains_key("mcp_servers.other.command"));
        assert_eq!(config["profile"], "worker-profile");
        let mut approval_keys: Vec<_> = config
            .keys()
            .filter(|key| key.ends_with("approval_mode"))
            .map(String::as_str)
            .collect();
        approval_keys.sort_unstable();
        assert_eq!(
            approval_keys,
            ["mcp_servers.vibe_kanban.tools.integration_action.approval_mode",]
        );
        for key in &approval_keys {
            assert_eq!(config[*key], "approve");
            assert!(!normal.config.as_ref().unwrap().contains_key(*key));
        }
        assert_eq!(worker.approval_policy, normal.approval_policy);
        assert_eq!(worker.sandbox, normal.sandbox);

        assert_eq!(
            resume_params_from("same-native-session".into(), worker.clone()).config,
            worker.config
        );
    }
}

#[cfg(test)]
mod next_run_reasoning_tests {
    use super::*;

    #[test]
    fn unspecified_native_model_uses_common_efforts_without_changing_model() {
        let models = vec![
            ModelInfo {
                id: "first".into(),
                name: "First".into(),
                provider_id: None,
                reasoning_options: ReasoningOption::from_names_with_default(
                    ["high", "max"],
                    Some("max"),
                ),
            },
            ModelInfo {
                id: "second".into(),
                name: "Second".into(),
                provider_id: None,
                reasoning_options: ReasoningOption::from_names_with_default(
                    ["low", "high"],
                    Some("high"),
                ),
            },
        ];
        let (model, options) = next_run_reasoning_options(None, &models);
        assert_eq!(model, None);
        assert_eq!(
            options
                .iter()
                .map(|option| option.id.as_str())
                .collect::<Vec<_>>(),
            vec!["high"]
        );
        assert!(!options[0].is_default);
        let (model, options) = next_run_reasoning_options(Some("first-fast"), &models);
        assert_eq!(model.as_deref(), Some("first"));
        assert!(options.iter().any(|option| option.id == "max"));
        assert!(
            next_run_reasoning_options(Some("missing"), &models)
                .1
                .is_empty()
        );
        assert!(next_run_reasoning_options(None, &[]).1.is_empty());
    }
}

#[cfg(test)]
mod next_run_defaults_tests {
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn next_run_partial_reads_and_resume_wire_match_display_without_saved_overrides() {
        for case in ["empty", "models-fail", "config-fail", "models-timeout"] {
            let root = tempfile::tempdir().unwrap();
            let record = root.path().join("wire.jsonl");
            let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/run-selection/fake-codex.py");
            let agent: Codex = serde_json::from_value(json!({
                "base_command_override":format!("python3 '{}'",fixture.display()),
                "env":{"LVK480_RECORD":record,"LVK480_CASE":case}
            }))
            .unwrap();
            let saved = serde_json::to_value(&agent).unwrap();
            let cwd = root.path().to_path_buf();
            let native_cwd = cwd.clone();
            agent
                .with_discovery_app_server(&cwd, move |client| async move {
                    let (models, defaults) =
                        read_run_defaults(&client, Some(native_cwd.to_string_lossy().into_owned()))
                            .await;
                    if case == "config-fail" {
                        assert!(defaults.model.is_none() && defaults.reasoning.is_none());
                        assert!(
                            models
                                .iter()
                                .all(|m| m.reasoning_options.iter().all(|r| !r.is_default))
                        );
                        return Ok(());
                    }
                    assert_eq!(defaults.model.as_deref(), Some("astra"));
                    assert_eq!(defaults.reasoning.as_deref(), Some("medium"));
                    let mut params = ThreadStartParams::default();
                    apply_next_run_defaults(&mut params, &models, &defaults);
                    assert!(params.approval_policy.is_none());
                    let result = client
                        .thread_resume(resume_params_from("same-conversation".into(), params))
                        .await?;
                    assert_eq!(result.model, "astra");
                    assert_eq!(result.reasoning_effort.unwrap().to_string(), "medium");
                    Ok(())
                })
                .await
                .unwrap();
            assert_eq!(serde_json::to_value(&agent).unwrap(), saved);
            let wire = std::fs::read_to_string(record).unwrap();
            if case == "config-fail" {
                assert!(!wire.contains("thread/resume"));
                continue;
            }
            let resume: Value = wire
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .find(|r| r["method"] == "thread/resume")
                .unwrap();
            assert_eq!(resume["params"]["model"], "astra");
            assert_eq!(
                resume["params"]["config"]["model_reasoning_effort"],
                "medium"
            );
            assert!(resume["params"]["approvalPolicy"].is_null());
        }
    }

    #[test]
    fn next_run_model_change_uses_matching_default_and_explicit_fields_win() {
        let models = vec![ModelInfo {
            id: "new".into(),
            name: "New".into(),
            provider_id: None,
            reasoning_options: ReasoningOption::from_names_with_default(
                ["low", "high"],
                Some("low"),
            ),
        }];
        let defaults = crate::model_selector::RunDefaults {
            model: Some("old".into()),
            reasoning: Some("high".into()),
            reasoning_source: Some("provider".into()),
            ..Default::default()
        };
        for explicit in [false, true] {
            let mut params = ThreadStartParams {
                model: Some("new".into()),
                approval_policy: Some(V2AskForApproval::Never),
                ..Default::default()
            };
            if explicit {
                params.config = Some(HashMap::from([(
                    "model_reasoning_effort".into(),
                    json!("high"),
                )]));
            }
            apply_next_run_defaults(&mut params, &models, &defaults);
            assert_eq!(
                params.config.as_ref().unwrap()["model_reasoning_effort"],
                if explicit { "high" } else { "low" }
            );
            let resumed = resume_params_from("same".into(), params);
            assert_eq!(resumed.model.as_deref(), Some("new"));
            assert_eq!(resumed.approval_policy, Some(V2AskForApproval::Never));
        }
    }
}
