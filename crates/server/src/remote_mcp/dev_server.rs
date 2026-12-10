use anyhow::ensure;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use utils::mcp_error::Category;
use uuid::Uuid;

use super::{
    Remote,
    auth::Principal,
    read::{arguments, definition},
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Target {
    project_id: Uuid,
    workspace_id: Uuid,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Action {
    Start,
    Stop,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Change {
    action: Action,
    project_id: Uuid,
    workspace_id: Uuid,
    request_id: Uuid,
}

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    let mut tool=serde_json::to_value(definition::<Change>("control_dev_server","Start or stop the Workspace's managed DevServer and report the process outcome. Startup confirms all target scripts, with application readiness checked separately. Waits up to 30 seconds. Check get_operation and get_workspace(section=dev_server) if the outcome is unconfirmed.")).unwrap();
    tool["annotations"] = json!({"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":false});
    tool["_meta"] = json!({"securitySchemes":[{"type":"oauth2","scopes":["lvk:read","lvk:runtime:read","lvk:runtime:execute"]}]});
    vec![serde_json::from_value(tool).unwrap()]
}

pub(super) async fn call(
    remote: &Remote,
    principal: &Principal,
    name: &str,
    input: Value,
) -> anyhow::Result<Value> {
    ensure!(
        principal.allows("lvk:read") && principal.allows("lvk:runtime:read"),
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Permission,
            "Read and runtime read permissions required"
        )
    );
    if name == "get_dev_server_status" {
        let t: Target = arguments(input)?;
        remote
            .require_runtime_workspace(t.project_id, t.workspace_id)
            .await?;
        let runtime = remote
            .runtime
            .as_ref()
            .ok_or_else(|| super::errors::rejection(Category::Unavailable))?;
        return Ok(runtime
            .dev_server_status(t.project_id, t.workspace_id)
            .await?);
    }
    ensure!(
        principal.allows("lvk:runtime:execute"),
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Permission,
            "Runtime execute permission required"
        )
    );
    let t: Change = arguments(input.clone())?;
    remote
        .require_runtime_workspace(t.project_id, t.workspace_id)
        .await?;
    let runtime = remote
        .runtime
        .clone()
        .ok_or_else(|| super::errors::rejection(Category::Unavailable))?;
    let owned = remote.clone();
    let operations = remote.operations();
    let start = matches!(t.action, Action::Start);
    remote.submit_confirmed(&remote.principal_key(principal),t.request_id,(!t.project_id.is_nil()).then_some(t.project_id),name,input,json!({"workspace_id":t.workspace_id}),move |operation| async move {
        if owned.require_runtime_workspace(t.project_id,t.workspace_id).await.is_err() {
            return ("failed",json!({"code":"workspace_scope_changed"}));
        }
        match runtime.dev_server(t.project_id,t.workspace_id,start,&operations,operation).await {
            Ok(result) => result,
            Err(crate::error::ApiError::Conflict(_)) =>
                ("failed",json!({"code":"workspace_state_conflict","message":"Workspace state prevents this operation; read current state"})),
            Err(_) => {
                tracing::warn!("Managed DevServer outcome unconfirmed");
                ("uncertain",json!({"code":"dev_server_outcome_unconfirmed","message":"Managed execution may have changed before observation failed; inspect this receipt and current status before a new request"}))
            }
        }
    }).await
}
