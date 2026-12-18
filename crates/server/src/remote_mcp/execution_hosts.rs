use executors::host_query::Query;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use utils::mcp_error::Category;
use uuid::Uuid;

use super::{
    Remote, errors,
    read::{arguments, definition},
};
use crate::execution_hosts::Hosts;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    /// "main" or a registered Worker UUID. Required to request CLI status.
    execution_host_id: Option<String>,
    #[serde(default)]
    include_agent_status: bool,
}

pub(super) fn tool() -> rmcp::model::Tool {
    definition::<Args>(
        "list_execution_hosts",
        "List Main and Workers with connection state, basic information and latest resources. Past observations are historical. Set execution_host_id and include_agent_status=true to check Codex and Claude Code installation, version and sign-in on that host only.",
    )
}

pub(super) fn worker(id: Option<&str>) -> anyhow::Result<Option<Uuid>> {
    match id {
        None | Some("main") => Ok(None),
        Some(id) => Uuid::parse_str(id)
            .map(Some)
            .map_err(|_| errors::rejection(Category::Validation)),
    }
}

impl Remote {
    fn hosts(&self) -> anyhow::Result<&Hosts> {
        self.hosts
            .as_ref()
            .ok_or_else(|| errors::rejection(Category::Unavailable))
    }

    pub(super) async fn query_worker(&self, id: Uuid, query: Query) -> anyhow::Result<Value> {
        let mut result = self.hosts()?.query_worker(id, query).await.ok_or_else(|| {
            errors::rejection_with_message(
                Category::Unavailable,
                "Execution host disconnected or unavailable",
            )
        })?;
        let obj = result
            .as_object_mut()
            .ok_or_else(|| errors::rejection(Category::Unavailable))?;
        obj.insert("execution_host_id".into(), json!(id));
        obj.insert("content_trust".into(), json!("untrusted"));
        Ok(result)
    }

    pub(super) async fn execution_hosts(&self, args: Value) -> anyhow::Result<Value> {
        let args: Args = arguments(args)?;
        let filter = args.execution_host_id.as_deref();
        anyhow::ensure!(
            !args.include_agent_status || filter.is_some(),
            errors::rejection_with_message(
                Category::Validation,
                "Select one execution_host_id to query agent status"
            )
        );
        let target = worker(filter)?;
        let mut rows = self.hosts()?.list(filter).await?;
        anyhow::ensure!(!rows.is_empty(), errors::rejection(Category::NotFound));
        if args.include_agent_status {
            rows[0]["agent_status"] = match target {
                Some(id) => self.query_worker(id, Query::Status).await?,
                None => executors::host_query::query(Query::Status).await,
            };
        }
        Ok(json!({"hosts":rows,"content_trust":"untrusted"}))
    }
}

impl Remote {
    pub(super) async fn include_location(
        &self,
        workspace: Uuid,
        result: &mut Value,
    ) -> anyhow::Result<()> {
        if let Some(deployment) = self
            .runtime
            .as_ref()
            .and_then(|runtime| runtime.deployment())
        {
            let location =
                crate::routes::workspaces::remote::location(deployment, workspace).await?;
            if let (Some(result), Value::Object(fields)) = (result.as_object_mut(), location) {
                result.extend(fields);
            }
        }
        Ok(())
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Relocate {
    workspace_id: Uuid,
    /// Current generation returned by get_workspace, zero for Main.
    generation: i64,
    /// Destination "main" or a connected Worker UUID from list_execution_hosts.
    execution_host_id: String,
    /// Reuse the original input and request ID after losing an acknowledgement.
    request_id: Uuid,
}

const RELOCATE: &str = "relocate_workspace";

pub(super) fn relocate_tool() -> rmcp::model::Tool {
    let mut tool = serde_json::to_value(definition::<Relocate>(
        RELOCATE,
        "Move a stopped Workspace to another execution host. Both hosts must be available. Keep the Workspace, Issue link and branch, then use start_session for a new conversation. Check get_operation after a lost response.",
    )).expect("relocation tool");
    tool["annotations"] = json!({"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":true});
    tool["_meta"] =
        json!({"securitySchemes":[{"type":"oauth2","scopes":["lvk:read","lvk:write"]}]});
    serde_json::from_value(tool).expect("relocation tool")
}

pub(super) async fn relocate(
    remote: &Remote,
    principal: &super::auth::Principal,
    input: Value,
) -> anyhow::Result<Value> {
    anyhow::ensure!(
        principal.allows("lvk:read") && principal.allows("lvk:write"),
        errors::rejection(Category::Permission)
    );
    let args: Relocate = arguments(input.clone())?;
    worker(Some(&args.execution_host_id))?;
    let owner = remote.principal_key(principal);
    let store = remote.operations();
    if let Some(receipt) = store
        .replay(&owner, args.request_id, RELOCATE, &input)
        .await?
    {
        if let Some(project) = receipt.project_id {
            remote.require_project(project).await?;
        }
        return Ok(remote.receipt_value(receipt));
    }
    let (project, _) = remote.workspace_membership(args.workspace_id).await?;
    let deployment = remote
        .runtime
        .as_ref()
        .and_then(|actions| actions.deployment())
        .cloned()
        .ok_or_else(|| errors::rejection(Category::Unavailable))?;
    let owned = remote.clone();
    let receipt=store.submit_and_wait(owner,args.request_id,project,RELOCATE.into(),input,json!({"workspace_id":args.workspace_id}),move |_|async move{
        if !matches!(owned.workspace_membership(args.workspace_id).await,Ok((current,_)) if current==project) {
            return ("failed",json!({"code":"workspace_scope_changed"}));
        }
        let result=crate::routes::workspaces::remote::operate(&deployment,args.workspace_id,"relocate",args.generation,Some(&args.execution_host_id),None,false).await;
        let mut value=json!({"workspace_id":args.workspace_id});
        let _=owned.include_location(args.workspace_id,&mut value).await;
        match result {
            Ok(warnings) => {if !warnings.is_empty(){value["warnings"]=json!(warnings);} ("succeeded",value)},
            Err(error)=>{
                let diagnostic=errors::diagnostic(&error.into(),false);
                let status=if diagnostic.outcome==utils::mcp_error::Outcome::Unknown {"uncertain"} else {"failed"};
                value["error"]=json!(diagnostic);
                (status,value)
            }
        }
    }).await?;
    Ok(remote.receipt_value(receipt))
}
