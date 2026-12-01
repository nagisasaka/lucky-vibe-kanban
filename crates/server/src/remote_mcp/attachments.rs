//! Catalog entries for the legacy MCP attachment tools until LOCAL-526.
use schemars::JsonSchema;
use serde_json::json;
use uuid::Uuid;

use super::read::definition;

#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
#[allow(dead_code, reason = "Legacy catalog schema only")]
struct HostFile {
    download_url: String,
    file_id: String,
    mime_type: Option<String>,
    file_name: Option<String>,
}

#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
#[allow(dead_code, reason = "Legacy catalog schema only")]
struct Upload {
    project_id: Uuid,
    request_id: Uuid,
    original_name: String,
    #[schemars(length(max = 2796204))]
    data_base64: Option<String>,
    file: Option<HostFile>,
    expected_sha256: Option<String>,
}

#[derive(JsonSchema)]
#[serde(deny_unknown_fields)]
#[allow(dead_code, reason = "Legacy catalog schema only")]
struct Place {
    project_id: Uuid,
    workspace_id: Uuid,
    session_id: Uuid,
    request_id: Uuid,
    attachment_ids: Vec<Uuid>,
}

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    let description = utils::mcp_error::MCP_ATTACHMENTS_UNAVAILABLE;
    let mut upload =
        serde_json::to_value(definition::<Upload>("upload_attachment", description)).unwrap();
    upload["inputSchema"]["properties"]["file"] =
        serde_json::to_value(schemars::schema_for!(HostFile)).unwrap();
    // Optional properties must be declared, but not nullable/required, for host file inputs.
    for key in ["mime_type", "file_name"] {
        upload["inputSchema"]["properties"]["file"]["properties"][key] = json!({"type":"string"});
    }
    let mut place =
        serde_json::to_value(definition::<Place>("place_attachments", description)).unwrap();
    for t in [&mut upload, &mut place] {
        t["annotations"] = json!({"readOnlyHint":false,"destructiveHint":false,"idempotentHint":true,"openWorldHint":true});
        t["_meta"] =
            json!({"securitySchemes":[{"type":"oauth2","scopes":["lvk:read","lvk:write"]}]});
    }
    upload["_meta"]["openai/fileParams"] = json!(["file"]);
    vec![
        serde_json::from_value(upload).unwrap(),
        serde_json::from_value(place).unwrap(),
    ]
}
