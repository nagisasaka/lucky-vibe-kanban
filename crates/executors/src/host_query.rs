//! On-demand execution-host information. No paths, profiles, prompts, or
//! native session identifiers can be supplied by the host-query peer.
use std::{io, path::Path, process::Stdio, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{io::AsyncReadExt, process::Command};
use workspace_utils::command_ext::GroupSpawnNoWindowExt;

use crate::{
    account_usage::Provider,
    command::{self, CommandBuilder},
    env::{ExecutionEnv, RepoContext},
    executors::{BaseCodingAgent, CodingAgent, ExecutorError, StandardCodingAgentExecutor},
    profile::{ExecutorConfig, ExecutorConfigs, ExecutorProfileId},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Query {
    Status,
    Models {
        engine: Provider,
    },
    Usage {
        engine: Provider,
        #[serde(default)]
        include_usage: bool,
    },
}

impl Provider {
    pub fn profile_id(&self) -> ExecutorProfileId {
        ExecutorProfileId::new(match self {
            Self::Codex => BaseCodingAgent::Codex,
            Self::ClaudeCode => BaseCodingAgent::ClaudeCode,
        })
    }
}

const UPDATE: &str =
    "This feature is unsupported. Check the selected profile and update the provider CLI.";

pub async fn query(request: Query) -> Value {
    let profiles = ExecutorConfigs::get_cached();
    match request {
        Query::Status => {
            let (codex, claude) = tokio::join!(
                status(profiles.get_coding_agent(&Provider::Codex.profile_id())),
                status(profiles.get_coding_agent(&Provider::ClaudeCode.profile_id())),
            );
            json!({"codex":codex, "claude_code":claude})
        }
        Query::Models { engine } => {
            let Ok(directory) = tempfile::tempdir() else {
                return json!({"status":"unavailable", "reason":"Unable to prepare a neutral directory"});
            };
            let config = ExecutorConfig::new(engine.profile_id().executor);
            match initial_model_capabilities(&config, directory.path()).await {
                Ok(result) => json!(result),
                Err(error) => {
                    json!({"status":error.status, "reason":if error.status == "unsupported" { UPDATE } else { error.reason }})
                }
            }
        }
        Query::Usage {
            engine,
            include_usage,
        } => {
            let Some(agent) = profiles.get_coding_agent(&engine.profile_id()) else {
                return json!({"status":"unavailable", "reason":"Provider profile unavailable"});
            };
            if let Err(error) = launcher(&agent).await {
                return json!({"status":classify(&error), "reason":"Could not locate the provider CLI"});
            }
            // The Claude adapter's short-lived session is never account usage.
            let no_summary = matches!(engine, Provider::ClaudeCode) && include_usage;
            let mut usage = read_usage(
                agent,
                engine,
                include_usage && !no_summary,
                None,
                "worker_default",
            )
            .await;
            for key in ["/result", "/result/quota", "/result/usage"] {
                if let Some(item) = usage.pointer_mut(key)
                    && item["status"] == "unsupported"
                {
                    item["update_hint"] = json!(UPDATE);
                }
            }
            if no_summary {
                usage["result"]["usage"] = json!({"status":"unsupported", "reason":"The provider does not expose cumulative account usage on the passive connection", "data":null});
            }
            usage
        }
    }
}

// Project only public version numbers. Never report a complete stdout line.
fn version_number(output: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(output).ok()?.trim();
    let number = text
        .strip_prefix("codex-cli ")
        .unwrap_or(text)
        .split_whitespace()
        .next()?;
    if number.len() > 64
        || number.split('.').count() != 3
        || !number.split('.').all(|n| n.parse::<u32>().is_ok())
    {
        return None;
    }
    Some(number.to_owned())
}

fn classify(error: &ExecutorError) -> &'static str {
    match error {
        ExecutorError::ExecutableNotFound { .. } => "not_installed",
        ExecutorError::AuthRequired(_) => "unauthenticated",
        ExecutorError::Io(e) if e.kind() == io::ErrorKind::Unsupported => "unsupported",
        _ => "unavailable",
    }
}

// Use the same passive resolution as the provider control channels. Missing
// executables must not source a shell profile or inspect credential files.
async fn launcher(
    agent: &CodingAgent,
) -> Result<(&'static str, &command::CmdOverrides, bool), ExecutorError> {
    let (base, cmd, unsupported) = match agent {
        CodingAgent::ClaudeCode(a) => (
            command::CLAUDE_DEFAULT_BASE_COMMAND,
            &a.cmd,
            a.claude_code_router == Some(true) || a.validate_subscription_profile().is_err(),
        ),
        CodingAgent::Codex(a) => (
            command::CODEX_DEFAULT_BASE_COMMAND,
            &a.cmd,
            a.oss == Some(true),
        ),
        #[cfg(feature = "qa-mode")]
        CodingAgent::QaMock(_) => {
            return Err(ExecutorError::InvalidInput("Unsupported provider".into()));
        }
    };
    command::apply_overrides(CommandBuilder::new(base), cmd)?
        .build_initial()?
        .into_resolved_passive()
        .await?;
    Ok((base, cmd, unsupported))
}

async fn status(agent: Option<CodingAgent>) -> Value {
    let unavailable = || json!({"installed":null, "version":null, "authentication":"unavailable"});
    let Some(agent) = agent else {
        return unavailable();
    };
    let (base, cmd, unsupported) = match launcher(&agent).await {
        Ok(launcher) => launcher,
        Err(ExecutorError::ExecutableNotFound { .. }) => {
            return json!({"installed":false,"version":null,"authentication":"not_installed"});
        }
        Err(_) => return unavailable(),
    };
    if unsupported || !command::supports_passive_launcher(cmd) {
        return json!({"installed":true,"version":null,"authentication":"unsupported","reason":UPDATE});
    }
    let Ok(dir) = tempfile::tempdir() else {
        return unavailable();
    };
    let version = metadata_probe(
        CommandBuilder::new(base).params(["--version"]),
        cmd,
        dir.path(),
    )
    .await
    .ok()
    .and_then(|(exit, text)| exit.success().then(|| version_number(&text)).flatten());
    let auth = match agent {
        CodingAgent::Codex(agent) => agent.authentication_status().await,
        CodingAgent::ClaudeCode(agent) => agent.authentication_status(dir.path()).await,
        #[cfg(feature = "qa-mode")]
        CodingAgent::QaMock(_) => return unavailable(),
    };
    let authentication = match auth {
        Ok(true) => "authenticated",
        Ok(false) => "unauthenticated",
        Err(error) => classify(&error),
    };
    let mut result = json!({"installed":true,"version":version,"authentication":authentication});
    if authentication == "unsupported" {
        result["reason"] = json!(UPDATE);
    }
    result
}

/// CLI metadata only. A caller dropping the request cannot drop ownership
/// before the bounded read and process-group cleanup finish.
pub(crate) async fn metadata_probe(
    builder: CommandBuilder,
    profile: &command::CmdOverrides,
    dir: &Path,
) -> Result<(std::process::ExitStatus, Vec<u8>), ExecutorError> {
    let (program, args) = command::apply_overrides(builder, profile)?
        .build_initial()?
        .into_resolved_passive()
        .await?;
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    ExecutionEnv::new(RepoContext::default())
        .with_profile(profile)
        .apply_to_command(&mut command);
    tokio::spawn(async move {
        let mut child = command.group_spawn_no_window()?;
        let mut owner = match workspace_utils::process::OwnedProcessGroup::capture(
            &mut child,
            "agent-metadata",
        ) {
            Ok(owner) => owner,
            Err(error) => {
                let _ = workspace_utils::process::kill_process_group(&mut child).await;
                return Err(error);
            }
        };
        let read = async {
            let stdout = child
                .inner()
                .stdout
                .take()
                .ok_or_else(|| io::Error::other("Missing metadata output"))?;
            let mut data = Vec::new();
            stdout.take(16 * 1024).read_to_end(&mut data).await?;
            Ok((owner.wait(&mut child).await?, data))
        };
        let result = tokio::time::timeout(Duration::from_secs(10), read).await;
        owner.terminate(&mut child).await?;
        result.map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "CLI metadata timed out"))?
    })
    .await
    .map_err(io::Error::other)?
    .map_err(ExecutorError::Io)
}

