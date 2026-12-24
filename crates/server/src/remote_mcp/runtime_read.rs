use anyhow::ensure;
use executors::runtime::{AgentLiveEvent, AgentLiveEventPayload, AgentRunStatus};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqlitePool, types::Json};
use uuid::Uuid;

use super::{
    Remote,
    read::{arguments, definition, page},
};

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum WorkspaceSection {
    TokenUsage,
    DevServer,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WorkspaceArgs {
    project_id: Option<Uuid>,
    section: Option<WorkspaceSection>,
    workspace_id: Uuid,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RunListArgs {
    project_id: Option<Uuid>,
    workspace_id: Option<Uuid>,
    issue_id: Option<Uuid>,
    session_id: Option<Uuid>,
    execution_mode: Option<String>,
    status: Option<String>,
    /// Items per page (default 20, capped at 50).
    #[serde(default = "super::default_limit")]
    #[schemars(range(min = 1))]
    limit: u64,
    /// Pass next_cursor with the same filters.
    cursor: Option<Uuid>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "scope", rename_all = "snake_case", deny_unknown_fields)]
#[schemars(extend("type"="object"))]
enum SettingsArgs {
    Global {},
    Session {
        session_id: Uuid,
        /// Discover next-Run choices in the Session Workspace. Omit or set false to read saved settings only.
        #[serde(default)]
        include_capabilities: bool,
    },
    Repository {
        /// Project UUID or key.
        #[schemars(with = "String")]
        project_id: Uuid,
        repository_id: Uuid,
        /// Repository settings section. The response includes its edit_token for update_settings.
        section: super::repository_settings::Section,
        /// Zero-based character offset for repository text. Continue with settings.next_offset.
        #[serde(default)]
        offset: usize,
        /// Unicode characters per page (default 8000, capped at 16000).
        #[serde(default = "super::read::text_limit")]
        #[schemars(range(min = 1))]
        limit: u64,
        /// Required after offset zero. Pass the edit_token from the previous page.
        expected_revision: Option<String>,
    },
    Runtime {},
}
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ExecutionSection {
    WikiResult,
    Input,
    Goal,
    Evidence,
}

const PLAN_CONTENT: &str = r#"(SELECT json_extract(e.event_envelope,'$.payload.data.payload.content')
    FROM agent_events e WHERE e.agent_run_id=r.id AND e.run_attempt_id=s.last_run_attempt_id
    AND r.provider_id='codex' AND e.schema_version=1 AND e.payload_version=1
    AND json_extract(e.event_envelope,'$.payload.type')='provider_extension'
    AND json_extract(e.event_envelope,'$.payload.data.provider_namespace')='codex'
    AND json_extract(e.event_envelope,'$.payload.data.provider_event')='plan'
    AND json_type(e.event_envelope,'$.payload.data.payload.content')='text'
    ORDER BY e.sequence DESC LIMIT 1)"#;
