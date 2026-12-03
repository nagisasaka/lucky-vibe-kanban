//! MCP Issue discovery inputs. The Board HTTP search has its own contract.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{IssueArchiveFilter, some_if_present};

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpIssueListArgs<Project = Uuid> {
    /// Project ID. In stdio, an omitted ID uses the linked Workspace Project.
    pub project_id: Project,
    #[serde(flatten)]
    pub page: IssuePageArgs,
    #[serde(flatten)]
    pub filters: IssueMechanicalFilters,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpIssueSearchArgs<Project = Uuid> {
    /// Project ID. In stdio, an omitted ID uses the linked Workspace Project.
    pub project_id: Project,
    #[serde(flatten)]
    pub page: IssuePageArgs,
    #[serde(flatten)]
    pub filters: IssueMechanicalFilters,
    pub mode: IssueSearchMode,
    /// Keyword mode only. Each literal term must have at least 2 Unicode code points
    /// after normalization. Spaces and punctuation are part of the term.
    #[serde(
        default,
        deserialize_with = "some_if_present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(length(min = 1))]
    pub keywords: Option<Vec<String>>,
    /// Keyword mode only. Combine terms with AND (default) or OR.
    #[serde(
        default,
        deserialize_with = "some_if_present",
        skip_serializing_if = "Option::is_none"
    )]
    pub operator: Option<KeywordOperator>,
    /// Semantic mode only. Non-empty text, at most 2048 model tokens including
    /// the model's special tokens.
    #[serde(
        default,
        deserialize_with = "some_if_present",
        skip_serializing_if = "Option::is_none"
    )]
    pub query: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct IssuePageArgs {
    /// Number of summaries to fetch (default 50, maximum 200).
    #[serde(default = "default_issue_limit")]
    #[schemars(range(min = 1, max = 200))]
    pub limit: u32,
    /// Opaque next_cursor from a page with the same Project, mode, query and conditions.
    pub cursor: Option<String>,
    /// false selects unarchived Issues, true selects archived Issues, "all" selects both.
    /// Defaults to false for list_issues and "all" for search_issues.
    #[serde(
        default,
        deserialize_with = "some_if_present",
        skip_serializing_if = "Option::is_none"
    )]
    pub archived: Option<IssueArchiveFilter>,
}