#[derive(Debug)]
pub struct DiscoveryError {
    status: &'static str,
    pub reason: &'static str,
}

impl DiscoveryError {
    fn unavailable(reason: &'static str) -> Self {
        Self {
            status: "unavailable",
            reason,
        }
    }
}

/// Live initial-session choices, including configured provider defaults. These
/// are launch inputs, not evidence of what a provider subsequently used.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct InitialModelCapabilities {
    pub models: Vec<crate::model_selector::ModelInfo>,
    pub effective_model_id: Option<String>,
    pub effective_reasoning_id: Option<String>,
}

pub async fn initial_model_capabilities(
    config: &ExecutorConfig,
    workdir: &std::path::Path,
) -> Result<InitialModelCapabilities, DiscoveryError> {
    let mut agent = ExecutorConfigs::get_cached()
        .get_coding_agent(&config.profile_id())
        .ok_or_else(|| DiscoveryError::unavailable("Runtime profile does not exist"))?;
    agent.apply_overrides(config);
    let preset = agent.get_preset_options();
    // The provider adapters may ignore values they cannot parse. Never report
    // such an override as accepted merely because discovery advertises it.
    if config
        .reasoning_id
        .as_ref()
        .is_some_and(|v| preset.reasoning_id.as_ref() != Some(v))
    {
        return Err(DiscoveryError::unavailable(
            "reasoning_id cannot be applied by the selected provider",
        ));
    }
    let (models, model, reasoning) = match agent {
        CodingAgent::Codex(codex) => tokio::time::timeout(
            Duration::from_secs(30),
            codex.discover_initial_models(workdir.to_path_buf()),
        )
        .await
        .map_err(|_| DiscoveryError::unavailable("Codex model discovery timed out"))?
        .map_err(|err| DiscoveryError {
            status: classify(&err),
            reason: "Unable to verify Codex model discovery",
        })?,
        CodingAgent::ClaudeCode(claude) => {
            let selection = claude
                .discover_model_choices(
                    workdir,
                    preset.model_id.as_deref().as_slice(),
                    config.model_id.is_none(),
                )
                .await
                .map_err(|err| DiscoveryError {
                    status: classify(&err),
                    reason: "Unable to verify Claude Code model discovery",
                })?;
            // Resolve aliases for comparison only. Keep the requested ID in
            // the launch config and never borrow another model's default effort.
            let selected = selection.resolved_model_info(preset.model_id.as_deref());
            let model = selected.map(|entry| entry.id.clone());
            let reasoning = preset.reasoning_id.or_else(|| {
                selected?
                    .reasoning_options
                    .iter()
                    .find(|option| option.is_default)
                    .map(|option| option.id.clone())
            });
            (selection.models, model, reasoning)
        }
        #[cfg(feature = "qa-mode")]
        CodingAgent::QaMock(_) => {
            return Err(DiscoveryError::unavailable(
                "Model discovery is unavailable for this provider",
            ));
        }
    };
    Ok(InitialModelCapabilities {
        models,
        effective_model_id: model,
        effective_reasoning_id: reasoning,
    })
}

