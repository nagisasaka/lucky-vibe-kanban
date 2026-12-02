use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::some_if_present;

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct Tag {
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub color: String,
}

#[derive(Debug, Clone, Deserialize, TS)]
pub struct CreateTagRequest {
    /// Optional client-generated ID. If not provided, server generates one.
    /// Using client-generated IDs enables stable optimistic updates.
    #[ts(optional)]
    pub id: Option<Uuid>,
    pub project_id: Uuid,
    pub name: String,
    pub color: String,
}

#[derive(Debug, Clone, Deserialize, TS)]
pub struct UpdateTagRequest {
    #[serde(default, deserialize_with = "some_if_present")]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "some_if_present")]
    pub color: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ListTagsQuery {
    pub project_id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ListTagsResponse {
    pub tags: Vec<Tag>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateBoardTagRequest {
    pub project_id: Uuid,
    pub name: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CreateBoardTagResult {
    #[serde(flatten)]
    pub tag: Tag,
    pub created: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TagNameCandidate {
    pub id: Uuid,
    pub name: String,
}

/// Known tag-definition rejections that happened before a write committed.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum TagDefinitionRejection {
    EmptyName,
    NameContainsNul,
    NameTooLong,
    ReservedName,
    TagNotFound,
    ProjectNotFound,
    IdConflict,
    NameConflict,
    AmbiguousName { candidates: Vec<TagNameCandidate> },
}

impl TagDefinitionRejection {
    pub fn message(&self) -> &'static str {
        match self {
            Self::EmptyName => "Tag name must not be empty",
            Self::NameContainsNul => "Tag name must not contain a NUL character",
            Self::NameTooLong => "Tag name must be at most 500 Unicode code points",
            Self::ReservedName => "System tags are managed by LVK",
            Self::TagNotFound => "Tag not found",
            Self::ProjectNotFound => "Project not found",
            Self::IdConflict => "Tag ID already has different creation details",
            Self::NameConflict => "Another tag in this Project already has that name",
            Self::AmbiguousName { .. } => "Multiple tags in this Project match that name",
        }
    }
}
