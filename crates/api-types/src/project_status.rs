use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::some_if_present;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type, TS)]
#[serde(rename_all = "snake_case")]
#[sqlx(rename_all = "snake_case")]
pub enum ProjectStatusKind {
    Todo,
    Ready,
    InProgress,
    InReview,
    Done,
    Cancelled,
}

impl ProjectStatusKind {
    pub const DEFAULTS: [(Self, &'static str, i32, bool); 6] = [
        (Self::Todo, "17 88% 40%", 0, false),
        (Self::Ready, "210 80% 52%", 100, false),
        (Self::InProgress, "38 92% 50%", 200, false),
        (Self::InReview, "265 70% 62%", 300, false),
        (Self::Done, "145 63% 42%", 400, false),
        (Self::Cancelled, "0 0% 50%", 500, true),
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Todo => "TODO",
            Self::Ready => "Ready",
            Self::InProgress => "In Progress",
            Self::InReview => "In Review",
            Self::Done => "Done",
            Self::Cancelled => "Cancelled",
        }
    }

    pub fn is_reserved_name(name: &str) -> bool {
        Self::DEFAULTS
            .iter()
            .any(|(kind, ..)| kind.name().eq_ignore_ascii_case(name.trim()))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ProjectStatus {
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub kind: Option<ProjectStatusKind>,
    pub color: String,
    pub sort_order: i32,
    pub hidden: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct CreateProjectStatusRequest {
    /// Optional client-generated ID. If not provided, server generates one.
    /// Using client-generated IDs enables stable optimistic updates.
    #[ts(optional)]
    pub id: Option<Uuid>,
    pub project_id: Uuid,
    pub name: String,
    pub color: String,
    pub sort_order: i32,
    pub hidden: bool,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct UpdateProjectStatusRequest {
    #[serde(default, deserialize_with = "some_if_present")]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "some_if_present")]
    pub color: Option<String>,
    #[serde(default, deserialize_with = "some_if_present")]
    pub sort_order: Option<i32>,
    #[serde(default, deserialize_with = "some_if_present")]
    pub hidden: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ListProjectStatusesQuery {
    pub project_id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ListProjectStatusesResponse {
    pub project_statuses: Vec<ProjectStatus>,
}
