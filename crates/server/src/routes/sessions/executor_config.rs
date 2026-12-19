use std::{path::Path, str::FromStr, time::Duration};

use axum::{Extension, extract::State, response::Json};
use db::models::session::Session;
use deployment::Deployment;
use executors::{
    executors::{BaseCodingAgent, CodingAgent, StandardCodingAgentExecutor, codex::resolve_model},
    model_selector::ModelInfo,
    profile::{ExecutorConfig, ExecutorConfigs},
    runtime::ProviderSessionReference,
};
use serde_json::{Value, json};
use sqlx::{SqlitePool, types::Json as SqlJson};
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{DeploymentImpl, error::ApiError};

pub(super) async fn get_executor_config(
    Extension(session): Extension<Session>,
    State(deployment): State<DeploymentImpl>,
) -> Result<Json<ApiResponse<Option<ExecutorConfig>>>, ApiError> {
    let config = read_executor_config(&deployment.db().pool, session.id).await?;
    Ok(Json(ApiResponse::success(config)))
}

/// Read the immutable launch request, not script processes or mutable presets.
pub(crate) async fn read_executor_config(
    pool: &SqlitePool,
    session_id: Uuid,
) -> Result<Option<ExecutorConfig>, ApiError> {
    let config = sqlx::query_scalar::<_, SqlJson<ExecutorConfig>>(
        r#"
        SELECT json_extract(attempt.request_envelope, '$.executor_config')
        FROM agent_run_attempts attempt
        JOIN agent_runs run ON run.id = attempt.agent_run_id
        WHERE run.session_id = ?
        ORDER BY julianday(attempt.created_at) DESC, attempt.rowid DESC
        LIMIT 1
        "#,
    )
    .bind(session_id)
    .fetch_optional(pool)
    .await?;
    if let Some(config) = config {
        return Ok(Some(config.0));
    }

    // Native adoption can bind a session before its first VK run launches.
    let binding = sqlx::query_scalar::<_, SqlJson<ProviderSessionReference>>(
        "SELECT session_reference FROM agent_provider_sessions WHERE session_id = ? LIMIT 1",
    )
    .bind(session_id)
    .fetch_optional(pool)
    .await?;
    binding
        .map(|binding| config_from_binding(&binding.0))
        .transpose()
}

pub(crate) async fn read_execution_settings(
    pool: &SqlitePool,
    session_id: Uuid,
    include_capabilities: bool,
) -> Result<Value, ApiError> {
    let session = Session::find_by_id(pool, session_id)
        .await?
        .ok_or_else(|| ApiError::BadRequest("Session missing".into()))?;
    let config = read_executor_config(pool, session_id).await?;
    let binding = sqlx::query_scalar::<_, SqlJson<ProviderSessionReference>>(
        "SELECT session_reference FROM agent_provider_sessions WHERE session_id=? LIMIT 1",
    )
    .bind(session_id)
    .fetch_optional(pool)
    .await?
    .map(|v| v.0);
    let adopted = binding
        .as_ref()
        .and_then(|b| b.metadata.as_ref())
        .and_then(|m| m.get("source"))
        .and_then(|s| s.as_str())
        == Some("native_adopted");
    let capabilities = if include_capabilities
        && !adopted
        && let Some(config) = &config
    {
        if db::models::workspace_assignment::Assignment::is_remote(pool, session.workspace_id)
            .await?
        {
            Some(remote_next_run_capabilities(pool, session.workspace_id, config).await)
        } else {
            let path: Option<String> =
                sqlx::query_scalar("SELECT container_ref FROM workspaces WHERE id=?")
                    .bind(session.workspace_id)
                    .fetch_one(pool)
                    .await?;
            match path {
                Some(path) => Some(next_run_capabilities(config, Path::new(&path)).await),
                None => None,
            }
        }
    } else {
        None
    };
    Ok(
        json!({"session_id":session_id,"workspace_id":session.workspace_id,
        "executor_config":config,"capabilities":capabilities,
        "native_session_id":binding.as_ref().map(|b| &b.provider_session_id),
        "native_adopted":adopted,"settings_change_allowed":!adopted,
        "settings_change_reason":if adopted {Some("A native-adopted Session allows mode-only switches supported by its provider. To change its runtime profile, model, permissions or selected skills, create a new Session.")} else {None},
        "engine_change_requires_new_session":true,"applies_to":"next_run",
        "provider_settings_verified":false}),
    )
}

/// Advertised values are validated using the same provider discovery as the UI.
/// Provider adoption of these values is only known after an actual launch.
#[derive(Debug, serde::Serialize)]
pub(crate) struct NextRunCapabilities {
    pub models: Vec<ModelInfo>,
    pub execution_modes: Vec<executors::profile::ExecutionMode>,
    pub reasoning_options: Vec<executors::model_selector::ReasoningOption>,
    pub effective_model_id: Option<String>,
    pub reasoning_scope: &'static str,
    pub unavailable_reason: Option<String>,
}

fn empty_capabilities(config: &ExecutorConfig) -> NextRunCapabilities {
    use executors::profile::ExecutionMode;
    let modes = if config.executor == BaseCodingAgent::Codex {
        vec![
            ExecutionMode::Code,
            ExecutionMode::Review,
            ExecutionMode::Plan,
            ExecutionMode::Goal,
        ]
    } else if config.executor == BaseCodingAgent::ClaudeCode {
        vec![ExecutionMode::Code, ExecutionMode::Review]
    } else {
        vec![]
    };
    NextRunCapabilities {
        execution_modes: modes,
        models: vec![],
        reasoning_options: vec![],
        effective_model_id: None,
        reasoning_scope: "selected_model",
        unavailable_reason: None,
    }
}

