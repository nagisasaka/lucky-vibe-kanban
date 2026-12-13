// Official CLI protocol submodules
mod auth;
pub mod client;
pub mod command_adapter;
mod instructions;
pub mod protocol;
mod run_defaults;
pub use run_defaults::Selection;
pub mod slash_commands;
pub mod types;
pub mod usage;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use futures::StreamExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use ts_rs::TS;
use workspace_utils::{
    approvals::{ApprovalStatus, QuestionStatus},
    command_ext::GroupSpawnNoWindowExt,
};

use self::{
    client::{AUTO_APPROVE_CALLBACK_ID, ClaudeAgentClient},
    protocol::ProtocolPeer,
    types::{ControlRequestType, ControlResponseType, PermissionMode},
};
use crate::{
    approvals::ExecutorApprovalService,
    command::{CmdOverrides, CommandBuildError, CommandBuilder, CommandParts},
    env::ExecutionEnv,
    executors::{
        AppendPrompt, AvailabilityInfo, BaseCodingAgent, ExecutorError, SpawnedChild,
        StandardCodingAgentExecutor, codex::client::LogWriter, utils::reorder_slash_commands,
    },
    logs::utils::patch,
    model_selector::PermissionPolicy,
    profile::ExecutorConfig,
    stdout_dup::create_stdout_pipe_writer,
};

fn base_command(claude_code_router: bool) -> String {
    if claude_code_router {
        "ccr code".to_string()
    } else {
        "claude".to_string()
    }
}

use derivative::Derivative;
use strum_macros::{AsRefStr, EnumString};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, JsonSchema, AsRefStr, EnumString)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum ClaudeEffort {
    Low,
    Medium,
    High,
    XHigh,
    Max,
}

#[derive(Derivative, Clone, Serialize, Deserialize, TS, JsonSchema)]
#[derivative(Debug, PartialEq)]
pub struct ClaudeCode {
    #[serde(default)]
    pub append_prompt: AppendPrompt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_code_router: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approvals: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ClaudeEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dangerously_skip_permissions: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_api_key: Option<bool>,
    /// Require the official CLI to report a first-party Claude subscription login.
    #[schemars(
        title = "Require Subscription Login",
        description = "Verify the official Claude CLI login before each run. Reject API/provider credentials and custom command overrides instead of using another billing method."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_subscription_login: Option<bool>,
    #[serde(flatten)]
    pub cmd: CmdOverrides,

    #[serde(skip)]
    #[ts(skip)]
    #[derivative(Debug = "ignore", PartialEq = "ignore")]
    approvals_service: Option<Arc<dyn ExecutorApprovalService>>,
    #[serde(skip)]
    #[ts(skip)]
    unsupported_permission_policy: bool,
    #[serde(skip)]
    #[ts(skip)]
    review_mode: bool,
}

impl ClaudeCode {
    /// V1 direct-runtime metadata and decoder entry point.
    pub const DIRECT_PROVIDER: super::provider_adapter::DirectProvider =
        super::provider_adapter::DirectProvider::ClaudeCode;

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

    pub(crate) fn apply_direct_overrides(&mut self, executor_config: &ExecutorConfig) {
        self.review_mode =
            executor_config.execution_mode == Some(crate::profile::ExecutionMode::Review);
        if let Some(model_id) = &executor_config.model_id {
            if self.model.as_ref() != Some(model_id) && executor_config.reasoning_id.is_none() {
                self.effort = None;
            }
            self.model = Some(model_id.clone());
        }
        if let Some(agent) = &executor_config.agent_id {
            self.agent = Some(agent.clone());
        }
        if let Some(reasoning_id) = &executor_config.reasoning_id {
            self.effort = reasoning_id.parse().ok();
        }
        if let Some(permission_policy) = executor_config.permission_policy.clone() {
            self.unsupported_permission_policy = permission_policy == PermissionPolicy::OnRequest;
            match permission_policy {
                PermissionPolicy::Plan => {
                    self.plan = Some(true);
                    self.approvals = Some(false);
                }
                PermissionPolicy::OnRequest => {}
                PermissionPolicy::Supervised => {
                    self.plan = Some(false);
                    self.approvals = Some(true);
                    // An explicit policy narrows this runtime copy, including
                    // DEFAULT's saved AUTO flag. Never rewrite the profile.
                    self.dangerously_skip_permissions = Some(false);
                }
                PermissionPolicy::Auto => {
                    self.plan = Some(false);
                    self.approvals = Some(false);
                }
            }
        }
    }

    pub(crate) fn use_direct_approvals(&mut self, approvals: Arc<dyn ExecutorApprovalService>) {
        self.approvals_service = Some(approvals);
    }

