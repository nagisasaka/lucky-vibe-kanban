//! Git identity checks and immutable initial worker dispatch. No merge planner.
use std::{path::Path, process::Command};

use anyhow::{Context, ensure};
use db::models::integration::{IntegrationRun, IntegrationValidationSuggestion};
use executors::{
    executors::{BaseCodingAgent, provider_adapter::DirectProvider},
    profile::ExecutorConfig,
    provider_policy::direct_provider_capability_snapshot,
    runtime::*,
};
use uuid::Uuid;

pub(super) fn git(root: &Path, args: &[&str]) -> anyhow::Result<String> {
    let result = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()?;
    ensure!(
        result.status.success(),
        "Git operation failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(String::from_utf8(result.stdout)?.trim().to_owned())
}

pub(super) fn require_private_branch(
    root: &Path,
    branch: &str,
    target: &str,
) -> anyhow::Result<()> {
    let expected = format!("refs/heads/{branch}");
    let observed = git(root, &["symbolic-ref", "HEAD"])
        .unwrap_or_else(|error| format!("unavailable: {error}"));
    ensure!(
        expected != target && observed == expected,
        "Auto-merge worktree is not on its private branch; refusing a Git mutation: path={}, expected={}, observed={}, target={}",
        root.display(),
        expected,
        observed,
        target
    );

    Ok(())
}

pub(crate) async fn validation_suggestions(
    pool: &sqlx::SqlitePool,
    repository_id: Uuid,
) -> anyhow::Result<(Option<String>, Vec<IntegrationValidationSuggestion>)> {
    let settings = super::super::integration_validation::read_settings(pool, repository_id).await?;
    let Some(text) = settings.content else {
        return Ok((Some(settings.revision), Vec::new()));
    };
    Ok((
        Some(settings.revision.clone()),
        super::super::integration_validation::parse_commands(&text)?
            .into_iter()
            .map(|command| IntegrationValidationSuggestion {
                command,
                cwd: ".".into(),
                evidence: format!(
                    "repository:{repository_id}:validation-settings:{}",
                    settings.revision
                ),
                environment_requirements: include_str!(
                    "../../../../../assets/instructions/auto-merge/prerequisites.md"
                )
                .trim_end()
                .into(),
            })
            .collect(),
    ))
}

/// Shared UI/MCP input: the immutable dispatch retains this exact text. Full
/// adopted reference material stays in the existing payload, available via get_auto_merge_context.
pub(super) fn worker_content(run: &IntegrationRun) -> String {
    let issues = run
        .payload
        .sources
        .iter()
        .map(|source| {
            source
                .issue_snapshot
                .as_ref()
                .map(|issue| issue.simple_id.clone())
                .unwrap_or_else(|| source.selection.card_id.to_string())
        })
        .collect::<Vec<_>>()
        .join(", ");
    let target = run.target_ref.trim_start_matches("refs/heads/");
    let mut content = include_str!("../../../../../assets/instructions/auto-merge/request.md")
        .trim_end()
        .replace("{issues}", &issues)
        .replace("{target}", target);
    if !run.payload.instructions.is_empty() {
        content.push_str("\n\n");
        content.push_str(&run.payload.instructions);
    }
    content
}

pub(crate) fn require_code_mode(
    config: &ExecutorConfig,
    intent: AgentRunIntent,
) -> anyhow::Result<()> {
    use executors::{
        executors::provider_adapter::resolve_execution_mode, model_selector::PermissionPolicy,
        profile::ExecutionMode,
    };
    ensure!(
        intent != AgentRunIntent::Review
            && resolve_execution_mode(config) == ExecutionMode::Code
            && config.permission_policy != Some(PermissionPolicy::Plan),
        "Auto-merge requires Code mode"
    );
    Ok(())
}

pub(super) fn worker_request(
    run: &IntegrationRun,
    workspace_path: String,
    content: String,
) -> anyhow::Result<AgentRunPortCommand> {
    let config: ExecutorConfig = serde_json::from_value(
        run.payload
            .executor_config
            .clone()
            .context("Missing worker executor")?,
    )?;
    ensure!(
        config.executor == BaseCodingAgent::Codex,
        "Auto-merge requires Codex"
    );
    require_code_mode(&config, AgentRunIntent::Initial)?;
    let provider = DirectProvider::Codex;
    let now = chrono::Utc::now();
    let id = Uuid::new_v4();
    let session_id = run.session_id.context("Missing session")?;
    let workspace = WorkspaceReference {
        workspace_id: run.workspace_id.context("Missing workspace")?,
        mode: WorkspaceMode::IsolatedWorktree,
        path: workspace_path,
    };
    let profile = config.profile_id().cache_key();
    let request = AgentRunRequestEnvelope {
        schema_version: AGENT_REQUEST_SCHEMA_VERSION,
        literal_goal: false,
        payload_version: AGENT_REQUEST_PAYLOAD_VERSION,
        request_id: id,
        idempotency_key: format!("integration:{}:worker:{id}", run.id),
        session_id,
        agent_run_id: id,
        turn_id: Uuid::new_v4(),
        correlation_id: run.id,
        intent: AgentRunIntent::Initial,
        runtime_profile_id: profile.clone(),
        provider_id: provider.id().into(),
        workspace: workspace.clone(),
        input: CanonicalMessage {
            message_id: Uuid::new_v4(),
            role: AgentRuntimeMessageRole::User,
            content,
        },
        created_at: now,
    };
    let attempt = RunAttemptRequest {
        schema_version: AGENT_REQUEST_SCHEMA_VERSION,
        payload_version: AGENT_REQUEST_PAYLOAD_VERSION,
        request_id: id,
        idempotency_key: format!("{}:attempt:1", request.idempotency_key),
        session_id,
        agent_run_id: id,
        turn_id: request.turn_id,
        run_attempt_id: Uuid::new_v4(),
        attempt_number: 1,
        correlation_id: run.id,
        mode: RunAttemptMode::Launch,
        transport: provider.transport(),
        runtime_profile_id: profile.clone(),
        provider_id: provider.id().into(),
        workspace,
        capability_snapshot: direct_provider_capability_snapshot(provider, profile),
        executor_config: config,
        selected_skills: None,
        reset_to_message_id: None,
        provider_session: None,
        created_at: now,
    };
    Ok(AgentRunPortCommand::Create { request, attempt })
}