const FINAL_CONTENT: &str = "json_extract(s.state_json,'$.terminal_output.content')";
const RUN_STARTED_AT: &str = "(SELECT MIN(p.process_started_at) FROM agent_run_attempts a
    JOIN agent_process_registry p ON p.run_attempt_id=a.id WHERE a.agent_run_id=r.id)";

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ResultSection {
    Plan,
    FinalResponse,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RunResultArgs {
    project_id: Option<Uuid>,
    workspace_id: Uuid,
    agent_run_id: Uuid,
    /// Omit for the mode default. Continue with the resolved section.
    section: Option<ResultSection>,
    /// Zero-based Unicode character offset. Continue with next_offset.
    #[serde(default)]
    offset: u32,
    /// Unicode characters per page (default 8000, capped at 16000).
    #[serde(default = "super::read::text_limit")]
    #[schemars(range(min = 1))]
    limit: u64,
    /// Required after offset zero. Pass the previous page's revision.
    expected_revision: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum TextSection {
    Plan,
    FinalResponse,
    Input,
    Goal,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ExecutionArgs {
    project_id: Option<Uuid>,
    workspace_id: Uuid,
    /// Run ID. Error diagnostics may include error_kind, error_provider_code and error_will_retry.
    agent_run_id: Uuid,
    /// Omit for status and the latest attempt’s saved observations. Observed children do not prove live activity or total usage.
    /// Context occupancy differs from cumulative usage. Parent thread totals may include earlier Runs.
    section: Option<ExecutionSection>,
    /// Required for evidence. Use the event UUID from list_run_events for projected JSON text,
    /// or setup_process_id from get_run for separate stdout/stderr records.
    evidence_ref: Option<Uuid>,
    /// For ExecutionProcess evidence only. Pass next_cursor even at the current saved end.
    cursor: Option<super::run_evidence::LogCursor>,
    /// For input, goal or event evidence. Continue with next_offset (Unicode characters).
    #[serde(default)]
    offset: u32,
    /// For ExecutionProcess logs, this is the total across
    /// records in the page. Each empty or non-text record counts as at least one character.
    /// Unicode characters per page (default 8000, capped at 16000).
    #[serde(default = "super::read::text_limit")]
    #[schemars(range(min = 1))]
    limit: u64,
    /// Required after offset zero for fixed text and event evidence. Pass the prior revision. Omit for ExecutionProcess logs.
    expected_revision: Option<String>,
}

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    vec![
        super::usage_read::tool(),
        definition::<SettingsArgs>(
            "get_settings",
            "Read LVK settings by scope. Use global for launch defaults, session for Session execution settings, runtime for runtime access settings, or repository for basic settings, automated documentation maintenance and OpenWiki settings (section=wiki), and Auto-merge validation settings.",
        ),
        definition::<WorkspaceArgs>(
            "get_workspace",
            "Read Workspace identity, working branch, each repository’s target_branch, session/run counts, cumulative token_usage (reported scope, not cost) and review link. The default response includes execution_host_id, generation, connected, last_synced_at, sync_status and workspace_root, the canonical absolute common directory of an available managed interactive worktree Workspace, or null. Use it with query_filesystem and change_filesystem where authorized. Use list_runs for current execution IDs.",
        ),
        definition::<RunListArgs>(
            "list_runs",
            "List Runs and their status, newest first. Filter by Project, Issue, Workspace, Session, execution mode or status. Model and reasoning depth are the requested values. Continue with next_cursor.",
        ),
        definition::<ExecutionArgs>(
            "get_run",
            "A recorded auto_commit_warning indicates failure or uncertainty. It may arrive after completion. Absence does not imply success. See list_run_events for Change Manifest warnings. Read a Run’s status, Host connection and cancellation progress, saved usage, observed subagents and error details. Select input, goal, wiki_result or evidence for the initial instruction, Goal objective, Wiki publication evidence or saved event and host logs. GOAL usage is cumulative. Use get_run_result for the plan or final response.",
        ),
        definition::<RunResultArgs>(
            "get_run_result",
            "Read a Run’s saved plan or final response. Defaults to plan for PLAN and final_response otherwise. Saved content may be available before completion or after failure or cancellation. Continue with next_offset and revision.",
        ),
    ]
}

pub(super) async fn call(remote: &Remote, name: &str, args: Value) -> anyhow::Result<Value> {
    match name {
        "get_settings" => match arguments::<SettingsArgs>(args)? {
            SettingsArgs::Global {} => {
                let config = remote
                    .launch
                    .as_ref()
                    .ok_or_else(|| {
                        super::errors::rejection(utils::mcp_error::Category::Unavailable)
                    })?
                    .defaults()
                    .await;
                Ok(
                    json!({"scope":"global","executor":config.executor,"variant":config.variant,"execution_mode":config.execution_mode.unwrap_or_default(),"model":"configured_profile"}),
                )
            }
            SettingsArgs::Session {
                session_id,
                include_capabilities,
            } => {
                let workspace: Uuid =
                    sqlx::query_scalar("SELECT workspace_id FROM sessions WHERE id=?")
                        .bind(session_id)
                        .fetch_optional(&remote.pool)
                        .await?
                        .ok_or_else(|| {
                            super::errors::rejection(utils::mcp_error::Category::NotFound)
                        })?;
                remote.workspace_membership(workspace).await?;
                let mut v = crate::routes::sessions::executor_config::read_execution_settings(
                    &remote.pool,
                    session_id,
                    include_capabilities,
                )
                .await?;
                v["scope"] = json!("session");
                Ok(v)
            }
            SettingsArgs::Repository {
                project_id,
                repository_id,
                section,
                offset,
                limit,
                expected_revision,
            } => {
                super::repository_settings::read(
                    remote,
                    project_id,
                    repository_id,
                    section,
                    offset,
                    super::read::page_limit(limit, 16000)?,
                    expected_revision,
                )
                .await
            }
            SettingsArgs::Runtime {} => Err(super::errors::rejection(
                utils::mcp_error::Category::Permission,
            )),
        },
        "get_workspace" => remote.workspace(arguments(args)?).await,
        "list_runs" => remote.runs(arguments(args)?).await,
        "get_run" => remote.execution(arguments(args)?).await,
        "get_run_result" => {
            let args: RunResultArgs = arguments(args)?;
            remote
                .require_runtime_workspace(args.project_id.unwrap_or_default(), args.workspace_id)
                .await?;
            let section = args.section.map(|section| match section {
                ResultSection::Plan => TextSection::Plan,
                ResultSection::FinalResponse => TextSection::FinalResponse,
            });
            remote
                .run_text(
                    args.workspace_id,
                    args.agent_run_id,
                    section,
                    args.offset,
                    super::read::page_limit(args.limit, 16000)?,
                    args.expected_revision,
                )
                .await
        }
        _ => anyhow::bail!("Unknown runtime read tool"),
    }
}

impl Remote {
    async fn workspace(&self, args: WorkspaceArgs) -> anyhow::Result<Value> {
        let (project, issue) = self.workspace_membership(args.workspace_id).await?;
        ensure!(
            args.project_id.is_none() || args.project_id == project,
            super::errors::rejection(utils::mcp_error::Category::NotFound)
        );
        if let Some(WorkspaceSection::TokenUsage) = args.section {
            return Ok(
                json!({"workspace_id":args.workspace_id,"token_usage":db::models::workspace_tokens::WorkspaceTokenUsage::get(&self.pool,args.workspace_id).await?}),
            );
        }
        let repos = db::models::workspace_repo::WorkspaceRepo::find_repos_with_target_branch_for_workspace(
            &self.pool,
            args.workspace_id,
        )
        .await?
        .into_iter()
        .map(|r| json!({"repository_id":r.repo.id,"name":r.repo.display_name,"target_branch":r.target_branch}))
        .collect::<Vec<_>>();
        let row = sqlx::query(
            "SELECT name,branch,workspace_kind,container_ownership,archived,worktree_deleted,pinned,updated_at,
                    CASE WHEN workspace_kind='worktree' AND container_ownership='managed'
                              AND usage='interactive' AND NOT archived AND NOT worktree_deleted
                              AND NOT EXISTS(SELECT 1 FROM workspace_assignments a WHERE a.workspace_id=workspaces.id)
                         THEN container_ref END AS root_ref,
                    (SELECT count(*) FROM sessions WHERE workspace_id=workspaces.id) AS session_count,
                    (SELECT count(*) FROM agent_runs WHERE workspace_id=workspaces.id) AS run_count
             FROM workspaces WHERE id=?",
        )
        .bind(args.workspace_id)
        .fetch_one(&self.pool)
        .await?;
        let workspace_root = row
            .try_get::<Option<String>, _>("root_ref")?
            .filter(|path| std::path::Path::new(path).is_absolute())
            .and_then(|path| super::environment::workspace_path(path).ok())
            .filter(|path| path.is_dir())
            .and_then(|path| path.into_os_string().into_string().ok());
        let mut result = json!({"repositories":repos,"workspace_root":workspace_root,"branch":row.try_get::<String,_>("branch")?,"kind":row.try_get::<String,_>("workspace_kind")?,"ownership":row.try_get::<String,_>("container_ownership")?,"token_usage":db::models::workspace_tokens::WorkspaceTokenUsage::get(&self.pool,args.workspace_id).await?,"workspace_id":args.workspace_id,"project_id":project,"issue_id":issue,"name":row.try_get::<Option<String>,_>("name")?,"archived":row.try_get::<bool,_>("archived")?,"worktree_deleted":row.try_get::<bool,_>("worktree_deleted")?,"pinned":row.try_get::<bool,_>("pinned")?,"updated_at":row.try_get::<String,_>("updated_at")?,"session_count":row.try_get::<i64,_>("session_count")?,"run_count":row.try_get::<i64,_>("run_count")?,"url":self.workspace_link(project,issue,args.workspace_id)});
        self.include_location(args.workspace_id, &mut result)
            .await?;
        Ok(result)
    }

    async fn runs(&self, args: RunListArgs) -> anyhow::Result<Value> {
        let limit = super::read::page_limit(args.limit, 50)?;
        let sql=format!("{} , filtered AS (
                SELECT r.id,r.session_id,r.workspace_id,r.status,r.projection_status,r.execution_mode,r.created_at,r.updated_at,r.rowid AS admission_order,w.project_id,w.issue_id
                FROM agent_runs r JOIN visible w ON w.id=r.workspace_id
                JOIN sessions sess ON sess.id=r.session_id AND sess.workspace_id=w.id
                WHERE (?2 IS NULL OR w.project_id=?2) AND (?3 IS NULL OR w.issue_id=?3)
                  AND (?4 IS NULL OR w.id=?4) AND (?5 IS NULL OR r.session_id=?5)
                  AND (?6 IS NULL OR r.execution_mode=?6) AND (?7 IS NULL OR r.status=?7)
            ), selected AS (
                SELECT * FROM filtered WHERE ?8 IS NULL OR (created_at,admission_order) <
                  (SELECT created_at,admission_order FROM filtered WHERE id=?8)
                ORDER BY created_at DESC,admission_order DESC LIMIT ?9
            )
            , result AS (SELECT r.id,r.admission_order,r.workspace_id,r.project_id,r.issue_id,r.session_id,n.session_number,r.status,r.projection_status,r.created_at,r.updated_at,
                   CASE WHEN r.execution_mode IN ('code','review','plan','goal')
                        THEN r.execution_mode END AS execution_mode,
                   CASE WHEN json_type(first.request_envelope,'$.executor_config.model_id')='text'
                        THEN json_extract(first.request_envelope,'$.executor_config.model_id') END AS requested_model,
                   CASE WHEN json_type(first.request_envelope,'$.executor_config.reasoning_id')='text'
                        THEN json_extract(first.request_envelope,'$.executor_config.reasoning_id') END AS requested_reasoning,
                   {RUN_STARTED_AT} AS started_at,
                   CASE WHEN r.status IN ('succeeded','failed','cancelled','crashed','audit_failed')
                        THEN (SELECT a.finished_at FROM agent_run_attempts a
                              WHERE a.agent_run_id=r.id ORDER BY a.attempt_number DESC LIMIT 1)
                   END AS finished_at,
                   NOT EXISTS (
                       SELECT 1 FROM agent_runs newer WHERE newer.session_id=r.session_id
                          AND (newer.created_at>r.created_at
                               OR (newer.created_at=r.created_at AND newer.rowid>r.admission_order))
                   ) AS is_current_run,
                   json_extract(s.state_json,'$.goal.status') AS goal_status
            FROM selected r LEFT JOIN numbered_sessions n ON n.session_id=r.session_id
            LEFT JOIN agent_run_state s ON s.agent_run_id=r.id
            LEFT JOIN agent_run_attempts first ON first.id=(
                SELECT a.id FROM agent_run_attempts a
                WHERE a.agent_run_id=r.id ORDER BY a.attempt_number LIMIT 1
            ) AND json_valid(first.request_envelope)
            ) SELECT result.*,(?8 IS NULL OR EXISTS(SELECT 1 FROM filtered WHERE id=?8)) AS valid_cursor
            FROM (SELECT 1) LEFT JOIN result ON true ORDER BY created_at DESC,admission_order DESC
            ",super::read::VISIBLE_WORKSPACES);
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(self.visible_projects())
            .bind(args.project_id)
            .bind(args.issue_id)
            .bind(args.workspace_id)
            .bind(args.session_id)
            .bind(args.execution_mode)
            .bind(args.status)
            .bind(args.cursor)
            .bind(limit + 1)
            .fetch_all(&self.pool)
            .await?;
        ensure!(
            rows.first()
                .is_some_and(|r| r.get::<bool, _>("valid_cursor")),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Conflict,
                "Stale or foreign Run cursor; restart listing"
            )
        );
        let items = rows.into_iter().filter(|r|r.get::<Option<Uuid>,_>("id").is_some())
            .map(|row| -> anyhow::Result<Value> {
                Ok(json!({
                    "id":row.try_get::<Uuid,_>("id")?,
                    "session_id":row.try_get::<Uuid,_>("session_id")?,
                    "session_number":row.try_get::<Option<i64>,_>("session_number")?,
                    "workspace_id":row.try_get::<Uuid,_>("workspace_id")?,
                    "project_id":row.try_get::<Option<Uuid>,_>("project_id")?,
                    "issue_id":row.try_get::<Option<Uuid>,_>("issue_id")?,
                    "run_id":row.try_get::<Uuid,_>("id")?,
                    "status":row.try_get::<String,_>("status")?,
                    "projection_status":row.try_get::<String,_>("projection_status")?,
                    "is_current_run":row.try_get::<bool,_>("is_current_run")?,
                    "goal_status":row.try_get::<Option<String>,_>("goal_status")?,
                    "execution_mode":row.try_get::<Option<String>,_>("execution_mode")?,
                    "created_at":row.try_get::<String,_>("created_at")?,
                    "updated_at":row.try_get::<String,_>("updated_at")?,
                    "requested_model":row.try_get::<Option<String>,_>("requested_model")?,
                    "requested_reasoning":row.try_get::<Option<String>,_>("requested_reasoning")?,
                    "started_at":row.try_get::<Option<String>,_>("started_at")?,
                    "finished_at":row.try_get::<Option<String>,_>("finished_at")?,
                    "url":self.workspace_link(row.try_get("project_id")?,row.try_get("issue_id")?,row.try_get("workspace_id")?),
                }))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        Ok(page(items, limit))
    }

    async fn execution(&self, args: ExecutionArgs) -> anyhow::Result<Value> {
        let (project, issue) = self.workspace_membership(args.workspace_id).await?;
        ensure!(
            project == args.project_id,
            super::errors::rejection(utils::mcp_error::Category::NotFound)
        );
        let limit = super::read::page_limit(args.limit, 16000)?;
        if args.section == Some(ExecutionSection::Evidence) {
            return super::run_evidence::read(
                self,
                args.workspace_id,
                args.agent_run_id,
                super::run_evidence::EvidencePage {
                    reference: args.evidence_ref,
                    offset: args.offset,
                    limit,
                    expected_revision: args.expected_revision.as_deref(),
                    cursor: args.cursor,
                },
            )
            .await;
        }
        ensure!(
            args.evidence_ref.is_none() && args.cursor.is_none(),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "evidence_ref and cursor require section=evidence"
            )
        );
        let section = match args.section {
            Some(ExecutionSection::Input) => Some(TextSection::Input),
            Some(ExecutionSection::Goal) => Some(TextSection::Goal),
            _ => None,
        };
        if section.is_some() {
            return self
                .run_text(
                    args.workspace_id,
                    args.agent_run_id,
                    section,
                    args.offset,
                    limit,
                    args.expected_revision,
                )
                .await;
        }
        ensure!(
            args.offset == 0 && args.expected_revision.is_none(),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "This operation has no text pages"
            )
        );
        if args.section == Some(ExecutionSection::WikiResult) {
            return super::repository_wiki::execution_result(
                self,
                args.workspace_id,
                args.agent_run_id,
            )
            .await;
        }
        let sql = format!(
            "SELECT r.session_id,r.status,r.projection_status,r.created_at,r.updated_at,
                {RUN_STARTED_AT} AS started_at,r.provider_id,
                (SELECT json_object('model_id',json_extract(a.request_envelope,'$.executor_config.model_id'),
                                    'reasoning_id',json_extract(a.request_envelope,'$.executor_config.reasoning_id'))
                 FROM agent_run_attempts a WHERE a.agent_run_id=r.id AND json_valid(a.request_envelope)
                 ORDER BY a.attempt_number LIMIT 1) AS settings,
                s.last_event_sequence,s.last_run_attempt_id,
                CASE WHEN r.execution_mode IN ('code','review','plan','goal') THEN r.execution_mode END AS execution_mode,
                NOT EXISTS (SELECT 1 FROM agent_runs newer WHERE newer.session_id=r.session_id AND
                    (newer.created_at>r.created_at OR (newer.created_at=r.created_at AND newer.rowid>r.rowid))) AS is_current_run,
                json_extract(s.state_json,'$.goal.status') AS goal_status,
                json_extract(s.state_json,'$.goal.token_budget') AS goal_token_budget,
                json_extract(s.state_json,'$.goal.tokens_used') AS goal_tokens_used,
                json_extract(s.state_json,'$.goal.time_used_seconds') AS goal_time_used_seconds,
                json_extract(s.state_json,'$.last_error.code') AS error_code,
                CASE WHEN json_type(s.state_json,'$.last_error.kind')='text'
                     THEN json_extract(s.state_json,'$.last_error.kind') END AS error_kind,
                CASE WHEN json_type(s.state_json,'$.last_error.provider_code')='text'
                     THEN json_extract(s.state_json,'$.last_error.provider_code') END AS error_provider_code,
                CASE WHEN json_type(s.state_json,'$.last_error.will_retry') IN ('true','false')
                     THEN json_extract(s.state_json,'$.last_error.will_retry') END AS error_will_retry
             FROM agent_runs r LEFT JOIN agent_run_state s ON s.agent_run_id=r.id
             WHERE r.id=? AND r.workspace_id=?"
        );
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(args.agent_run_id)
            .bind(args.workspace_id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| super::errors::rejection(utils::mcp_error::Category::NotFound))?;
        let sequence = row.try_get::<Option<i64>, _>("last_event_sequence")?;
        // Saved/native messages can contain secrets. Expose only the closed
        // runtime kind, allowlisted provider classification and a boolean.
        let error_kind = row
            .try_get::<Option<String>, _>("error_kind")?
            .and_then(|kind| {
                serde_json::from_value::<executors::runtime::AgentRuntimeErrorKind>(json!(kind))
                    .ok()
            });
        let error_provider_code = row
            .try_get::<Option<String>, _>("error_provider_code")?
            .and_then(|code| executors::executors::provider_adapter::safe_codex_error_code(&code));
        let error_will_retry = row.try_get::<Option<bool>, _>("error_will_retry")?;
        let session: Uuid = row.try_get("session_id")?;
        let goal = if row.try_get::<Option<String>, _>("goal_status")?.is_some() {
            Some(
                super::goals::observation(
                    &self.pool,
                    &super::runtime_write::Target {
                        project_id: project.unwrap_or_default(),
                        workspace_id: args.workspace_id,
                        session_id: session,
                        agent_run_id: args.agent_run_id,
                    },
                )
                .await?,
            )
        } else {
            None
        };
        let subagents = super::run_evidence::subagents(
            &self.pool,
            args.agent_run_id,
            session,
            row.try_get("provider_id")?,
        )
        .await?;
        let (auto_merge_id, setup_process_id) = super::run_evidence::links(
            &self.pool,
            project,
            args.workspace_id,
            session,
            args.agent_run_id,
        )
        .await?;
        let usage = match row.try_get("last_run_attempt_id")? {
            Some(attempt) => {
                token_usage_observation(&self.pool, args.agent_run_id, session, attempt).await?
            }
            None => Value::Null,
        };
        let status: AgentRunStatus = row.try_get("status")?;
        let host = if !status.is_terminal()
            && let Some(deployment) = self.runtime.as_ref().and_then(|r| r.deployment())
        {
            Some(
                deployment
                    .agent_run_port()
                    .host_status(args.agent_run_id)
                    .await?,
            )
        } else {
            None
        };
        let mut response = json!({
            "run_id":args.agent_run_id, "session_id":session, "workspace_id":args.workspace_id,
            "host":host,
            "remote_result":sqlx::query_scalar::<_,Json<Value>>("SELECT json_object('sync_error',sync_error,'collection_error',collection_error,'collecting',json(CASE WHEN collecting THEN 'true' ELSE 'false' END)) FROM agent_run_attempts WHERE agent_run_id=? AND worker_id IS NOT NULL ORDER BY attempt_number DESC LIMIT 1").bind(args.agent_run_id).fetch_optional(&self.pool).await?,
            "provider":row.try_get::<String,_>("provider_id")?,
            "created_at":row.try_get::<String,_>("created_at")?,
            "updated_at":row.try_get::<String,_>("updated_at")?,
            "started_at":row.try_get::<Option<String>,_>("started_at")?,
            "requested_settings":row.try_get::<Option<Json<Value>>,_>("settings")?,
            "status":status,
            "projection_status":row.try_get::<String,_>("projection_status")?,
            "is_current_run":row.try_get::<bool,_>("is_current_run")?,
            "projection_available":sequence.is_some(),
            "execution_mode":row.try_get::<Option<String>,_>("execution_mode")?,
            "goal":goal, "goal_status":row.try_get::<Option<String>,_>("goal_status")?,
            "goal_usage":{
                "token_budget":row.try_get::<Option<i64>,_>("goal_token_budget")?,
                "tokens_used":row.try_get::<Option<i64>,_>("goal_tokens_used")?,
                "time_used_seconds":row.try_get::<Option<i64>,_>("goal_time_used_seconds")?,
            },
            "error_code":row.try_get::<Option<String>,_>("error_code")?,
            "error_kind":error_kind, "error_provider_code":error_provider_code, "error_will_retry":error_will_retry,
            "subagents":subagents, "token_usage_observation":usage,
            "auto_merge_id":auto_merge_id, "setup_process_id":setup_process_id,
            "url":self.workspace_link(project,issue,args.workspace_id)
        });
        if let Some(attempt) = row.try_get::<Option<Uuid>, _>("last_run_attempt_id")? {
            let id = utils::repository_memory::auto_commit_warning_id(attempt);
            if let Some(item) = super::run_events::evidence(
                &mut *self.pool.acquire().await?,
                args.agent_run_id,
                session,
                row.try_get("provider_id")?,
                id,
            )
            .await?
                && item["run_attempt_id"] == json!(attempt)
                && item["event"]["type"] == "system_message"
            {
                response["auto_commit_warning"] = json!({"event_id":id,"content":item["event"]["content"],"content_withheld":item["event"]["content_withheld"]});
            }
        }
        Ok(response)
    }

    async fn run_text(
        &self,
        workspace: Uuid,
        run: Uuid,
        section: Option<TextSection>,
        offset: u32,
        limit: u32,
        expected_revision: Option<String>,
    ) -> anyhow::Result<Value> {
        ensure!(
            offset == 0 || expected_revision.is_some(),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "Supply expected_revision for subsequent execution pages"
            )
        );
        let default_expression = format!(
            "CASE r.execution_mode WHEN 'plan' THEN {PLAN_CONTENT} ELSE {FINAL_CONTENT} END"
        );
        let expression = match section {
            Some(TextSection::Plan) => PLAN_CONTENT,
            Some(TextSection::FinalResponse) => FINAL_CONTENT,
            Some(TextSection::Input) => "json_extract(r.request_envelope,'$.input.content')",
            Some(TextSection::Goal) => "json_extract(s.state_json,'$.goal.objective')",
            None => &default_expression,
        };
        // Resolve the default and read its page from the same saved Run snapshot.
        let sql = format!(
            "SELECT r.status,r.projection_status,r.updated_at,s.last_event_sequence,
                CASE WHEN r.execution_mode IN ('code','review','plan','goal') THEN r.execution_mode END AS execution_mode,
                substr({expression},?,?) AS content,length(coalesce({expression},'')) AS total
             FROM agent_runs r LEFT JOIN agent_run_state s ON s.agent_run_id=r.id
             WHERE r.id=? AND r.workspace_id=?"
        );
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(i64::from(offset) + 1)
            .bind(limit)
            .bind(run)
            .bind(workspace)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| super::errors::rejection(utils::mcp_error::Category::NotFound))?;
        let sequence = row.try_get::<Option<i64>, _>("last_event_sequence")?;
        let mode: Option<String> = row.try_get("execution_mode")?;
        let section = section.unwrap_or(if mode.as_deref() == Some("plan") {
            TextSection::Plan
        } else {
            TextSection::FinalResponse
        });
        let content: Option<String> = row.try_get("content")?;
        let status: executors::runtime::AgentRunStatus = row.try_get("status")?;
        let revision = format!(
            "{}:Some({:?}):{}:{}",
            run,
            section,
            row.try_get::<String, _>("updated_at")?,
            sequence
                .map(|s| s.to_string())
                .unwrap_or_else(|| "missing".into())
        );
        ensure!(
            expected_revision
                .as_ref()
                .is_none_or(|expected| expected == &revision),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Conflict,
                "Run changed; restart reading this section"
            )
        );
        let total: i64 = row.try_get("total")?;
        ensure!(
            i64::from(offset) <= total,
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "Page offset is outside this section"
            )
        );
        let next = i64::from(offset) + i64::from(limit);
        let content_status = match &content {
            Some(_) if total == 0 => "empty",
            Some(_) => "available",
            None if status.is_terminal() => "not_recorded",
            None => "pending",
        };
        Ok(json!({
            "run_id":run, "execution_mode":mode, "status":status,
            "projection_status":row.try_get::<String,_>("projection_status")?,
            "section":section, "content_status":content_status, "content":content.unwrap_or_default(),
            "revision":revision, "offset":offset, "total_characters":total,
            "has_more":next<total, "next_offset":(next<total).then_some(next)
        }))
    }
}

