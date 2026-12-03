//! The board keeps the live specification. An initial Goal carries its
//! identity as observed at admission, plus the work and completion criteria.
use db::models::requests::{CreateAndStartWorkspaceRequest, LinkedIssueInfo};
use executors::{
    executors::provider_adapter::{resolve_execution_mode, validate_goal_prompt},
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

    pub(crate) fn saved_prompt(&self) -> String {
        match self.description.as_deref().map(str::trim) {
            Some(body) if !body.is_empty() => format!("{}\n\n{body}", self.title.trim()),
            _ => self.title.trim().to_owned(),
        }
    }

    pub(crate) fn with_acceptance_criteria(&self, mut prompt: String) -> String {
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

    /// Keep explicit launch instructions while attaching the saved acceptance conditions.
    /// Standalone control commands are passed through with their original meaning.
    pub(crate) fn regular_workspace_prompt(&self, prompt: String) -> String {
        use executors::executors::codex::slash_commands::CodexSlashCommand;

        if prompt.trim().is_empty() || CodexSlashCommand::parse(prompt.trim()).is_some() {
            return prompt;
        }
        self.with_acceptance_criteria(prompt)
    }

    pub(crate) fn workspace_objective(
        &self,
        config: &ExecutorConfig,
        prompt: &str,
        operation: Option<Uuid>,
    ) -> Result<Option<String>, ApiError> {
        use executors::executors::codex::slash_commands::CodexSlashCommand;

        if !is_goal(config) {
            return Ok(None);
        }
        let prompt = prompt.trim();
        let supplied = (!prompt.is_empty()).then_some(prompt);
        if supplied.is_some_and(|text| CodexSlashCommand::parse(text).is_some()) {
            return Ok(None);
        }
        self.objective(config, supplied, operation).map(Some)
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
        objective.push_str(&format!(
            "\n\nBefore working, use stdio MCP get_issue with section=specification and issue_id={} and verify project_id. Read the complete current Issue, following all pages with the same revision if paged. Use get_issue_version to inspect a specific version when needed. The launch version is a reference. After an approved steer, re-read the current Issue specification. If the specification cannot be read in full, report the blocker and stop. Ask through the existing question mechanism if instructions conflict or approval is unclear.",
            self.issue_id
        ));
        if self.has_attachments {
            objective.push_str("\n\nRead the relevant files staged in the Workspace's `.lvk/attachments/` directory.");
        }
        validate_goal_prompt(config, &objective, supplied)
            .map_err(|error| ApiError::BadRequest(error.to_string()))?;
        Ok(objective)
    }
}

pub(crate) fn is_goal(config: &ExecutorConfig) -> bool {
    config.executor == executors::executors::BaseCodingAgent::Codex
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
    let goal = is_goal(&payload.executor_config);
    if use_saved && (!initial || payload.linked_issue.is_none()) {
        return Err(ApiError::BadRequest(
            "use_saved_issue_prompt requires a new Workspace linked to an Issue".into(),
        ));
    }
    if initial && let Some(link) = &payload.linked_issue {
        let issue = IssueLaunchSpec::read(pool, link.issue_id).await?;
        issue.require_project(link)?;
        if use_saved && !goal {
            payload.prompt = issue.regular_workspace_prompt(issue.saved_prompt());
        } else if let Some(objective) = issue.workspace_objective(
            &payload.executor_config,
            if use_saved { "" } else { &payload.prompt },
            None,
        )? {
            payload.prompt = objective;
        } else if !goal {
            payload.prompt = issue.regular_workspace_prompt(std::mem::take(&mut payload.prompt));
        }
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
    use executors::executors::BaseCodingAgent;

    use super::*;

    #[test]
    fn empty_prompt_selects_standard_goal_and_manual_text_is_preserved() {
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
        let objective = issue
            .workspace_objective(&config, "", None)
            .unwrap()
            .unwrap();
        assert!(objective.contains("stdio MCP get_issue"));
        assert!(objective.contains("version revision=7"));
        assert!(objective.contains(".lvk/attachments/"));
        assert!(objective.contains("report the blocker and stop"));
        assert!(!objective.contains("仕様書"));
        assert!(!objective.contains("独立した受入条件"));
        assert!(objective.contains("section=specification"));
        let supplemented =
            "Issue title\n\nSaved Issue body\n\nPrioritize the browser flow.".to_owned();
        let prompt = issue.regular_workspace_prompt(supplemented.clone());
        assert!(prompt.starts_with(&supplemented));
        assert!(prompt.contains("## Acceptance Criteria\n\n独立した受入条件"));
        let prompt = issue.regular_workspace_prompt("Explicit initial REVIEW prompt".to_owned());
        assert!(prompt.starts_with("Explicit initial REVIEW prompt"));
        assert!(prompt.contains("## Acceptance Criteria\n\n独立した受入条件"));
        assert_eq!(
            issue.regular_workspace_prompt("/goal status".into()),
            "/goal status"
        );
        assert!(
            issue
                .with_acceptance_criteria(issue.saved_prompt())
                .contains("## Acceptance Criteria")
        );
        assert!(
            issue
                .workspace_objective(&config, "/goal status", None)
                .unwrap()
                .is_none()
        );
        let short = IssueLaunchSpec {
            title: "This is the explicit objective".into(),
            description: None,
            ..issue
        };
        let explicit = short
            .workspace_objective(&config, &short.saved_prompt(), None)
            .unwrap()
            .unwrap();
        assert!(explicit.contains(&short.title));
        for mode in [
            ExecutionMode::Code,
            ExecutionMode::Review,
            ExecutionMode::Plan,
        ] {
            config.execution_mode = Some(mode);
            assert!(
                short
                    .workspace_objective(&config, &short.saved_prompt(), None)
                    .unwrap()
                    .is_none()
            );
        }
    }
}
