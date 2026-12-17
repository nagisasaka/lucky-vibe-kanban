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
