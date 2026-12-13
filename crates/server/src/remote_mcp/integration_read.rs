use anyhow::ensure;
use db::models::integration::IntegrationRun;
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
    project_id: Option<Uuid>,
    repository_id: Option<Uuid>,
    issue_id: Option<Uuid>,
    source_workspace_id: Option<Uuid>,
    workspace_id: Option<Uuid>,
    status: Option<String>,
    /// Items per page (default 20, capped at 50).
    #[serde(default = "super::default_limit")]
    #[schemars(range(min = 1))]
    limit: u64,
    /// Pass next_cursor with the same filters.
    cursor: Option<Uuid>,
}
#[derive(Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Section {
    #[default]
    Summary,
    Sources,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DetailArgs {
    auto_merge_id: Uuid,
    /// Defaults to summary for publication and Wiki status. Select sources for pinned commits.
    #[serde(default)]
    section: Section,
    /// Continue sources with next_offset.
    #[serde(default)]
    offset: u32,
    /// Items per page (default 20, capped at 50).
    #[serde(default = "super::default_limit")]
    #[schemars(range(min = 1))]
    limit: u64,
    /// Required after offset zero. Pass revision from the previous page.
    expected_revision: Option<String>,
}

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    vec![
        definition::<ListArgs>(
            "list_auto_merges",
            "List Auto-merge history and execution status, newest first.",
        ),
        definition::<DetailArgs>(
            "get_auto_merge",
            "Check Auto-merge publication status or list pinned sources. Use conversation.agent_run_id with get_run_result for the assigned agent’s report and with list_run_events and get_run for progress and saved logs.",
        ),
    ]
}
pub(super) async fn call(remote: &Remote, name: &str, args: Value) -> anyhow::Result<Value> {
    match name {
        "list_auto_merges" => remote.integrations(arguments(args)?).await,
        "get_auto_merge" => remote.integration(arguments(args)?).await,
        _ => anyhow::bail!("Unknown Auto-merge read tool"),
    }
}