async fn remote_next_run_capabilities(
    pool: &SqlitePool,
    workspace: Uuid,
    config: &ExecutorConfig,
) -> NextRunCapabilities {
    let mut result = empty_capabilities(config);
    match remote_models(pool, workspace, config).await {
        Ok(live) => {
            result.models = live.models;
            result.effective_model_id = live.effective_model_id;
            if let Some(model) = result
                .models
                .iter()
                .find(|m| Some(&m.id) == result.effective_model_id.as_ref())
            {
                result.reasoning_options = model.reasoning_options.clone();
            }
        }
        Err(_) => result.unavailable_reason = Some("Worker model discovery unavailable".into()),
    }
    result
}

async fn next_run_capabilities(config: &ExecutorConfig, workdir: &Path) -> NextRunCapabilities {
    let mut result = empty_capabilities(config);
    let Some(mut agent) = ExecutorConfigs::get_cached().get_coding_agent(&config.profile_id())
    else {
        result.unavailable_reason = Some(
            "Runtime profile no longer exists; start a new Session with a valid profile".into(),
        );
        return result;
    };
    agent.apply_overrides(config);
    let preset = agent.get_preset_options();
    let model_id = preset.model_id;
    result.effective_model_id = model_id.clone();
    match agent {
        CodingAgent::Codex(codex) => {
            match tokio::time::timeout(
                std::time::Duration::from_secs(30),
                codex.discover_next_run_reasoning(workdir.to_path_buf()),
            )
            .await
            {
                Ok(Ok((models, model, options))) => {
                    result.models = models;
                    result.reasoning_scope = if model.is_some() {
                        "selected_model"
                    } else {
                        "all_advertised_models"
                    };
                    result.effective_model_id = model;
                    result.reasoning_options = options;
                    if result.reasoning_options.is_empty() {
                        result.unavailable_reason = Some("No compatible reasoning options were advertised for the selected model or across live advertised models".into());
                    }
                }
                Ok(Err(_)) => {
                    result.unavailable_reason =
                        Some("Unable to verify Codex model discovery".into())
                }
                Err(_) => {
                    result.unavailable_reason = Some("Codex model discovery timed out".into())
                }
            }
        }
        CodingAgent::ClaudeCode(claude) => {
            match claude
                .discover_model_choices(
                    workdir,
                    model_id.as_deref().as_slice(),
                    config.model_id.is_none(),
                )
                .await
            {
                Ok(selection) => {
                    let model = selection.resolved_model_info(model_id.as_deref());
                    result.effective_model_id = model.map(|entry| entry.id.clone());
                    if let Some(model) = model {
                        result.reasoning_options = model.reasoning_options.clone();
                        if result.reasoning_options.is_empty() {
                            result.unavailable_reason =
                                Some("The selected model advertises no reasoning options".into());
                        }
                    } else {
                        result.unavailable_reason = Some("The effective model cannot be identified in provider discovery; select a model before setting reasoning".into());
                    }
                    result.models = selection.models;
                }
                Err(_) => {
                    result.unavailable_reason =
                        Some("Unable to verify Claude Code model discovery".into());
                }
            }
        }
        #[cfg(feature = "qa-mode")]
        CodingAgent::QaMock(_) => {
            result.unavailable_reason =
                Some("Reasoning overrides are not supported by this provider".into());
        }
    }
    result
}

use executors::host_query::InitialModelCapabilities;

pub(crate) async fn initial_model_capabilities(
    config: &ExecutorConfig,
    workdir: &std::path::Path,
) -> Result<InitialModelCapabilities, ApiError> {
    executors::host_query::initial_model_capabilities(config, workdir)
        .await
        .map_err(|error| ApiError::BadRequest(error.reason.into()))
}

pub(crate) async fn validate_initial_config(
    config: &ExecutorConfig,
    workdir: &std::path::Path,
) -> Result<(), ApiError> {
    config
        .validate_permission_policy()
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    if config.model_id.is_none() && config.reasoning_id.is_none() {
        return Ok(());
    }
    for (name, value) in [
        ("model_id", &config.model_id),
        ("reasoning_id", &config.reasoning_id),
    ] {
        if value
            .as_ref()
            .is_some_and(|v| v.trim().is_empty() || v.trim() != v)
        {
            return Err(ApiError::BadRequest(format!(
                "{name} must be non-empty and have no surrounding whitespace"
            )));
        }
    }
    let capabilities = initial_model_capabilities(config, workdir).await?;
    validate_initial_choices(&capabilities)
}

pub(crate) async fn validate_remote_config(
    pool: &SqlitePool,
    workspace: Uuid,
    config: &ExecutorConfig,
) -> Result<(), ApiError> {
    config
        .validate_permission_policy()
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    if config.model_id.is_none() && config.reasoning_id.is_none() {
        return Ok(());
    }
    validate_initial_choices(&remote_models(pool, workspace, config).await?)
}

