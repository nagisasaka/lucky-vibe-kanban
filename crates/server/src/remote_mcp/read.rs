//! Bounded read projections over the existing local Board records. Reads do not
//! initialise metadata, reconcile jobs, or invoke a model.
use anyhow::ensure;
use api_types::issue_search_mcp::{
    IssueMechanicalFilters, IssuePageArgs, IssueTextPage, IssueTextSection, McpIssueListArgs,
    McpIssueSearchArgs,
};
use rmcp::model::Tool;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use utils::mcp_error::Category;
use uuid::Uuid;

use super::{
    Remote,
    issue_search::{self, Query},
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProjectArgs {
    project_id: Uuid,
}

pub(super) fn text_limit() -> u32 {
    8000
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WorkspaceListArgs {
    project_id: Option<Uuid>,
    issue_id: Option<Uuid>,
    archived: Option<bool>,
    issue_unlinked: Option<bool>,
    project_unassigned: Option<bool>,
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
            "Read Project attributes, Issue, Workspace and Session counts, and all statuses with Issue counts.",
        ),
        definition::<McpIssueListArgs>(
            "list_issues",
            "Inspect the board with mechanical conditions. archived defaults to false (unarchived); use true or 'all' explicitly. Filters combine with AND. Default 50, maximum 200. Follow next_cursor with the same conditions in created_at DESC, ID DESC order. Use issue_url_template with the returned id. Missing workspace_count means zero and missing title_truncated means false. Use get_issue for the edit token and full text.",
        ),
        definition::<McpIssueSearchArgs>(
            "search_issues",
            "Find work by keyword or semantic query. archived defaults to 'all'; false selects unarchived and true selects archived. Keyword mode combines literal terms (2+ Unicode code points each after normalization) with AND or OR. Semantic mode ranks Issues by their closest title, selected specification, acceptance result, or current comment chunk. For an acceptance_result match, read get_issue_version with section=acceptance_result. Mechanical filters are applied first. Default 50, maximum 200. Follow next_cursor with identical conditions. Coverage describes indexing of the eligible Issues. Combine candidates by ID and read their bodies with get_issue. To share a chosen subset, use the response ui_origin plus /projects/<project_id>/graph?issues=<comma-separated Issue UUIDs>. Optional title is URL-encoded plain text, issue focuses one UUID, and scope=all retains the selection while showing the whole graph. If ui_origin is null, no canonical UI origin is configured.",
        ),
        super::native_issue::tool(),
        definition::<WorkspaceListArgs>(
            "list_workspaces",
            "List Workspaces by Project, Issue, archive state or missing membership. Omitted filters include linked and unlinked Workspaces.",
        ),
    ]
}

pub(super) fn arguments<T: serde::de::DeserializeOwned>(args: Value) -> anyhow::Result<T> {
    serde_json::from_value(args)
        .map_err(|_| super::errors::rejection(utils::mcp_error::Category::Validation))
}

#[cfg(test)]
pub(super) async fn call(remote: &Remote, name: &str, args: Value) -> anyhow::Result<Value> {
    call_with_context(remote, name, args, None).await
}

