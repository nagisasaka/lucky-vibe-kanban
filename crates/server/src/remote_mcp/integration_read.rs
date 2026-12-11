use anyhow::ensure;
use db::models::integration::IntegrationRun;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqlitePool};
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
    #[serde(default = "super::default_limit")]
    #[schemars(range(min = 1, max = 50))]
    limit: u32,
    /// Pass next_cursor with the same filters.
    cursor: Option<Uuid>,
}
#[derive(Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Section {
    #[default]
    Summary,
    Sources,
    Validation,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DetailArgs {
    auto_merge_id: Uuid,
    /// Defaults to summary. Sources are pinned commits. Validation reports code-commit evidence, including skipped checks. Publication and Wiki updates have separate outcomes.
    #[serde(default)]
    section: Section,
    /// Continue sources or validation with next_offset.
    #[serde(default)]
    offset: u32,
    #[serde(default = "super::default_limit")]
    #[schemars(range(min = 1, max = 50))]
    limit: u32,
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
            "Read an Auto-merge result and status. Use section to select the summary, merge sources, or validation results. Use the validation item or running validation receipt agent_run_id and process_id with get_run(section=evidence, evidence_ref=process_id) to read saved host output.",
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
        ensure!(
            (1..=50).contains(&args.limit),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "limit must be between 1 and 50"
            )
        );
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
            .bind(args.limit + 1)
            .fetch_all(&self.pool)
            .await?;
        let items=rows.into_iter().map(|row|->anyhow::Result<Value>{Ok(json!({"id":row.try_get::<Uuid,_>("id")?,"repository_id":row.try_get::<Uuid,_>("repository_id")?,"target_ref":row.try_get::<String,_>("target_ref")?,"status":row.try_get::<String,_>("status")?,"created_at":row.try_get::<String,_>("created_at")?,"published":row.try_get::<Option<bool>,_>("published")?,"source_count":row.try_get::<Option<i64>,_>("source_count")?,"revision":row.try_get::<String,_>("updated_at")?,"url":self.config.project_url(row.try_get("project_id")?)}))}).collect::<anyhow::Result<Vec<_>>>()?;
        let mut result = page(items, args.limit);
        for row in result["items"].as_array_mut().unwrap() {
            let id = row.as_object_mut().unwrap().remove("id").unwrap();
            row["auto_merge_id"] = id;
        }
        Ok(result)
    }

    async fn integration(&self, args: DetailArgs) -> anyhow::Result<Value> {
        ensure!(
            (1..=50).contains(&args.limit),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "limit must be between 1 and 50"
            )
        );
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
        result["conversation"] = json!({"issue_id":run.payload.card_id,"workspace_id":run.workspace_id,"session_id":run.session_id,"agent_run_id":run.agent_run_id,"candidate_commit":run.payload.result_commit,"evidence_count":run.payload.evidence.len(),"publication_request":run.payload.publication_request,"wiki_enabled":run.payload.wiki_enabled,"stop":run.payload.stop});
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
            let wiki_result = run
                .payload
                .result_commit
                .as_ref()
                .filter(|_| run.payload.wiki_enabled && run.payload.publication_intent);
            result["wiki"] = json!({"enabled":run.payload.wiki_enabled,"published":run.payload.published,"commit":wiki_result});
            result["validation"] = json!({"recorded":run.payload.evidence.len(),"details_tool":"get_auto_merge(section=validation)","scope":"code_commit on each evidence; never final Wiki SHA"});
            return Ok(result);
        }
        if matches!(args.section, Section::Validation) {
            let start = args.offset as usize;
            ensure!(
                start <= run.payload.evidence.len(),
                super::errors::rejection_with_message(
                    utils::mcp_error::Category::Validation,
                    "Evidence offset out of range"
                )
            );
            let end = (start + args.limit as usize).min(run.payload.evidence.len());
            result["items"] = json!(&run.payload.evidence[start..end]);
            if start == 0 {
                result["pending_validation"] = json!(pending_validation(&self.pool, &run).await?);
            }
            result["offset"] = json!(start);
            result["has_more"] = json!(end < run.payload.evidence.len());
            result["next_offset"] = json!(if end < run.payload.evidence.len() {
                Some(end)
            } else {
                None
            });
            return Ok(result);
        }
        let total = match args.section {
            Section::Sources => run.payload.sources.len(),
            Section::Validation => unreachable!(),
            Section::Summary => unreachable!(),
        };
        ensure!(
            args.offset as usize <= total,
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "Page offset is outside this Auto-merge section"
            )
        );
        let end = (args.offset as usize + args.limit as usize).min(total);
        let items=(args.offset as usize..end).map(|index|match args.section {
            Section::Sources=>{
                let source=&run.payload.sources[index];
                json!({"index":index,"issue_id":source.selection.card_id,"workspace_id":source.selection.workspace_id,"expected_commit":source.selection.expected_commit,"frozen_commit":source.commit,"requirements_revision":source.requirements_revision,"done_result_truncated":source.done_result.as_ref().is_some_and(|s|s.chars().count()>500),"done_result":source.done_result.as_deref().map(|s|s.chars().take(500).collect::<String>())})
            }
            Section::Validation=>unreachable!(),
            Section::Summary=>unreachable!(),
        }).collect::<Vec<_>>();
        result["items"] = json!(items);
        result["offset"] = json!(args.offset);
        result["has_more"] = json!(end < total);
        result["next_offset"] = json!(if end < total { Some(end) } else { None });
        Ok(result)
    }
}

// A verify receipt is persisted before entering the wait loop. It can
// outlive both the process and the integration, without becoming evidence.
async fn pending_validation(pool: &SqlitePool, run: &IntegrationRun) -> anyhow::Result<Vec<Value>> {
    let Some(session) = run.session_id else {
        return Ok(Vec::new());
    };
    let running: Vec<Uuid> = sqlx::query_scalar(
        "SELECT p.id FROM integration_runs i
         JOIN execution_processes p ON p.session_id=i.session_id
         WHERE i.id=? AND i.session_id=? AND i.status IN ('integrating','validating')
           AND i.cancel_requested=0 AND p.status='running' AND p.run_reason='integrationvalidation'",
    )
    .bind(run.id)
    .bind(session)
    .fetch_all(pool)
    .await?;
    Ok(run.payload.history.iter().filter_map(|entry| {
        let input = &entry["input"];
        let process: Uuid = entry["process_id"].as_str()?.parse().ok()?;
        let request: Uuid = entry["request_id"].as_str()?.parse().ok()?;
        let workspace: Uuid = input["workspace_id"].as_str()?.parse().ok()?;
        let owner: Uuid = input["agent_run_id"].as_str()?.parse().ok()?;
        if input["action"] != "verify" || Some(workspace) != run.workspace_id
            || !running.contains(&process)
            || run.payload.evidence.iter().any(|e| e.request_id == request)
        {
            return None;
        }
        Some(json!({"agent_run_id":owner,"process_id":process,"code_commit":entry["candidate_commit"]}))
    }).collect())
}