    fn validate_permission_support(&self) -> Result<(), ExecutorError> {
        if self.unsupported_permission_policy {
            return Err(ExecutorError::Io(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "On-request approval is available only for Codex",
            )));
        }
        if self.plan.unwrap_or(false) {
            return Err(ExecutorError::Io(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "Claude Plan is unavailable: plan transition/question UI is not connected",
            )));
        }
        if self.approvals.unwrap_or(false)
            && (self.dangerously_skip_permissions.unwrap_or(false)
                || self.claude_code_router.unwrap_or(false)
                || !crate::command::supports_passive_launcher(&self.cmd))
        {
            return Err(ExecutorError::Io(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "Claude Supervised requires the direct CLI without permission overrides or additional arguments",
            )));
        }
        if self.approvals.unwrap_or(false)
            && !self
                .approvals_service
                .as_ref()
                .is_some_and(|service| service.supports_interactive_tools())
        {
            return Err(ExecutorError::Io(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "Claude interactive approval UI is not connected",
            )));
        }
        Ok(())
    }

    pub(crate) async fn launch_direct(
        &self,
        intent: super::provider_adapter::DirectIntent,
        current_dir: &Path,
        prompt: &str,
        session_id: Option<&str>,
        reset_to_message_id: Option<&str>,
        env: &ExecutionEnv,
    ) -> Result<SpawnedChild, ExecutorError> {
        self.validate_permission_support()?;
        let supports_effort = if self.effort.is_some() {
            self.supports_effort_flag_or_false().await
        } else {
            false
        };
        let command_parts = command_adapter::ClaudeCodeCommandAdapter::new(self).build_for_intent(
            supports_effort,
            intent,
            session_id,
            reset_to_message_id,
        )?;
        self.spawn_internal(current_dir, prompt, command_parts, env)
            .await
    }

    fn build_command_builder_with_effort_support(
        &self,
        supports_effort: bool,
    ) -> Result<CommandBuilder, CommandBuildError> {
        command_adapter::ClaudeCodeCommandAdapter::new(self).build_runtime(supports_effort)
    }

    async fn build_command_builder(&self) -> Result<CommandBuilder, ExecutorError> {
        let supports_effort = if self.effort.is_some() {
            self.supports_effort_flag_or_false().await
        } else {
            false
        };

        Ok(self.build_command_builder_with_effort_support(supports_effort)?)
    }

    pub async fn supports_effort_flag(&self) -> Result<bool, ExecutorError> {
        self.validate_subscription_profile()?;
        use crate::{
            executor_discovery::ExecutorConfigCacheKey, executors::utils::executor_options_cache,
        };
        // Reuse the options cache and its five-minute lifetime, in a separate
        // key namespace so capability-only entries never replace discovery.
        // Profile/PATH changes invalidate immediately; replacing the binary at
        // the same path is observed on expiry, without another --version probe.
        let cache = executor_options_cache();
        let cache_key = ExecutorConfigCacheKey::new(
            None,
            format!("claude-effort:{}", self.compute_cmd_key()),
            BaseCodingAgent::ClaudeCode,
        );
        if let Some(options) = cache.get(&cache_key) {
            return Ok(options
                .model_selector
                .models
                .iter()
                .any(|model| !model.reasoning_options.is_empty()));
        }
        let builder = command_adapter::ClaudeCodeCommandAdapter::new(self).build_effort_probe()?;

        let command_parts = builder.build_initial()?;
        let (program_path, args) = command_parts.into_resolved().await?;

        let mut command = Command::new(program_path);
        command
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("NPM_CONFIG_LOGLEVEL", "error")
            .args(&args);

        ExecutionEnv::new(crate::env::RepoContext::default())
            .with_profile(&self.cmd)
            .apply_to_command(&mut command);

        if self.disable_api_key.unwrap_or(false)
            && !self.require_subscription_login.unwrap_or(false)
        {
            command.env_remove("ANTHROPIC_API_KEY");
        }

        let output = tokio::time::timeout(Duration::from_secs(5), command.output())
            .await
            .map_err(|_| {
                ExecutorError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "Timed out checking Claude Code --effort support",
                ))
            })?
            .map_err(ExecutorError::Io)?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        let supports_effort = stdout.contains("--effort") || stderr.contains("--effort");
        cache.put(cache_key, default_discovered_options(supports_effort));
        Ok(supports_effort)
    }

    async fn supports_effort_flag_or_false(&self) -> bool {
        match self.supports_effort_flag().await {
            Ok(supports_effort) => supports_effort,
            Err(error) => {
                tracing::warn!("Failed to detect Claude Code --effort support: {}", error);
                false
            }
        }
    }

    pub fn permission_mode(&self) -> PermissionMode {
        if self.plan.unwrap_or(false) {
            PermissionMode::Plan
        } else if self.approvals.unwrap_or(false) {
            PermissionMode::Default
        } else {
            PermissionMode::BypassPermissions
        }
    }

    pub fn get_hooks(&self) -> Option<serde_json::Value> {
        let mut hooks = serde_json::Map::new();

        // Add PreToolUse hooks based on plan/approvals settings
        if self.plan.unwrap_or(false) {
            hooks.insert(
                "PreToolUse".to_string(),
                serde_json::json!([
                    {
                        "matcher": "^(ExitPlanMode|AskUserQuestion)$",
                        "hookCallbackIds": ["tool_approval"],
                    },
                    {
                        "matcher": "^(?!(ExitPlanMode|AskUserQuestion)$).*",
                        "hookCallbackIds": [AUTO_APPROVE_CALLBACK_ID],
                    }
                ]),
            );
        } else if self.approvals.unwrap_or(false) {
            hooks.insert(
                "PreToolUse".to_string(),
                serde_json::json!([
                    {
                        "matcher": "^(?!(Glob|Grep|NotebookRead|Read|Task|TodoWrite)$).*",
                        "hookCallbackIds": ["tool_approval"],
                    }
                ]),
            );
        } else {
            hooks.insert(
                "PreToolUse".to_string(),
                serde_json::json!([
                    {
                        "matcher": "^AskUserQuestion$",
                        "hookCallbackIds": ["tool_approval"],
                    }
                ]),
            );
        }

        Some(serde_json::Value::Object(hooks))
    }

    fn compute_cmd_key(&self) -> String {
        serde_json::to_string(&(
            &self.cmd,
            self.require_subscription_login,
            self.disable_api_key,
            std::env::var_os("PATH").map(|path| path.to_string_lossy().into_owned()),
        ))
        .unwrap_or_default()
    }
}

pub fn claude_model_options(supports_effort: bool) -> Vec<crate::model_selector::ModelInfo> {
    use crate::model_selector::{ModelInfo, ReasoningOption};

    let effort_options =
        ReasoningOption::from_names(["low", "medium", "high", "xhigh", "max"].map(String::from));

    let model_supports_effort = |id: &str| -> bool { id.contains("opus") || id.contains("sonnet") };

    [
        ("opus", "Opus"),
        ("opus[1m]", "Opus (1M context)"),
        ("sonnet", "Sonnet"),
        ("haiku", "Haiku"),
    ]
    .into_iter()
    .map(|(id, name)| ModelInfo {
        id: id.to_string(),
        name: name.to_string(),
        provider_id: None,
        reasoning_options: if supports_effort && model_supports_effort(id) {
            effort_options.clone()
        } else {
            vec![]
        },
    })
    .collect()
}

fn apply_run_selection(
    options: &mut crate::executor_discovery::ExecutorDiscoveredOptions,
    selection: Option<&run_defaults::Selection>,
) {
    // Cached candidate data cannot preserve stale defaults after a failed read.
    options.model_selector.run_defaults = selection.map(|s| s.defaults.clone()).unwrap_or_default();
    options.model_selector.unsupported_reasoning_models = selection.map(|s| s.unsupported.clone());
    if let Some(selection) = selection
        && !selection.models.is_empty()
    {
        options.model_selector.models = selection.models.clone();
    }
}

fn apply_claude_effort_support(
    options: &mut crate::executor_discovery::ExecutorDiscoveredOptions,
    supports_effort: bool,
) {
    options.model_selector.models = claude_model_options(supports_effort);
}

fn default_discovered_options(
    supports_effort: bool,
) -> crate::executor_discovery::ExecutorDiscoveredOptions {
    use crate::{
        executor_discovery::ExecutorDiscoveredOptions, model_selector::ModelSelectorConfig,
    };

    ExecutorDiscoveredOptions {
        model_selector: ModelSelectorConfig {
            providers: vec![],
            models: claude_model_options(supports_effort),
            default_model: None,
            run_defaults: Default::default(),
            unsupported_reasoning_models: None,
            agents: vec![],
            permissions: vec![PermissionPolicy::Auto, PermissionPolicy::Supervised],
        },
        slash_commands: ClaudeCode::hardcoded_slash_commands(),
        skills: vec![],
        skill_errors: vec![],
        loading_models: false,
        loading_agents: false,
        loading_slash_commands: false,
        loading_skills: false,
        error: None,
    }
}

