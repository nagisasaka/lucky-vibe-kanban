//! Bounded read projections over the existing local Board records. Reads do not
//! initialise metadata, reconcile jobs, or invoke a model.
use anyhow::ensure;
use api_types::issue_search_mcp::{
    IssueMechanicalFilters, IssuePageArgs, McpIssueListArgs, McpIssueSearchArgs,
};
use rmcp::model::Tool;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use utils::mcp_error::Category;
use uuid::Uuid;

use super::{
    Remote,
    issue_search::{self, Projection, Query},
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProjectArgs {
    project_id: Uuid,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct IssueArgs {
    project_id: Uuid,
    issue_id: Uuid,
    #[serde(default)]
    offset: u32,
    #[serde(default = "text_limit")]
    #[schemars(range(min = 1, max = 16000))]
    limit: u32,
    /// Required after the first page, to prevent combining changed requirements.
    expected_revision: Option<String>,
}
pub(super) fn text_limit() -> u32 {
    8000
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WorkspaceListArgs {
    project_id: Uuid,
    issue_id: Uuid,
    #[serde(default = "super::default_limit")]
    #[schemars(range(min = 1, max = 50))]
    limit: u32,
    cursor: Option<Uuid>,
}

pub(super) fn definition<T: JsonSchema>(name: &str, description: &str) -> Tool {
    serde_json::from_value(json!({"name":name,"description":description,"inputSchema":schemars::schema_for!(T),"annotations":{"readOnlyHint":true,"destructiveHint":false,"openWorldHint":false},"_meta":{"securitySchemes":[{"type":"oauth2","scopes":["lvk:read"]}]}})).expect("read tool schema")
}

pub(super) fn tools() -> Vec<Tool> {
    vec![
        definition::<ProjectArgs>(
            "get_project",
            "Read current Project totals and status counts. Counts are facts, not evidence of test, merge or Wiki success. Use list_issues for individual work.",
        ),
        definition::<McpIssueListArgs>(
            "list_issues",
            "Inspect the board with mechanical conditions. archived defaults to false (unarchived); use true or 'all' explicitly. Filters combine with AND. Default 50, maximum 200. Follow next_cursor with the same conditions in created_at DESC, ID DESC order. Use search_issues to find past or related work and get_issue to read a body.",
        ),
        definition::<McpIssueSearchArgs>(
            "search_issues",
            "Find work by keyword or semantic query. archived defaults to 'all'; false selects unarchived and true selects archived. Keyword mode combines literal terms (2+ Unicode code points each after normalization) with AND or OR. Semantic mode ranks Issues by their closest title, selected specification, or current comment chunk. match_source identifies that source; use get_issue_version or get_issue_comment when a source ID is returned. Mechanical filters are applied first. Default 50, maximum 200. Follow next_cursor with identical conditions. Coverage describes indexing of the eligible Issues. Combine candidates by ID and read their bodies with get_issue. To share a chosen subset, use the response ui_origin plus /projects/<project_id>/graph?issues=<comma-separated Issue UUIDs>. Optional title is URL-encoded plain text, issue focuses one UUID, and scope=all retains the selection while showing the whole graph. If ui_origin is null, no canonical UI origin is configured.",
        ),
        definition::<IssueArgs>(
            "get_issue",
            "Read current agreed requirements in character pages (up to 16000). Use returned revision for subsequent pages and before edits/start. Returns parent_issue_id (null means no parent); use list_issue_relationships for incoming/outgoing relations. An Issue may have multiple Workspaces.",
        ),
        definition::<WorkspaceListArgs>(
            "list_issue_workspaces",
            "List every attempt for one Issue in pages up to 50. Choose an explicit Workspace; do not assume all attempts should be continued or merged.",
        ),
    ]
}

pub(super) fn arguments<T: serde::de::DeserializeOwned>(args: Value) -> anyhow::Result<T> {
    serde_json::from_value(args)
        .map_err(|_| super::errors::rejection(utils::mcp_error::Category::Validation))
}

pub(super) async fn call(remote: &Remote, name: &str, args: Value) -> anyhow::Result<Value> {
    match name {
        "get_project" => remote.project(arguments(args)?).await,
        "list_issues" => {
            let args: McpIssueListArgs = arguments(args)?;
            remote
                .issues(args.project_id, args.page, args.filters, Query::List)
                .await
        }
        "search_issues" => {
            let args: McpIssueSearchArgs = arguments(args)?;
            let (project, page, filters, query) =
                Query::from_args(args).map_err(|error| error.as_diagnostic())?;
            remote.issues(project, page, filters, query).await
        }
        "get_issue" => remote.issue(arguments(args)?).await,
        "list_issue_workspaces" => remote.issue_workspaces(arguments(args)?).await,
        _ => Err(super::errors::rejection(Category::Validation)),
    }
}

pub(super) fn page(items: Vec<Value>, limit: u32) -> Value {
    let more = items.len() > limit as usize;
    let items: Vec<_> = items.into_iter().take(limit as usize).collect();
    let next = if more {
        items.last().map(|item| item["id"].clone())
    } else {
        None
    };
    json!({"items":items,"has_more":more,"next_cursor":next,"observed_at":chrono::Utc::now(),"consistency":"live; restart listing after concurrent changes"})
}

impl Remote {
    pub(super) async fn require_project(&self, project: Uuid) -> anyhow::Result<()> {
        if !self.config.project_ids.contains(&project) {
            return Err(super::errors::rejection_with_message(
                utils::mcp_error::Category::Permission,
                "Project is not available to this connection",
            ));
        }
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id=?)")
            .bind(project)
            .fetch_one(&self.pool)
            .await
            .map_err(|error| super::errors::rejection(super::errors::database_category(&error)))?;
        if !exists {
            return Err(super::errors::rejection(
                utils::mcp_error::Category::NotFound,
            ));
        }
        Ok(())
    }

    pub(super) async fn require_issue(&self, project: Uuid, issue: Uuid) -> anyhow::Result<()> {
        self.require_project(project).await?;
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM local_issues WHERE id=? AND project_id=?)",
        )
        .bind(issue)
        .bind(project)
        .fetch_one(&self.pool)
        .await
        .map_err(|error| super::errors::rejection(super::errors::database_category(&error)))?;
        if !exists {
            return Err(super::errors::rejection(
                utils::mcp_error::Category::NotFound,
            ));
        }
        Ok(())
    }

    pub(super) async fn require_workspace(
        &self,
        project: Uuid,
        workspace: Uuid,
    ) -> anyhow::Result<Uuid> {
        self.require_project(project).await?;
        let issue = sqlx::query_scalar("SELECT l.issue_id FROM local_workspace_links l JOIN local_issues i ON i.id=l.issue_id JOIN workspaces w ON w.id=l.workspace_id WHERE l.workspace_id=? AND l.project_id=? AND i.project_id=?")
            .bind(workspace).bind(project).bind(project).fetch_optional(&self.pool).await.map_err(|error| super::errors::rejection(super::errors::database_category(&error)))?;
        issue.ok_or_else(|| super::errors::rejection(utils::mcp_error::Category::NotFound))
    }

    async fn project(&self, args: ProjectArgs) -> anyhow::Result<Value> {
        self.require_project(args.project_id).await?;
        let project = sqlx::query("SELECT substr(name,1,500) AS name,length(name)>500 AS name_truncated,updated_at FROM projects WHERE id=?").bind(args.project_id).fetch_one(&self.pool).await?;
        let statuses = self
            .project_statuses(super::project_read::ListArgs {
                project_id: args.project_id,
                limit: 50,
                cursor: None,
            })
            .await?;
        let activity = self.project_activity(args.project_id).await?;
        let merges = self.project_merges(args.project_id).await?;
        let total: i64 = sqlx::query_scalar("SELECT count(*) FROM local_issues WHERE project_id=?")
            .bind(args.project_id)
            .fetch_one(&self.pool)
            .await?;
        Ok(
            json!({"id":args.project_id,"name":project.try_get::<String,_>("name")?,"name_truncated":project.try_get::<bool,_>("name_truncated")?,"revision":project.try_get::<String,_>("updated_at")?,"issue_count":total,"statuses":statuses["items"],"statuses_incomplete":statuses["has_more"],"statuses_next_cursor":statuses["next_cursor"],"statuses_tool":"list_project_statuses","activity":activity,"merges":merges,"url":self.config.project_url(args.project_id),"observed_at":chrono::Utc::now()}),
        )
    }

    async fn issues(
        &self,
        project: Uuid,
        page: IssuePageArgs,
        filters: IssueMechanicalFilters,
        query: Query,
    ) -> anyhow::Result<Value> {
        self.require_project(project).await?;
        issue_search::read(
            &self.pool,
            project,
            page,
            filters,
            query,
            Projection::Remote(&self.config.public_base_url),
        )
        .await
        .map_err(|error| error.as_diagnostic())
    }

    async fn issue(&self, args: IssueArgs) -> anyhow::Result<Value> {
        self.require_issue(args.project_id, args.issue_id).await?;
        ensure!(
            (1..=16000).contains(&args.limit),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "limit must be between 1 and 16000 characters"
            )
        );
        ensure!(
            args.offset == 0 || args.expected_revision.is_some(),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "Supply expected_revision when reading another requirements page"
            )
        );
        let row = sqlx::query("SELECT substr(title,1,500) AS title,length(title)>500 AS title_truncated,simple_id,status_id,parent_issue_id,archived,coalesce(priority,'medium') AS priority,updated_at,substr(coalesce(description,''),?,?) AS content,length(coalesce(description,'')) AS total FROM local_issues WHERE id=? AND project_id=?")
            .bind(i64::from(args.offset)+1).bind(args.limit).bind(args.issue_id).bind(args.project_id).fetch_one(&self.pool).await?;
        let revision: String = row.try_get("updated_at")?;
        ensure!(
            args.expected_revision
                .as_ref()
                .is_none_or(|expected| expected == &revision),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Conflict,
                "Issue changed; restart reading requirements before acting"
            )
        );
        let total: i64 = row.try_get("total")?;
        ensure!(
            i64::from(args.offset) <= total,
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "Page offset is outside the requirements; restart reading"
            )
        );
        let next = i64::from(args.offset) + i64::from(args.limit);
        Ok(
            json!({"id":args.issue_id,"project_id":args.project_id,"archived":row.try_get::<bool,_>("archived")?,"simple_id":row.try_get::<String,_>("simple_id")?,"title":row.try_get::<String,_>("title")?,"title_truncated":row.try_get::<bool,_>("title_truncated")?,"priority":row.try_get::<String,_>("priority")?,"status_id":row.try_get::<Uuid,_>("status_id")?,"revision":revision,"parent_issue_id":row.try_get::<Option<Uuid>,_>("parent_issue_id")?,"review_target":{"issue_id":args.issue_id,"revision":revision},"description_page":row.try_get::<String,_>("content")?,"offset":args.offset,"total_characters":total,"next_offset":if next<total {Some(next)} else {None},"has_more":next<total,"url":self.config.issue_url(args.project_id,args.issue_id)}),
        )
    }

    async fn issue_workspaces(&self, args: WorkspaceListArgs) -> anyhow::Result<Value> {
        self.require_issue(args.project_id, args.issue_id).await?;
        ensure!(
            (1..=50).contains(&args.limit),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "limit must be between 1 and 50"
            )
        );
        if let Some(cursor) = args.cursor {
            ensure!(
                self.require_workspace(args.project_id, cursor).await? == args.issue_id,
                super::errors::rejection_with_message(
                    utils::mcp_error::Category::Validation,
                    "Cursor belongs to another Issue; restart listing"
                )
            );
        }
        let rows = sqlx::query("SELECT w.id,substr(w.name,1,500) AS name,w.archived,w.pinned,w.updated_at FROM workspaces w JOIN local_workspace_links l ON l.workspace_id=w.id WHERE l.project_id=? AND l.issue_id=? AND (? IS NULL OR w.id>?) ORDER BY w.id LIMIT ?")
            .bind(args.project_id).bind(args.issue_id).bind(args.cursor).bind(args.cursor).bind(args.limit+1).fetch_all(&self.pool).await?;
        let items = rows.into_iter().map(|row| -> anyhow::Result<Value> {
            let id: Uuid = row.try_get("id")?;
            Ok(json!({"id":id,"issue_id":args.issue_id,"name":row.try_get::<Option<String>,_>("name")?,"archived":row.try_get::<bool,_>("archived")?,"pinned":row.try_get::<bool,_>("pinned")?,"updated_at":row.try_get::<String,_>("updated_at")?,"url":self.config.workspace_url(args.project_id,args.issue_id,id)}))
        }).collect::<anyhow::Result<Vec<_>>>()?;
        Ok(page(items, args.limit))
    }
}