fn default_issue_limit() -> u32 {
    50
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct IssueMechanicalFilters {
    /// Case-insensitive exact simple ID.
    pub simple_id: Option<String>,
    /// Case-insensitive exact status name or UUID.
    pub status: Option<String>,
    /// urgent, high, medium or low.
    pub priority: Option<String>,
    pub parent_issue_id: Option<Uuid>,
    pub assignee_user_id: Option<Uuid>,
    pub tag_id: Option<Uuid>,
    /// Case-insensitive exact tag name. If tag_id is also supplied, it must identify that same tag.
    pub tag_name: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IssueSearchMode {
    Keyword,
    Semantic,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KeywordOperator {
    And,
    Or,
}

/// Safe domain failure codes for the authenticated stdio adapter.
#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueQueryFailure {
    InvalidLimit,
    InvalidPriority,
    KeywordArguments,
    InvalidKeyword,
    SemanticArguments,
    InvalidSemantic,
    InvalidCursor,
    NotFound,
    Busy,
    Unavailable,
    Internal,
}

impl IssueQueryFailure {
    pub fn message(self) -> &'static str {
        match self {
            Self::InvalidLimit => "limit must be between 1 and 200",
            Self::InvalidPriority => "Unknown priority. Allowed values: urgent, high, medium, low",
            Self::KeywordArguments => {
                "Keyword mode requires keywords and accepts an optional operator. Remove query."
            }
            Self::InvalidKeyword => {
                "Supply at least one keyword and use at least 2 Unicode code points per keyword after normalization"
            }
            Self::SemanticArguments => {
                "Semantic mode requires query. Remove keywords and operator."
            }
            Self::InvalidSemantic => {
                "Semantic query must be non-empty and fit within 2048 model tokens including special tokens"
            }
            Self::InvalidCursor => {
                "Invalid cursor or changed search conditions. Restart at the first page without a cursor."
            }
            Self::NotFound => "Project unavailable. Verify its ID and access.",
            Self::Busy => "Issue search is busy. Retry shortly.",
            Self::Unavailable => {
                "Issue search is temporarily unavailable. Check the vector search status for semantic search."
            }
            Self::Internal => "Issue search failed. Use the correlation ID to inspect the failure.",
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StdioIssueReadReply {
    Page(serde_json::Value),
    Failure(IssueQueryFailure),
}

/// Select only the text needed for the current decision.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IssueTextSection {
    #[default]
    Description,
    Specification,
    AcceptanceCriteria,
    AcceptanceResult,
}

#[derive(Debug, Default, Clone, Deserialize, Serialize, JsonSchema)]
pub struct IssueTextPage<Revision> {
    /// Specification reads include the body and acceptance criteria in distinct fields.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section: Option<IssueTextSection>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub offset: u32,
    /// Characters per page (default 8000, maximum 16000).
    #[schemars(range(min = 1, max = 16000))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Observed specification revision. Required after the first page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<Revision>,
    /// Required on another acceptance result page; use the returned timestamp.
    #[serde(
        default,
        deserialize_with = "some_if_present",
        skip_serializing_if = "Option::is_none"
    )]
    pub expected_acceptance_result_updated_at: Option<Option<String>>,
}

impl<Revision> IssueTextPage<Revision> {
    pub fn is_legacy(&self) -> bool {
        self.section.is_none()
            && self.offset == 0
            && self.limit.is_none()
            && self.expected_revision.is_none()
            && self.expected_acceptance_result_updated_at.is_none()
    }
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpGetIssueArgs<Project = Uuid> {
    /// Project ID. In stdio an omitted ID can use the linked Workspace.
    pub project_id: Project,
    pub issue_id: Option<Uuid>,
    /// Exact, case-insensitive Issue key in the Project. Supply only one Issue identifier.
    pub simple_id: Option<String>,
    #[serde(flatten)]
    pub text: IssueTextPage<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpGetIssueVersionArgs {
    pub project_id: Uuid,
    pub issue_id: Uuid,
    pub version_id: Uuid,
    #[serde(flatten)]
    pub text: IssueTextPage<i64>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpDiffIssueVersionsArgs {
    pub project_id: Uuid,
    pub issue_id: Uuid,
    /// Supply both version IDs or omit both to compare the current version with its previous version.
    pub from_version_id: Option<Uuid>,
    pub to_version_id: Option<Uuid>,
    pub expected_from_revision: Option<i64>,
    pub expected_to_revision: Option<i64>,
    #[serde(default)]
    pub offset: u32,
    #[schemars(range(min = 1, max = 16000))]
    pub limit: Option<u32>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn fields_are_flat_and_mcp_rejects_legacy_arguments() {
        let id = Uuid::nil();
        let value = json!({
            "project_id":id, "limit":200, "status":"Review", "archived":"all",
            "mode":"keyword", "keywords":[" db "], "operator":"or"
        });
        let search: McpIssueSearchArgs = serde_json::from_value(value).unwrap();
        assert_eq!(search.project_id, id);
        assert_eq!(search.page.limit, 200);
        assert_eq!(search.filters.status.as_deref(), Some("Review"));
        assert_eq!(search.keywords, Some(vec![" db ".into()]));
        assert_eq!(search.page.archived.unwrap().value(), None);
        assert!(
            serde_json::from_value::<McpIssueListArgs>(json!({"project_id":id,"status":"Review"}))
                .is_ok()
        );
        assert!(
            serde_json::from_value::<McpIssueListArgs>(json!({"project_id":id,"search":"DB"}))
                .is_err()
        );
        assert!(
            serde_json::from_value::<McpIssueSearchArgs>(
                json!({"project_id":id,"mode":"semantic","query":"database","offset":1})
            )
            .is_err()
        );
        let stdio: McpIssueListArgs<Option<Uuid>> = serde_json::from_value(json!({})).unwrap();
        assert_eq!(stdio.project_id, None);
        assert_eq!(stdio.page.limit, 50);
        assert!(serde_json::from_value::<McpIssueListArgs>(json!({})).is_err());
    }
}