#[async_trait]
impl StandardCodingAgentExecutor for ClaudeCode {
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
        let command_builder = self.build_command_builder().await?;
        let command_parts = command_builder.build_initial()?;
        self.spawn_internal(current_dir, prompt, command_parts, env)
            .await
    }

    async fn spawn_follow_up(
        &self,
        current_dir: &Path,
        prompt: &str,
        session_id: &str,
        reset_to_message_id: Option<&str>,
        env: &ExecutionEnv,
    ) -> Result<SpawnedChild, ExecutorError> {
        let command_builder = self.build_command_builder().await?;

        let mut args = vec!["--resume".to_string(), session_id.to_string()];

        // --resume-session-at truncates Claude's conversation history to the specified
        // message and continues from there.
        if let Some(uuid) = reset_to_message_id {
            args.push("--resume-session-at".to_string());
            args.push(uuid.to_string());
        }

        let command_parts = command_builder.build_follow_up(&args)?;
        self.spawn_internal(current_dir, prompt, command_parts, env)
            .await
    }

    async fn discover_options(
        &self,
        workdir: Option<&Path>,
        repo_path: Option<&Path>,
        repository_roots: &[PathBuf],
    ) -> Result<futures::stream::BoxStream<'static, json_patch::Patch>, ExecutorError> {
        let repository_roots = repository_roots.to_vec();
        use crate::{
            executor_discovery::ExecutorConfigCacheKey, executors::utils::executor_options_cache,
        };

        let selection = if let Some(cwd) = workdir.or(repo_path) {
            self.read_run_selection(cwd).await.ok()
        } else {
            None
        };
        let cache = executor_options_cache();
        let cmd_key =
            crate::repo_skills::discovery_cache_key(self.compute_cmd_key(), &repository_roots);
        let base_executor = BaseCodingAgent::ClaudeCode;
        let supports_effort = if let Some(selection) = &selection {
            selection
                .models
                .iter()
                .any(|m| !m.reasoning_options.is_empty())
        } else {
            self.supports_effort_flag_or_false().await
        };

        let (target_path, mut initial_options) = if let Some(wd) = workdir {
            let wd_buf = wd.to_path_buf();
            let target_key =
                ExecutorConfigCacheKey::new(Some(&wd_buf), cmd_key.clone(), base_executor);
            if let Some(cached) = cache.get(&target_key) {
                let mut options = cached.as_ref().clone().with_loading(false);
                apply_claude_effort_support(&mut options, supports_effort);
                apply_run_selection(&mut options, selection.as_ref());
                return Ok(Box::pin(futures::stream::once(async move {
                    patch::executor_discovered_options(options)
                })));
            }
            let provisional = repo_path
                .and_then(|rp| {
                    let rp_buf = rp.to_path_buf();
                    let repo_key =
                        ExecutorConfigCacheKey::new(Some(&rp_buf), cmd_key.clone(), base_executor);
                    cache.get(&repo_key)
                })
                .or_else(|| {
                    let global_key =
                        ExecutorConfigCacheKey::new(None, cmd_key.clone(), base_executor);
                    cache.get(&global_key)
                });
            (
                Some(wd.to_path_buf()),
                provisional
                    .map(|p| {
                        let mut opts = p.as_ref().clone();
                        apply_claude_effort_support(&mut opts, supports_effort);
                        opts.loading_models = false;
                        opts.loading_agents = true;
                        opts.loading_slash_commands = true;
                        opts.loading_skills = true;
                        opts
                    })
                    .unwrap_or_else(|| {
                        let mut opts = default_discovered_options(supports_effort);
                        opts.loading_models = false;
                        opts.loading_agents = true;
                        opts.loading_slash_commands = true;
                        opts.loading_skills = true;
                        opts
                    }),
            )
        } else if let Some(rp) = repo_path {
            let rp_buf = rp.to_path_buf();
            let target_key =
                ExecutorConfigCacheKey::new(Some(&rp_buf), cmd_key.clone(), base_executor);
            if let Some(cached) = cache.get(&target_key) {
                let mut options = cached.as_ref().clone().with_loading(false);
                apply_claude_effort_support(&mut options, supports_effort);
                apply_run_selection(&mut options, selection.as_ref());
                return Ok(Box::pin(futures::stream::once(async move {
                    patch::executor_discovered_options(options)
                })));
            }
            let global_key = ExecutorConfigCacheKey::new(None, cmd_key.clone(), base_executor);
            let provisional = cache.get(&global_key);
            (
                Some(rp.to_path_buf()),
                provisional
                    .map(|p| {
                        let mut opts = p.as_ref().clone();
                        apply_claude_effort_support(&mut opts, supports_effort);
                        opts.loading_models = false;
                        opts.loading_agents = true;
                        opts.loading_slash_commands = true;
                        opts.loading_skills = true;
                        opts
                    })
                    .unwrap_or_else(|| {
                        let mut opts = default_discovered_options(supports_effort);
                        opts.loading_models = false;
                        opts.loading_agents = true;
                        opts.loading_slash_commands = true;
                        opts.loading_skills = true;
                        opts
                    }),
            )
        } else {
            let global_key = ExecutorConfigCacheKey::new(None, cmd_key.clone(), base_executor);
            if let Some(cached) = cache.get(&global_key) {
                let mut options = cached.as_ref().clone().with_loading(false);
                apply_claude_effort_support(&mut options, supports_effort);
                apply_run_selection(&mut options, selection.as_ref());
                return Ok(Box::pin(futures::stream::once(async move {
                    patch::executor_discovered_options(options)
                })));
            }
            let mut opts = default_discovered_options(supports_effort);
            opts.loading_models = false;
            opts.loading_agents = true;
            opts.loading_slash_commands = true;
            opts.loading_skills = true;
            (None, opts)
        };

        apply_run_selection(&mut initial_options, selection.as_ref());
        let initial_patch = patch::executor_discovered_options(initial_options);

        let this = self.clone();
        let cmd_key_for_discovery = cmd_key.clone();

        let discovery_stream = async_stream::stream! {
            let discovery_path = target_path.clone().or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from("."));
            let mut final_options = default_discovered_options(supports_effort);
            apply_run_selection(&mut final_options, selection.as_ref());

            match this.discover_agents_and_slash_commands_initial(&discovery_path, &repository_roots).await {
                Ok((mut agent_options, slash_commands_initial, plugins, skills)) => {
                    let conflicts = crate::repo_skills::ambiguous_claude_names(&repository_roots);
                    if !conflicts.is_empty() { yield patch::discovery_error(format!("Repository skills/commands have conflicting names and are disabled: {}", conflicts.join(", "))); }
                    let default_agents = [
                        "Bash",
                        "general-purpose",
                        "statusline-setup",
                        "Explore",
                        "Plan",
                    ];
                    agent_options.retain(|a| !default_agents.contains(&a.id.as_str()));
                    final_options.model_selector.agents = agent_options.clone();
                    yield patch::update_agents(agent_options);
                    yield patch::agents_loaded();

                    // The discovered list already contains builtin + custom
                    // commands reported by the actual binary. Fall back to the
                    // hardcoded list only when discovery yields nothing (e.g. an
                    // unexpected or very old binary).
                    let slash_commands = if slash_commands_initial.is_empty() {
                        Self::hardcoded_slash_commands()
                    } else {
                        slash_commands_initial
                    };
                    let slash_commands = reorder_slash_commands(slash_commands);
                    final_options.slash_commands = slash_commands.clone();
                    yield patch::update_slash_commands(slash_commands);

                    let slash_commands_with_descriptions = Self::fill_slash_command_descriptions(
                        &discovery_path,
                        &plugins,
                        &final_options.slash_commands,
                        &repository_roots,
                    ).await;
                    final_options.slash_commands = slash_commands_with_descriptions;
                    yield patch::update_slash_commands(final_options.slash_commands.clone());
                    yield patch::slash_commands_loaded();

                    final_options.skills = skills.clone();
                    yield patch::update_skills(skills);
                    yield patch::skills_loaded();

                    let cache = executor_options_cache();
                    if let Some(path) = &target_path {
                        let target_cache_key = ExecutorConfigCacheKey::new(
                            Some(path),
                            cmd_key_for_discovery.clone(),
                            BaseCodingAgent::ClaudeCode,
                        );
                        cache.put(target_cache_key, final_options.clone());
                    }
                    // Never advertise a Workspace's local skills as global options.
                    if target_path.is_none() {
                        let global_cache_key = ExecutorConfigCacheKey::new(None, cmd_key_for_discovery, BaseCodingAgent::ClaudeCode);
                        cache.put(global_cache_key, final_options);
                    }
                }
                Err(e) => {
                    tracing::warn!("Failed to discover Claude Code options: {}", e);
                    yield patch::discovery_error(e.to_string());
                }
            }
        };

        Ok(Box::pin(
            futures::stream::once(async move { initial_patch }).chain(discovery_stream),
        ))
    }

    fn get_preset_options(&self) -> ExecutorConfig {
        use crate::model_selector::*;

        let permission_policy = if self.plan.unwrap_or(false) {
            PermissionPolicy::Plan
        } else if self.dangerously_skip_permissions.unwrap_or(false) {
            PermissionPolicy::Auto
        } else if self.approvals.unwrap_or(false) {
            PermissionPolicy::Supervised
        } else {
            PermissionPolicy::Auto
        };

        ExecutorConfig {
            executor: BaseCodingAgent::ClaudeCode,
            variant: None,
            model_id: self.model.clone(),
            agent_id: None,
            reasoning_id: self.effort.as_ref().map(|e| e.as_ref().to_owned()),
            permission_policy: Some(permission_policy),
            execution_mode: None,
            goal_token_budget: None,
            goal_max_concurrent_agents: None,
        }
    }

    // MCP configuration methods

    fn default_mcp_config_path(&self) -> Option<std::path::PathBuf> {
        dirs::home_dir().map(|home| home.join(".claude.json"))
    }

    fn get_availability_info(&self) -> AvailabilityInfo {
        if !crate::command::is_command_installed(
            &base_command(self.claude_code_router.unwrap_or(false)),
            &self.cmd,
        ) {
            return AvailabilityInfo::NotFound;
        }
        // A config file timestamp is not evidence of an authenticated CLI.
        AvailabilityInfo::InstallationFound
    }
}

