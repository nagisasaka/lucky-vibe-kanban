//! The board keeps the live specification. An initial Goal carries its
//! identity as observed at admission, plus the work and completion criteria.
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

const STANDARD_OBJECTIVE: &str = "Implement the agreed Issue specification and satisfy its acceptance criteria. Complete implementation, verification, integration of your work into the working branch, and commit. Report the verification evidence, results, and anything still unverified in the conversation. Follow the applicable authorization boundaries for integration and deployment.";

#[derive(sqlx::FromRow)]
pub(crate) struct IssueLaunchSpec {
    pub project_id: Uuid,
    pub issue_id: Uuid,
    pub title: String,
    pub description: Option<String>,
    pub acceptance_criteria: Option<String>,
    pub revision: String,
    version_id: Uuid,
    version_revision: i64,
    has_attachments: bool,
}

impl IssueLaunchSpec {
    pub(crate) async fn read(pool: &SqlitePool, issue_id: Uuid) -> Result<Self, ApiError> {
        // Read the selected specification and its admission token in one query.
        sqlx::query_as(
            "SELECT i.project_id, i.id AS issue_id, i.title, v.description, v.acceptance_criteria, \
             i.updated_at AS revision, v.id AS version_id, v.revision AS version_revision, \
             EXISTS(SELECT 1 FROM attachments a WHERE a.issue_id=i.id AND a.deleted_at IS NULL) AS has_attachments \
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
        operation: Option<Uuid>,
    ) -> Result<String, ApiError> {
        if use_saved {
            return if is_goal(config) {
                self.objective(config, None, operation)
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
            return self.objective(config, supplied, operation);
        }
        if supplied.is_none() {
            return Ok(prompt.to_owned());
        }
        Ok(format!("{prompt}\n\n{}", self.specification_read_hint()))
    }

    fn specification_read_hint(&self) -> String {
        format!(
            "The linked Issue is available through stdio MCP get_issue({{}}). Before working, verify the returned id={} and project_id={} and read the complete current specification (body and acceptance criteria). Follow next_offset with page_revision as expected_revision when paged.",
            self.issue_id, self.project_id
        )
    }

    pub(crate) fn objective(
        &self,
        config: &ExecutorConfig,
        supplied: Option<&str>,
        operation: Option<Uuid>,
    ) -> Result<String, ApiError> {
        check_explicit_mode(config, supplied)?;
        let mut objective = format!(
            "LVK Issue specification at launch (project_id={}, issue_id={}, version_id={}, version revision={}).",
            self.project_id, self.issue_id, self.version_id, self.version_revision
        );
        if let Some(operation) = operation {
            objective.push_str(&format!("\nLVK MCP operation: {operation}"));
        }
        objective.push_str("\n\n");
        objective.push_str(supplied.unwrap_or(STANDARD_OBJECTIVE));
        objective.push_str("\n\n");
        objective.push_str(&self.specification_read_hint());
        objective.push_str(" Use get_issue_version to inspect a specific version when needed. The launch version is a reference. After an approved steer, re-read the current Issue specification. If the specification cannot be read in full, report the blocker and stop. Ask through the existing question mechanism if instructions conflict or approval is unclear.");
        if self.has_attachments {
            objective.push_str("\n\nRead the relevant files staged in the Workspace's `.lvk/attachments/` directory.");
        }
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
            issue.workspace_prompt(&payload.executor_config, &payload.prompt, use_saved, None)?;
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
            version_id: Uuid::new_v4(),
            version_revision: 7,
            has_attachments: true,
            title: "/status".into(),
            description: Some("仕様書".repeat(4_000)),
            acceptance_criteria: Some("独立した受入条件".repeat(4_000)),
            revision: "test revision".into(),
        };
        let mut config = ExecutorConfig::new(BaseCodingAgent::Codex);
        config.execution_mode = Some(ExecutionMode::Goal);
        let objective = issue.workspace_prompt(&config, "", true, None).unwrap();
        assert!(objective.contains("stdio MCP get_issue"));
        assert!(objective.contains("version revision=7"));
        assert!(objective.contains(".lvk/attachments/"));
        assert!(objective.contains("report the blocker and stop"));
        assert!(!objective.contains("仕様書"));
        assert!(!objective.contains("独立した受入条件"));
        assert!(objective.contains("body and acceptance criteria"));
        assert!(objective.contains("next_offset with page_revision as expected_revision"));

        let manual = "  Investigate the browser flow first.  ";
        let explicit = issue
            .workspace_prompt(&config, manual, false, None)
            .unwrap();
        assert!(explicit.contains(manual));
        assert!(!explicit.contains("仕様書"));
        assert!(!explicit.contains("独立した受入条件"));
        assert_eq!(
            issue
                .workspace_prompt(&config, "/goal status", false, None)
                .unwrap(),
            "/goal status"
        );
        for mode in [
            ExecutionMode::Code,
            ExecutionMode::Review,
            ExecutionMode::Plan,
        ] {
            config.execution_mode = Some(mode);
            let saved = issue.workspace_prompt(&config, "", true, None).unwrap();
            assert!(saved.starts_with("# /status\n\n仕様書"));
            assert!(saved.contains("## Acceptance Criteria\n\n独立した受入条件"));
            let explicit = issue
                .workspace_prompt(&config, manual, false, None)
                .unwrap();
            assert!(explicit.starts_with(manual));
            assert!(explicit.contains("stdio MCP get_issue({})"));
            assert!(explicit.contains(&format!(
                "returned id={} and project_id={}",
                issue.issue_id, issue.project_id
            )));
            assert!(!explicit.contains("仕様書"));
            assert!(!explicit.contains("独立した受入条件"));
            assert_eq!(
                issue
                    .workspace_prompt(&config, "/review browser flow", false, None)
                    .unwrap(),
                "/review browser flow"
            );
        }
        let config = ExecutorConfig::new(BaseCodingAgent::ClaudeCode);
        assert_eq!(
            issue
                .workspace_prompt(&config, "/custom", false, None)
                .unwrap(),
            "/custom"
        );
    }
}
