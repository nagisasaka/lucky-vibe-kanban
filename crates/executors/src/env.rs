use std::{collections::HashMap, path::PathBuf};

use tokio::process::Command;

use crate::command::CmdOverrides;

const MEMORY_INSTRUCTIONS: &str = "LVK_REPOSITORY_MEMORY_INSTRUCTIONS";
const LITERAL_INPUT: &str = "LVK_LITERAL_INPUT";

/// Main permits omitted or empty args. A Worker must select the stdio role exactly.
pub(crate) fn native_args_match(config: &serde_json::Value, native: &serde_json::Value) -> bool {
    let args = &config["args"];
    args == &native["args"]
        || (args.is_null() && native["args"].as_array().is_some_and(Vec::is_empty))
}

/// Help has a non-command header at admission. Only the isolated Help
/// workspace can supply the extracted question at dispatch.
pub fn is_literal_input(
    literal_goal: bool,
    graph_snapshot_id: Option<&str>,
    help_question: Option<&str>,
) -> bool {
    literal_goal || graph_snapshot_id.is_some() || help_question.is_some()
}

// Cutover diagnostic only. A retired name is never registered or dispatched.
pub(crate) fn retired_lvk_tool(name: &str) -> bool {
    matches!(
        name,
        "add_issue_comment"
            | "cancel_goal"
            | "cancel_integration"
            | "clear_goal"
            | "confirm_issue_archive"
            | "confirm_workspace_archive"
            | "continue_execution"
            | "create_session"
            | "decide_execution_approval"
            | "delete_issue"
            | "delete_workspace"
            | "edit_issue_comment"
            | "get_codex_usage"
            | "get_connection"
            | "get_context"
            | "get_dev_server_status"
            | "get_execution"
            | "get_execution_approval"
            | "get_execution_defaults"
            | "get_goal"
            | "get_initial_model_capabilities"
            | "get_integration"
            | "get_integration_candidate"
            | "get_issue_archive_operation"
            | "get_repo"
            | "get_repository_wiki"
            | "get_repository_wiki_sync"
            | "get_runtime_access"
            | "get_session_execution_settings"
            | "get_workspace_diff"
            | "get_workspace_merge_status"
            | "get_workspace_tokens"
            | "get_workspace_wiki_page"
            | "integration_action"
            | "link_workspace_issue"
            | "list_execution_models"
            | "list_integrations"
            | "list_issue_priorities"
            | "list_issue_tags"
            | "list_issue_workspaces"
            | "list_org_members"
            | "list_organizations"
            | "list_project_merge_status"
            | "list_project_sessions"
            | "list_project_statuses"
            | "list_repos"
            | "list_workspace_diff"
            | "list_workspace_runs"
            | "list_workspace_wiki"
            | "pause_goal"
            | "prepare_issue_archive"
            | "prepare_workspace_archive"
            | "read_provider_usage"
            | "resume_goal"
            | "run_session_prompt"
            | "set_current_issue_version"
            | "start_dev_server"
            | "start_integration"
            | "steer_execution"
            | "stop_dev_server"
            | "sync_repository_wiki"
            | "update_cleanup_script"
            | "update_dev_server_script"
            | "update_setup_script"
    )
}

/// Repository context for executor operations
#[derive(Debug, Clone, Default)]
pub struct RepoContext {
    pub workspace_root: PathBuf,
    /// Names of repositories in the workspace (subdirectory names)
    pub repo_names: Vec<String>,
}

impl RepoContext {
    pub fn new(workspace_root: PathBuf, repo_names: Vec<String>) -> Self {
        Self {
            workspace_root,
            repo_names,
        }
    }
}

/// Runtime inputs for the adapter and its child process.
#[derive(Debug, Clone)]
pub struct ExecutionEnv {
    pub vars: HashMap<String, String>,
    pub repo_context: RepoContext,
}

impl ExecutionEnv {
    pub fn mark_literal_input(&mut self) {
        self.insert(LITERAL_INPUT, "1");
    }

    pub fn literal_input(&self) -> bool {
        self.contains_key(LITERAL_INPUT)
    }

    pub(crate) fn ordinary_workspace(&self) -> bool {
        self.contains_key("VK_WORKSPACE_ID")
            && !self.contains_key("LVK_INTEGRATION_WORKER")
            && !self.contains_key("LVK_OPENWIKI_MAINTENANCE")
    }

    /// Per-process stdio configuration for an ordinary, managed Workspace.
    pub(crate) fn native_mcp(&self) -> Option<serde_json::Value> {
        use workspace_utils::mcp_connection::{BACKEND_URL_ENV, TOKEN_FILE_ENV};
        if !self.ordinary_workspace() {
            return None;
        }
        let command = self.get("LVK_NATIVE_MCP_COMMAND")?;
        let mut env = serde_json::Map::new();
        for key in [
            BACKEND_URL_ENV,
            TOKEN_FILE_ENV,
            "VK_WORKSPACE_ID",
            "VK_AGENT_RUN_ID",
            "VK_RUN_ATTEMPT_ID",
        ] {
            env.insert(key.into(), self.get(key)?.clone().into());
        }
        let args: &[&str] = if env[BACKEND_URL_ENV] == "unix://localhost/" {
            &["__mcp"]
        } else {
            &[]
        };
        Some(serde_json::json!({"command":command,"args":args,"env":env}))
    }