impl ClaudeCode {
    fn run_mode(&self) -> crate::profile::ExecutionMode {
        use crate::profile::ExecutionMode;
        if self.review_mode {
            ExecutionMode::Review
        } else {
            ExecutionMode::Code
        }
    }

    async fn spawn_internal(
        &self,
        current_dir: &Path,
        prompt: &str,
        command_parts: CommandParts,
        env: &ExecutionEnv,
    ) -> Result<SpawnedChild, ExecutorError> {
        self.validate_permission_support()?;
        self.check_subscription_login(current_dir, env).await?;
        let (program_path, args) = command_parts.into_resolved().await?;
        let mode = self.run_mode();
        let mode_instructions = crate::instruction_delivery::mode_instructions(mode);
        let slash_command = prompt.trim_start().starts_with('/');
        let mut combined_prompt = if slash_command {
            self.append_prompt.combine_prompt(prompt)
        } else {
            self.append_prompt
                .combine_prompt(&format!("{prompt}\n\n{mode_instructions}"))
        };
        let marked_suffix = env.get("LVK_DELIVERED_USER_SUFFIX").cloned();
        let mut additional_instructions = if slash_command {
            self.append_prompt.get().unwrap_or_default()
        } else {
            format!(
                "{}\n\n{mode_instructions}{}",
                marked_suffix.as_deref().unwrap_or_default(),
                self.append_prompt.get().unwrap_or_default()
            )
        };

        let manual_compact = prompt.split_whitespace().next() == Some("/compact");
        let original_suffix = marked_suffix.or_else(|| {
            manual_compact
                .then(|| {
                    env.repository_memory_instructions()
                        .map(|s| format!("\n\n{s}"))
                })
                .flatten()
        });
        let session = args
            .windows(2)
            .find(|pair| pair[0] == "--resume")
            .map(|pair| pair[1].clone());
        let candidate = env
            .resume_instructions_for_mode(&serde_json::to_string(self)?, mode)
            .map(|receipt| {
                instructions::Instructions::new(
                    receipt,
                    format!(
                        "{}\n\n{mode_instructions}",
                        original_suffix.as_deref().unwrap_or_default()
                    ),
                    session.clone(),
                )
            });
        // Every continuation invalidates the old receipt before launch, including
        // unknown versions, special modes and history resets. Only a fresh echo restores it.
        let reduced = if let Some(state) = &candidate {
            state.prepare()?
        } else {
            if let Some(session) = &session {
                let mut receipt = crate::instruction_delivery::ResumeInstructions::new(
                    &env.repo_context.workspace_root,
                    "",
                    String::new(),
                );
                receipt.directory = receipt.directory.join("claude");
                receipt.invalidate(session)?;
            }
            false
        };
        let mut instruction_state = None;
        if !self.review_mode
            && env.get("LVK_CLAUDE_NORMAL_CODE").is_some_and(|v| v == "1")
            && !self.plan.unwrap_or(false)
            && self.agent.is_none()
            && !self.claude_code_router.unwrap_or(false)
            && self.cmd.base_command_override.is_none()
            && self
                .cmd
                .additional_params
                .as_ref()
                .is_none_or(Vec::is_empty)
            && !args.iter().any(|a| a == "--resume-session-at")
            && let Some(suffix) = original_suffix.as_ref()
            && let Some(human) = prompt
                .strip_suffix(suffix)
                .or(manual_compact.then_some(prompt))
            && let Some(state) = candidate
        {
            // A passive version check uses the exact resolved executable and launch environment.
            let mut version = Command::new(&program_path);
            version
                .arg("--version")
                .kill_on_drop(true)
                .current_dir(current_dir);
            env.clone()
                .with_profile(&self.cmd)
                .apply_to_command(&mut version);
            let verified = tokio::time::timeout(Duration::from_secs(5), version.output())
                .await
                .ok()
                .and_then(Result::ok)
                .is_some_and(|v| {
                    v.status.success()
                        && String::from_utf8_lossy(&v.stdout).trim() == "2.1.308 (Claude Code)"
                });
            if verified {
                if reduced && !manual_compact {
                    let current_suffix = format!("\n\n{}", state.receipt.current);
                    combined_prompt = self
                        .append_prompt
                        .combine_prompt(&format!("{human}{current_suffix}"));
                    additional_instructions = format!(
                        "{current_suffix}{}",
                        self.append_prompt.get().unwrap_or_default()
                    );
                }
                instruction_state = Some(state);
            }
        }

        let mut command = tokio::process::Command::new(&program_path);
        command
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .current_dir(current_dir)
            .env("NPM_CONFIG_LOGLEVEL", "error")
            .args(&args);

        // Keep slash command syntax intact when supplying the current mode.
        if slash_command {
            command.args(["--append-system-prompt", &mode_instructions]);
        }

        if (self.model.is_none() || self.effort.is_none())
            && let Ok(selection) = self.read_run_selection(current_dir).await
        {
            command.args(self.resolved_run_arguments(&selection));
        }

        let repository_roots = env.repository_roots();
        let conflicts = crate::repo_skills::ambiguous_claude_names(&repository_roots);
        for name in &conflicts {
            if crate::repo_skills::mentions_skill(prompt, name) {
                return Err(ExecutorError::Io(std::io::Error::other(format!(
                    "Skill/command '{name}' occurs in multiple Workspace repositories. Use a uniquely named repository skill; no ambiguous command was run."
                ))));
            }
            command.arg(format!("--disallowedTools=Skill({name})"));
        }
        for root in &repository_roots {
            command.arg("--add-dir").arg(root);
        }
        for root in env.shared_resource_roots() {
            command.arg("--add-dir").arg(root);
        }

        env.clone()
            .with_profile(&self.cmd)
            .apply_to_command(&mut command);

        // Remove ANTHROPIC_API_KEY if disable_api_key is enabled
        if self.disable_api_key.unwrap_or(false)
            && !self.require_subscription_login.unwrap_or(false)
        {
            command.env_remove("ANTHROPIC_API_KEY");
            tracing::info!("ANTHROPIC_API_KEY removed from environment");
        }

        let mut child = command.group_spawn_no_window()?;
        let child_stdout = child.inner().stdout.take().ok_or_else(|| {
            ExecutorError::Io(std::io::Error::other("Claude Code missing stdout"))
        })?;
        let child_stdin =
            child.inner().stdin.take().ok_or_else(|| {
                ExecutorError::Io(std::io::Error::other("Claude Code missing stdin"))
            })?;

        let new_stdout = create_stdout_pipe_writer(&mut child)?;
        let permission_mode = self.permission_mode();
        let mut hooks = self.get_hooks();
        if instruction_state.is_some() {
            let hooks = hooks.get_or_insert_with(|| serde_json::json!({}));
            hooks["PreCompact"] = serde_json::json!([{"hookCallbackIds":[instructions::CALLBACK]}]);
            hooks["SessionStart"] = serde_json::json!([{"matcher":"compact","hookCallbackIds":[instructions::CALLBACK]}]);
        }

        // Create cancellation token for graceful shutdown
        let cancel = CancellationToken::new();

        let log_writer = LogWriter::new(new_stdout);
        let client = ClaudeAgentClient::new(
            log_writer.clone(),
            self.approvals_service.clone(),
            cancel.clone(),
        );
        *client.instructions.lock().await = instruction_state;
        let (protocol_peer, exit_signal) =
            ProtocolPeer::spawn(child_stdin, child_stdout, client.clone(), cancel.clone());
        let control = Arc::new(protocol_peer.clone());

        // Spawn task to initialize the SDK client and send the first message.
        let native_mcp = env.native_mcp();
        let prompt_clone = combined_prompt.clone();
        let cancel_startup = cancel.clone();
        tokio::spawn(async move {
            let startup = async {
                protocol_peer
                    .initialize(hooks)
                    .await
                    .map_err(|e| ("initialize", protocol::ControlFailureKind::from_error(&e)))?;
                if let Some(native) = native_mcp {
                    protocol_peer
                        .connect_native_mcp(native)
                        .await
                        .map_err(|e| {
                            (
                                "native_lvk_mcp",
                                protocol::ControlFailureKind::from_error(&e),
                            )
                        })?;
                }
                protocol_peer
                    .set_permission_mode(permission_mode)
                    .await
                    .map_err(|e| {
                        (
                            "set_permission_mode",
                            protocol::ControlFailureKind::from_error(&e),
                        )
                    })?;
                client
                    .begin_instruction_delivery(prompt_clone.clone(), additional_instructions)
                    .await
                    .map_err(|e| {
                        (
                            "instruction_record",
                            protocol::ControlFailureKind::from_error(&e),
                        )
                    })?;
                protocol_peer
                    .send_user_message(prompt_clone)
                    .await
                    .map_err(|e| {
                        (
                            "send_user_message",
                            protocol::ControlFailureKind::from_error(&e),
                        )
                    })
            };
            tokio::select! {
                _ = cancel_startup.cancelled() => {},
                result = startup => if let Err((phase, failure_kind)) = result {
                    let _ = client.finish_instruction_delivery().await;
                    let _ = log_writer.log_raw(&serde_json::json!({
                        "type":"error", "message":"Claude startup failed", "phase":phase, "failure_kind":failure_kind
                    }).to_string()).await;
                    protocol_peer.fail_runtime();
                }
            }
        });

        Ok(SpawnedChild {
            child,
            exit_signal: Some(exit_signal),
            cancel: Some(cancel),
            control: Some(control),
        })
    }
}