/// Call only after the host has authorized the provider-account read and
/// resolved any existing native session. The Worker never receives a session.
pub async fn read_usage(
    agent: CodingAgent,
    engine: Provider,
    include_usage: bool,
    native_id: Option<String>,
    context: &str,
) -> Value {
    let scope = if native_id.is_some() {
        "account_quota_and_existing_session_usage"
    } else {
        "account"
    };
    let result = match agent {
        CodingAgent::Codex(agent) => agent.read_account(native_id, include_usage).await,
        CodingAgent::ClaudeCode(agent) => {
            agent
                .read_account_usage(native_id.is_some(), include_usage)
                .await
        }
        #[cfg(feature = "qa-mode")]
        CodingAgent::QaMock(_) => {
            return json!({"status":"unsupported","reason":"Provider profile mismatch"});
        }
    };
    json!({"provider":engine,"account_context":context,"scope":scope,"source":"official_cli_control","result":result,"semantics":{"observedAt":"time observed, not provider accounting time or immediate posting guarantee","quota":"account scope; never summed across workers","usage":"cumulative provider snapshot, not added to Workspace tokens; parent/child inclusion unknown","money":"provider estimates; micros are millionths; not subscription invoice amounts","remaining":"if displayed, derived as 100 minus matching usedPercent"}})
}
#[cfg(all(test, target_os = "linux"))]
mod tests;
