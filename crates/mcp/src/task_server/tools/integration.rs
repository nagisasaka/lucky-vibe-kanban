//! Only the assigned Auto-merge worker receives these tools. The host supplies
//! the Workspace and Run binding and resolves the current Git candidate.
use rmcp::{handler::server::wrapper::Parameters, schemars, tool, tool_router};
use serde::{Deserialize, Serialize};
use utils::mcp_request::REQUEST_ID;
use uuid::Uuid;

use super::{McpServer, ToolCallResult};

#[derive(Default, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
enum Section {
    #[default]
    Status,
    Issues,
    ChangeManifests,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ContextInput {
    /// Select the information to retrieve: status (execution and publication state), issues (adopted Issue specifications and acceptance records), or change_manifests (relevant Change Manifests). Defaults to status.
    #[serde(default)]
    section: Section,
    /// For issues and change_manifests only. Pass next_offset to continue reading the same section.
    #[serde(skip_serializing_if = "Option::is_none")]
    offset: Option<u32>,
    /// Unicode characters per page for issues and change_manifests (default 8000, capped at 16000).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    limit: Option<u64>,
    /// On continuation, pass the revision returned with the first page.
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_revision: Option<String>,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct WriteInput {
    #[schemars(description = format!("{REQUEST_ID} Reuse the same ID and input on retry. From another Run, use the original UUID or origin-run-UUID/key."))]
    request_id: String,
}

#[derive(Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Operation {
    GetAutoMergeContext(ContextInput),
    PrepareWiki(WriteInput),
    PublishAutoMerge(WriteInput),
}

#[derive(Serialize)]
struct WorkerCall {
    workspace_id: Uuid,
    agent_run_id: Uuid,
    #[serde(flatten)]
    operation: Operation,
}

impl McpServer {
    async fn worker_call(&self, operation: Operation) -> ToolCallResult {
        let Some(context) = &self.context else {
            return Self::err("Current runtime context required", None);
        };
        let Some(agent_run_id) = std::env::var("VK_AGENT_RUN_ID")
            .ok()
            .and_then(|s| Uuid::parse_str(&s).ok())
        else {
            return Self::err("Current AgentRun binding required", None);
        };
        let read_only = matches!(operation, Operation::GetAutoMergeContext(_));
        let body = WorkerCall {
            workspace_id: context.workspace_id,
            agent_run_id,
            operation,
        };
        match self
            .send_json_with_effects::<serde_json::Value>(
                self.client
                    .post(self.url("/api/integrations/worker"))
                    .json(&body),
                read_only,
            )
            .await
        {
            Ok(value) => Self::success(&value),
            Err(error) => Ok(Self::tool_error(error)),
        }
    }
}

#[tool_router(router = integration_tools_router, vis = "pub")]
impl McpServer {
    #[tool(
        description = "Read the current Auto-merge context, including its execution state, adopted Issue specifications, or relevant Change Manifests.",
        annotations(read_only_hint = true)
    )]
    async fn get_auto_merge_context(
        &self,
        Parameters(input): Parameters<ContextInput>,
    ) -> ToolCallResult {
        self.worker_call(Operation::GetAutoMergeContext(input))
            .await
    }

    #[tool(
        description = "Record the current Git HEAD as the base for OpenWiki maintenance. Call before starting Wiki maintenance.",
        annotations(read_only_hint = false, idempotent_hint = true)
    )]
    async fn prepare_wiki(&self, Parameters(input): Parameters<WriteInput>) -> ToolCallResult {
        self.worker_call(Operation::PrepareWiki(input)).await
    }

    #[tool(
        description = "Request publication of the current Auto-merge candidate. LVK publishes the candidate after the Run and its writers have completed.",
        annotations(read_only_hint = false, idempotent_hint = true)
    )]
    async fn publish_auto_merge(
        &self,
        Parameters(input): Parameters<WriteInput>,
    ) -> ToolCallResult {
        self.worker_call(Operation::PublishAutoMerge(input)).await
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{from_value, json, to_value};

    use super::*;

    #[test]
    fn worker_catalog_exposes_only_context_and_two_idempotent_writes() {
        let mut tools = McpServer::integration_tools_router().list_all();
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(
            tools.iter().map(|t| t.name.as_ref()).collect::<Vec<_>>(),
            [
                "get_auto_merge_context",
                "prepare_wiki",
                "publish_auto_merge"
            ]
        );
        let schema = &tools[0].input_schema;
        assert_eq!(
            schema["properties"]["section"]["enum"],
            json!(["status", "issues", "change_manifests"])
        );
        assert_eq!(schema["properties"]["section"]["default"], "status");
        assert_eq!(schema["properties"].as_object().unwrap().len(), 4);
        assert!(
            schema["properties"]["offset"]["description"]
                .as_str()
                .unwrap()
                .contains("next_offset")
        );
        let limit = &schema["properties"]["limit"];
        assert_eq!(limit["minimum"], 1);
        assert!(limit.get("maximum").is_none());
        for tool in &tools[1..] {
            let schema = &tool.input_schema;
            assert_eq!(schema["required"], json!(["request_id"]));
            assert_eq!(schema["properties"].as_object().unwrap().len(), 1);
            assert_eq!(schema["properties"]["request_id"]["type"], "string");
            assert!(
                schema["properties"]["request_id"]["description"]
                    .as_str()
                    .unwrap()
                    .starts_with(REQUEST_ID)
            );
        }
    }

    #[test]
    fn worker_inputs_cannot_override_the_binding_or_candidate() {
        let write = json!({"request_id":"publish.1"});
        assert!(from_value::<WriteInput>(write.clone()).is_ok());
        assert!(from_value::<WriteInput>(json!({})).is_err());
        assert!(from_value::<ContextInput>(write.clone()).is_err());
        for name in [
            "workspace_id",
            "repository_id",
            "session_id",
            "agent_run_id",
            "target_branch",
            "action",
            "expected_commit",
            "code_commit",
            "wiki_commit",
            "reason",
            "command",
            "reference_section",
        ] {
            let mut read = json!({});
            let mut attempted = write.clone();
            attempted[name] = json!(Uuid::new_v4());
            read[name] = attempted[name].clone();
            assert!(from_value::<WriteInput>(attempted).is_err(), "{name}");
            assert!(from_value::<ContextInput>(read).is_err(), "{name}");
        }
    }

    #[test]
    fn worker_body_binds_the_host_and_forwards_frozen_page_identity() {
        let workspace_id = Uuid::new_v4();
        let agent_run_id = Uuid::new_v4();
        let body = |operation| {
            to_value(WorkerCall {
                workspace_id,
                agent_run_id,
                operation,
            })
            .unwrap()
        };
        let read = |args| body(Operation::GetAutoMergeContext(from_value(args).unwrap()));
        assert_eq!(
            read(json!({})),
            json!({"workspace_id":workspace_id,"agent_run_id":agent_run_id,"action":"get_auto_merge_context","section":"status"})
        );
        let page = json!({"section":"change_manifests","offset":120,"limit":u64::MAX,"expected_revision":"rev"});
        let mut expected = page.clone();
        expected["workspace_id"] = json!(workspace_id);
        expected["agent_run_id"] = json!(agent_run_id);
        expected["action"] = json!("get_auto_merge_context");
        assert_eq!(read(page), expected);
        assert_eq!(
            body(Operation::PrepareWiki(WriteInput {
                request_id: "base".into()
            }))["action"],
            "prepare_wiki"
        );
        let publish = body(Operation::PublishAutoMerge(WriteInput {
            request_id: "submit".into(),
        }));
        assert_eq!(publish["action"], "publish_auto_merge");
        assert_eq!(publish["request_id"], "submit");
    }
}