// Data structures for parsing Claude's JSON output format
fn deserialize_string_list_from_values<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    let Some(value) = value else {
        return Ok(vec![]);
    };

    let values = match value {
        serde_json::Value::Array(values) => values,
        serde_json::Value::String(value) => return Ok(vec![value]),
        _ => return Ok(vec![]),
    };

    Ok(values
        .into_iter()
        .filter_map(|value| match value {
            serde_json::Value::String(value) => Some(value),
            serde_json::Value::Object(object) => object
                .get("name")
                .or_else(|| object.get("command"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            _ => None,
        })
        .collect())
}

#[derive(Deserialize, Serialize, Debug, Clone)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClaudeJson {
    System {
        subtype: Option<String>,
        session_id: Option<String>,
        cwd: Option<String>,
        tools: Option<Vec<serde_json::Value>>,
        model: Option<String>,
        #[serde(default, rename = "apiKeySource")]
        api_key_source: Option<String>,
        status: Option<String>,
        #[serde(default)]
        slash_commands: Vec<String>,
        #[serde(default)]
        plugins: Vec<ClaudePlugin>,
        #[serde(default)]
        agents: Vec<String>,
        #[serde(default, deserialize_with = "deserialize_string_list_from_values")]
        skills: Vec<String>,
        #[serde(default)]
        task_id: Option<String>,
        #[serde(default)]
        tool_use_id: Option<String>,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        task_type: Option<String>,
        #[serde(default)]
        prompt: Option<String>,
        #[serde(default)]
        summary: Option<String>,
        #[serde(default)]
        last_tool_name: Option<String>,
        #[serde(default)]
        #[serde(flatten)]
        extra: HashMap<String, serde_json::Value>,
    },
    Assistant {
        message: ClaudeMessage,
        session_id: Option<String>,
        #[serde(default)]
        uuid: Option<String>,
    },
    User {
        message: ClaudeMessage,
        session_id: Option<String>,
        #[serde(default)]
        uuid: Option<String>,
        #[serde(default, rename = "isSynthetic")]
        is_synthetic: bool,
        #[serde(default, rename = "isReplay")]
        is_replay: bool,
    },
    ToolUse {
        id: String,
        tool_name: String,
        #[serde(flatten)]
        tool_data: ClaudeToolData,
        session_id: Option<String>,
    },
    ToolResult {
        result: serde_json::Value,
        is_error: Option<bool>,
        session_id: Option<String>,
    },
    StreamEvent {
        event: ClaudeStreamEvent,
        #[serde(default)]
        session_id: Option<String>,
        #[serde(default)]
        parent_tool_use_id: Option<String>,
        #[serde(default)]
        uuid: Option<String>,
    },
    Result {
        #[serde(default)]
        subtype: Option<String>,
        #[serde(default, alias = "isError")]
        is_error: Option<bool>,
        #[serde(default, alias = "durationMs")]
        duration_ms: Option<u64>,
        #[serde(default)]
        result: Option<serde_json::Value>,
        #[serde(default)]
        error: Option<String>,
        #[serde(default, alias = "numTurns")]
        num_turns: Option<u32>,
        #[serde(default, alias = "sessionId")]
        session_id: Option<String>,
        #[serde(default, alias = "modelUsage")]
        model_usage: Option<HashMap<String, ClaudeModelUsage>>,
        #[serde(default)]
        usage: Option<ClaudeUsage>,
    },
    ApprovalRequested {
        tool_call_id: String,
        tool_name: String,
        approval_id: String,
    },
    ApprovalResponse {
        tool_call_id: String,
        tool_name: String,
        approval_status: ApprovalStatus,
    },
    QuestionResponse {
        tool_call_id: String,
        tool_name: String,
        question_status: QuestionStatus,
    },
    ControlRequest {
        request_id: String,
        request: ControlRequestType,
    },
    ControlResponse {
        response: ControlResponseType,
    },
    ControlCancelRequest {
        request_id: String,
    },
    RateLimitEvent {
        #[serde(default)]
        session_id: Option<String>,
        #[serde(default)]
        rate_limit_info: Option<serde_json::Value>,
    },
    // Catch-all for unknown message types
    #[serde(untagged)]
    Unknown {
        #[serde(flatten)]
        data: HashMap<String, serde_json::Value>,
    },
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ClaudePlugin {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
pub struct ClaudeMessage {
    pub id: Option<String>,
    #[serde(rename = "type")]
    pub message_type: Option<String>,
    pub role: String,
    pub model: Option<String>,
    pub content: ClaudeMessageContent,
    pub stop_reason: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
#[serde(untagged)]
pub enum ClaudeMessageContent {
    Array(Vec<ClaudeContentItem>),
    Text(String),
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(tag = "type")]
pub enum ClaudeContentItem {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "thinking")]
    Thinking { thinking: String },
    #[serde(rename = "tool_use")]
    ToolUse {
        id: String,
        #[serde(flatten)]
        tool_data: ClaudeToolData,
    },
    #[serde(rename = "tool_result")]
    ToolResult {
        tool_use_id: String,
        content: serde_json::Value,
        is_error: Option<bool>,
    },
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(tag = "type")]
pub enum ClaudeStreamEvent {
    #[serde(rename = "message_start")]
    MessageStart { message: ClaudeMessage },
    #[serde(rename = "content_block_start")]
    ContentBlockStart {
        index: usize,
        content_block: ClaudeContentItem,
    },
    #[serde(rename = "content_block_delta")]
    ContentBlockDelta {
        index: usize,
        delta: ClaudeContentBlockDelta,
    },
    #[serde(rename = "content_block_stop")]
    ContentBlockStop { index: usize },
    #[serde(rename = "message_delta")]
    MessageDelta {
        #[serde(default)]
        delta: Option<ClaudeMessageDelta>,
        #[serde(default)]
        usage: Option<ClaudeUsage>,
    },
    #[serde(rename = "message_stop")]
    MessageStop,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(tag = "type")]
pub enum ClaudeContentBlockDelta {
    #[serde(rename = "text_delta")]
    TextDelta { text: String },
    #[serde(rename = "thinking_delta")]
    ThinkingDelta { thinking: String },
    #[serde(rename = "signature_delta")]
    SignatureDelta {
        #[serde(default)]
        signature: String,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Default)]
pub struct ClaudeMessageDelta {
    #[serde(default)]
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub stop_sequence: Option<String>,
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Default)]
pub struct ClaudeUsage {
    #[serde(default)]
    pub input_tokens: Option<u64>,
    #[serde(default)]
    pub output_tokens: Option<u64>,
    #[serde(default, rename = "cache_creation_input_tokens")]
    pub cache_creation_input_tokens: Option<u64>,
    #[serde(default, rename = "cache_read_input_tokens")]
    pub cache_read_input_tokens: Option<u64>,
    #[serde(default)]
    pub service_tier: Option<String>,
}

