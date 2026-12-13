//! Keep the native Goal objective independent of the linked Issue context.
use std::borrow::Cow;

use db::models::requests::{CreateAndStartWorkspaceRequest, LinkedIssueInfo};
use executors::{
    executors::{
        BaseCodingAgent,
        codex::slash_commands::CodexSlashCommand,
        provider_adapter::{
            DirectIntent, DirectProvider, memory_source_completion_allowed, resolve_execution_mode,
            saved_issue_description_for_prompt, validate_goal_prompt,
        },
    },
    profile::{ExecutionMode, ExecutorConfig},
};
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::error::ApiError;

const STANDARD_OBJECTIVE: &str =
    include_str!("../../../../assets/instructions/workspace/default-goal.md");

#[derive(sqlx::FromRow)]
pub(crate) struct IssueLaunchSpec {
    pub project_id: Uuid,
    pub issue_id: Uuid,
    pub title: String,
    pub description: Option<String>,
    pub acceptance_criteria: Option<String>,
    pub revision: String,
}

impl IssueLaunchSpec {
    pub(crate) async fn read(pool: &SqlitePool, issue_id: Uuid) -> Result<Self, ApiError> {
        // Read the selected specification and its admission token in one query.
        sqlx::query_as(
            "SELECT i.project_id, i.id AS issue_id, i.title, v.description, v.acceptance_criteria, \
             i.updated_at AS revision \
             FROM local_issues i JOIN issue_versions v \
             ON v.id=i.current_version_id AND v.issue_id=i.id WHERE i.id=?",
        )
        .bind(issue_id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| ApiError::BadRequest("Issue or its current version was not found".into()))
    }

    pub(crate) fn require_project(&self, link: &LinkedIssueInfo) -> Result<(), ApiError> {
        if self.project_id != link.remote_project_id {
            return Err(ApiError::BadRequest("Issue is outside this Project".into()));
        }
        Ok(())
    }

    pub(crate) fn saved_prompt(&self, config: &ExecutorConfig) -> String {
        let body = self.description.as_deref().unwrap_or_default();
        let body = if DirectProvider::from_base_agent(config.executor).is_some_and(|provider| {
            memory_source_completion_allowed(provider, DirectIntent::Initial, config, body)
        }) {
            Cow::Owned(saved_issue_description_for_prompt(body))
        } else {
            Cow::Borrowed(body)
        };
        let mut prompt = String::new();
        let title = self.title.trim();
        // The saved title is Issue text, even when it starts with a slash command.
        if title.starts_with('/') {
            prompt.push_str("# ");
        }
        prompt.push_str(title);
        if !body.trim().is_empty() {
            prompt.push_str("\n\n");
            prompt.push_str(&body);
        }
        if let Some(criteria) = self
            .acceptance_criteria
            .as_deref()
            .filter(|text| !text.trim().is_empty())
        {
            prompt.push_str("\n\n## Acceptance Criteria\n\n");
            prompt.push_str(criteria);
        }
        prompt
    }

    pub(crate) fn workspace_prompt(
        &self,
        config: &ExecutorConfig,
        prompt: &str,
        use_saved: bool,
    ) -> Result<String, ApiError> {
        if use_saved {
            return if is_goal(config) {
                Self::objective(config, None)
            } else {
                Ok(self.saved_prompt(config))
            };
        }
        let is_command = if config.executor == BaseCodingAgent::Codex {
            CodexSlashCommand::parse(prompt).is_some()
        } else {
            prompt.trim_start().starts_with('/')
        };
        if is_command {
            return Ok(prompt.to_owned());
        }
        let supplied = (!prompt.trim().is_empty()).then_some(prompt);
        if is_goal(config) {
            return Self::objective(config, supplied);
        }
        Ok(prompt.to_owned())
    }

    pub(crate) fn objective(
        config: &ExecutorConfig,
        supplied: Option<&str>,
    ) -> Result<String, ApiError> {
        check_explicit_mode(config, supplied)?;
        let objective = supplied.unwrap_or(STANDARD_OBJECTIVE.trim_end()).to_owned();
        validate_goal_prompt(config, &objective, supplied)
            .map_err(|error| ApiError::BadRequest(error.to_string()))?;
        Ok(objective)
    }
}