async fn token_usage_observation(
    pool: &SqlitePool,
    run: Uuid,
    session: Uuid,
    attempt: Uuid,
) -> anyhow::Result<Value> {
    let snapshot = sqlx::query_scalar::<_, Json<AgentLiveEvent>>(
        "SELECT event_json FROM agent_run_usage_snapshots
         WHERE run_attempt_id=? AND agent_run_id=? AND session_id=?",
    )
    .bind(attempt)
    .bind(run)
    .bind(session)
    .fetch_optional(pool)
    .await?;
    let Some(Json(AgentLiveEvent {
        timestamp,
        run_attempt_number,
        payload:
            AgentLiveEventPayload::TokenUsageSnapshot {
                input_tokens,
                output_tokens,
                context_tokens,
                model_context_window,
                cumulative_usage,
                ..
            },
        ..
    })) = snapshot
    else {
        return Ok(Value::Null);
    };

    let cumulative_tokens = input_tokens.checked_add(output_tokens);
    let scope = if cumulative_usage.is_some_and(|usage| {
        usage.provider_id == "codex"
            && !usage.provider_session_id.is_empty()
            && cumulative_tokens == Some(usage.total_tokens)
    }) {
        "parent_provider_thread"
    } else {
        "unknown"
    };

    // Match the UI's safe integer range and report unknowns as null.
    let safe_count = |count: &u64| *count < (1_u64 << 53);
    let context_tokens = context_tokens.filter(safe_count);
    let model_context_window =
        model_context_window.filter(|window| *window > 0 && safe_count(window));
    let context_usage_percent = context_tokens
        .zip(model_context_window)
        .map(|(context, window)| ((context as f64 / window as f64) * 100.0).min(100.0));
    Ok(json!({
        "observed_at": timestamp,
        "attempt_id": attempt,
        "attempt_number": run_attempt_number,
        "context_tokens": context_tokens,
        "model_context_window": model_context_window,
        "context_usage_percent": context_usage_percent,
        "cumulative_tokens": cumulative_tokens.filter(safe_count),
        "cumulative_scope": scope
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_mcp::{
        runtime_write,
        runtime_write_tests::{fixture, insert_run},
    };

    #[tokio::test]
    async fn execution_observes_only_latest_attempt_usage_snapshot() {
        use crate::remote_mcp::runtime_write_tests::emit_questions;

        let (remote, _, _, target, _) = fixture().await;
        emit_questions(&remote.pool, &target).await;
        let (attempt, turn): (Uuid, Uuid) =
            sqlx::query_as("SELECT id,turn_id FROM agent_run_attempts WHERE agent_run_id=?")
                .bind(target.agent_run_id)
                .fetch_one(&remote.pool)
                .await
                .unwrap();
        sqlx::query("UPDATE agent_runs SET execution_mode='code' WHERE id=?")
            .bind(target.agent_run_id)
            .execute(&remote.pool)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE agent_run_state SET last_run_attempt_id=?,
            state_json=json_object('terminal_output',json_object('content','example output'))
            WHERE agent_run_id=?",
        )
        .bind(attempt)
        .bind(target.agent_run_id)
        .execute(&remote.pool)
        .await
        .unwrap();
        let args = json!({"project_id":target.project_id,"workspace_id":target.workspace_id,
            "agent_run_id":target.agent_run_id,"limit":4});
        let read_run = || call(&remote, "get_run", args.clone());
        assert_eq!(
            read_run().await.unwrap()["token_usage_observation"],
            Value::Null
        );

        // Saved input/output and context observed in LOCAL-734; identifiers here are synthetic.
        let at = "2026-12-12T13:38:43.205979Z";
        let run = target.agent_run_id;
        let session = target.session_id;
        let snapshot = json!({
            "schema_version":1,"event_id":Uuid::new_v4(),"session_id":session,"agent_run_id":run,
            "turn_id":turn,"run_attempt_id":attempt,"run_attempt_number":1,"native_sequence":464,
            "timestamp":at,"payload":{"type":"token_usage_snapshot","data":{
                "input_tokens":13_388_616,"output_tokens":49_323,
                "context_tokens":299_050,"model_context_window":475_000,
                "cumulative_usage":{"provider_id":"codex","provider_session_id":"private-thread-id",
                    "total_tokens":13_437_939,"reasoning_tokens":null}
            }}
        });
        sqlx::query(
            "INSERT INTO agent_run_usage_snapshots(run_attempt_id,agent_run_id,session_id,
            run_attempt_number,native_sequence,event_json,updated_at)
            VALUES(?,?,?,1,464,?,?)",
        )
        .bind(attempt)
        .bind(run)
        .bind(session)
        .bind(snapshot.to_string())
        .bind(at)
        .execute(&remote.pool)
        .await
        .unwrap();
        let first = read_run().await.unwrap();
        let observation = &first["token_usage_observation"];
        assert_eq!(observation["observed_at"], at);
        assert_eq!(observation["attempt_id"], json!(attempt));
        assert_eq!(observation["attempt_number"], 1);
        assert_eq!(observation["context_tokens"], 299_050);
        assert_eq!(observation["model_context_window"], 475_000);
        assert!(
            (observation["context_usage_percent"].as_f64().unwrap() - 62.9578947368421).abs()
                < 1e-9
        );
        assert_eq!(observation["cumulative_tokens"], 13_437_939);
        assert_eq!(observation["cumulative_scope"], "parent_provider_thread");
        assert!(!first.to_string().contains("private-thread-id"));

        // A later snapshot can report lower occupancy on the same thread after compaction.
        let after_compaction = "2026-12-12T13:38:44Z";
        sqlx::query("UPDATE agent_run_usage_snapshots SET native_sequence=465, updated_at=?1,
            event_json=json_set(event_json,'$.native_sequence',465,'$.timestamp',?1,'$.payload.data.context_tokens',0)
            WHERE run_attempt_id=?2")
            .bind(after_compaction).bind(attempt).execute(&remote.pool).await.unwrap();
        let compacted = read_run().await.unwrap();
        let observation = &compacted["token_usage_observation"];
        assert_eq!(observation["observed_at"], after_compaction);
        assert_eq!(observation["context_tokens"], 0);
        assert_eq!(observation["context_usage_percent"], 0.0);
        assert_eq!(observation["cumulative_tokens"], 13_437_939);

        for field in [
            "section",
            "content",
            "content_status",
            "revision",
            "offset",
            "total_characters",
            "has_more",
            "next_offset",
        ] {
            assert!(first.get(field).is_none(), "{field}");
        }
        let first = call(&remote, "get_run_result", args.clone()).await.unwrap();
        assert_eq!(first["content"], "exam");
        assert!(first.get("token_usage_observation").is_none());
        let mut continued = args.clone();
        continued["offset"] = first["next_offset"].clone();
        continued["expected_revision"] = first["revision"].clone();
        continued["section"] = first["section"].clone();
        let next = call(&remote, "get_run_result", continued).await.unwrap();
        assert_eq!(next["content"], "ple ");
        assert!(next.get("token_usage_observation").is_none());

        let retry = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,
            attempt_number,mode,transport,schema_version,payload_version,capability_snapshot,request_envelope)
            SELECT ?,agent_run_id,turn_id,?,?,2,mode,transport,1,1,capability_snapshot,request_envelope
            FROM agent_run_attempts WHERE id=?")
            .bind(retry).bind(retry).bind(retry.to_string()).bind(attempt)
            .execute(&remote.pool).await.unwrap();
        sqlx::query(
            "UPDATE agent_run_state SET last_run_attempt_id=?,last_run_attempt_number=2
            WHERE agent_run_id=?",
        )
        .bind(retry)
        .bind(run)
        .execute(&remote.pool)
        .await
        .unwrap();
        assert_eq!(
            read_run().await.unwrap()["token_usage_observation"],
            Value::Null
        );
    }

    #[tokio::test]
    async fn execution_diagnostics_are_additive_allowlisted_and_do_not_expose_messages() {
        let (remote, _, _, target, _) = fixture().await;
        crate::remote_mcp::runtime_write_tests::emit_questions(&remote.pool, &target).await;
        let args = json!({"project_id":target.project_id,"workspace_id":target.workspace_id,"agent_run_id":target.agent_run_id});
        let before = call(&remote, "get_run", args.clone()).await.unwrap();
        assert!(before["error_code"].is_null());
        assert!(before["error_kind"].is_null());
        for (error, kind, code, retry) in [
            (
                json!({"kind":"protocol_failed","message":"secret-fixture","provider_code":"responseStreamDisconnected","will_retry":false}),
                json!("protocol_failed"),
                json!("responseStreamDisconnected"),
                json!(false),
            ),
            (
                json!({"kind":"auth_required","message":"secret-fixture"}),
                json!("auth_required"),
                Value::Null,
                Value::Null,
            ),
            (
                json!({"kind":123,"message":"secret-fixture","provider_code":["secret-fixture"],"will_retry":2}),
                Value::Null,
                Value::Null,
                Value::Null,
            ),
            (
                json!({"kind":"secret-fixture","message":"secret-fixture","provider_code":"secret-fixture","will_retry":"secret-fixture"}),
                Value::Null,
                Value::Null,
                Value::Null,
            ),
        ] {
            sqlx::query("UPDATE agent_run_state SET state_json=json_set(state_json,'$.last_error',json(?)) WHERE agent_run_id=?").bind(error.to_string()).bind(target.agent_run_id).execute(&remote.pool).await.unwrap();
            let result = call(&remote, "get_run", args.clone()).await.unwrap();
            assert_eq!(result["error_kind"], kind);
            assert_eq!(result["error_provider_code"], code);
            assert_eq!(result["error_will_retry"], retry);
            assert_eq!(result["error_code"], before["error_code"]);
            assert_eq!(result["status"], before["status"]);
            assert!(result.get("content").is_none());
            assert!(!result.to_string().contains("secret-fixture"));
        }
    }

    #[tokio::test]
    async fn completed_plan_pages_use_canonical_items_and_the_current_attempt() {
        let (remote, _, _, target, _) = fixture().await;
        crate::remote_mcp::runtime_write_tests::emit_questions(&remote.pool, &target).await;
        let (turn, attempt): (Uuid, Uuid) =
            sqlx::query_as("SELECT turn_id,id FROM agent_run_attempts WHERE agent_run_id=?")
                .bind(target.agent_run_id)
                .fetch_one(&remote.pool)
                .await
                .unwrap();
        sqlx::query("UPDATE agent_run_state SET last_run_attempt_id=? WHERE agent_run_id=?")
            .bind(attempt)
            .bind(target.agent_run_id)
            .execute(&remote.pool)
            .await
            .unwrap();
        for (sequence, event, content) in [
            (4, "plan", "older plan"),
            (5, "plan", "計画を確認"),
            (6, "plan_update", "progress"),
            (7, "reasoning_summary", "private"),
        ] {
            let envelope = json!({"payload":{"type":"provider_extension","data":{
                "provider_namespace":"codex","provider_event":event,"payload":{"content":content}
            }}});
            sqlx::query("INSERT INTO agent_events(event_id,session_id,agent_run_id,turn_id,run_attempt_id,run_attempt_number,sequence,correlation_id,schema_version,payload_version,event_envelope) VALUES(?,?,?,?,?,1,?,?,1,1,?)")
                .bind(Uuid::new_v4()).bind(target.session_id).bind(target.agent_run_id).bind(turn).bind(attempt)
                .bind(sequence).bind(Uuid::new_v4()).bind(envelope.to_string()).execute(&remote.pool).await.unwrap();
        }
        sqlx::query("UPDATE agent_runs SET execution_mode='plan' WHERE id=?")
            .bind(target.agent_run_id)
            .execute(&remote.pool)
            .await
            .unwrap();
        let mut args = json!({"project_id":target.project_id,"workspace_id":target.workspace_id,
            "agent_run_id":target.agent_run_id,"limit":3});
        let first = call(&remote, "get_run_result", args.clone()).await.unwrap();
        assert_eq!(first["section"], "plan");
        assert_eq!(first["content"], "計画を");
        let mut explicit = args.clone();
        explicit["section"] = json!("final_response");
        let answer = call(&remote, "get_run_result", explicit.clone())
            .await
            .unwrap();
        assert_eq!(answer["section"], "final_response");
        explicit["expected_revision"] = first["revision"].clone();
        assert!(call(&remote, "get_run_result", explicit).await.is_err());
        assert_eq!(first["total_characters"], 5);
        assert_eq!(first["has_more"], true);
        args["section"] = first["section"].clone();
        args["offset"] = first["next_offset"].clone();
        args["expected_revision"] = first["revision"].clone();
        let second = call(&remote, "get_run_result", args.clone()).await.unwrap();
        assert_eq!(second["content"], "確認");
        assert_eq!(second["has_more"], false);
        sqlx::query("UPDATE agent_run_state SET last_event_sequence=8,last_run_attempt_id=NULL WHERE agent_run_id=?")
            .bind(target.agent_run_id).execute(&remote.pool).await.unwrap();
        assert!(call(&remote, "get_run_result", args.clone()).await.is_err());
        args["offset"] = json!(0);
        args.as_object_mut().unwrap().remove("expected_revision");
        let missing = call(&remote, "get_run_result", args).await.unwrap();
        assert_eq!(missing["content"], "");
    }

    #[tokio::test]
    async fn default_final_result_distinguishes_pending_missing_and_empty() {
        let (remote, _, _, target, _) = fixture().await;
        crate::remote_mcp::runtime_write_tests::emit_questions(&remote.pool, &target).await;
        let input = json!({"project_id":target.project_id,"workspace_id":target.workspace_id,
            "agent_run_id":target.agent_run_id});
        for mode in ["review", "code", "goal"] {
            sqlx::query("UPDATE agent_runs SET execution_mode=?,status='running' WHERE id=?")
                .bind(mode)
                .bind(target.agent_run_id)
                .execute(&remote.pool)
                .await
                .unwrap();
            let pending = call(&remote, "get_run_result", input.clone())
                .await
                .unwrap();
            assert_eq!(pending["section"], "final_response");
            assert_eq!(pending["content_status"], "pending");
            sqlx::query("UPDATE agent_runs SET status='succeeded' WHERE id=?")
                .bind(target.agent_run_id)
                .execute(&remote.pool)
                .await
                .unwrap();
            let missing = call(&remote, "get_run_result", input.clone())
                .await
                .unwrap();
            assert_eq!(missing["content_status"], "not_recorded");
            for (value, status) in [("", "empty"), ("Result", "available")] {
                sqlx::query("UPDATE agent_run_state SET state_json=json_set(state_json,'$.terminal_output',json_object('content',?)) WHERE agent_run_id=?")
                    .bind(value).bind(target.agent_run_id).execute(&remote.pool).await.unwrap();
                let reply = call(&remote, "get_run_result", input.clone())
                    .await
                    .unwrap();
                assert_eq!(reply["content_status"], status);
                assert_eq!(reply["content"], value);
            }
            sqlx::query("UPDATE agent_run_state SET state_json=json_remove(state_json,'$.terminal_output') WHERE agent_run_id=?")
                .bind(target.agent_run_id).execute(&remote.pool).await.unwrap();
        }
    }

    #[tokio::test]
    async fn saved_results_are_independent_of_run_success() {
        let (remote, _, _, target, _) = fixture().await;
        crate::remote_mcp::runtime_write_tests::emit_questions(&remote.pool, &target).await;
        let args = json!({"project_id":target.project_id,"workspace_id":target.workspace_id,
            "agent_run_id":target.agent_run_id});
        let body = "計画🌏".repeat(6000);
        for status in [
            "running",
            "cancelling",
            "succeeded",
            "failed",
            "cancelled",
            "crashed",
            "audit_failed",
        ] {
            sqlx::query("UPDATE agent_runs SET execution_mode=NULL,status=? WHERE id=?")
                .bind(status)
                .bind(target.agent_run_id)
                .execute(&remote.pool)
                .await
                .unwrap();
            for (value, expected) in [
                (
                    None,
                    if matches!(status, "running" | "cancelling") {
                        "pending"
                    } else {
                        "not_recorded"
                    },
                ),
                (Some(""), "empty"),
                (Some(body.as_str()), "available"),
            ] {
                sqlx::query("UPDATE agent_run_state SET state_json=json_set(state_json,'$.terminal_output',json_object('content',?)) WHERE agent_run_id=?")
                    .bind(value).bind(target.agent_run_id).execute(&remote.pool).await.unwrap();
                let first = call(&remote, "get_run_result", args.clone()).await.unwrap();
                assert_eq!(first["status"], status);
                assert_eq!(first["section"], "final_response");
                assert_eq!(first["content_status"], expected);
                if expected != "available" {
                    assert_eq!(first["content"], "");
                    continue;
                }
                assert_eq!(first["total_characters"], 18000);
                assert_eq!(first["next_offset"], 8000);
                let mut next = args.clone();
                next["offset"] = first["next_offset"].clone();
                assert!(call(&remote, "get_run_result", next.clone()).await.is_err());
                next["expected_revision"] = first["revision"].clone();
                next["limit"] = json!(16001);
                let last = call(&remote, "get_run_result", next).await.unwrap();
                assert_eq!(last["has_more"], false);
                assert_eq!(
                    first["content"].as_str().unwrap().to_owned()
                        + last["content"].as_str().unwrap(),
                    body
                );
            }
        }
    }

    #[tokio::test]
    async fn run_status_keeps_structured_goal_and_usage_separate_from_text() {
        let (remote, _, _, target, _) = fixture().await;
        crate::remote_mcp::runtime_write_tests::emit_questions(&remote.pool, &target).await;
        sqlx::query("UPDATE agent_runs SET execution_mode='goal' WHERE id=?")
            .bind(target.agent_run_id)
            .execute(&remote.pool)
            .await
            .unwrap();
        let state = json!({"objective":"fixture goal","status":"active","tokens_used":11,
            "token_budget":100,"time_used_seconds":3});
        sqlx::query("UPDATE agent_run_state SET state_json=json_set(state_json,'$.goal',json(?),'$.terminal_output',json_object('content','saved answer')) WHERE agent_run_id=?")
            .bind(state.to_string()).bind(target.agent_run_id).execute(&remote.pool).await.unwrap();
        let mut args = json!({"project_id":target.project_id,"workspace_id":target.workspace_id,
            "agent_run_id":target.agent_run_id});
        let result = call(&remote, "get_run", args.clone()).await.unwrap();
        assert!(result.get("content").is_none());
        let answer = call(&remote, "get_run_result", args.clone()).await.unwrap();
        assert_eq!(answer["section"], "final_response");
        assert_eq!(answer["content"], "saved answer");
        assert!(answer.get("goal").is_none());
        assert_eq!(result["goal"]["goal_status"], "active");
        assert_eq!(result["goal_usage"]["tokens_used"], 11);
        args["section"] = json!("goal");
        let explicit = call(&remote, "get_run", args).await.unwrap();
        assert_eq!(explicit["content"], "fixture goal");
        assert!(explicit.get("goal").is_none());
        assert!(explicit.get("goal_usage").is_none());
    }

    #[tokio::test]
    async fn review_execution_mode_is_read_from_the_requested_run() {
        let (remote, _, _, target, _) = fixture().await;
        crate::remote_mcp::runtime_write_tests::emit_questions(&remote.pool, &target).await;
        sqlx::query("UPDATE agent_runs SET execution_mode='review' WHERE id=?")
            .bind(target.agent_run_id)
            .execute(&remote.pool)
            .await
            .unwrap();
        // Later sessions/runs cannot overwrite the observed run's review intent.
        let unknown = Uuid::new_v4();
        insert_run(
            &remote.pool,
            target.session_id,
            target.workspace_id,
            unknown,
        )
        .await;
        sqlx::query("UPDATE agent_runs SET execution_mode=NULL WHERE id=?")
            .bind(unknown)
            .execute(&remote.pool)
            .await
            .unwrap();
        for (run, mode, is_current) in [
            (target.agent_run_id, json!("review"), false),
            (unknown, serde_json::Value::Null, true),
        ] {
            let args = json!({"project_id":target.project_id,"workspace_id":target.workspace_id,"agent_run_id":run});
            let detail = call(&remote, "get_run", args.clone()).await.unwrap();
            let answer = call(&remote, "get_run_result", args).await.unwrap();
            assert_eq!(answer["execution_mode"], mode);
            assert_eq!(answer["section"], "final_response");
            assert_eq!(detail.get("execution_mode"), Some(&mode));
            assert_eq!(detail["is_current_run"], is_current);
        }
    }

    #[tokio::test]
    async fn run_list_uses_saved_attempt_overrides_and_observed_process_times() {
        let (remote, _, _, target, _) = fixture().await;
        let pool = &remote.pool;
        crate::remote_mcp::runtime_write_tests::emit_questions(pool, &target).await;
        let (first, turn): (Uuid, Uuid) =
            sqlx::query_as("SELECT id,turn_id FROM agent_run_attempts WHERE agent_run_id=?")
                .bind(target.agent_run_id)
                .fetch_one(pool)
                .await
                .unwrap();
        let saved = json!({"executor_config":{"model_id":"gpt-6.2-sol","reasoning_id":"medium"},
            "workspace":{"path":"/private/fixture-secret"}});
        sqlx::query("UPDATE agent_run_attempts SET request_envelope=?,status='failed',finished_at='2026-01-01T00:00:02Z' WHERE id=?")
            .bind(saved.to_string()).bind(first).execute(pool).await.unwrap();
        let last = Uuid::new_v4();
        let retry = json!({"executor_config":{"model_id":"gpt-6.2-astra","reasoning_id":"high"}});
        sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,attempt_number,mode,transport,schema_version,payload_version,capability_snapshot,request_envelope,status,finished_at) VALUES(?,?,?,?,?,2,'restart','stdio_rpc',1,1,'{}',?,'succeeded','2026-01-01T00:00:04Z')")
            .bind(last).bind(target.agent_run_id).bind(turn).bind(Uuid::new_v4()).bind(last.to_string())
            .bind(retry.to_string()).execute(pool).await.unwrap();
        for (id, pid, start, exit) in [
            (first, 101, "2026-01-01T00:00:01Z", "2026-01-01T00:00:02Z"),
            (last, 102, "2026-01-01T00:00:03Z", "2026-01-01T00:00:04Z"),
        ] {
            sqlx::query("INSERT INTO agent_process_registry(id,run_attempt_id,registry_status,pid,process_started_at,observed_exited_at) VALUES(?,?,'exited',?,?,?)")
                .bind(Uuid::new_v4()).bind(id).bind(pid).bind(start).bind(exit).execute(pool).await.unwrap();
        }
        sqlx::query("UPDATE agent_runs SET execution_mode='goal', created_at='2026-01-01T00:00:00Z', updated_at='2026-01-01T00:00:09Z' WHERE id=?")
            .bind(target.agent_run_id).execute(pool).await.unwrap();
        sqlx::query("UPDATE agent_run_state SET last_run_attempt_id=?,last_run_attempt_number=2,state_json=json_set(state_json,'$.goal',json(?)) WHERE agent_run_id=?")
            .bind(last).bind(json!({"status":"active","tokens_used":900}).to_string())
            .bind(target.agent_run_id).execute(pool).await.unwrap();

        let args = json!({"project_id":target.project_id,"workspace_id":target.workspace_id});
        let running = call(&remote, "list_runs", args.clone()).await.unwrap();
        assert_eq!(running["items"][0]["status"], "running");
        assert_eq!(running["items"][0]["goal_status"], "active");
        assert!(running["items"][0]["finished_at"].is_null());
        sqlx::query("UPDATE agent_runs SET status='succeeded' WHERE id=?")
            .bind(target.agent_run_id)
            .execute(pool)
            .await
            .unwrap();

        let later = Uuid::new_v4();
        insert_run(pool, target.session_id, target.workspace_id, later).await;
        sqlx::query("UPDATE agent_runs SET execution_mode='plan',created_at='2026-01-01T00:01:00Z' WHERE id=?")
            .bind(later).execute(pool).await.unwrap();
        let result = call(&remote, "list_runs", args).await.unwrap();
        let item = &result["items"][0];
        assert_eq!(item["id"], json!(later));
        assert_eq!(item["execution_mode"], "plan");
        assert_eq!(item["is_current_run"], true);
        for key in [
            "requested_model",
            "requested_reasoning",
            "started_at",
            "finished_at",
        ] {
            assert!(item[key].is_null());
        }
        let item = &result["items"][1];
        assert_eq!(item["id"], json!(target.agent_run_id));
        assert_eq!(item["created_at"], "2026-01-01T00:00:00Z");
        assert_eq!(item["started_at"], "2026-01-01T00:00:01Z");
        assert_eq!(item["finished_at"], "2026-01-01T00:00:04Z");
        assert_eq!(item["updated_at"], "2026-01-01T00:00:09Z");
        assert_eq!(item["execution_mode"], "goal");
        assert_eq!(item["requested_model"], "gpt-6.2-sol");
        assert_eq!(item["requested_reasoning"], "medium");
        assert_eq!(item["is_current_run"], false);
        assert!(!result.to_string().contains("fixture-secret"));
    }

    #[tokio::test]
    async fn current_runs_follow_session_admission_order_across_equal_timestamp_pages() {
        let (remote, _, _, mut target, _) = fixture().await;
        let original = target.agent_run_id;
        let mut expected = vec![original];
        // Reverse UUID order deliberately disagrees with admission order.
        for n in (1..=105).rev() {
            let run = Uuid::from_u128(n);
            insert_run(&remote.pool, target.session_id, target.workspace_id, run).await;
            expected.push(run);
        }
        let other_session = Uuid::new_v4();
        db::models::session::Session::create(
            &remote.pool,
            &db::models::session::CreateSession {
                executor: Some("CODEX".into()),
                name: None,
            },
            other_session,
            target.workspace_id,
        )
        .await
        .unwrap();
        let other_run = Uuid::new_v4();
        insert_run(&remote.pool, other_session, target.workspace_id, other_run).await;
        expected.push(other_run);
        sqlx::query("UPDATE agent_runs SET created_at='2026-01-01T00:00:00Z',updated_at='2026-01-01T00:00:00Z'")
            .execute(&remote.pool).await.unwrap();
        expected.reverse();
        let mut args =
            json!({"project_id":target.project_id,"workspace_id":target.workspace_id,"limit":20});
        let mut actual = Vec::new();
        loop {
            let result = call(&remote, "list_runs", args.clone()).await.unwrap();
            let items = result["items"].as_array().unwrap();
            assert!(items.len() <= 20);
            for item in items {
                let run: Uuid = serde_json::from_value(item["id"].clone()).unwrap();
                assert_eq!(
                    item["is_current_run"],
                    run == other_run || run == Uuid::from_u128(1)
                );
                actual.push(run);
            }
            if result["has_more"] == false {
                break;
            }
            args["cursor"] = result["next_cursor"].clone();
        }
        assert_eq!(actual, expected);
        assert!(
            runtime_write::validate_run(&remote.pool, &target, false)
                .await
                .is_err()
        );
        target.agent_run_id = Uuid::from_u128(1);
        runtime_write::validate_run(&remote.pool, &target, false)
            .await
            .unwrap();
        let detail_args = json!({"project_id":target.project_id,"workspace_id":target.workspace_id,"agent_run_id":original,"section":"input"});
        let detail = call(&remote, "get_run", detail_args.clone()).await.unwrap();
        assert_eq!(detail["run_id"], json!(original));
        let mut foreign_revision = detail_args.clone();
        foreign_revision["agent_run_id"] = json!(target.agent_run_id);
        foreign_revision["expected_revision"] = detail["revision"].clone();
        assert!(call(&remote, "get_run", foreign_revision).await.is_err());
        let mut wrong_section = detail_args;
        wrong_section["section"] = json!("goal");
        wrong_section["expected_revision"] = detail["revision"].clone();
        assert!(call(&remote, "get_run", wrong_section).await.is_err());
        sqlx::query("DELETE FROM agent_runs WHERE id=?")
            .bind(args["cursor"].as_str().unwrap().parse::<Uuid>().unwrap())
            .execute(&remote.pool)
            .await
            .unwrap();
        assert!(call(&remote, "list_runs", args).await.is_err());
    }
}