/// Per-model usage statistics from result message
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeModelUsage {
    #[serde(default)]
    pub context_window: Option<u32>,
}

/// Structured tool data for Claude tools based on real samples
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(tag = "name", content = "input")]
pub enum ClaudeToolData {
    #[serde(rename = "TodoWrite", alias = "todo_write")]
    TodoWrite {
        todos: Vec<ClaudeTodoItem>,
    },
    #[serde(rename = "Task", alias = "task", alias = "Agent")]
    Task {
        subagent_type: Option<String>,
        description: Option<String>,
        prompt: Option<String>,
    },
    #[serde(rename = "Glob", alias = "glob")]
    Glob {
        #[serde(alias = "filePattern")]
        pattern: String,
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        limit: Option<u32>,
    },
    #[serde(rename = "LS", alias = "list_directory", alias = "ls")]
    LS {
        path: String,
    },
    #[serde(rename = "Read", alias = "read")]
    Read {
        #[serde(alias = "path")]
        file_path: String,
    },
    #[serde(rename = "Bash", alias = "bash")]
    Bash {
        #[serde(alias = "cmd", alias = "command_line")]
        command: String,
        #[serde(default)]
        description: Option<String>,
    },
    #[serde(rename = "Grep", alias = "grep")]
    Grep {
        pattern: String,
        #[serde(default)]
        output_mode: Option<String>,
        #[serde(default)]
        path: Option<String>,
    },
    ExitPlanMode {
        plan: String,
    },
    #[serde(rename = "Edit", alias = "edit_file")]
    Edit {
        #[serde(alias = "path")]
        file_path: String,
        #[serde(alias = "old_str")]
        old_string: Option<String>,
        #[serde(alias = "new_str")]
        new_string: Option<String>,
    },
    #[serde(rename = "MultiEdit", alias = "multi_edit")]
    MultiEdit {
        #[serde(alias = "path")]
        file_path: String,
        edits: Vec<ClaudeEditItem>,
    },
    #[serde(rename = "Write", alias = "create_file", alias = "write_file")]
    Write {
        #[serde(alias = "path")]
        file_path: String,
        content: String,
    },
    #[serde(rename = "NotebookEdit", alias = "notebook_edit")]
    NotebookEdit {
        notebook_path: String,
        new_source: String,
        edit_mode: String,
        #[serde(default)]
        cell_id: Option<String>,
    },
    #[serde(rename = "WebFetch", alias = "read_web_page")]
    WebFetch {
        url: String,
        #[serde(default)]
        prompt: Option<String>,
    },
    #[serde(rename = "WebSearch", alias = "web_search")]
    WebSearch {
        query: String,
        #[serde(default)]
        num_results: Option<u32>,
    },
    #[serde(rename = "TodoRead", alias = "todo_read")]
    TodoRead {},
    AskUserQuestion {
        questions: Vec<AskUserQuestionInputItem>,
    },
    #[serde(untagged)]
    Unknown {
        #[serde(flatten)]
        data: std::collections::HashMap<String, serde_json::Value>,
    },
}

/// A single question from AskUserQuestion tool input.
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
pub struct AskUserQuestionInputItem {
    pub question: String,
    pub header: String,
    pub options: Vec<AskUserQuestionInputOption>,
    #[serde(rename = "multiSelect")]
    pub multi_select: bool,
}

/// An option for an AskUserQuestion question.
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
pub struct AskUserQuestionInputOption {
    pub label: String,
    pub description: String,
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
pub struct ClaudeTodoItem {
    #[serde(default)]
    pub id: Option<String>,
    pub content: String,
    pub status: String,
    #[serde(default)]
    pub priority: Option<String>,
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
pub struct ClaudeEditItem {
    pub old_string: Option<String>,
    pub new_string: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    fn test_executor(claude_code_router: Option<bool>) -> ClaudeCode {
        ClaudeCode {
            claude_code_router,
            plan: None,
            approvals: None,
            model: None,
            effort: None,
            agent: None,
            append_prompt: AppendPrompt::default(),
            dangerously_skip_permissions: None,
            cmd: crate::command::CmdOverrides::default(),
            approvals_service: None,
            unsupported_permission_policy: false,
            review_mode: false,
            disable_api_key: None,
            require_subscription_login: None,
        }
    }