pub(super) async fn call_with_context(
    remote: &Remote,
    name: &str,
    args: Value,
    binding: Option<super::native_issue::Binding>,
) -> anyhow::Result<Value> {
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
        super::native_issue::NAME => super::native_issue::get(remote, binding, args).await,
        "list_workspaces" => remote.issue_workspaces(arguments(args)?).await,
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

pub(super) const VISIBLE_WORKSPACES: &str = include_str!("sql/visible_workspaces.sql");

impl Remote {
    pub(super) fn visible_projects(&self) -> String {
        json!(
            self.config
                .project_ids
                .iter()
                .map(|p| p.simple().to_string())
                .collect::<Vec<_>>()
        )
        .to_string()
    }

    pub(super) fn workspace_link(
        &self,
        project: Option<Uuid>,
        issue: Option<Uuid>,
        workspace: Uuid,
    ) -> String {
        match project.zip(issue) {
            Some((p, i)) => self.config.workspace_url(p, i, workspace),
            None => format!("{}/workspaces/{workspace}", self.config.public_base_url),
        }
    }

    pub(super) async fn require_runtime_workspace(
        &self,
        project: Uuid,
        workspace: Uuid,
    ) -> anyhow::Result<Option<Uuid>> {
        let (owner, issue) = self.workspace_membership(workspace).await?;
        ensure!(
            owner == (!project.is_nil()).then_some(project),
            super::errors::rejection(Category::NotFound)
        );
        Ok(issue)
    }

    pub(super) async fn workspace_membership(
        &self,
        id: Uuid,
    ) -> anyhow::Result<(Option<Uuid>, Option<Uuid>)> {
        self.workspace_membership_on(&mut *self.pool.acquire().await?, id)
            .await
    }

    pub(super) async fn workspace_membership_on(
        &self,
        conn: &mut SqliteConnection,
        id: Uuid,
    ) -> anyhow::Result<(Option<Uuid>, Option<Uuid>)> {
        let sql =
            format!("{VISIBLE_WORKSPACES} SELECT project_id,issue_id FROM visible WHERE id=?2");
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(self.visible_projects())
            .bind(id)
            .fetch_optional(conn)
            .await?
            .ok_or_else(|| super::errors::rejection(Category::NotFound))
    }

    pub(super) async fn require_project(&self, project: Uuid) -> anyhow::Result<()> {
        self.require_project_on(&mut *self.pool.acquire().await?, project)
            .await
    }

    pub(super) async fn require_project_on(
        &self,
        conn: &mut SqliteConnection,
        project: Uuid,
    ) -> anyhow::Result<()> {
        if !self.config.project_ids.contains(&project) {
            return Err(super::errors::rejection_with_message(
                utils::mcp_error::Category::Permission,
                "Project is not available to this connection",
            ));
        }
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id=?)")
            .bind(project)
            .fetch_one(conn)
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
        let mut tx = self.pool.begin().await?;
        let project = sqlx::query("SELECT key,name,updated_at FROM projects WHERE id=?")
            .bind(args.project_id)
            .fetch_one(&mut *tx)
            .await?;
        let rows = sqlx::query("SELECT s.id,s.name,s.color,s.sort_order,s.hidden,s.kind,count(i.id) AS issue_count
            FROM local_project_statuses s LEFT JOIN local_issues i ON i.status_id=s.id AND i.project_id=s.project_id
            WHERE s.project_id=? GROUP BY s.id ORDER BY s.sort_order,s.id")
            .bind(args.project_id).fetch_all(&mut *tx).await?;
        let statuses = rows.iter().map(|row| -> anyhow::Result<Value> {
            Ok(json!({"id":row.try_get::<Uuid,_>("id")?, "name":row.try_get::<String,_>("name")?,
                "color":row.try_get::<String,_>("color")?, "sort_order":row.try_get::<i64,_>("sort_order")?,
                "hidden":row.try_get::<bool,_>("hidden")?, "kind":row.try_get::<Option<String>,_>("kind")?,
                "issue_count":row.try_get::<i64,_>("issue_count")?}))
        }).collect::<anyhow::Result<Vec<_>>>()?;
        let (workspaces,sessions): (i64,i64) = sqlx::query_as("SELECT count(DISTINCT w.id),count(s.id)
            FROM local_workspace_links l JOIN local_issues i ON i.id=l.issue_id AND i.project_id=l.project_id
            JOIN workspaces w ON w.id=l.workspace_id LEFT JOIN sessions s ON s.workspace_id=w.id WHERE l.project_id=?")
            .bind(args.project_id).fetch_one(&mut *tx).await?;
        let total: i64 = sqlx::query_scalar("SELECT count(*) FROM local_issues WHERE project_id=?")
            .bind(args.project_id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(
            json!({"id":args.project_id,"key":project.try_get::<String,_>("key")?,"name":project.try_get::<String,_>("name")?,
            "revision":project.try_get::<String,_>("updated_at")?, "issue_count":total,"statuses":statuses,
            "workspace_count":workspaces,"session_count":sessions,"url":self.config.project_url(args.project_id)}),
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
            &self.config.public_base_url,
        )
        .await
        .map_err(|error| error.as_diagnostic())
    }

    async fn issue_workspaces(&self, args: WorkspaceListArgs) -> anyhow::Result<Value> {
        ensure!(
            (1..=50).contains(&args.limit),
            super::errors::rejection(Category::Validation)
        );
        let filter = "SELECT * FROM visible WHERE (?2 IS NULL OR project_id=?2) AND (?3 IS NULL OR issue_id=?3) AND (?4 IS NULL OR archived=?4) AND (?5 IS NULL OR (issue_id IS NULL)=?5) AND (?6 IS NULL OR (project_id IS NULL)=?6)";
        let sql = format!(
            "{VISIBLE_WORKSPACES}, filtered AS ({filter}), slice AS (SELECT id,project_id,issue_id,substr(name,1,500) AS name,archived,pinned,updated_at FROM filtered WHERE ?7 IS NULL OR id>?7 ORDER BY id LIMIT ?8) SELECT slice.*, (?7 IS NULL OR EXISTS(SELECT 1 FROM filtered WHERE id=?7)) AS valid_cursor FROM (SELECT 1) LEFT JOIN slice ON true ORDER BY id"
        );
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(self.visible_projects())
            .bind(args.project_id)
            .bind(args.issue_id)
            .bind(args.archived)
            .bind(args.issue_unlinked)
            .bind(args.project_unassigned)
            .bind(args.cursor)
            .bind(args.limit + 1)
            .fetch_all(&self.pool)
            .await?;
        ensure!(
            rows.first()
                .is_some_and(|r| r.get::<bool, _>("valid_cursor")),
            super::errors::rejection_with_message(
                Category::Conflict,
                "Stale or foreign Workspace cursor; restart listing"
            )
        );
        let items = rows.into_iter().filter(|r|r.get::<Option<Uuid>,_>("id").is_some()).map(|row| -> anyhow::Result<Value> {
            let id: Uuid = row.try_get("id")?;
            let project:Option<Uuid>=row.try_get("project_id")?;
            let issue:Option<Uuid>=row.try_get("issue_id")?;
            Ok(json!({"id":id,"workspace_id":id,"project_id":project,"issue_id":issue,"name":row.try_get::<Option<String>,_>("name")?,"archived":row.try_get::<bool,_>("archived")?,"pinned":row.try_get::<bool,_>("pinned")?,"updated_at":row.try_get::<String,_>("updated_at")?,"url":self.workspace_link(project,issue,id)}))
        }).collect::<anyhow::Result<Vec<_>>>()?;
        Ok(page(items, args.limit))
    }
}

pub(super) async fn read_issue(
    conn: &mut SqliteConnection,
    project: Uuid,
    issue: Uuid,
    page: &IssueTextPage<String>,
) -> anyhow::Result<Value> {
    let reading_result = page.section == Some(IssueTextSection::AcceptanceResult);
    let row = sqlx::query(
        "SELECT i.id,i.project_id,i.simple_id,i.status_id,s.name AS status_name,i.archived,i.parent_issue_id,
                substr(i.title,1,500) AS title,length(i.title)>500 AS title_truncated,
                coalesce(i.priority,'medium') AS priority,i.updated_at,
                (SELECT count(*) FROM local_issue_comments c WHERE c.issue_id=i.id) AS comment_count,
                (SELECT count(*) FROM attachments a WHERE a.issue_id=i.id) AS attachment_count,
                i.current_version_id,v.version_number,v.revision AS version_revision,
                v.acceptance_result_updated_at, nullif(v.acceptance_result, '') IS NOT NULL AS has_acceptance_result,
                CASE WHEN ? THEN v.description END AS description,
                CASE WHEN ? THEN v.acceptance_criteria END AS acceptance_criteria,
                CASE WHEN ? THEN v.acceptance_result END AS acceptance_result
         FROM local_issues i
         JOIN issue_versions v ON v.id=i.current_version_id AND v.issue_id=i.id
         LEFT JOIN local_project_statuses s ON s.id=i.status_id AND s.project_id=i.project_id
         WHERE i.project_id=? AND i.id=?",
    )
    .bind(!reading_result)
    .bind(!reading_result)
    .bind(reading_result)
    .bind(project).bind(issue)
    .fetch_optional(&mut *conn).await?
    .ok_or_else(|| super::errors::rejection(utils::mcp_error::Category::NotFound))?;
    let tags: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT t.id,t.name FROM local_issue_tags it JOIN local_tags t ON t.id=it.tag_id
         WHERE it.issue_id=? AND t.project_id=? ORDER BY t.name,t.id",
    )
    .bind(issue)
    .bind(row.try_get::<Uuid, _>("project_id")?)
    .fetch_all(&mut *conn)
    .await?;
    let revision: String = row.try_get("updated_at")?;
    let version_id: Uuid = row.try_get("current_version_id")?;
    let version_revision: i64 = row.try_get("version_revision")?;
    // A legacy writer might already have rewound the Issue revision before
    // upgrade. Keep the selected specification identity in the page token.
    let page_revision = format!("{revision}:{version_id}:{version_revision}");
    let result_timestamp: Option<String> = row.try_get("acceptance_result_updated_at")?;
    let mut output = text_page(
        page,
        &page_revision,
        &result_timestamp,
        row.try_get::<Option<&str>, _>("description")?,
        row.try_get::<Option<&str>, _>("acceptance_criteria")?,
        row.try_get::<Option<&str>, _>("acceptance_result")?,
    )?;
    output
        .as_object_mut()
        .expect("text page projection")
        .extend(
            json!({
                "id":issue, "tags":tags.iter().map(|(id,name)|json!({"id":id,"name":name,"system":db::models::board_tag::is_system(name)})).collect::<Vec<_>>(),
                "comment_count":row.try_get::<i64,_>("comment_count")?,
                "attachment_count":row.try_get::<i64,_>("attachment_count")?,
                "project_id":row.try_get::<Uuid,_>("project_id")?,
                "archived":row.try_get::<bool,_>("archived")?,
                "simple_id":row.try_get::<String,_>("simple_id")?,
                "title":row.try_get::<String,_>("title")?,
                "title_truncated":row.try_get::<bool,_>("title_truncated")?,
                "priority":row.try_get::<String,_>("priority")?,
                "status_id":row.try_get::<Uuid,_>("status_id")?,
                "status_name":row.try_get::<Option<String>,_>("status_name")?,
                "revision":revision,
                "current_version_id":version_id,
                "version_number":row.try_get::<i64,_>("version_number")?,
                "edit_token":super::issue_versions::EditObservation {
                    project: row.try_get("project_id")?, issue, version: version_id,
                    spec_revision: version_revision, result_time: result_timestamp.clone(),
                    issue_revision: Some(revision.clone()),
                }.encode(),
                "parent_issue_id":row.try_get::<Option<Uuid>,_>("parent_issue_id")?,
                "review_target":{"issue_id":issue,"revision":revision},
                "acceptance_result_updated_at":result_timestamp,
                "has_acceptance_result":row.try_get::<bool,_>("has_acceptance_result")?,
            })
            .as_object()
            .expect("issue projection")
            .clone(),
        );
    Ok(output)
}

pub(super) fn text_page<R: PartialEq + serde::Serialize>(
    page: &IssueTextPage<R>,
    page_revision: &R,
    result_timestamp: &Option<String>,
    description: Option<&str>,
    criteria: Option<&str>,
    result: Option<&str>,
) -> anyhow::Result<Value> {
    ensure!(
        page.offset == 0 || page.expected_revision.is_some(),
        super::errors::rejection_with_message(
            Category::Validation,
            "Supply expected_revision when reading another page"
        )
    );
    ensure!(
        page.expected_revision
            .as_ref()
            .is_none_or(|expected| expected == page_revision),
        super::errors::rejection_with_message(
            Category::Conflict,
            "Issue specification changed; restart reading"
        )
    );
    let section = page.section.unwrap_or_default();
    if section == IssueTextSection::AcceptanceResult {
        ensure!(
            page.offset == 0 || page.expected_acceptance_result_updated_at.is_some(),
            super::errors::rejection_with_message(
                Category::Validation,
                "Supply expected_acceptance_result_updated_at when reading another result page"
            )
        );
        ensure!(
            page.expected_acceptance_result_updated_at
                .as_ref()
                .is_none_or(|expected| expected == result_timestamp),
            super::errors::rejection_with_message(
                Category::Conflict,
                "Acceptance result changed; restart reading"
            )
        );
    }
    let fields: &[(&str, Option<&str>)] = match section {
        IssueTextSection::Specification => &[
            ("description_page", description),
            ("acceptance_criteria_page", criteria),
        ],
        IssueTextSection::AcceptanceResult => &[("acceptance_result_page", result)],
    };
    let total = fields
        .iter()
        .map(|(_, value)| value.unwrap_or_default().chars().count())
        .sum();
    let mut output = page_metadata(page.offset, page.limit, total)?;
    let mut skipped = page.offset as usize;
    let mut remaining = page.limit.unwrap_or_else(text_limit) as usize;
    for (field, value) in fields {
        let text = value.unwrap_or_default();
        let length = text.chars().count();
        let available = length.saturating_sub(skipped).min(remaining);
        if *field == "description_page" || value.is_some() {
            output[*field] = json!(
                text.chars()
                    .skip(skipped)
                    .take(available)
                    .collect::<String>()
            );
        } else {
            output[*field] = Value::Null;
        }
        skipped = skipped.saturating_sub(length);
        remaining -= available;
    }
    output["section"] = json!(section);
    output["page_revision"] = json!(page_revision);
    Ok(output)
}

pub(super) fn page_metadata(
    offset: u32,
    limit: Option<u32>,
    total: usize,
) -> anyhow::Result<Value> {
    let limit = limit.unwrap_or_else(text_limit);
    ensure!(
        (1..=16000).contains(&limit),
        super::errors::rejection_with_message(
            Category::Validation,
            "limit must be between 1 and 16000 characters"
        )
    );
    ensure!(
        offset as usize <= total,
        super::errors::rejection_with_message(
            Category::Validation,
            "Page offset is outside the text; restart reading"
        )
    );
    let next = offset as usize + limit as usize;
    Ok(
        json!({"offset":offset,"total_characters":total,"next_offset":(next < total).then_some(next),"has_more":next < total}),
    )
}