#[cfg(test)]
mod token_tests {
    use super::*;

    #[tokio::test]
    async fn workspace_root_requires_a_live_managed_interactive_directory() {
        let (remote, _, _, target, _) = crate::remote_mcp::runtime_write_tests::fixture().await;
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().to_str().unwrap();
        let missing = dir.path().join("missing");
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        let args = json!({"project_id":target.project_id,"workspace_id":target.workspace_id});

        for (root, kind, ownership, usage, archived, deleted) in [
            (None, "worktree", "managed", "interactive", false, false),
            (
                missing.to_str(),
                "worktree",
                "managed",
                "interactive",
                false,
                false,
            ),
            (
                file.to_str(),
                "worktree",
                "managed",
                "interactive",
                false,
                false,
            ),
            (
                Some("."),
                "worktree",
                "managed",
                "interactive",
                false,
                false,
            ),
            (
                Some(live),
                "worktree",
                "managed",
                "interactive",
                true,
                false,
            ),
            (
                Some(live),
                "worktree",
                "managed",
                "interactive",
                false,
                true,
            ),
            (
                Some(live),
                "worktree",
                "external",
                "interactive",
                false,
                false,
            ),
            (
                Some(live),
                "direct_folder",
                "managed",
                "interactive",
                false,
                false,
            ),
            (
                Some(live),
                "worktree",
                "managed",
                "execution_only",
                false,
                false,
            ),
        ] {
            sqlx::query(
                "UPDATE workspaces SET container_ref=?,workspace_kind=?,container_ownership=?,
                        usage=?,archived=?,worktree_deleted=? WHERE id=?",
            )
            .bind(root)
            .bind(kind)
            .bind(ownership)
            .bind(usage)
            .bind(archived)
            .bind(deleted)
            .bind(target.workspace_id)
            .execute(&remote.pool)
            .await
            .unwrap();
            let detail = call(&remote, "get_workspace", args.clone()).await.unwrap();
            assert_eq!(detail.get("workspace_root"), Some(&Value::Null), "{detail}");
        }

        let mut args = args;
        args["section"] = json!("token_usage");
        let detail = call(&remote, "get_workspace", args).await.unwrap();
        assert!(detail.get("workspace_root").is_none());
    }

