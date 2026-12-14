//! Read the official CLI's next-Run settings without sending a user/model turn.
//! `initialize` and `get_settings` are Agent SDK 0.3.308 control methods.
use std::{collections::HashMap, path::Path, time::Duration};

use serde_json::Value;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use workspace_utils::command_ext::GroupSpawnNoWindowExt;

use super::{
    ClaudeCode, ClaudeEffort, command_adapter::ClaudeCodeCommandAdapter, protocol::ProtocolPeer,
};
use crate::{
    env::{ExecutionEnv, RepoContext},
    executors::ExecutorError,
    model_selector::{ModelInfo, ReasoningOption, RunDefaults},
};

#[derive(Default)]
pub struct Selection {
    pub models: Vec<ModelInfo>,
    pub defaults: RunDefaults,
    pub(super) unsupported: Vec<String>,
    aliases: HashMap<String, String>,
}

impl Selection {
    pub fn resolved_model_info(&self, model: Option<&str>) -> Option<&ModelInfo> {
        let value = model.or(self.defaults.model.as_deref())?;
        let id = self.aliases.get(value).map_or(value, String::as_str);
        self.models.iter().find(|entry| entry.id == id)
    }

    pub fn resolved_model(&self, model: Option<&str>) -> Option<&str> {
        self.resolved_model_info(model)
            .map(|entry| entry.id.as_str())
    }

    // The picker matches profile IDs literally. Only duplicate a row for
    // an alias the unselected provider catalog actually resolves.
    fn include_alias(&mut self, alias: Option<&str>) {
        if let Some(alias) = alias
            && !self.models.iter().any(|row| row.id == alias)
            && let Some(mut row) = self.resolved_model_info(Some(alias)).cloned()
        {
            if self.unsupported.contains(&row.id) {
                self.unsupported.push(alias.to_owned());
            }
            row.id = alias.to_owned();
            self.models.push(row);
        }
    }

    // A CLI can advertise newer effort names than our runtime accepts. The UI
    // also consumes defaults separately, including on selected-model updates.
    fn retain_supported_efforts(&mut self, supports_effort: bool) {
        let default_model = self.resolved_model(None).map(str::to_owned);
        for model in &mut self.models {
            if !supports_effort || self.unsupported.contains(&model.id) {
                model.reasoning_options.clear();
            } else {
                model
                    .reasoning_options
                    .retain(|option| option.id.parse::<ClaudeEffort>().is_ok());
                let id = self.aliases.get(&model.id).unwrap_or(&model.id);
                for option in &mut model.reasoning_options {
                    option.is_default = default_model.as_ref() == Some(id)
                        && self.defaults.reasoning.as_ref() == Some(&option.id);
                }
            }
        }
        if let Some(effort) = &self.defaults.reasoning
            && (!supports_effort
                || effort.parse::<ClaudeEffort>().is_err()
                || self.resolved_model_info(None).is_some_and(|model| {
                    !model
                        .reasoning_options
                        .iter()
                        .any(|option| option.id == *effort)
                }))
        {
            self.defaults.reasoning = None;
            self.defaults.reasoning_source = None;
        }
    }
}

