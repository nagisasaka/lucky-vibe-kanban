use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

pub const STDIO_WORKSPACE_HEADER: &str = "x-lvk-stdio-workspace";

pub const INLINE_LIMIT: usize = 2 * 1024 * 1024;
pub const IMAGE_LIMIT: i64 = 4 * 1024 * 1024;
pub const DOCUMENT_LIMIT: i64 = 2 * 1024 * 1024;

pub const UPLOAD_DESCRIPTION: &str = "Save an original on the specified Issue. LVK places it at the next Run start. Prefer Host File (up to 20 MiB) where supported, such as ChatGPT. Otherwise use inline standard base64 (decoded up to 2 MiB). Claude remote clients may need the LVK UI for upload; use list/get to read it. Supply exactly one input. Use get_operation with the same request_id to check a pending or lost response.";
pub const STDIO_UPLOAD_DESCRIPTION: &str = "Save an original on the specified Issue. LVK places it at the next Run start. Supply exactly one of Host File (20 MiB, requires client support), inline standard base64 (decoded up to 2 MiB), or path (20 MiB, regular file relative to the current Workspace root, current linked Issue only). The permitted Workspace management subdirectory is .lvk/local. Path inputs default original_name to the file basename. Claude Code and Codex can use path for Workspace output. For other client files, use the LVK UI if the client cannot supply the bytes. Use get_operation with the same request_id to check a pending or lost response.";
pub const LIST_DESCRIPTION: &str = "List Issue-owned attachment metadata, including deletion state. Default 25, maximum 50, ordered by attachment creation sequence. Follow next_cursor. file_path identifies the relative destination used at Run start.";
pub const GET_DESCRIPTION: &str = "Read the verified Issue original. PNG, JPEG, GIF, and WebP up to 4 MiB return MCP image content. PDF up to 2 MiB returns an embedded MCP resource. UTF-8 text/plain up to 2 MiB returns text content. Client support varies. For other formats or sizes, download through the authenticated LVK Issue attachment UI.";

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostFile {
    pub download_url: String,
    pub file_id: String,
    pub mime_type: Option<String>,
    pub file_name: Option<String>,
}

/// ChatGPT's Host File picker expects optional strings, rather than nullable properties.
pub fn host_file_schema() -> Value {
    let mut schema =
        serde_json::to_value(schemars::schema_for!(HostFile)).expect("Host File schema");
    for key in ["mime_type", "file_name"] {
        schema["properties"][key] = json!({"type":"string"});
    }
    schema
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Upload {
    pub project_id: Uuid,
    pub issue_id: Uuid,
    pub request_id: Uuid,
    pub original_name: String,
    #[schemars(length(max = 2796204))]
    pub data_base64: Option<String>,
    pub file: Option<HostFile>,
    pub expected_sha256: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StdioUpload {
    pub project_id: Option<Uuid>,
    pub issue_id: Uuid,
    pub request_id: Uuid,
    pub original_name: Option<String>,
    #[schemars(length(max = 2796204))]
    pub data_base64: Option<String>,
    pub file: Option<HostFile>,
    pub expected_sha256: Option<String>,
    pub path: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct List<Project = Uuid> {
    pub project_id: Project,
    pub issue_id: Uuid,
    #[schemars(range(min = 1, max = 50))]
    pub limit: Option<i64>,
    pub cursor: Option<Uuid>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Get<Project = Uuid> {
    pub project_id: Project,
    pub issue_id: Uuid,
    pub attachment_id: Uuid,
}