    #[tokio::test]
    async fn workspace_tokens_share_api_aggregate_and_enforce_project_scope() {
        let (remote, _, _, target, _) = crate::remote_mcp::runtime_write_tests::fixture().await;
        let args = json!({"project_id":target.project_id,"workspace_id":target.workspace_id});
        let initial = call(&remote, "get_workspace", args.clone()).await.unwrap();
        assert_eq!(initial["token_usage"]["completeness"], "unknown");
        assert!(initial["token_usage"]["total_tokens"].is_null());
        sqlx::query("INSERT INTO workspace_token_usage VALUES(?,'codex','fixture',42,30,12,10,4,'2026-10-21T00:00:00Z','2026-10-21T00:00:00Z')")
            .bind(target.workspace_id).execute(&remote.pool).await.unwrap();
        let result = call(&remote, "get_workspace", args).await.unwrap();
        let shared = db::models::workspace_tokens::WorkspaceTokenUsage::get(
            &remote.pool,
            target.workspace_id,
        )
        .await
        .unwrap();
        assert_eq!(result["token_usage"], serde_json::to_value(shared).unwrap());
        assert_eq!(result["token_usage"]["total_tokens"], 42);
        assert!(
            call(
                &remote,
                "get_workspace",
                json!({"project_id":Uuid::new_v4(),"workspace_id":target.workspace_id})
            )
            .await
            .is_err()
        );
        assert!(
            call(
                &remote,
                "get_workspace",
                json!({"project_id":target.project_id,"workspace_id":Uuid::new_v4()})
            )
            .await
            .is_err()
        );
    }
}
