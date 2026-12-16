use anyhow::ensure;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use super::{
    Remote,
    read::{arguments, definition, page},
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    project_id: Uuid,
    workspace_id: Uuid,
    /// Run whose accepted commands are listed. Delivery does not establish implementation completion. Refresh the first page to see newly observed direct steering.
    agent_run_id: Uuid,
    /// Items per page (default 20, capped at 50).
    #[serde(default = "super::default_limit")]
    #[schemars(range(min = 1))]
    limit: u64,
    /// Pass next_cursor from the previous page for the same Run.
    cursor: Option<Uuid>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CommandArgs {
    project_id: Uuid,
    workspace_id: Uuid,
    agent_run_id: Uuid,
    /// Command ID from list_run_commands. Details exclude runtime envelopes, native handles, and execution approval contents.
    command_id: Uuid,
    /// Zero-based character offset. Continue with next_offset.
    #[serde(default)]
    offset: u32,
    /// Unicode characters per page (default 8000, capped at 16000).
    #[serde(default = "super::read::text_limit")]
    #[schemars(range(min = 1))]
    limit: u64,
}

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    vec![
        definition::<ListArgs>(
            "list_run_commands",
            "List a Run's steering instructions, answers to questions, and control actions, newest first. Use get_run_command for details.",
        ),
        definition::<CommandArgs>(
            "get_run_command",
            "Read the details of one steering instruction, answer to a question, or Goal instruction for a Run.",
        ),
    ]
}

pub(super) async fn call(remote: &Remote, name: &str, args: Value) -> anyhow::Result<Value> {
    match name {
        "list_run_commands" => remote.commands(arguments(args)?).await,
        "get_run_command" => remote.command(arguments(args)?).await,
        _ => anyhow::bail!("Unknown activity tool"),
    }
}

impl Remote {
    pub(super) async fn require_run(
        &self,
        project: Uuid,
        workspace: Uuid,
        run: Uuid,
    ) -> anyhow::Result<Option<Uuid>> {
        let issue = self.require_runtime_workspace(project, workspace).await?;
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agent_runs WHERE id=? AND workspace_id=?)",
        )
        .bind(run)
        .bind(workspace)
        .fetch_one(&self.pool)
        .await?;
        ensure!(
            exists,
            super::errors::rejection_with_message(
                utils::mcp_error::Category::NotFound,
                "Run does not exist in this Workspace"
            )
        );
        Ok(issue)
    }

    async fn commands(&self, args: ListArgs) -> anyhow::Result<Value> {
        let issue = self
            .require_run(args.project_id, args.workspace_id, args.agent_run_id)
            .await?;
        let limit = super::read::page_limit(args.limit, 50)?;
        let before:Option<String>=match args.cursor {
            Some(cursor)=>Some(sqlx::query_scalar("SELECT created_at FROM agent_run_commands WHERE command_id=? AND agent_run_id=?").bind(cursor).bind(args.agent_run_id).fetch_optional(&self.pool).await?.ok_or_else(||anyhow::anyhow!("Stale or foreign command cursor; refresh activity"))?),
            None=>None,
        };
        let rows=sqlx::query("SELECT command_id,delivery_status,delivery_attempts,failure_kind,admitted_attempt_id,target_event_id,retry_of,created_at,updated_at,json_extract(command_envelope,'$.command.type') AS kind FROM agent_run_commands WHERE agent_run_id=? AND (? IS NULL OR created_at<? OR (created_at=? AND command_id<?)) ORDER BY created_at DESC,command_id DESC LIMIT ?")
            .bind(args.agent_run_id).bind(&before).bind(&before).bind(&before).bind(args.cursor).bind(limit+1).fetch_all(&self.pool).await?;
        let items=rows.into_iter().map(|row|->anyhow::Result<Value>{
            let kind:Option<String>=row.try_get("kind")?;
            Ok(json!({"id":row.try_get::<Uuid,_>("command_id")?,"run_id":args.agent_run_id,"workspace_id":args.workspace_id,"kind":kind,"delivery_status":row.try_get::<String,_>("delivery_status")?,
                "delivery_attempts":row.try_get::<i64,_>("delivery_attempts")?,
                "failure_kind":row.try_get::<Option<String>,_>("failure_kind")?,
                "admitted_attempt_id":row.try_get::<Option<Uuid>,_>("admitted_attempt_id")?,
                "target_event_id":row.try_get::<Option<Uuid>,_>("target_event_id")?,
                "retry_of":row.try_get::<Option<Uuid>,_>("retry_of")?,"created_at":row.try_get::<String,_>("created_at")?,"updated_at":row.try_get::<String,_>("updated_at")?,"instruction_readable":matches!(kind.as_deref(),Some("steer"|"submit_input"|"goal_update")),"implementation_unverified":true,"url":self.workspace_link((!args.project_id.is_nil()).then_some(args.project_id),issue,args.workspace_id)}))
        }).collect::<anyhow::Result<Vec<_>>>()?;
        Ok(page(items, limit))
    }

    async fn command(&self, args: CommandArgs) -> anyhow::Result<Value> {
        let issue = self
            .require_run(args.project_id, args.workspace_id, args.agent_run_id)
            .await?;
        let limit = super::read::page_limit(args.limit, 16000)?;
        let row=sqlx::query("SELECT delivery_status,delivery_attempts,failure_kind,admitted_attempt_id,target_event_id,retry_of,json_extract(command_envelope,'$.command.type') AS kind,CASE json_extract(command_envelope,'$.command.type') WHEN 'steer' THEN json_extract(command_envelope,'$.command.data.content') WHEN 'submit_input' THEN json_extract(command_envelope,'$.command.data.content') WHEN 'goal_update' THEN json_extract(command_envelope,'$.command.data.objective') ELSE NULL END AS content FROM agent_run_commands WHERE command_id=? AND agent_run_id=?")
            .bind(args.command_id).bind(args.agent_run_id).fetch_optional(&self.pool).await?.ok_or_else(||anyhow::anyhow!("Command does not exist in this run"))?;
        let text: Option<String> = row.try_get("content")?;
        let available = text.is_some();
        let text = text.unwrap_or_default();
        let total = text.chars().count();
        ensure!(
            args.offset as usize <= total,
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "Instruction offset is outside the content"
            )
        );
        let end = (args.offset as usize + limit as usize).min(total);
        Ok(
            json!({"command_id":args.command_id,"run_id":args.agent_run_id,"kind":row.try_get::<Option<String>,_>("kind")?,"delivery_status":row.try_get::<String,_>("delivery_status")?,
                "delivery_attempts":row.try_get::<i64,_>("delivery_attempts")?,
                "failure_kind":row.try_get::<Option<String>,_>("failure_kind")?,
                "admitted_attempt_id":row.try_get::<Option<Uuid>,_>("admitted_attempt_id")?,
                "target_event_id":row.try_get::<Option<Uuid>,_>("target_event_id")?,
                "retry_of":row.try_get::<Option<Uuid>,_>("retry_of")?,"instruction_available":available,"content":text.chars().skip(args.offset as usize).take(limit as usize).collect::<String>(),"offset":args.offset,"has_more":end<total,"next_offset":if end<total {Some(end)} else {None},"implementation_unverified":true,"url":self.workspace_link((!args.project_id.is_nil()).then_some(args.project_id),issue,args.workspace_id)}),
        )
    }
}