async fn remote_models(
    pool: &SqlitePool,
    workspace: Uuid,
    config: &ExecutorConfig,
) -> Result<InitialModelCapabilities, ApiError> {
    use services::services::remote_workspace::{active, target, transport};
    let a = active(pool, workspace)
        .await
        .map_err(crate::routes::workspaces::remote::conflict)?;
    let result = transport::call(pool, &target(&a), "models", json!(config), None, None)
        .await
        .map_err(crate::routes::workspaces::remote::conflict)?;
    if result.to_string().len() > execution_host::MAX_CLI_REPLY_BYTES {
        return Err(ApiError::BadRequest("CLI response too large".into()));
    }
    a.check(pool).await?;
    serde_json::from_value(result).map_err(|e| ApiError::BadRequest(e.to_string()))
}

fn validate_initial_choices(capabilities: &InitialModelCapabilities) -> Result<(), ApiError> {
    let model = capabilities
        .effective_model_id
        .as_ref()
        .and_then(|id| capabilities.models.iter().find(|m| &m.id == id))
        .ok_or_else(|| {
            ApiError::BadRequest(format!(
                "model_id {:?} cannot be verified in provider discovery",
                capabilities.effective_model_id
            ))
        })?;
    if let Some(reasoning) = &capabilities.effective_reasoning_id
        && !model.reasoning_options.iter().any(|r| &r.id == reasoning)
    {
        return Err(ApiError::BadRequest(format!(
            "reasoning_id {reasoning:?} is not available for model {:?}",
            model.id
        )));
    }
    Ok(())
}

pub(crate) async fn apply_next_run_overrides(
    saved: &ExecutorConfig,
    overrides: &executors::profile::NextRunOverrides,
    workdir: &std::path::Path,
) -> Result<ExecutorConfig, ApiError> {
    apply_overrides(saved, overrides, Discovery::Local(workdir)).await
}

pub(crate) async fn apply_remote_overrides(
    pool: &SqlitePool,
    workspace: Uuid,
    saved: &ExecutorConfig,
    overrides: &executors::profile::NextRunOverrides,
) -> Result<ExecutorConfig, ApiError> {
    apply_overrides(saved, overrides, Discovery::Worker(pool, workspace)).await
}

