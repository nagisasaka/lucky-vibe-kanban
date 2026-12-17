use executors::account_usage::{Provider, Request};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    Remote,
    read::{arguments, definition},
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    /// Omit for Main. A Worker UUID cannot be combined with session_id.
    execution_host_id: Option<String>,
    engine: Provider,
    #[serde(default)]
    include_usage: bool,
    /// Existing LVK Session UUID. Requests usage even when include_usage is false.
    session_id: Option<Uuid>,
}

impl Args {
    fn request(self) -> Request {
        Request {
            engine: self.engine,
            include_usage: self.session_id.is_some() || self.include_usage,
            session_id: self.session_id,
            workspace_id: None,
            project_id: None,
        }
    }
}

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    let mut tool = definition::<Args>(
        "get_provider_usage",
        "Read the provider account's quota and, when supported, cumulative account or existing Session usage. Uses the selected host's default account through the official CLI and requires administrator or authenticated internal read access. Estimated costs are separate from subscription charges. For Run-level tokens, use get_token_usage.",
    );
    if let Some(annotations) = &mut tool.annotations {
        annotations.open_world_hint = Some(true);
    }
    vec![tool]
}
pub(super) async fn call(remote: &Remote, args: Value) -> anyhow::Result<Value> {
    let args = arguments::<Args>(args)?;
    // Check delegation before even resolving the server-global launcher/auth.
    let authorized = server_access::ACTOR
        .try_with(|p| {
            crate::provider_usage::allows_server_context(
                p.admin,
                p.channel,
                p.scopes.contains("lvk:read"),
            )
        })
        .unwrap_or(false);
    anyhow::ensure!(
        authorized,
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Permission,
            "Server-managed account usage requires an administrator or authenticated internal agent with read access"
        )
    );
    if let Some(id) = super::execution_hosts::worker(args.execution_host_id.as_deref())? {
        anyhow::ensure!(
            args.session_id.is_none(),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "Worker account queries do not accept session_id"
            )
        );
        return remote
            .query_worker(
                id,
                executors::host_query::Query::Usage {
                    engine: args.engine,
                    include_usage: args.include_usage,
                },
            )
            .await;
    }
    let mut request = args.request();
    if let Some(session) = request.session_id {
        let workspace: uuid::Uuid =
            sqlx::query_scalar("SELECT workspace_id FROM sessions WHERE id=?")
                .bind(session)
                .fetch_optional(&remote.pool)
                .await?
                .ok_or_else(|| super::errors::rejection(utils::mcp_error::Category::NotFound))?;
        let (project, _) = remote.workspace_membership(workspace).await?;
        request.workspace_id = Some(workspace);
        request.project_id = project;
    }
    let account_usage_unsupported = matches!(request.engine, Provider::ClaudeCode)
        && request.session_id.is_none()
        && request.include_usage;
    if account_usage_unsupported {
        request.include_usage = false;
    }
    let mut result = crate::provider_usage::read(&remote.pool, request, authorized).await?;
    if account_usage_unsupported {
        mark_account_usage_unsupported(&mut result);
    }
    Ok(result)
}

fn mark_account_usage_unsupported(result: &mut Value) {
    result["result"]["usage"] = json!({
        "status": "unsupported",
        "reason": "The provider does not expose cumulative account usage on the passive connection",
        "data": null
    });
}

#[cfg(test)]
mod tests {
    use executors::{
        account_usage::Request, executors::BaseCodingAgent, profile::ExecutorProfileId,
    };
    use serde_json::json;
    use uuid::Uuid;

    use super::*;
    #[test]
    fn public_arguments_enable_session_usage_and_reject_internal_ids() {
        let id = Uuid::new_v4();
        for include_usage in [json!(null), json!(false), json!(true)] {
            let mut input = json!({"engine":"codex","session_id":id});
            if !include_usage.is_null() {
                input["include_usage"] = include_usage;
            }
            let request = arguments::<Args>(input).unwrap().request();
            assert!(request.include_usage);
            assert_eq!(request.session_id, Some(id));
            assert!(request.workspace_id.is_none() && request.project_id.is_none());
        }
        assert!(
            !arguments::<Args>(json!({"engine":"codex"}))
                .unwrap()
                .request()
                .include_usage
        );
        for key in ["workspace_id", "project_id", "native_session_id"] {
            let mut json = json!({"engine":"codex"});
            json[key] = json!(id);
            assert!(arguments::<Args>(json).is_err());
        }
        let mut result = json!({"result":{"quota":{"status":"fresh","data":{"window":1}},"usage":{"status":"not_requested","data":null}}});
        let quota = result["result"]["quota"].clone();
        mark_account_usage_unsupported(&mut result);
        assert_eq!(result["result"]["quota"], quota);
        assert_eq!(result["result"]["usage"]["status"], "unsupported");
        assert!(result["result"]["usage"]["data"].is_null());
    }

    #[tokio::test]
    async fn provider_usage_authorizes_account_and_native_session_before_launch_without_writes() {
        let (remote, _, _, target, _) = super::super::runtime_write_tests::fixture().await;
        let account = json!({"engine":"codex"});
        // Absence of an authenticated administrator never falls back to local admin.
        assert!(call(&remote, account.clone()).await.is_err());
        assert!(
            crate::provider_usage::read(
                &remote.pool,
                serde_json::from_value(account.clone()).unwrap(),
                false
            )
            .await
            .is_err()
        );
        let profile = ExecutorProfileId::new(BaseCodingAgent::Codex);
        let account: Request = serde_json::from_value(account).unwrap();
        assert!(
            crate::provider_usage::resolve_native(&remote.pool, &account, &profile)
                .await
                .unwrap()
                .is_none()
        );
        let mut args = json!({"engine":"codex","include_usage":true,"session_id":target.session_id,"workspace_id":target.workspace_id,"project_id":target.project_id});
        sqlx::query("INSERT INTO agent_provider_sessions(id,session_id,schema_version,provider_id,runtime_profile_id,provider_session_id,session_reference,observed_at) VALUES(?,?,1,'codex','CODEX:DEFAULT','native-not-a-run-id','{}',datetime('now','subsec'))")
            .bind(Uuid::new_v4()).bind(target.session_id).execute(&remote.pool).await.unwrap();
        let request: Request = serde_json::from_value(args.clone()).unwrap();
        assert_eq!(
            crate::provider_usage::resolve_native(&remote.pool, &request, &profile)
                .await
                .unwrap()
                .as_deref(),
            Some("native-not-a-run-id")
        );
        for field in ["project_id", "workspace_id", "session_id"] {
            let mut foreign = args.clone();
            foreign[field] = json!(Uuid::new_v4());
            assert!(
                crate::provider_usage::resolve_native(
                    &remote.pool,
                    &serde_json::from_value(foreign).unwrap(),
                    &profile
                )
                .await
                .is_err()
            );
        }
        args["engine"] = json!("claude_code");
        assert!(
            crate::provider_usage::resolve_native(
                &remote.pool,
                &serde_json::from_value(args).unwrap(),
                &profile
            )
            .await
            .is_err()
        );
        sqlx::query("UPDATE agent_provider_sessions SET runtime_profile_id='CODEX:OTHER'")
            .execute(&remote.pool)
            .await
            .unwrap();
        assert!(
            crate::provider_usage::resolve_native(&remote.pool, &request, &profile)
                .await
                .is_err()
        );
        let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_runs")
            .fetch_one(&remote.pool)
            .await
            .unwrap();
        let commands: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_run_commands")
            .fetch_one(&remote.pool)
            .await
            .unwrap();
        assert_eq!(runs, 1);
        assert_eq!(commands, 0);
    }
}