    /// Host-provided Project storage and repository system artifact directories. Passed through process-host
    /// as regular environment metadata, without changing user configuration.
    pub fn shared_resource_roots(&self) -> Vec<PathBuf> {
        self.vars
            .get("LVK_SHARED_RESOURCE_ROOTS")
            .and_then(|value| serde_json::from_str(value).ok())
            .unwrap_or_default()
    }

    pub fn repository_roots(&self) -> Vec<PathBuf> {
        crate::repo_skills::workspace_repos(
            &self.repo_context.workspace_root,
            &self.repo_context.repo_names,
        )
    }

    /// Host-owned guidance for this execution, independent of saved Card context.
    /// Both providers use this composition; native delivery roles stay separate.
    pub fn repository_memory_instructions(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(memory) = self.get(MEMORY_INSTRUCTIONS) {
            parts.push(memory.as_str());
        }
        if !self.contains_key("LVK_PARENT_AGENTS") {
            if self.contains_key("LVK_WORKSPACE_LOCAL") {
                parts.push(workspace_utils::path::WORKSPACE_LOCAL_GUIDANCE);
            }
            if self.contains_key("LVK_PROJECT_SHARED") {
                parts.push(workspace_utils::path::SHARED_RESOURCE_GUIDANCE);
            }
        }
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    pub fn new(repo_context: RepoContext) -> Self {
        Self {
            vars: HashMap::new(),
            repo_context,
        }
    }

    /// Insert an environment variable
    pub fn insert(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.vars.insert(key.into(), value.into());
    }

    /// Merge additional vars into this env. Incoming keys overwrite existing ones.
    pub fn merge(&mut self, other: &HashMap<String, String>) {
        self.vars
            .extend(other.iter().map(|(k, v)| (k.clone(), v.clone())));
    }

    /// Return a new env with overrides applied. Overrides take precedence.
    pub fn with_overrides(mut self, overrides: &HashMap<String, String>) -> Self {
        self.merge(overrides);
        self
    }

    /// Return a new env with profile env from CmdOverrides merged in.
    pub fn with_profile(self, cmd: &CmdOverrides) -> Self {
        if let Some(ref profile_env) = cmd.env {
            self.with_overrides(profile_env)
        } else {
            self
        }
    }

    pub fn apply_to_command(&self, command: &mut Command) {
        // Both adapters deliver instructions natively. A Sync with many frozen
        // paths can exceed execve's per-variable limit even before CLI startup.
        command.env_remove(MEMORY_INSTRUCTIONS);
        for (key, value) in &self.vars {
            if key != MEMORY_INSTRUCTIONS && key != LITERAL_INPUT {
                command.env(key, value);
            }
        }
        if self.contains_key("VK_RUN_ATTEMPT_ID") {
            // Append to Git's command-scope config without replacing profile entries.
            let count = self
                .get("GIT_CONFIG_COUNT")
                .cloned()
                .or_else(|| std::env::var("GIT_CONFIG_COUNT").ok())
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(0);
            command
                .env("GIT_CONFIG_COUNT", (count + 1).to_string())
                .env(format!("GIT_CONFIG_KEY_{count}"), "user.useConfigOnly")
                .env(format!("GIT_CONFIG_VALUE_{count}"), "true");
        }
        if self.contains_key("VK_WORKSPACE_ID") {
            command.env_remove("LVK_INSTANCE_DIR");
            command.env("LVK_REQUIRE_ISOLATED_INSTANCE", "1");
        }
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.vars.contains_key(key)
    }

    pub fn get(&self, key: &str) -> Option<&String> {
        self.vars.get(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_git_requires_config_and_keeps_existing_entries() {
        let home = tempfile::tempdir().unwrap();
        let mut env = ExecutionEnv::new(RepoContext::default());
        env.insert("VK_RUN_ATTEMPT_ID", "attempt");
        env.insert("GIT_CONFIG_COUNT", "1");
        env.insert("GIT_CONFIG_KEY_0", "user.name");
        env.insert("GIT_CONFIG_VALUE_0", "Agent Test");
        let git = |args: &[&str]| {
            let mut child = Command::new("git");
            child
                .current_dir(home.path())
                .env_clear()
                .env("HOME", home.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("EMAIL", "guess@example.invalid")
                .args(args);
            env.apply_to_command(&mut child);
            child.as_std_mut().output().unwrap()
        };
        assert!(git(&["init", "-q"]).status.success());
        let commit = ["commit", "--allow-empty", "-qm", "direct"];
        assert!(!git(&commit).status.success());
        assert!(
            git(&["config", "user.email", "set@example.invalid"])
                .status
                .success()
        );
        assert!(git(&commit).status.success());
        assert_eq!(
            git(&["log", "-1", "--format=%an <%ae>"]).stdout,
            b"Agent Test <set@example.invalid>\n"
        );
    }

    #[test]
    fn native_mcp_is_limited_to_ordinary_managed_workspaces() {
        let mut env = super::ExecutionEnv::new(Default::default());
        assert!(env.native_mcp().is_none());
        for key in [
            "LVK_NATIVE_MCP_COMMAND",
            "LVK_MCP_BACKEND_URL",
            "LVK_MCP_TOKEN_FILE",
            "VK_WORKSPACE_ID",
            "VK_AGENT_RUN_ID",
            "VK_RUN_ATTEMPT_ID",
        ] {
            env.insert(key, "fixture");
        }
        assert_eq!(env.native_mcp().unwrap()["args"], serde_json::json!([]));
        env.insert("LVK_MCP_BACKEND_URL", "unix://localhost/");
        env.insert("LVK_NATIVE_MCP_COMMAND", "/test path/lvk-worker");
        let worker = env.native_mcp().unwrap();
        assert_eq!(worker["command"], "/test path/lvk-worker");
        assert_eq!(worker["args"], serde_json::json!(["__mcp"]));
        for excluded in ["LVK_INTEGRATION_WORKER", "LVK_OPENWIKI_MAINTENANCE"] {
            let mut restricted = env.clone();
            restricted.insert(excluded, "1");
            assert!(restricted.native_mcp().is_none());
        }
    }

    #[test]
    fn workspace_stdio_child_drops_instance_even_after_profile_overrides() {
        let mut env = ExecutionEnv::new(RepoContext::default());
        env.insert("VK_WORKSPACE_ID", "workspace");
        env.mark_literal_input();
        let env = env.with_overrides(&HashMap::from([
            ("LVK_INSTANCE_DIR".into(), "/parent".into()),
            ("LVK_MCP_BACKEND_URL".into(), "http://127.0.0.1:3000".into()),
        ]));
        let mut child = Command::new("fixture");
        env.apply_to_command(&mut child);
        let vars = child.as_std().get_envs().collect::<HashMap<_, _>>();
        assert!(!vars.contains_key(std::ffi::OsStr::new(LITERAL_INPUT)));
        assert_eq!(
            vars.get(std::ffi::OsStr::new("LVK_INSTANCE_DIR")),
            Some(&None)
        );
        assert_eq!(
            vars.get(std::ffi::OsStr::new("LVK_REQUIRE_ISOLATED_INSTANCE")),
            Some(&Some(std::ffi::OsStr::new("1")))
        );
        assert_eq!(
            vars.get(std::ffi::OsStr::new("LVK_MCP_BACKEND_URL")),
            Some(&Some(std::ffi::OsStr::new("http://127.0.0.1:3000")))
        );
    }

    #[test]
    fn managed_root_only_forwards_the_current_host_context() {
        let mut env = ExecutionEnv::new(RepoContext::default());
        env.insert("LVK_PARENT_AGENTS", "1");
        env.insert("LVK_PROJECT_SHARED", "1");
        env.insert("LVK_SHARED_RESOURCE_ROOTS", r#"["/shared/cache"]"#);
        for identity in ["initial identity", "continued identity"] {
            env.insert("LVK_REPOSITORY_MEMORY_INSTRUCTIONS", identity);
            let instructions = env.repository_memory_instructions().unwrap();
            assert_eq!(instructions, identity);
        }
        env.insert("LVK_OPENWIKI_MAINTENANCE", "1");
        let instructions = env.repository_memory_instructions().unwrap();
        assert!(instructions.contains("continued identity"));
    }

    #[test]
    fn repository_artifact_permissions_do_not_imply_project_sharing() {
        let mut env = ExecutionEnv::new(RepoContext::default());
        env.insert("LVK_SHARED_RESOURCE_ROOTS", r#"["/system/repository/tmp"]"#);
        assert!(env.repository_memory_instructions().is_none());
        env.insert("LVK_WORKSPACE_LOCAL", "1");
        let instructions = env.repository_memory_instructions().unwrap();
        assert!(instructions.contains(workspace_utils::path::WORKSPACE_LOCAL_GUIDANCE));
        assert!(!instructions.contains(workspace_utils::path::SHARED_RESOURCE_GUIDANCE));
        env.insert("LVK_PROJECT_SHARED", "1");
        assert!(
            env.repository_memory_instructions()
                .unwrap()
                .contains(workspace_utils::path::SHARED_RESOURCE_GUIDANCE)
        );
        env.insert("LVK_PARENT_AGENTS", "1");
        assert!(env.repository_memory_instructions().is_none());
    }

    #[test]
    fn profile_overrides_runtime_env() {
        let mut base = ExecutionEnv::new(RepoContext::default());
        base.insert("VK_PROJECT_NAME", "runtime");
        base.insert("FOO", "runtime");

        let mut profile = HashMap::new();
        profile.insert("FOO".to_string(), "profile".to_string());
        profile.insert("BAR".to_string(), "profile".to_string());

        let merged = base.with_overrides(&profile);

        assert_eq!(merged.vars.get("VK_PROJECT_NAME").unwrap(), "runtime");
        assert_eq!(merged.vars.get("FOO").unwrap(), "profile"); // overrides
        assert_eq!(merged.vars.get("BAR").unwrap(), "profile");
    }
}