enum Discovery<'a> {
    Local(&'a Path),
    Worker(&'a SqlitePool, Uuid),
}

async fn apply_overrides(
    saved: &ExecutorConfig,
    overrides: &executors::profile::NextRunOverrides,
    discovery: Discovery<'_>,
) -> Result<ExecutorConfig, ApiError> {
    use executors::profile::ExecutionMode;
    let mut config = saved.clone();
    if let Some(mode) = overrides.execution_mode {
        if mode.is_some_and(|m| !m.supported_by(config.executor)) {
            return Err(ApiError::BadRequest(
                "Unsupported execution_mode for this engine. Claude Code supports CODE and REVIEW."
                    .into(),
            ));
        }
        config.execution_mode = mode;
        // Mode reset also discards Goal-only launch options. Goal is still explicit intent.
        if config.execution_mode != Some(ExecutionMode::Goal) {
            config.goal_token_budget = None;
            config.goal_max_concurrent_agents = None;
        }
    }
    if let Some(model) = &overrides.model_id {
        if model
            .as_ref()
            .is_some_and(|id| id.trim().is_empty() || id.trim() != id)
        {
            return Err(ApiError::BadRequest(
                "model_id must be non-empty and have no surrounding whitespace".into(),
            ));
        }
        config.model_id = model.clone();
        if let Some(reasoning) = &overrides.reasoning_id {
            config.reasoning_id = reasoning.clone();
        }
        let explicit_effort = overrides.reasoning_id.as_ref().and_then(Option::as_deref);
        let compare_models = overrides.reasoning_id.is_none()
            && saved.reasoning_id.is_some()
            && saved.model_id != config.model_id;
        if model.is_some() || compare_models || explicit_effort.is_some() {
            let changed = match discovery {
                Discovery::Local(workdir) => {
                    validate_model_override(
                        saved,
                        &config,
                        workdir,
                        compare_models,
                        explicit_effort,
                    )
                    .await?
                }
                Discovery::Worker(pool, workspace) => {
                    let mut probe = config.clone();
                    if compare_models {
                        probe.reasoning_id = None;
                    }
                    let next = remote_models(pool, workspace, &probe).await?;
                    validate_initial_choices(&next)?;
                    compare_models
                        && remote_models(pool, workspace, saved)
                            .await?
                            .effective_model_id
                            != next.effective_model_id
                }
            };
            if changed {
                config.reasoning_id = None;
            }
        }
        return Ok(config);
    }
    if let Some(reasoning) = &overrides.reasoning_id {
        if let Some(value) = reasoning {
            let capabilities = match discovery {
                Discovery::Local(workdir) => next_run_capabilities(&config, workdir).await,
                Discovery::Worker(pool, workspace) => {
                    remote_next_run_capabilities(pool, workspace, &config).await
                }
            };
            validate_reasoning(value, &capabilities)?;
        }
        config.reasoning_id = reasoning.clone();
    }
    Ok(config)
}

async fn validate_model_override(
    saved: &ExecutorConfig,
    next: &ExecutorConfig,
    cwd: &Path,
    compare_models: bool,
    explicit_effort: Option<&str>,
) -> Result<bool, ApiError> {
    let mut agent = ExecutorConfigs::get_cached()
        .get_coding_agent(&next.profile_id())
        .ok_or_else(|| ApiError::BadRequest("Runtime profile does not exist".into()))?;
    let previous = compare_models
        .then(|| {
            let mut old = agent.clone();
            old.apply_overrides(saved);
            old.get_preset_options().model_id
        })
        .flatten();
    agent.apply_overrides(next);
    let preset = agent.get_preset_options();
    if explicit_effort.is_some_and(|effort| preset.reasoning_id.as_deref() != Some(effort)) {
        return Err(ApiError::BadRequest(
            "reasoning_id cannot be applied by the selected provider".into(),
        ));
    }
    let upcoming = preset.model_id;
    let (models, previous, upcoming) = match agent {
        CodingAgent::Codex(codex) => {
            let previous = resolve_model(previous.as_deref()).0;
            let upcoming = resolve_model(upcoming.as_deref()).0;
            let read_default = (compare_models && previous.is_none()) || upcoming.is_none();
            let (models, default) = tokio::time::timeout(
                Duration::from_secs(30),
                codex.discover_model_choices(cwd.to_path_buf(), read_default),
            )
            .await
            .map_err(|_| ApiError::BadRequest("Codex model discovery timed out".into()))?
            .map_err(|_| ApiError::BadRequest("Unable to verify Codex model discovery".into()))?;
            let resolved =
                |value: Option<&str>| value.map(str::to_owned).or_else(|| default.clone());
            (models, resolved(previous), resolved(upcoming))
        }
        CodingAgent::ClaudeCode(claude) => {
            let requested: Vec<_> = [previous.as_deref(), upcoming.as_deref()]
                .into_iter()
                .flatten()
                .collect();
            let selection = claude
                .discover_model_choices(cwd, &requested, false)
                .await
                .map_err(|_| {
                    ApiError::BadRequest("Unable to verify Claude Code model discovery".into())
                })?;
            let previous = selection
                .resolved_model(previous.as_deref())
                .map(str::to_owned);
            let upcoming = selection
                .resolved_model(upcoming.as_deref())
                .map(str::to_owned);
            (selection.models, previous, upcoming)
        }
        #[cfg(feature = "qa-mode")]
        CodingAgent::QaMock(_) => {
            return Err(ApiError::BadRequest(
                "Model discovery is unavailable for this provider".into(),
            ));
        }
    };
    validate_model_change(
        next,
        compare_models,
        explicit_effort,
        &models,
        previous,
        upcoming,
    )
}

fn validate_model_change(
    next: &ExecutorConfig,
    compare_models: bool,
    explicit_effort: Option<&str>,
    models: &[ModelInfo],
    previous: Option<String>,
    upcoming: Option<String>,
) -> Result<bool, ApiError> {
    if next.model_id.is_some() || explicit_effort.is_some() {
        let model = models
            .iter()
            .find(|entry| Some(&entry.id) == upcoming.as_ref())
            .ok_or_else(|| {
                ApiError::BadRequest(format!(
                    "model_id {:?} cannot be verified in provider discovery",
                    next.model_id.as_ref().or(upcoming.as_ref())
                ))
            })?;
        if let Some(effort) = explicit_effort
            && !model
                .reasoning_options
                .iter()
                .any(|option| option.id == effort)
        {
            return Err(ApiError::BadRequest(format!(
                "reasoning_id {effort:?} is not available for model {:?}",
                model.id
            )));
        }
    }
    if compare_models && (previous.is_none() || upcoming.is_none()) {
        return Err(ApiError::BadRequest(
            "The previous and next effective models could not both be verified".into(),
        ));
    }
    Ok(compare_models && previous != upcoming)
}

fn validate_reasoning(value: &str, capabilities: &NextRunCapabilities) -> Result<(), ApiError> {
    if !capabilities
        .reasoning_options
        .iter()
        .any(|option| option.id == value)
    {
        return Err(ApiError::BadRequest(format!(
            "reasoning_id {value:?} is not available for the selected provider/model: {}",
            capabilities
                .unavailable_reason
                .as_deref()
                .unwrap_or("value was not advertised by provider discovery")
        )));
    }
    Ok(())
}

fn config_from_binding(binding: &ProviderSessionReference) -> Result<ExecutorConfig, ApiError> {
    if let Some(config) = binding
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("profile_context"))
        .and_then(|context| context.get("executor_config"))
    {
        return serde_json::from_value(config.clone())
            .map_err(|error| ApiError::Database(sqlx::Error::Decode(Box::new(error))));
    }
    let (executor, variant) = binding.runtime_profile_id.split_once(':').map_or(
        (binding.runtime_profile_id.as_str(), None),
        |(executor, variant)| (executor, Some(variant.to_owned())),
    );
    let executor = BaseCodingAgent::from_str(executor)
        .map_err(|error| ApiError::Database(sqlx::Error::Decode(Box::new(error))))?;
    Ok(ExecutorConfig {
        variant,
        ..ExecutorConfig::new(executor)
    })
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use executors::runtime::PROVIDER_SESSION_REFERENCE_SCHEMA_VERSION;
    use serde_json::json;

    use super::*;

    #[cfg(unix)]
    #[test]
    fn claude_catalog_matches_across_initial_and_next_runs() -> anyhow::Result<()> {
        use std::{fs, os::unix::fs::PermissionsExt};

        // Isolate the process-wide profile cache from other server tests.
        let root = tempfile::tempdir()?;
        let cli = root.path().join("claude");
        fs::write(
            &cli,
            include_str!("../../../../../tests/run-selection/fake-claude.py"),
        )?;
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700))?;
        let profile = |mode| {
            json!({"CLAUDE_CODE": {
                "base_command_override": cli,
                "disable_api_key": true,
                "env": {"LVK480_RECORD": root.path().join("calls.jsonl"), "LVK480_CASE": mode}
            }})
        };
        let custom = |mode, args: &[&str]| {
            let mut result = profile(mode);
            result["CLAUDE_CODE"]["additional_params"] = json!(args);
            result
        };
        let mut beta = profile("catalog");
        beta["CLAUDE_CODE"]["model"] = json!("beta");
        beta["CLAUDE_CODE"]["env"]["LVK480_RECORD"] = json!(root.path().join("beta.jsonl"));
        let mut alias = beta.clone();
        alias["CLAUDE_CODE"]["model"] = json!("opus");
        let mut unconfirmed = beta.clone();
        unconfirmed["CLAUDE_CODE"]["env"]["LVK480_CASE"] = json!("model-missing");
        let profiles = json!({"executors": {"CLAUDE_CODE": {
            "UNCONFIRMED": unconfirmed,
            "VERBOSE": custom("catalog", &["--verbose"]),
            "APPEND": custom("catalog", &["--append-system-prompt", "test"]),
            "PLUGIN": custom("catalog", &["--plugin-dir", "/example"]),
            "PLUGIN_OLD": custom("no-effort", &["--plugin-dir", "/example"]),
            "CONFLICT": custom("catalog", &["--model=other"]),
            "BETA": beta,
            "ALIAS": alias,
            "CATALOG": profile("catalog"),
            "OLD": profile("no-effort"),
            "BROKEN": profile("models-fail"),
            "SUBSCRIPTION_WRAPPER": {"CLAUDE_CODE": {
                "base_command_override": cli,
                "require_subscription_login": true,
                "env": {"LVK480_RECORD": root.path().join("rejected.jsonl")}
            }}
        }}});
        fs::create_dir(root.path().join("data"))?;
        fs::write(root.path().join("data/profiles.json"), profiles.to_string())?;
        let output = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--ignored",
                "--exact",
                "routes::sessions::executor_config::tests::claude_catalog_fixture",
            ])
            .env("LVK_INSTANCE_DIR", root.path())
            .env("ANTHROPIC_API_KEY", "fixture-disabled")
            .output()?;
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!root.path().join("rejected.jsonl").exists());
        for line in fs::read_to_string(root.path().join("calls.jsonl"))?.lines() {
            // The passive protocol itself requires exactly one --verbose.
            assert_eq!(
                line.matches("--verbose").count(),
                usize::from(!line.contains("--help"))
            );
            assert!(
                ![
                    "--model",
                    "--effort",
                    "--append-system-prompt",
                    "--plugin-dir",
                    "/example"
                ]
                .iter()
                .any(|arg| line.contains(arg)),
                "{line}"
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "uses isolated profiles created by claude_catalog_matches_across_initial_and_next_runs"]
    async fn claude_catalog_fixture() -> anyhow::Result<()> {
        use futures_util::StreamExt;

        let root = std::path::PathBuf::from(std::env::var("LVK_INSTANCE_DIR")?);
        let mut config = ExecutorConfig {
            variant: Some("CATALOG".into()),
            ..ExecutorConfig::new(BaseCodingAgent::ClaudeCode)
        };
        // Compare the actual first UI discovery patch with both MCP catalogs.
        for variant in [
            "VERBOSE",
            "CATALOG",
            "OLD",
            "BETA",
            "ALIAS",
            "APPEND",
            "PLUGIN",
            "PLUGIN_OLD",
        ] {
            let profile = ExecutorConfig {
                variant: Some(variant.into()),
                ..ExecutorConfig::new(BaseCodingAgent::ClaudeCode)
            };
            let agent = ExecutorConfigs::get_cached()
                .get_coding_agent(&profile.profile_id())
                .unwrap();
            let mut ui = agent.discover_options(Some(&root), None, &[]).await?;
            let patch = json!(ui.next().await.unwrap());
            let selector = &patch[0]["value"]["model_selector"];
            let initial = initial_model_capabilities(&profile, &root).await?;
            let next = next_run_capabilities(&profile, &root).await;
            assert_eq!(selector["models"], json!(initial.models), "{variant}");
            assert_eq!(selector["models"], json!(next.models), "{variant}");
            if variant == "ALIAS" {
                let alias = initial.models.iter().find(|m| m.id == "opus").unwrap();
                assert_eq!(alias.reasoning_options[0].id, "high");
                assert_eq!(initial.effective_model_id.as_deref(), Some("opus-current"));
                assert_eq!(next.effective_model_id, initial.effective_model_id);
                continue;
            }
            assert_eq!(
                selector["run_defaults"]["model"],
                json!(initial.effective_model_id),
                "{variant}"
            );
            assert_eq!(
                selector["run_defaults"]["reasoning"],
                json!(initial.effective_reasoning_id),
                "{variant}"
            );
            if variant == "BETA" {
                assert_eq!(initial.effective_model_id.as_deref(), Some("beta"));
                assert_eq!(initial.effective_reasoning_id.as_deref(), Some("low"));
            }
            if matches!(variant, "OLD" | "PLUGIN_OLD") {
                assert!(
                    initial
                        .models
                        .iter()
                        .all(|m| m.reasoning_options.is_empty())
                );
                assert!(initial.effective_reasoning_id.is_none());
            }
            if matches!(variant, "VERBOSE" | "APPEND" | "PLUGIN") {
                let opus = initial
                    .models
                    .iter()
                    .find(|m| m.id == "opus-current")
                    .unwrap();
                assert_eq!(opus.reasoning_options.len(), 1);
                assert_eq!(opus.reasoning_options[0].id, "high");
                assert!(initial.models.iter().any(|m| m.id == "beta"));
                assert!(initial.effective_model_id.is_none());
                assert!(initial.effective_reasoning_id.is_none());
                for (id, effort, valid) in [
                    ("beta", "high", true),
                    ("unknown", "high", false),
                    ("opus", "future", false),
                ] {
                    let overrides =
                        serde_json::from_value(json!({"model_id":id,"reasoning_id":effort}))?;
                    assert_eq!(
                        apply_next_run_overrides(&profile, &overrides, &root)
                            .await
                            .is_ok(),
                        valid
                    );
                }
                let mut selected = profile.clone();
                selected.model_id = Some("opus".into());
                let overrides = serde_json::from_value(json!({"reasoning_id":"high"}))?;
                let continued = apply_next_run_overrides(&selected, &overrides, &root).await?;
                selected.reasoning_id = Some("high".into());
                assert_eq!(continued, selected);
                validate_initial_config(&selected, &root).await?;
                for invalid in ["unknown", "unsupported"] {
                    selected.model_id = Some(invalid.into());
                    assert!(validate_initial_config(&selected, &root).await.is_err());
                }
            }
        }
        // The selected settings report an effort but no applied model.
        let unconfirmed = ExecutorConfig {
            variant: Some("UNCONFIRMED".into()),
            ..ExecutorConfig::new(BaseCodingAgent::ClaudeCode)
        };
        let partial = initial_model_capabilities(&unconfirmed, &root).await?;
        assert_eq!(partial.effective_model_id.as_deref(), Some("beta"));
        assert!(partial.effective_reasoning_id.is_none());

        let choices = initial_model_capabilities(&config, &root).await?;
        assert_eq!(choices.effective_model_id.as_deref(), Some("astra"));
        assert_eq!(choices.effective_reasoning_id.as_deref(), Some("medium"));
        assert!(choices.models.iter().any(|model| model.id == "beta"));
        let next = next_run_capabilities(&config, &root).await;
        assert_eq!(json!(choices.models), json!(next.models));
        for (id, effort, valid) in [
            ("beta", "high", true),
            ("claude-fable-5-2", "high", true),
            ("opus", "high", true),
            ("opus-current", "high", true),
            ("opus", "low", false),
            ("opus", "future", false),
            ("unsupported", "high", false),
            ("unknown", "high", false),
            ("beta", "max", false),
        ] {
            let overrides = serde_json::from_value(json!({"model_id":id, "reasoning_id":effort}))?;
            let updated = apply_next_run_overrides(&config, &overrides, &root).await;
            assert_eq!(updated.is_ok(), valid, "{id} / {effort}");
            let mut selected = config.clone();
            selected.model_id = Some(id.into());
            let reasoning = serde_json::from_value(json!({"reasoning_id":effort}))?;
            assert_eq!(
                apply_next_run_overrides(&selected, &reasoning, &root)
                    .await
                    .is_ok(),
                valid,
                "{id} / {effort}"
            );
            selected.reasoning_id = Some(effort.into());
            assert_eq!(
                validate_initial_config(&selected, &root).await.is_ok(),
                valid,
                "{id} / {effort}"
            );
            if valid {
                assert_eq!(updated?, selected);
            }
        }
        config.reasoning_id = Some("high".into());
        validate_initial_config(&config, &root).await?;
        config.variant = Some("OLD".into());
        assert!(validate_initial_config(&config, &root).await.is_err());
        assert!(
            next_run_capabilities(&config, &root)
                .await
                .reasoning_options
                .is_empty()
        );
        for profile in ["BROKEN", "CONFLICT", "SUBSCRIPTION_WRAPPER"] {
            config.variant = Some(profile.into());
            assert!(initial_model_capabilities(&config, &root).await.is_err());
        }
        config.reasoning_id = None;
        validate_initial_config(&config, &root).await?;
        Ok(())
    }

    #[test]
    fn initial_choices_validate_effective_model_and_reasoning() {
        use executors::model_selector::{ModelInfo, ReasoningOption};
        let mut choices = InitialModelCapabilities {
            models: vec![ModelInfo {
                id: "model-a".into(),
                name: "A".into(),
                provider_id: None,
                reasoning_options: ReasoningOption::from_names(["low", "high"]),
            }],
            effective_model_id: Some("model-a".into()),
            effective_reasoning_id: Some("low".into()),
        };
        assert!(validate_initial_choices(&choices).is_ok());
        choices.effective_reasoning_id = Some("ultra".into());
        assert!(validate_initial_choices(&choices).is_err());
        choices.effective_reasoning_id = None;
        choices.effective_model_id = Some("missing".into());
        assert!(validate_initial_choices(&choices).is_err());
        choices.effective_model_id = None;
        assert!(validate_initial_choices(&choices).is_err());
    }

    #[tokio::test]
    async fn next_run_override_preserves_unrelated_fields_and_clears_goal_only_options() {
        use executors::profile::{ExecutionMode, NextRunOverrides};
        let saved = ExecutorConfig {
            model_id: Some("custom-model".into()),
            variant: Some("CUSTOM".into()),
            reasoning_id: Some("high".into()),
            permission_policy: Some(executors::model_selector::PermissionPolicy::Supervised),
            execution_mode: Some(ExecutionMode::Goal),
            goal_token_budget: Some(5000),
            goal_max_concurrent_agents: Some(0),
            ..ExecutorConfig::new(BaseCodingAgent::Codex)
        };
        let path = std::path::Path::new(".");
        assert_eq!(
            apply_next_run_overrides(&saved, &NextRunOverrides::default(), path)
                .await
                .unwrap(),
            saved
        );
        for mode in [ExecutionMode::Review, ExecutionMode::Code] {
            let overrides = NextRunOverrides {
                execution_mode: Some(Some(mode)),
                ..Default::default()
            };
            let actual = apply_next_run_overrides(&saved, &overrides, path)
                .await
                .unwrap();
            let mut expected = saved.clone();
            expected.execution_mode = Some(mode);
            expected.goal_token_budget = None;
            expected.goal_max_concurrent_agents = None;
            assert_eq!(actual, expected);
        }
        let overrides: NextRunOverrides =
            serde_json::from_value(json!({"reasoning_id":null})).unwrap();
        let actual = apply_next_run_overrides(&saved, &overrides, path)
            .await
            .unwrap();
        let mut expected = saved.clone();
        expected.reasoning_id = None;
        assert_eq!(actual, expected);
        let overrides: NextRunOverrides =
            serde_json::from_value(json!({"execution_mode":null})).unwrap();
        let actual = apply_next_run_overrides(&saved, &overrides, path)
            .await
            .unwrap();
        assert_eq!(actual.execution_mode, None);
        assert_eq!(actual.goal_token_budget, None);
        assert_eq!(actual.reasoning_id, saved.reasoning_id);
    }

    #[tokio::test]
    async fn unsupported_provider_mode_is_rejected() {
        use executors::profile::NextRunOverrides;
        let overrides: NextRunOverrides =
            serde_json::from_value(json!({"execution_mode":"plan"})).unwrap();
        assert!(
            apply_next_run_overrides(
                &ExecutorConfig::new(BaseCodingAgent::ClaudeCode),
                &overrides,
                std::path::Path::new(".")
            )
            .await
            .is_err()
        );
    }

    #[test]
    fn model_change_compares_effective_ids_and_checks_only_explicit_effort() {
        let mut next = ExecutorConfig::new(BaseCodingAgent::Codex);
        next.model_id = Some("new-fast".into());
        let models = vec![ModelInfo {
            id: "new".into(),
            name: "New".into(),
            provider_id: None,
            reasoning_options: executors::model_selector::ReasoningOption::from_names(["high"]),
        }];
        let validate = |old: Option<&str>, effort, upcoming: Option<&str>| {
            validate_model_change(
                &next,
                true,
                effort,
                &models,
                old.map(str::to_owned),
                upcoming.map(str::to_owned),
            )
        };
        assert!(validate(Some("old"), None, Some("new")).unwrap());
        assert!(!validate(Some("new"), None, Some("new")).unwrap());
        assert!(validate(Some("old"), Some("high"), Some("new")).unwrap());
        assert!(validate(Some("old"), Some("ultra"), Some("new")).is_err());
        assert!(validate(Some("old"), None, Some("unknown")).is_err());
        assert!(validate(None, None, Some("new")).is_err());
    }

    #[tokio::test]
    async fn clearing_overrides_with_no_model_comparison_needs_no_provider() {
        let saved = ExecutorConfig {
            variant: Some("MISSING_PROFILE".into()),
            model_id: Some("old".into()),
            ..ExecutorConfig::new(BaseCodingAgent::Codex)
        };
        let config = apply_next_run_overrides(
            &saved,
            &serde_json::from_value(json!({"model_id":null})).unwrap(),
            Path::new("/no-cwd"),
        )
        .await
        .unwrap();
        assert!(config.model_id.is_none() && config.reasoning_id.is_none());
    }

    #[test]
    fn reasoning_values_must_be_advertised_for_effective_model() {
        let mut capabilities = NextRunCapabilities {
            execution_modes: vec![],
            models: vec![],
            reasoning_options: executors::model_selector::ReasoningOption::from_names([
                "high", "max",
            ]),
            effective_model_id: Some("model".into()),
            reasoning_scope: "selected_model",
            unavailable_reason: None,
        };
        assert!(validate_reasoning("max", &capabilities).is_ok());
        assert!(validate_reasoning("ultra", &capabilities).is_err());
        assert!(validate_reasoning("", &capabilities).is_err());
        capabilities.reasoning_options.clear();
        capabilities.unavailable_reason = Some("CLI does not support --effort".into());
        assert!(validate_reasoning("high", &capabilities).is_err());
    }

    fn binding(profile: &str) -> ProviderSessionReference {
        ProviderSessionReference {
            schema_version: PROVIDER_SESSION_REFERENCE_SCHEMA_VERSION,
            provider_id: "codex".into(),
            runtime_profile_id: profile.into(),
            provider_session_id: "native-session".into(),
            observed_at: Utc::now(),
            metadata: None,
        }
    }

    #[test]
    fn native_binding_preserves_profile_and_adoption_overrides() {
        let mut reference = binding("CODEX:PLAN");
        assert_eq!(
            config_from_binding(&reference).unwrap().variant.as_deref(),
            Some("PLAN")
        );
        let config = ExecutorConfig {
            variant: Some("PLAN".into()),
            model_id: Some("provider/custom/model".into()),
            agent_id: Some("plan".into()),
            reasoning_id: Some("high".into()),
            ..ExecutorConfig::new(BaseCodingAgent::Codex)
        };
        reference.metadata = Some(json!({"profile_context": {"executor_config": config}}));
        assert_eq!(config_from_binding(&reference).unwrap(), config);
        assert!(config_from_binding(&binding("UNKNOWN:PLAN")).is_err());
    }

    #[tokio::test]
    async fn empty_session_does_not_borrow_another_sessions_binding() {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_runs (id BLOB, session_id BLOB);
             CREATE TABLE agent_run_attempts (agent_run_id BLOB, request_envelope TEXT, created_at TEXT);
             CREATE TABLE agent_provider_sessions (session_id BLOB, session_reference TEXT);",
        ).execute(&pool).await.unwrap();
        let owner = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_provider_sessions VALUES (?, ?)")
            .bind(owner)
            .bind(SqlJson(binding("CODEX:PLAN")))
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            read_executor_config(&pool, Uuid::new_v4())
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            read_executor_config(&pool, owner)
                .await
                .unwrap()
                .unwrap()
                .variant
                .as_deref(),
            Some("PLAN")
        );
    }

    #[tokio::test]
    async fn next_run_mode_and_reset_survive_immutable_launch_readback() {
        use executors::profile::{ExecutionMode, NextRunOverrides};
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_runs (id BLOB, session_id BLOB);
             CREATE TABLE agent_run_attempts (agent_run_id BLOB, request_envelope TEXT, created_at TEXT);
             CREATE TABLE agent_provider_sessions (session_id BLOB, session_reference TEXT);",
        ).execute(&pool).await.unwrap();
        let session = Uuid::new_v4();
        let run = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_runs VALUES (?, ?)")
            .bind(run)
            .bind(session)
            .execute(&pool)
            .await
            .unwrap();
        let mut saved = ExecutorConfig {
            execution_mode: Some(ExecutionMode::Review),
            reasoning_id: Some("high".into()),
            model_id: Some("custom-model".into()),
            ..ExecutorConfig::new(BaseCodingAgent::Codex)
        };
        for (date, input) in [
            ("2026-11-06T01:00:00Z", json!({"execution_mode":"code"})),
            (
                "2026-11-06T02:00:00Z",
                json!({"execution_mode":null,"reasoning_id":null}),
            ),
        ] {
            let overrides: NextRunOverrides = serde_json::from_value(input).unwrap();
            let expected = apply_next_run_overrides(&saved, &overrides, std::path::Path::new("."))
                .await
                .unwrap();
            sqlx::query("INSERT INTO agent_run_attempts VALUES (?, ?, ?)")
                .bind(run)
                .bind(SqlJson(json!({"executor_config":expected})))
                .bind(date)
                .execute(&pool)
                .await
                .unwrap();
            let restored = read_executor_config(&pool, session).await.unwrap().unwrap();
            assert_eq!(restored, expected);
            assert_eq!(restored.model_id.as_deref(), Some("custom-model"));
            saved = restored;
        }
        assert_eq!(saved.execution_mode, None);
        assert_eq!(saved.reasoning_id, None);
    }

    #[tokio::test]
    async fn latest_attempt_restores_all_overrides_and_respects_session_boundary() {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_runs (id BLOB, session_id BLOB);
             CREATE TABLE agent_run_attempts (agent_run_id BLOB, request_envelope TEXT, created_at TEXT);
             CREATE TABLE agent_provider_sessions (session_id BLOB, session_reference TEXT);",
        ).execute(&pool).await.unwrap();
        let session_id = Uuid::new_v4();
        let run_id = Uuid::new_v4();
        let sibling_run_id = Uuid::new_v4();
        for (run, session) in [(run_id, session_id), (sibling_run_id, Uuid::new_v4())] {
            sqlx::query("INSERT INTO agent_runs VALUES (?, ?)")
                .bind(run)
                .bind(session)
                .execute(&pool)
                .await
                .unwrap();
        }
        let expected = ExecutorConfig {
            variant: Some("PLAN".into()),
            model_id: Some("provider/model:latest".into()),
            agent_id: Some("plan".into()),
            reasoning_id: Some("high".into()),
            permission_policy: Some(executors::model_selector::PermissionPolicy::Supervised),
            execution_mode: Some(executors::profile::ExecutionMode::Review),
            goal_token_budget: Some(123456),
            goal_max_concurrent_agents: Some(0),
            ..ExecutorConfig::new(BaseCodingAgent::Codex)
        };
        // Mixed SQLite/RFC3339 dates must order by time, not their separator.
        for (run, date, config) in [
            (
                run_id,
                "2026-09-07T09:00:00Z",
                ExecutorConfig::new(BaseCodingAgent::Codex),
            ),
            (run_id, "2026-09-07 10:00:00", expected.clone()),
            (
                sibling_run_id,
                "2026-09-07T11:00:00Z",
                ExecutorConfig::new(BaseCodingAgent::ClaudeCode),
            ),
        ] {
            sqlx::query("INSERT INTO agent_run_attempts VALUES (?, ?, ?)")
                .bind(run)
                .bind(SqlJson(json!({"executor_config": config})))
                .bind(date)
                .execute(&pool)
                .await
                .unwrap();
        }
        assert_eq!(
            read_executor_config(&pool, session_id).await.unwrap(),
            Some(expected)
        );
        // A malformed latest snapshot is an error, never fallback to an older run/default.
        sqlx::query("INSERT INTO agent_run_attempts VALUES (?, ?, '2026-09-07T12:00:00Z')")
            .bind(run_id)
            .bind("{}")
            .execute(&pool)
            .await
            .unwrap();
        assert!(read_executor_config(&pool, session_id).await.is_err());
    }
}