    #[test]
    fn review_instructions_are_scoped_to_the_current_prompt() {
        use crate::profile::ExecutionMode;

        let mut agent = test_executor(None);
        let mut config = ExecutorConfig::new(BaseCodingAgent::ClaudeCode);
        config.model_id = Some("claude-test".into());
        config.reasoning_id = Some("high".into());
        config.permission_policy = Some(PermissionPolicy::Supervised);
        config.execution_mode = Some(ExecutionMode::Review);
        agent.apply_direct_overrides(&config);
        let review = crate::instruction_delivery::mode_instructions(agent.run_mode());
        assert!(review.contains(crate::instruction_delivery::REVIEW_INSTRUCTIONS));
        let permission = agent.get_preset_options().permission_policy;
        let model = agent.model.clone();
        let effort = agent.effort.clone();

        config.execution_mode = Some(ExecutionMode::Code);
        agent.apply_direct_overrides(&config);
        let code = crate::instruction_delivery::mode_instructions(agent.run_mode());
        assert!(code.contains("mode for this Run is CODE"));
        assert!(!code.contains(crate::instruction_delivery::REVIEW_INSTRUCTIONS));
        assert_eq!(agent.get_preset_options().permission_policy, permission);
        assert_eq!(agent.model, model);
        assert_eq!(agent.effort, effort);
    }

    #[test]
    fn codex_on_request_permission_is_rejected_without_coercion() {
        let mut agent = test_executor(None);
        let mut config = ExecutorConfig::new(BaseCodingAgent::ClaudeCode);
        config.permission_policy = Some(PermissionPolicy::OnRequest);
        agent.apply_direct_overrides(&config);
        assert!(agent.validate_permission_support().is_err());
        assert!(agent.approvals.is_none());
        config.permission_policy = Some(PermissionPolicy::Auto);
        agent.apply_direct_overrides(&config);
        assert!(agent.validate_permission_support().is_ok());
    }

    #[test]
    fn model_change_clears_inherited_reasoning_but_preserves_explicit_effort() {
        let mut agent = test_executor(None);
        agent.model = Some("original".into());
        agent.effort = Some(ClaudeEffort::High);
        let mut config = ExecutorConfig::new(BaseCodingAgent::ClaudeCode);
        config.model_id = Some("original".into());
        agent.apply_direct_overrides(&config);
        assert_eq!(agent.effort, Some(ClaudeEffort::High));
        config.model_id = Some("different".into());
        agent.apply_direct_overrides(&config);
        assert_eq!(agent.effort, None);
        config.model_id = Some("third".into());
        config.reasoning_id = Some("low".into());
        agent.apply_direct_overrides(&config);
        assert_eq!(agent.effort, Some(ClaudeEffort::Low));
    }

    #[tokio::test]
    async fn interactive_profiles_are_rejected_before_cli_resolution_without_fallback() {
        for (plan, approvals) in [(true, false), (false, true), (true, true)] {
            let mut agent = test_executor(None);
            agent.plan = Some(plan);
            agent.approvals = Some(approvals);
            agent.cmd.base_command_override = Some("nonexistent-claude-permission-fixture".into());
            let error = match agent
                .launch_direct(
                    super::super::provider_adapter::DirectIntent::Initial,
                    Path::new("/"),
                    "must not run",
                    None,
                    None,
                    &ExecutionEnv::new(crate::env::RepoContext::default()),
                )
                .await
            {
                Err(error) => error,
                Ok(_) => panic!("interactive launch must fail"),
            };
            assert!(error.to_string().contains("UI is not connected"));
            assert_eq!(agent.plan, Some(plan));
            assert_eq!(agent.approvals, Some(approvals));
        }
        let mut agent = test_executor(None);
        agent.approvals = Some(true);
        let config = serde_json::from_value(serde_json::json!({
            "executor": "CLAUDE_CODE", "permission_policy": "AUTO"
        }))
        .unwrap();
        agent.apply_direct_overrides(&config);
        assert!(agent.validate_permission_support().is_ok());
        assert_eq!(
            default_discovered_options(false).model_selector.permissions,
            vec![PermissionPolicy::Auto, PermissionPolicy::Supervised]
        );
    }

    struct ConnectedApprovalFixture;

    #[async_trait]
    impl ExecutorApprovalService for ConnectedApprovalFixture {
        fn supports_interactive_tools(&self) -> bool {
            true
        }
        async fn create_tool_approval(
            &self,
            _: &str,
        ) -> Result<String, crate::approvals::ExecutorApprovalError> {
            Err(crate::approvals::ExecutorApprovalError::ServiceUnavailable)
        }
        async fn create_question_approval(
            &self,
            _: &str,
            _: usize,
        ) -> Result<String, crate::approvals::ExecutorApprovalError> {
            Err(crate::approvals::ExecutorApprovalError::ServiceUnavailable)
        }
        async fn wait_tool_approval(
            &self,
            _: &str,
            _: CancellationToken,
        ) -> Result<ApprovalStatus, crate::approvals::ExecutorApprovalError> {
            Err(crate::approvals::ExecutorApprovalError::ServiceUnavailable)
        }
        async fn wait_question_answer(
            &self,
            _: &str,
            _: CancellationToken,
        ) -> Result<QuestionStatus, crate::approvals::ExecutorApprovalError> {
            Err(crate::approvals::ExecutorApprovalError::ServiceUnavailable)
        }
    }

    #[test]
    fn interactive_guard_requires_connected_supported_mode_and_safe_launcher() {
        let mut agent = test_executor(None);
        agent.approvals = Some(true);
        for service in [
            Arc::new(crate::approvals::NoopExecutorApprovalService)
                as Arc<dyn ExecutorApprovalService>,
            Arc::new(crate::approvals::UnavailableExecutorApprovalService),
        ] {
            agent.use_direct_approvals(service);
            assert!(agent.validate_permission_support().is_err());
        }
        agent.use_direct_approvals(Arc::new(ConnectedApprovalFixture));
        assert!(agent.validate_permission_support().is_ok());
        agent.plan = Some(true);
        assert!(agent.validate_permission_support().is_err());
        agent.plan = Some(false);
        agent.dangerously_skip_permissions = Some(true);
        assert!(agent.validate_permission_support().is_err());
        agent.dangerously_skip_permissions = None;
        agent.cmd.additional_params = Some(vec!["--permission-mode=bypassPermissions".into()]);
        assert!(agent.validate_permission_support().is_err());
        agent.cmd.additional_params = None;
        agent.cmd.base_command_override = Some("claude --allowedTools Bash".into());
        assert!(agent.validate_permission_support().is_err());
        agent.cmd.base_command_override = Some("/fixture/claude".into());
        assert!(agent.validate_permission_support().is_ok());
        agent.claude_code_router = Some(true);
        assert!(agent.validate_permission_support().is_err());
    }