impl Remote {
    async fn integrations(&self, args: ListArgs) -> anyhow::Result<Value> {
        if let Some(project) = args.project_id {
            self.require_project(project).await?;
        }
        let limit = super::read::page_limit(args.limit, 50)?;
        let visible = self.visible_projects();
        let filter = "lower(hex(project_id)) IN (SELECT value FROM json_each(?1)) AND (?2 IS NULL OR project_id=?2) AND (?3 IS NULL OR repository_id=?3) AND (?4 IS NULL OR workspace_id=?4) AND (?5 IS NULL OR status=?5) AND ((?6 IS NULL AND ?7 IS NULL) OR EXISTS (SELECT 1 FROM json_each(payload,'$.sources') s WHERE (?6 IS NULL OR json_extract(s.value,'$.selection.card_id')=?6) AND (?7 IS NULL OR json_extract(s.value,'$.selection.workspace_id')=?7)))";
        let issue = args.issue_id.map(|id| id.to_string());
        let source = args.source_workspace_id.map(|id| id.to_string());
        let before = if let Some(cursor) = args.cursor {
            let sql = format!("SELECT created_at FROM integration_runs WHERE {filter} AND id=?8");
            Some(
                sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(sql))
                    .bind(&visible)
                    .bind(args.project_id)
                    .bind(args.repository_id)
                    .bind(args.workspace_id)
                    .bind(&args.status)
                    .bind(&issue)
                    .bind(&source)
                    .bind(cursor)
                    .fetch_optional(&self.pool)
                    .await?
                    .ok_or_else(|| {
                        super::errors::rejection(utils::mcp_error::Category::Conflict)
                    })?,
            )
        } else {
            None
        };
        let sql = format!(
            "SELECT id,project_id,repository_id,target_ref,status,created_at,updated_at,json_extract(payload,'$.published') AS published,json_array_length(payload,'$.sources') AS source_count FROM integration_runs WHERE {filter} AND (?8 IS NULL OR created_at<?8 OR (created_at=?8 AND id<?9)) ORDER BY created_at DESC,id DESC LIMIT ?10"
        );
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(visible)
            .bind(args.project_id)
            .bind(args.repository_id)
            .bind(args.workspace_id)
            .bind(args.status)
            .bind(issue)
            .bind(source)
            .bind(before)
            .bind(args.cursor)
            .bind(limit + 1)
            .fetch_all(&self.pool)
            .await?;
        let items=rows.into_iter().map(|row|->anyhow::Result<Value>{Ok(json!({"id":row.try_get::<Uuid,_>("id")?,"repository_id":row.try_get::<Uuid,_>("repository_id")?,"target_ref":row.try_get::<String,_>("target_ref")?,"status":row.try_get::<String,_>("status")?,"created_at":row.try_get::<String,_>("created_at")?,"published":row.try_get::<Option<bool>,_>("published")?,"source_count":row.try_get::<Option<i64>,_>("source_count")?,"revision":row.try_get::<String,_>("updated_at")?,"url":self.config.project_url(row.try_get("project_id")?)}))}).collect::<anyhow::Result<Vec<_>>>()?;
        let mut result = page(items, limit);
        for row in result["items"].as_array_mut().unwrap() {
            let id = row.as_object_mut().unwrap().remove("id").unwrap();
            row["auto_merge_id"] = id;
        }
        Ok(result)
    }

    async fn integration(&self, args: DetailArgs) -> anyhow::Result<Value> {
        let limit = super::read::page_limit(args.limit, 50)?;
        let run = IntegrationRun::find(&self.pool, args.auto_merge_id)
            .await
            .map_err(|error| super::errors::rejection(super::errors::database_category(&error)))?;
        self.require_project(run.project_id).await?;
        ensure!(
            args.offset == 0 || args.expected_revision.is_some(),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "Supply expected_revision for subsequent Auto-merge pages"
            )
        );
        ensure!(
            args.expected_revision
                .as_ref()
                .is_none_or(|expected| expected == &run.updated_at),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Conflict,
                "Auto-merge changed; restart reading this section"
            )
        );
        let mut result = json!({"auto_merge_id":run.id,"project_id":run.project_id,"revision":run.updated_at,"status":run.status,"published":run.payload.published,"skip_validation":run.payload.skip_validation,"url":self.config.project_url(run.project_id)});
        result["diagnostics"] = match crate::routes::integrations::conversation::inspection(
            &self.pool, &run,
        )
        .await
        {
            Ok(value) => {
                json!({"repository_path":value["repository_path"],"candidate_branch":value["candidate_branch"],"observed_branch":value["observed_branch"],"branch_error":value["branch_error"],"observed_head":value["observed_head"],"head_error":value["head_error"]})
            }
            Err(error) => json!({"unavailable":error.to_string()}),
        };
        let request = run.payload.publication_request.as_ref();
        result["conversation"] = json!({
            "issue_id": run.payload.card_id,
            "workspace_id": run.workspace_id,
            "session_id": run.session_id,
            "agent_run_id": run.agent_run_id,
            "candidate_commit": request.map(|r| &r.candidate_commit).or(run.payload.result_commit.as_ref()),
            "publication_request": request,
            "wiki_enabled": run.payload.wiki_enabled,
            "stop": run.payload.stop
        });
        if matches!(args.section, Section::Summary) {
            ensure!(
                args.offset == 0,
                super::errors::rejection_with_message(
                    utils::mcp_error::Category::Validation,
                    "Summary has no further pages"
                )
            );
            result["lifecycle"] =
                super::integration_write::observation(self, run.project_id, run.id).await?;
            result["source_count"] = json!(run.payload.sources.len());
            result["repository_id"] = json!(run.repository_id);
            result["target_ref"] = json!(run.target_ref);
            result["result_commit"] = json!(run.payload.result_commit);
            result["error_present"] = json!(run.error.is_some());
            let wiki_result = request
                .filter(|_| run.payload.wiki_enabled && run.payload.publication_intent)
                .and_then(|r| r.wiki_commit.as_deref());
            result["wiki"] = json!({
                "enabled": run.payload.wiki_enabled,
                "published": run.payload.wiki_enabled && run.payload.published,
                "commit": wiki_result
            });
            return Ok(result);
        }
        let total = run.payload.sources.len();
        ensure!(
            args.offset as usize <= total,
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "Page offset is outside this Auto-merge section"
            )
        );
        let end = (args.offset as usize + limit as usize).min(total);
        let items = run.payload.sources.iter().enumerate().take(end).skip(args.offset as usize)
            .map(|(index, source)| json!({
                "index": index,
                "issue_id": source.selection.card_id,
                "workspace_id": source.selection.workspace_id,
                "expected_commit": source.selection.expected_commit,
                "frozen_commit": source.commit,
                "requirements_revision": source.requirements_revision,
                "done_result_truncated": source.done_result.as_ref().is_some_and(|s| s.chars().count() > 500),
                "done_result": source.done_result.as_deref().map(|s| s.chars().take(500).collect::<String>())
            }))
            .collect::<Vec<_>>();
        result["items"] = json!(items);
        result["offset"] = json!(args.offset);
        result["has_more"] = json!(end < total);
        result["next_offset"] = json!(if end < total { Some(end) } else { None });
        Ok(result)
    }
}
