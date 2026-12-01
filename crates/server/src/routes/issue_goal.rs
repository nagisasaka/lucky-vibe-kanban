//! The board keeps the live specification. An initial Goal carries its
//! identity as observed at admission, plus the work and completion criteria.
use db::models::requests::LinkedIssueInfo;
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
    pub revision: String,
    version_id: Uuid,
    version_revision: i64,
    has_attachments: bool,
}

impl IssueLaunchSpec {
    pub(crate) async fn read(pool: &SqlitePool, issue_id: Uuid) -> Result<Self, ApiError> {
        // Description is the board's compatibility copy of the selected
        // version. Read it, the admission token, and the version in one query.
        sqlx::query_as(
            "SELECT i.project_id, i.id AS issue_id, i.title, i.description, \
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
            "\n\nBefore working, use stdio MCP get_issue with issue_id={} and verify project_id. Read the complete current Issue, following all pages with the same revision if paged. Use get_issue_version to inspect a specific version when needed. The launch version is a reference. After an approved steer, re-read the current Issue. If the specification cannot be read in full, report the blocker and stop. Ask through the existing question mechanism if instructions conflict or approval is unclear.",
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
                "goal_objective requires Codex Goal mode. Legacy PlanWithGoal runs Plan; select Goal to use goal_objective.".into(),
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
            ExecutionMode::PlanWithGoal,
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