pub(crate) fn is_goal(config: &ExecutorConfig) -> bool {
    config.executor == BaseCodingAgent::Codex
        && resolve_execution_mode(config) == ExecutionMode::Goal
}

pub(crate) async fn prepare_workspace_prompt(
    pool: &SqlitePool,
    payload: &mut CreateAndStartWorkspaceRequest,
) -> Result<(), ApiError> {
    let initial = payload
        .resume_session_id
        .as_deref()
        .is_none_or(|id| id.trim().is_empty());
    let use_saved = payload.use_saved_issue_prompt == Some(true);
    if use_saved && (!initial || payload.linked_issue.is_none()) {
        return Err(ApiError::BadRequest(
            "use_saved_issue_prompt requires a new Workspace linked to an Issue".into(),
        ));
    }
    if initial && let Some(link) = &payload.linked_issue {
        let issue = IssueLaunchSpec::read(pool, link.issue_id).await?;
        issue.require_project(link)?;
        payload.prompt =
            issue.workspace_prompt(&payload.executor_config, &payload.prompt, use_saved)?;
    }
    Ok(())
}

pub(crate) fn check_explicit_mode(
    config: &ExecutorConfig,
    supplied: Option<&str>,
) -> Result<(), ApiError> {
    if let Some(supplied) = supplied {
        if supplied.trim().is_empty() {
            return Err(ApiError::BadRequest(
                "goal_objective must contain non-whitespace text. Omit it or use null for the standard Goal.".into(),
            ));
        }
        if !is_goal(config) {
            return Err(ApiError::BadRequest(
                "goal_objective requires Codex Goal mode.".into(),
            ));
        }
    }
    Ok(())
}

pub(crate) fn preflight(config: &ExecutorConfig, prompt: &str) -> Result<(), ApiError> {
    validate_goal_prompt(config, prompt, None)
        .map_err(|error| ApiError::BadRequest(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_prompt_keeps_saved_specification_and_explicit_intent_distinct() {
        let issue = IssueLaunchSpec {
            project_id: Uuid::new_v4(),
            issue_id: Uuid::new_v4(),
            title: "/status".into(),
            description: Some("仕様書".repeat(4_000)),
            acceptance_criteria: Some("独立した受入条件".repeat(4_000)),
            revision: "test revision".into(),
        };
        let mut config = ExecutorConfig::new(BaseCodingAgent::Codex);
        config.execution_mode = Some(ExecutionMode::Goal);
        let objective = issue.workspace_prompt(&config, "", true).unwrap();
        assert_eq!(objective, STANDARD_OBJECTIVE.trim_end());

        let manual = "  Investigate the browser flow first.  ";
        let explicit = issue.workspace_prompt(&config, manual, false).unwrap();
        assert_eq!(explicit, manual);
        assert!(!explicit.contains("仕様書"));
        assert!(!explicit.contains("独立した受入条件"));
        assert_eq!(
            issue
                .workspace_prompt(&config, "/goal status", false)
                .unwrap(),
            "/goal status"
        );
        for mode in [
            ExecutionMode::Code,
            ExecutionMode::Review,
            ExecutionMode::Plan,
        ] {
            config.execution_mode = Some(mode);
            let saved = issue.workspace_prompt(&config, "", true).unwrap();
            assert!(saved.starts_with("# /status\n\n仕様書"));
            assert!(saved.contains("## Acceptance Criteria\n\n独立した受入条件"));
            let explicit = issue.workspace_prompt(&config, manual, false).unwrap();
            assert_eq!(explicit, manual);
            assert!(!explicit.contains("仕様書"));
            assert!(!explicit.contains("独立した受入条件"));
            assert_eq!(
                issue
                    .workspace_prompt(&config, "/review browser flow", false)
                    .unwrap(),
                "/review browser flow"
            );
        }
        let config = ExecutorConfig::new(BaseCodingAgent::ClaudeCode);
        assert_eq!(
            issue.workspace_prompt(&config, "/custom", false).unwrap(),
            "/custom"
        );
    }
}