fn selection_from_responses(
    initial: Value,
    settings: Value,
    requested_model: Option<&str>,
) -> Selection {
    // Only the CLI's applied projection proves provider defaults. Older CLIs
    // may return effective configuration alone; retain each available field.
    let effective = &settings["effective"];
    let applied = &settings["applied"];
    let string = |v: &Value| v.as_str().filter(|v| !v.is_empty()).map(str::to_owned);
    let model = string(&applied["model"]).or_else(|| string(&effective["model"]));
    let reasoning = string(&applied["effort"]).or_else(|| string(&effective["effortLevel"]));
    let mut selection = Selection::default();
    for m in initial["models"].as_array().into_iter().flatten() {
        let Some(id) = string(&m["resolvedModel"]).or_else(|| string(&m["value"])) else {
            continue;
        };
        if let Some(alias) = string(&m["value"]) {
            selection.aliases.insert(alias, id.clone());
        }
        if m["value"] == "default"
            && initial["models"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|other| {
                    other["value"] != "default" && other["resolvedModel"].as_str() == Some(&id)
                })
        {
            continue;
        }
        if selection.models.iter().any(|m| m.id == id) {
            continue;
        }
        if m["supportsEffort"] == false {
            selection.unsupported.push(id.clone());
        }
        let names = m["supportedEffortLevels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str);
        let default = (Some(&id) == model.as_ref())
            .then_some(reasoning.as_deref())
            .flatten();
        selection.models.push(ModelInfo {
            id,
            name: string(&m["displayName"])
                .filter(|_| m["value"] != "default")
                .unwrap_or_else(|| string(&m["resolvedModel"]).unwrap_or_default()),
            provider_id: None,
            reasoning_options: ReasoningOption::from_names_with_default(names, default),
        });
    }
    selection.include_alias(requested_model.or(effective["model"].as_str()));
    selection.defaults = RunDefaults {
        model_source: model.as_ref().map(|_| {
            if effective["model"].is_string() {
                "configured"
            } else {
                "provider"
            }
            .into()
        }),
        reasoning_source: reasoning.as_ref().map(|_| {
            if effective["effortLevel"].is_string() {
                "configured"
            } else {
                "provider"
            }
            .into()
        }),
        model,
        reasoning,
        approval: None,
    };
    selection
}

impl ClaudeCode {
    pub(super) fn resolved_run_arguments(&self, selection: &Selection) -> Vec<String> {
        let mut args = Vec::new();
        if self.model.is_none()
            && let Some(model) = &selection.defaults.model
        {
            args.extend(["--model".into(), model.clone()]);
        }
        let unsupported = selection
            .defaults
            .model
            .as_ref()
            .is_some_and(|m| selection.unsupported.contains(m));
        if self.effort.is_none()
            && !unsupported
            && let Some(effort) = &selection.defaults.reasoning
        {
            args.extend(["--effort".into(), effort.clone()]);
        }
        args
    }

    pub(super) async fn read_run_selection(&self, cwd: &Path) -> Result<Selection, ExecutorError> {
        self.validate_subscription_profile()?;
        if self.claude_code_router == Some(true)
            || !crate::command::supports_passive_launcher(&self.cmd)
        {
            return Err(ExecutorError::Io(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "Run settings discovery requires the official CLI without custom arguments",
            )));
        }
        let parts = ClaudeCodeCommandAdapter::new(self)
            .build_settings_probe()?
            .build_initial()?;
        let (program, args) = parts.into_resolved_passive().await?;
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(cwd)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        self.apply_profile_env(&mut command, ExecutionEnv::new(RepoContext::default()));
        let requested_model = self.model.clone();
        let cancel = CancellationToken::new();
        let _on_drop = cancel.clone().drop_guard();
        // The owner task always reaps the probe, even if the WebSocket disappears.
        tokio::spawn(async move {
            let mut child = command.group_spawn_no_window()?;
            let mut owner = match workspace_utils::process::OwnedProcessGroup::capture(&mut child, "claude-run-settings") {
                Ok(owner) => owner,
                Err(e) => { let _ = workspace_utils::process::kill_process_group(&mut child).await; return Err(ExecutorError::Io(e)); }
            };
            let stdin = child.inner().stdin.take().expect("piped stdin");
            let stdout = child.inner().stdout.take().expect("piped stdout");
            let reader_cancel = CancellationToken::new();
            let (peer, mut reader) = ProtocolPeer::spawn_passive(stdin, stdout, reader_cancel.clone());
            let result = tokio::select! {
                _ = cancel.cancelled() => Err(ExecutorError::Io(std::io::Error::new(std::io::ErrorKind::Interrupted,"Settings read cancelled"))),
                result = peer.read_run_settings() => result.map(|(init, settings)| selection_from_responses(init, settings, requested_model.as_deref())),
            };
            reader_cancel.cancel();
            let cleanup = owner.terminate(&mut child).await;
            if tokio::time::timeout(Duration::from_secs(2), &mut reader).await.is_err() { reader.abort(); let _ = reader.await; }
            cleanup?;
            result
        }).await.map_err(|e| ExecutorError::Io(std::io::Error::other(e)))?
    }

    fn model_discovery_probe(&self) -> Result<Self, ExecutorError> {
        self.validate_subscription_profile()?;
        if let Some(args) = &self.cmd.additional_params
            && !args.is_empty()
        {
            // Runtime appends these arguments after LVK's own selection.
            // Competing selectors make explicit overrides unverifiable.
            let conflicts = args.iter().any(|arg| {
                matches!(
                    arg.split_once('=').map_or(arg.as_str(), |(key, _)| key),
                    "--model"
                        | "--effort"
                        | "--fallback-model"
                        | "--settings"
                        | "--resume"
                        | "--agent"
                )
            });
            if conflicts || self.approvals == Some(true) || self.plan == Some(true) {
                return Err(ExecutorError::InvalidInput(
                    "Cannot verify model settings with these Claude Code profile arguments".into(),
                ));
            }
        }
        // Only the passive model catalog needs an unselected, argument-free
        // copy. Keep the configured launcher, environment and authentication.
        let mut probe = self.clone();
        probe.cmd.additional_params = None;
        probe.model = None;
        probe.effort = None;
        Ok(probe)
    }

    /// Probe the unselected catalog first, so an arbitrary requested model cannot
    /// make itself appear available in the response.
    pub async fn discover_model_choices(
        &self,
        cwd: &Path,
        requested_models: &[&str],
        read_profile_default: bool,
    ) -> Result<Selection, ExecutorError> {
        let mut probe = self.model_discovery_probe()?;
        let mut selection = probe.read_run_selection(cwd).await?;
        if selection.models.is_empty() {
            return Err(ExecutorError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Claude Code did not return a model catalog",
            )));
        }
        if selection.resolved_model(Some("opus[1m]")).is_none()
            && let Some(opus) = selection.resolved_model(Some("opus"))
        {
            let expected = format!("{opus}[1m]");
            if requested_models
                .iter()
                .any(|id| *id == "opus[1m]" || *id == expected)
                && let Some(mut entry) = selection
                    .models
                    .iter()
                    .find(|entry| entry.id == opus)
                    .cloned()
            {
                probe.model = Some("opus[1m]".into());
                let selected = probe.read_run_selection(cwd).await?;
                if selected.defaults.model.as_deref() == Some(expected.as_str()) {
                    entry.id = expected.clone();
                    entry.name = "Opus (1M context)".into();
                    selection.models.push(entry);
                    selection.aliases.insert("opus[1m]".into(), expected);
                }
            }
        }
        let supports_effort = self.supports_effort_flag_or_false().await;
        if read_profile_default {
            selection.include_alias(self.model.as_deref());
        }
        // Only a verified profile model can supply its own default.
        if self
            .cmd
            .additional_params
            .as_ref()
            .is_some_and(|args| !args.is_empty())
        {
            // A sanitized catalog proves available IDs, not the launch defaults.
            selection.defaults = RunDefaults::default();
        } else if read_profile_default
            && supports_effort
            && self.effort.is_none()
            && let Some(requested) = self.model.as_deref()
            && let Some(model) = selection.resolved_model_info(Some(requested))
            && !model.reasoning_options.is_empty()
            && Some(model.id.as_str()) != selection.resolved_model(None)
        {
            let id = model.id.clone();
            probe.model = Some(requested.to_owned());
            let selected = probe.read_run_selection(cwd).await.ok();
            selection.defaults = selected
                .map(|read| read.defaults)
                .filter(|defaults| {
                    defaults.model.as_deref().is_some_and(|applied| {
                        selection.resolved_model(Some(applied)) == Some(id.as_str())
                    })
                })
                .unwrap_or_default();
        }
        selection.retain_supported_efforts(supports_effort);
        Ok(selection)
    }

    /// Only resolve the requested model; never enumerate candidate defaults.
    pub async fn discover_selected_model(
        &self,
        cwd: &Path,
        model: &str,
    ) -> Result<json_patch::Patch, ExecutorError> {
        // A default requires the original profile. read_run_selection
        // already declines custom arguments without launching a child.
        let mut probe = self.clone();
        probe.model = Some(model.to_owned());
        probe.effort = None;
        let mut selection = probe.read_run_selection(cwd).await.ok();
        if let Some(selection) = &mut selection {
            selection.retain_supported_efforts(self.supports_effort_flag_or_false().await);
        }
        let mut options = crate::executor_discovery::ExecutorDiscoveredOptions::default();
        super::apply_run_selection(&mut options, selection.as_ref());
        Ok(super::patch::executor_discovered_options(options))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    #[cfg(unix)]
    #[test]
    fn unselected_catalog_preserves_alias_identity_and_native_default() {
        let selection = selection_from_responses(
            json!({"models":[
                {"value":"default","resolvedModel":"model-a"},
                {"value":"opus","resolvedModel":"model-a","supportsEffort":true},
                {"value":"sonnet","resolvedModel":"model-b","supportsEffort":true}
            ]}),
            json!({"applied":{"model":"model-b"}}),
            None,
        );
        assert_eq!(selection.resolved_model(None), Some("model-b"));
        assert_eq!(selection.resolved_model(Some("opus")), Some("model-a"));
        assert_eq!(selection.resolved_model(Some("model-a")), Some("model-a"));
        assert_eq!(selection.resolved_model(Some("unknown")), None);
        assert_eq!(selection.models.len(), 2);
    }

    #[tokio::test]
    async fn next_run_control_probe_and_runtime_arguments_preserve_independent_fields() {
        use std::os::unix::fs::PermissionsExt;

        use crate::executors::provider_adapter::DirectIntent;
        let root = tempfile::tempdir().unwrap();
        let executable = root.path().join("claude-fixture");
        std::fs::write(
            &executable,
            include_str!("../../../../../tests/run-selection/fake-claude.py"),
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        for case in [
            "empty",
            "models-fail",
            "settings-fail",
            "model-missing",
            "effort-missing",
        ] {
            let record = root.path().join(format!("{case}.jsonl"));
            let agent: ClaudeCode =
                serde_json::from_value(json!({"base_command_override":executable,
                "env":{"LVK480_RECORD":record,"LVK480_CASE":case}}))
                .unwrap();
            let before = serde_json::to_value(&agent).unwrap();
            let selection = agent.read_run_selection(root.path()).await.unwrap();
            assert_eq!(
                selection.defaults.model.as_deref(),
                if ["model-missing", "settings-fail"].contains(&case) {
                    None
                } else {
                    Some("astra")
                }
            );
            assert_eq!(
                selection.defaults.reasoning.as_deref(),
                if ["effort-missing", "settings-fail"].contains(&case) {
                    None
                } else {
                    Some("medium")
                }
            );
            if case == "models-fail" {
                assert!(selection.unsupported.is_empty());
            }
            for intent in [DirectIntent::Initial, DirectIntent::Resume] {
                let parts = ClaudeCodeCommandAdapter::new(&agent)
                    .build_for_intent(true, intent, Some("same-conversation"), None)
                    .unwrap();
                let (_, mut args) = parts.into_resolved_passive().await.unwrap();
                args.extend(agent.resolved_run_arguments(&selection));
                assert_eq!(
                    args.iter().filter(|a| a.as_str() == "--model").count(),
                    usize::from(selection.defaults.model.is_some())
                );
                assert_eq!(
                    args.iter().filter(|a| a.as_str() == "--effort").count(),
                    usize::from(selection.defaults.reasoning.is_some())
                );
                if args.iter().any(|a| a == "--resume") {
                    assert!(args.iter().any(|a| a == "same-conversation"));
                }
            }
            assert_eq!(serde_json::to_value(&agent).unwrap(), before);
            for line in std::fs::read_to_string(record).unwrap().lines() {
                let value: Value = serde_json::from_str(line).unwrap();
                let args = value["args"].as_array().unwrap();
                assert!(args.contains(&json!("--no-session-persistence")));
                assert!(args.contains(&json!("--strict-mcp-config")));
                assert!(!args.contains(&json!("--resume")));
            }
        }
        let agent: ClaudeCode = serde_json::from_value(json!({"base_command_override":executable,
            "env":{"LVK480_RECORD":root.path().join("models.jsonl")}}))
        .unwrap();
        let selection = agent.read_run_selection(root.path()).await.unwrap();
        let beta = selection.models.iter().find(|m| m.id == "beta").unwrap();
        assert!(!beta.reasoning_options.iter().any(|r| r.is_default));
        let explicit: ClaudeCode =
            serde_json::from_value(json!({"model":"custom","effort":"high"})).unwrap();
        assert!(explicit.resolved_run_arguments(&selection).is_empty());
    }

    #[test]
    fn discovery_keeps_runtime_arguments_and_rejects_ambiguous_profiles() {
        let mut agent: ClaudeCode = serde_json::from_value(json!({
            "model":"opus", "effort":"high", "additional_params":["--verbose", "--debug"]
        }))
        .unwrap();
        let probe = agent.model_discovery_probe().unwrap();
        assert!(probe.cmd.additional_params.is_none());
        assert!(probe.model.is_none() && probe.effort.is_none());
        let runtime = ClaudeCodeCommandAdapter::new(&agent)
            .build_runtime(true)
            .unwrap()
            .params
            .unwrap();
        assert!(runtime.ends_with(&["--verbose".to_owned(), "--debug".to_owned()]));
        assert!(runtime.windows(2).any(|args| args == ["--model", "opus"]));
        assert!(runtime.windows(2).any(|args| args == ["--effort", "high"]));

        agent.approvals = Some(true);
        assert!(agent.model_discovery_probe().is_err());
        agent.approvals = None;
        agent.require_subscription_login = Some(true);
        assert!(agent.model_discovery_probe().is_err());
        agent.require_subscription_login = None;
        for flag in [
            "--model=other",
            "--effort",
            "--settings",
            "--resume",
            "--fallback-model=other",
        ] {
            agent.cmd.additional_params = Some(vec!["--verbose".into(), flag.into()]);
            assert!(agent.model_discovery_probe().is_err(), "{flag}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn profile_arguments_reach_ui_tools_but_not_model_probes()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;

        use futures::StreamExt;

        use crate::executors::StandardCodingAgentExecutor;

        let root = tempfile::tempdir()?;
        let executable = root.path().join("claude");
        std::fs::write(
            &executable,
            include_str!("../../../../../tests/run-selection/fake-claude.py"),
        )?;
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700))?;
        for args in [
            ["--plugin-dir", "/example"],
            ["--plugin-dir", "/other"],
            ["--append-system-prompt", "test"],
            ["--model", "unverified"],
        ] {
            // Keep cwd, command and environment identical across profiles so
            // only the profile arguments distinguish their cache entries.
            let record = root.path().join("calls.jsonl");
            std::fs::write(&record, "")?;
            let agent: ClaudeCode = serde_json::from_value(json!({
                "base_command_override": executable, "additional_params": args,
                "env": {"LVK480_RECORD": record}
            }))?;
            // Consume the full stream, then verify the cached response too.
            for cached in [false, true] {
                let mut stream = agent.discover_options(Some(root.path()), None, &[]).await?;
                let mut data = json!({"options":null});
                let first = stream.next().await.unwrap();
                json_patch::patch(&mut data, &first)?;
                assert_eq!(data["options"]["loading_agents"], !cached);
                while let Some(patch) = stream.next().await {
                    json_patch::patch(&mut data, &patch)?;
                }
                let options = &data["options"];
                let models = &options["model_selector"]["models"];
                if args[0] == "--model" {
                    assert_eq!(*models, json!(super::super::claude_model_options(true)));
                } else {
                    assert_eq!(models[0]["id"], "astra");
                }
                assert_eq!(
                    options["model_selector"]["agents"][0]["id"],
                    "fixture-agent"
                );
                assert!(
                    options["slash_commands"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|c| c["name"] == "fixture-command")
                );
                assert_eq!(options["skills"][0]["name"], "fixture-skill");
                for (field, name) in [
                    ("slash_commands", "example:profile-command"),
                    ("skills", "example:profile-skill"),
                ] {
                    assert_eq!(
                        options[field]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|row| row["name"] == name),
                        args == ["--plugin-dir", "/example"],
                        "{name} for {args:?}, cached={cached}"
                    );
                }
                for flag in ["loading_agents", "loading_slash_commands", "loading_skills"] {
                    assert_eq!(options[flag], false);
                }
            }
            let selected = agent
                .discover_selected_model(root.path(), "unknown")
                .await?;
            let patch = json!(selected);
            let selector = &patch[0]["value"]["model_selector"];
            assert!(selector["run_defaults"]["model"].is_null());
            assert!(
                !selector["models"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|m| m["id"] == "unknown")
            );
            let calls = std::fs::read_to_string(record)?;
            assert_eq!(
                calls.lines().count(),
                if args[0] == "--model" { 2 } else { 4 },
                "{calls}"
            );
            for line in calls.lines() {
                let call: Value = serde_json::from_str(line)?;
                let argv = call["args"].as_array().unwrap();
                if argv.ends_with(&[json!("--"), json!("/")]) {
                    assert!(argv.ends_with(&[
                        json!(args[0]),
                        json!(args[1]),
                        json!("--"),
                        json!("/")
                    ]));
                } else {
                    assert!(
                        argv == &[json!("--help")]
                            || argv.contains(&json!("--no-session-persistence"))
                    );
                    for arg in args {
                        assert!(!argv.contains(&json!(arg)), "{line}");
                    }
                }
            }
            let runtime = ClaudeCodeCommandAdapter::new(&agent)
                .build_runtime(true)?
                .params
                .unwrap();
            assert!(runtime.ends_with(&args.map(str::to_owned)));
        }
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn next_run_discovery_never_probes_unselected_candidates_even_with_cache() {
        use std::os::unix::fs::PermissionsExt;

        use futures::StreamExt;

        use crate::{
            executor_discovery::ExecutorConfigCacheKey,
            executors::{BaseCodingAgent, StandardCodingAgentExecutor},
        };
        let root = tempfile::tempdir().unwrap();
        let executable = root.path().join("claude");
        std::fs::write(
            &executable,
            include_str!("../../../../../tests/run-selection/fake-claude.py"),
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let record = root.path().join("calls.jsonl");
        let agent: ClaudeCode = serde_json::from_value(json!({"base_command_override":executable,
            "env":{"LVK480_RECORD":record,"LVK480_BETA_DELAY":"2"}}))
        .unwrap();
        for cached in [false, true] {
            if cached {
                let key = ExecutorConfigCacheKey::new(
                    Some(&root.path().to_path_buf()),
                    crate::repo_skills::discovery_cache_key(agent.compute_cmd_key(), &[]),
                    BaseCodingAgent::ClaudeCode,
                );
                crate::executors::utils::executor_options_cache()
                    .put(key, super::super::default_discovered_options(true));
            }
            let started = std::time::Instant::now();
            let mut stream = agent
                .discover_options(Some(root.path()), None, &[])
                .await
                .unwrap();
            let patch = stream.next().await.unwrap();
            let elapsed = started.elapsed();
            let mut data = json!({"options":null});
            json_patch::patch(&mut data, &patch).unwrap();
            assert_eq!(
                data["options"]["model_selector"]["run_defaults"]["model"],
                "astra"
            );
            assert_eq!(
                data["options"]["model_selector"]["run_defaults"]["reasoning"],
                "medium"
            );
            assert!(elapsed < Duration::from_secs(2));
            let calls = std::fs::read_to_string(&record).unwrap();
            // --help is shared across UI and MCP, with a single cold probe.
            assert_eq!(
                calls.lines().filter(|line| line.contains("--help")).count(),
                1
            );
            assert_eq!(calls.lines().count(), if cached { 3 } else { 2 });
            assert!(!calls.contains("beta"));
            eprintln!(
                "first usable cached={cached}: {}ms, total children={}",
                elapsed.as_millis(),
                calls.lines().count()
            );
        }
        let started = std::time::Instant::now();
        let patch = agent
            .discover_selected_model(root.path(), "beta")
            .await
            .unwrap();
        let mut data = json!({"options":null});
        json_patch::patch(&mut data, &patch).unwrap();
        assert_eq!(
            data["options"]["model_selector"]["run_defaults"]["reasoning"],
            "low"
        );
        assert_eq!(std::fs::read_to_string(record).unwrap().lines().count(), 4);
        eprintln!(
            "selected beta: {}ms, total children=4",
            started.elapsed().as_millis()
        );
        for (case, expected) in [
            ("no-effort", None),
            ("models-fail", Some("low")),
            ("effort-missing", None),
            ("settings-fail", None),
        ] {
            let probe: ClaudeCode =
                serde_json::from_value(json!({"base_command_override":executable,
                "env":{"LVK480_RECORD":root.path().join("partial.jsonl"),"LVK480_CASE":case}}))
                .unwrap();
            let patch = probe
                .discover_selected_model(root.path(), "beta")
                .await
                .unwrap();
            let mut data = json!({"options":null});
            json_patch::patch(&mut data, &patch).unwrap();
            assert_eq!(
                data["options"]["model_selector"]["run_defaults"]["reasoning"].as_str(),
                expected
            );
            if case == "models-fail" {
                assert_eq!(data["options"]["model_selector"]["models"], json!([]));
            }
        }
    }

    #[test]
    fn next_run_settings_are_resolved_per_field_without_inventing_capabilities() {
        let init = json!({"models":[
            {"value":"opus","resolvedModel":"opus-real","supportsEffort":true,"supportedEffortLevels":["low","medium"]},
            {"value":"unsupported","supportsEffort":false}, {"value":"unknown"}
        ]});
        let s = selection_from_responses(
            init.clone(),
            json!({"applied":{"model":"opus-real","effort":"medium"}}),
            None,
        );
        assert_eq!(s.defaults.model.as_deref(), Some("opus-real"));
        assert_eq!(
            s.models[0]
                .reasoning_options
                .iter()
                .find(|r| r.is_default)
                .unwrap()
                .id,
            "medium"
        );
        assert_eq!(s.unsupported, vec!["unsupported"]);
        let s = selection_from_responses(
            init,
            json!({"effective":{"effortLevel":"high"},"applied":{"model":"custom"}}),
            None,
        );
        assert_eq!(s.defaults.reasoning.as_deref(), Some("high"));
        assert_eq!(s.defaults.model.as_deref(), Some("custom"));
        let s = selection_from_responses(json!({}), json!({}), None);
        assert!(
            s.defaults.model.is_none()
                && s.defaults.reasoning.is_none()
                && s.unsupported.is_empty()
        );
    }
}