    #[tokio::test]
    async fn explicit_supervised_narrows_builtin_default_without_mutating_saved_profile() {
        let profiles: serde_json::Value =
            serde_json::from_str(include_str!("../../default_profiles.json")).unwrap();
        let saved = profiles["executors"]["CLAUDE_CODE"]["DEFAULT"]["CLAUDE_CODE"].clone();
        let original: ClaudeCode = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(original.dangerously_skip_permissions, Some(true));
        let mut runtime = original.clone();
        let config = serde_json::from_value(
            serde_json::json!({"executor":"CLAUDE_CODE", "permission_policy":"SUPERVISED"}),
        )
        .unwrap();
        runtime.apply_direct_overrides(&config);
        runtime.use_direct_approvals(Arc::new(ConnectedApprovalFixture));
        assert!(runtime.validate_permission_support().is_ok());
        assert_eq!(runtime.permission_mode(), PermissionMode::Default);
        runtime.cmd.base_command_override = Some(
            std::env::current_exe()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        );
        let (_, args) = command_adapter::ClaudeCodeCommandAdapter::new(&runtime)
            .build_runtime(false)
            .unwrap()
            .build_initial()
            .unwrap()
            .into_resolved()
            .await
            .unwrap();
        assert!(
            !args
                .iter()
                .any(|arg| arg == "--dangerously-skip-permissions")
        );
        assert!(args.iter().any(|arg| arg == "--permission-mode=default"));
        assert_eq!(original.dangerously_skip_permissions, Some(true));
        assert_eq!(saved["dangerously_skip_permissions"], true);
        let mut auto = original.clone();
        let config = serde_json::from_value(
            serde_json::json!({"executor":"CLAUDE_CODE", "permission_policy":"AUTO"}),
        )
        .unwrap();
        auto.apply_direct_overrides(&config);
        assert_eq!(auto.dangerously_skip_permissions, Some(true));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn effort_help_reuses_options_cache_and_invalidates_on_profile_changes() {
        let root = tempfile::tempdir().unwrap();
        let marker = root.path().join("help-count");
        let script = root.path().join("help.sh");
        std::fs::write(
            &script,
            format!(
                "printf x >> {}\nprintf '%s' --effort\n",
                shlex::try_quote(marker.to_str().unwrap()).unwrap()
            ),
        )
        .unwrap();
        let mut agent: ClaudeCode = serde_json::from_value(serde_json::json!({
            "base_command_override": format!("/bin/sh {}", shlex::try_quote(script.to_str().unwrap()).unwrap())
        })).unwrap();
        assert!(agent.supports_effort_flag().await.unwrap());
        assert!(agent.supports_effort_flag().await.unwrap());
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "x");
        agent.disable_api_key = Some(true);
        assert!(agent.supports_effort_flag().await.unwrap());
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "xx");
        agent.cmd.env = Some(HashMap::from([("PATH".into(), "/usr/bin:/bin".into())]));
        assert!(agent.supports_effort_flag().await.unwrap());
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "xxx");
        // Same-path executable changes wait for the shared cache TTL; they do
        // not trigger a new process/version check on every request.
        std::fs::write(&script, "printf old-cli").unwrap();
        assert!(agent.supports_effort_flag().await.unwrap());
        agent.cmd.env = None;
        agent.disable_api_key = None;
        agent.cmd.additional_params = Some(vec!["changed-profile".into()]);
        assert!(!agent.supports_effort_flag().await.unwrap());
        assert!(!agent.supports_effort_flag().await.unwrap());
    }

    #[tokio::test]
    async fn default_claude_uses_local_claude_command() {
        let executor = test_executor(None);

        let builder = executor
            .build_command_builder()
            .await
            .expect("command should build");

        assert_eq!(builder.base, "claude");
        assert_eq!(builder.params.as_ref().unwrap()[0], "-p");
    }

    #[tokio::test]
    async fn claude_code_router_uses_local_ccr_command() {
        let executor = test_executor(Some(true));

        let builder = executor
            .build_command_builder()
            .await
            .expect("command should build");

        assert_eq!(builder.base, "ccr code");
        assert_eq!(builder.params.as_ref().unwrap()[0], "-p");
    }

    #[tokio::test]
    async fn control_startup_failures_notify_owner_and_reap_without_model_turn() {
        use crate::env::RepoContext;
        for (mode, subtype) in [
            ("control_reject", "initialize"),
            ("control_reject", "set_permission_mode"),
            ("control_hang", "initialize"),
            ("control_eof", "initialize"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let state = root.path().join("state.json");
            std::fs::write(&state, serde_json::json!({mode: subtype}).to_string()).unwrap();
            let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/claude-subscription/cli_fixture.py");
            let agent: ClaudeCode = serde_json::from_value(serde_json::json!({
                "base_command_override": format!("python3 {}", shlex::try_quote(fixture.to_str().unwrap()).unwrap()),
                "env": {"LVK_CLAUDE_FIXTURE_STATE": state}
            })).unwrap();
            let env = ExecutionEnv::new(RepoContext::default());
            let mut spawned = agent
                .launch_direct(
                    super::super::provider_adapter::DirectIntent::Initial,
                    root.path(),
                    "must not reach a model",
                    None,
                    None,
                    &env,
                )
                .await
                .unwrap();
            let mut owner = workspace_utils::process::OwnedProcessGroup::capture(
                &mut spawned.child,
                "claude-startup-fixture",
            )
            .unwrap();
            let failure =
                tokio::time::timeout(Duration::from_secs(8), spawned.exit_signal.take().unwrap())
                    .await;
            let cleanup = owner.terminate(&mut spawned.child).await;
            assert!(matches!(
                failure.unwrap().unwrap(),
                super::super::ExecutorExitResult::Failure
            ));
            cleanup.unwrap();
        }
    }

    #[test]
    fn command_builder_omits_effort_when_cli_does_not_support_it() {
        let mut executor = test_executor(None);
        executor.effort = Some(ClaudeEffort::Max);

        let builder = executor
            .build_command_builder_with_effort_support(false)
            .expect("command should build");
        let params = builder.params.as_ref().expect("params should be present");

        assert!(!params.iter().any(|param| param == "--effort"));
    }

    #[test]
    fn command_builder_includes_effort_when_cli_supports_it() {
        let mut executor = test_executor(None);
        let mut config = ExecutorConfig::new(BaseCodingAgent::ClaudeCode);
        config.reasoning_id = Some("max".into());
        executor.apply_overrides(&config);

        let builder = executor
            .build_command_builder_with_effort_support(true)
            .expect("command should build");
        let params = builder.params.as_ref().expect("params should be present");
        let effort_index = params
            .iter()
            .position(|param| param == "--effort")
            .expect("effort flag should be present");

        assert_eq!(
            params.get(effort_index + 1).map(String::as_str),
            Some("max")
        );
    }

    #[test]
    fn default_options_hide_effort_when_cli_does_not_support_it() {
        let options = default_discovered_options(false);

        for model in &options.model_selector.models {
            assert!(
                model.reasoning_options.is_empty(),
                "{} should not expose effort options",
                model.id
            );
        }
    }

    #[test]
    fn default_options_show_effort_for_supported_models_when_cli_supports_it() {
        let options = default_discovered_options(true);
        let opus = options
            .model_selector
            .models
            .iter()
            .find(|model| model.id == "opus")
            .expect("opus model should exist");
        let haiku = options
            .model_selector
            .models
            .iter()
            .find(|model| model.id == "haiku")
            .expect("haiku model should exist");

        assert!(
            opus.reasoning_options
                .iter()
                .any(|option| option.id == "max")
        );
        assert!(haiku.reasoning_options.is_empty());
    }

    #[test]
    fn test_control_request_with_permission_suggestions() {
        let control_request_json = r#"{"type":"control_request","request_id":"f559d907-b139-475b-addd-79c05591eb99","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"./gradlew :web:testApi","timeout":300000,"description":"Run API tests"},"permission_suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"./gradlew :web:testApi:"}],"behavior":"allow","destination":"localSettings"}],"tool_use_id":"toolu_014PR3WXsJfiftSCbjcjEbeM"}}"#;
        let parsed: ClaudeJson = serde_json::from_str(control_request_json).unwrap();
        assert!(matches!(parsed, ClaudeJson::ControlRequest { .. }));
    }
}
