//! Wire contract shared by the dedicated stdio tools and their host endpoint.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::mcp_request::REQUEST_ID;

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum Section {
    #[default]
    Status,
    Issues,
    ChangeManifests,
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContextInput {
    /// Select the information to retrieve: status (execution and publication state), issues (adopted Issue specifications and acceptance records), or change_manifests (relevant Change Manifests). Defaults to status.
    #[serde(default)]
    pub section: Section,
    /// For issues and change_manifests only. Pass next_offset to continue reading the same section.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
    /// Unicode characters per page for issues and change_manifests (default 8000, capped at 16000).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub limit: Option<u64>,
    /// On continuation, pass the revision returned with the first page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WriteInput {
    #[schemars(description = format!("{REQUEST_ID} Reuse the same ID and input on retry. From another Run, use the original UUID or origin-run-UUID/key."))]
    pub request_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Operation {
    GetAutoMergeContext(ContextInput),
    PrepareWiki(WriteInput),
    PublishAutoMerge(WriteInput),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerCall {
    pub workspace_id: Uuid,
    pub agent_run_id: Uuid,
    #[serde(flatten)]
    pub operation: Operation,
}
