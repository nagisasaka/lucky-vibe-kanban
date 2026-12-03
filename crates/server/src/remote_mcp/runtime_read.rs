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
struct WorkspaceArgs {
    project_id: Uuid,
    workspace_id: Uuid,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RunListArgs {
    project_id: Uuid,
    workspace_id: Uuid,
    #[serde(default = "super::default_limit")]
    #[schemars(range(min = 1, max = 50))]
    limit: u32,
    cursor: Option<Uuid>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SettingsArgs {
    project_id: Uuid,
    workspace_id: Uuid,
    session_id: Uuid,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ExecutionSection {
    FinalResponse,
    Plan,
    Input,
    Goal,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ExecutionArgs {
    project_id: Uuid,
    workspace_id: Uuid,
    agent_run_id: Uuid,
    section: ExecutionSection,
    #[serde(default)]
    offset: u32,
    #[serde(default = "super::read::text_limit")]
    #[schemars(range(min = 1, max = 16000))]
    limit: u32,
    expected_revision: Option<String>,
}

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    vec![
        super::usage_read::tool(),
        definition::<SettingsArgs>(
            "get_session_execution_settings",
            "Read saved launch settings, current provider/model reasoning choices and next-run mode support. Native-adopted fingerprints are fixed; engine changes require a new Session. Provider adoption is unverified until observed at runtime. For Codex Goal, goal_max_concurrent_agents applies to native subagents only. Omitted lets Codex settings control them, 0 disables them, and a positive value caps their concurrency.",
        ),
        definition::<WorkspaceArgs>(
            "get_workspace",
            "Read Workspace identity, session/run counts, cumulative token_usage (reported scope, not cost) and review link. Use list_workspace_runs for current execution IDs. An agent turn ending does not prove tests, merge or Wiki completion.",
        ),
        definition::<RunListArgs>(
            "list_workspace_runs",
            "Read canonical runs newest first, including effective execution_mode, session IDs, lifecycle, projection and Goal status. Times distinguish creation, first observed process start and terminal attempt finish. Model and reasoning are requested overrides from the first saved attempt. Missing records or overrides are null. Page with next_cursor.",
        ),
        definition::<ExecutionArgs>(
            "get_execution",
            "Read one run's persisted effective execution_mode, final response, completed Codex plan (section=plan), initial instruction or Goal objective in bounded character pages. Returns canonical lifecycle separately from the text and allowlisted error_kind/error_provider_code/error_will_retry diagnostics; legacy error_code is preserved. goal_usage is cumulative for the Goal, not a per-Run delta. Native messages/details are not exposed as diagnostics. An agent claim is not independent test evidence.",
        ),
    ]
}

pub(super) async fn call(remote: &Remote, name: &str, args: Value) -> anyhow::Result<Value> {
    match name {
        "get_codex_usage" => super::usage_read::call(remote, args).await,
        "get_session_execution_settings" => {
            let args: SettingsArgs = arguments(args)?;
            remote
                .require_workspace(args.project_id, args.workspace_id)
                .await?;
            let belongs: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=? AND workspace_id=?)",
            )
            .bind(args.session_id)
            .bind(args.workspace_id)
            .fetch_one(&remote.pool)
            .await?;
            ensure!(belongs, "Session does not belong to selected Workspace");
            crate::routes::sessions::executor_config::read_execution_settings(
                &remote.pool,
                args.session_id,
            )
            .await
            .map_err(Into::into)
        }
        "get_workspace" => remote.workspace(arguments(args)?).await,
        "list_workspace_runs" => remote.runs(arguments(args)?).await,
        "get_execution" => remote.execution(arguments(args)?).await,
        _ => anyhow::bail!("Unknown runtime read tool"),
    }
}

impl Remote {
    async fn workspace(&self, args: WorkspaceArgs) -> anyhow::Result<Value> {
        let issue = self
            .require_workspace(args.project_id, args.workspace_id)
            .await?;
        let row = sqlx::query("SELECT substr(name,1,500) AS name,length(coalesce(name,''))>500 AS name_truncated,archived,worktree_deleted,pinned,updated_at,(SELECT count(*) FROM sessions WHERE workspace_id=workspaces.id) AS session_count,(SELECT count(*) FROM agent_runs WHERE workspace_id=workspaces.id) AS run_count FROM workspaces WHERE id=?")
            .bind(args.workspace_id).fetch_one(&self.pool).await?;
        Ok(
            json!({"token_usage":db::models::workspace_tokens::WorkspaceTokenUsage::get(&self.pool,args.workspace_id).await?,"workspace_id":args.workspace_id,"project_id":args.project_id,"issue_id":issue,"name":row.try_get::<Option<String>,_>("name")?,"name_truncated":row.try_get::<bool,_>("name_truncated")?,"archived":row.try_get::<bool,_>("archived")?,"worktree_deleted":row.try_get::<bool,_>("worktree_deleted")?,"pinned":row.try_get::<bool,_>("pinned")?,"updated_at":row.try_get::<String,_>("updated_at")?,"session_count":row.try_get::<i64,_>("session_count")?,"run_count":row.try_get::<i64,_>("run_count")?,"url":self.config.workspace_url(args.project_id,issue,args.workspace_id),"verification":{"status":"unknown","reason":"Inspect recorded verification and Auto-merge results; run completion alone is not proof"}}),
        )
    }

    async fn runs(&self, args: RunListArgs) -> anyhow::Result<Value> {
        let issue = self
            .require_workspace(args.project_id, args.workspace_id)
            .await?;
        ensure!(
            (1..=50).contains(&args.limit),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "limit must be between 1 and 50"
            )
        );
        let before: Option<(String, i64)> = match args.cursor {
            Some(cursor) => Some(
                sqlx::query_as(
                    "SELECT created_at,rowid FROM agent_runs WHERE id=? AND workspace_id=?",
                )
                .bind(cursor)
                .bind(args.workspace_id)
                .fetch_optional(&self.pool)
                .await?
                .ok_or_else(|| anyhow::anyhow!("Stale or foreign run cursor; restart listing"))?,
            ),
            None => None,
        };
        let rows = sqlx::query(
            r#"
            WITH selected AS (
                SELECT id,session_id,status,projection_status,execution_mode,
                       created_at,updated_at,rowid AS admission_order
                FROM agent_runs
                WHERE workspace_id=? AND (? IS NULL OR created_at<? OR (created_at=? AND rowid<?))
                ORDER BY created_at DESC,rowid DESC LIMIT ?
            )
            SELECT r.id,r.session_id,r.status,r.projection_status,r.created_at,r.updated_at,
                   s.last_event_sequence,
                   CASE WHEN r.execution_mode IN ('code','review','plan','goal')
                        THEN r.execution_mode END AS execution_mode,
                   CASE WHEN json_type(first.request_envelope,'$.executor_config.model_id')='text'
                        THEN json_extract(first.request_envelope,'$.executor_config.model_id') END AS requested_model,
                   CASE WHEN json_type(first.request_envelope,'$.executor_config.reasoning_id')='text'
                        THEN json_extract(first.request_envelope,'$.executor_config.reasoning_id') END AS requested_reasoning,
                   (SELECT MIN(p.process_started_at) FROM agent_run_attempts a
                    JOIN agent_process_registry p ON p.run_attempt_id=a.id
                    WHERE a.agent_run_id=r.id) AS started_at,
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
            FROM selected r
            LEFT JOIN agent_run_state s ON s.agent_run_id=r.id
            LEFT JOIN agent_run_attempts first ON first.id=(
                SELECT a.id FROM agent_run_attempts a
                WHERE a.agent_run_id=r.id ORDER BY a.attempt_number LIMIT 1
            ) AND json_valid(first.request_envelope)
            ORDER BY r.created_at DESC,r.admission_order DESC
            "#,
        )
        .bind(args.workspace_id)
        .bind(before.as_ref().map(|v| &v.0))
        .bind(before.as_ref().map(|v| &v.0))
        .bind(before.as_ref().map(|v| &v.0))
        .bind(before.as_ref().map(|v| v.1))
        .bind(args.limit + 1)
        .fetch_all(&self.pool)
        .await?;
        let items = rows
            .into_iter()
            .map(|row| -> anyhow::Result<Value> {
                Ok(json!({
                    "id":row.try_get::<Uuid,_>("id")?,
                    "session_id":row.try_get::<Uuid,_>("session_id")?,
                    "workspace_id":args.workspace_id,
                    "status":row.try_get::<String,_>("status")?,
                    "projection_status":row.try_get::<String,_>("projection_status")?,
                    "is_current_run":row.try_get::<bool,_>("is_current_run")?,
                    "goal_status":row.try_get::<Option<String>,_>("goal_status")?,
                    "last_event_sequence":row.try_get::<Option<i64>,_>("last_event_sequence")?,
                    "execution_mode":row.try_get::<Option<String>,_>("execution_mode")?,
                    "created_at":row.try_get::<String,_>("created_at")?,
                    "updated_at":row.try_get::<String,_>("updated_at")?,
                    "requested_model":row.try_get::<Option<String>,_>("requested_model")?,
                    "requested_reasoning":row.try_get::<Option<String>,_>("requested_reasoning")?,
                    "started_at":row.try_get::<Option<String>,_>("started_at")?,
                    "finished_at":row.try_get::<Option<String>,_>("finished_at")?,
                    "url":self.config.workspace_url(args.project_id,issue,args.workspace_id),
                }))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        Ok(page(items, args.limit))
    }

    async fn execution(&self, args: ExecutionArgs) -> anyhow::Result<Value> {
        let issue = self
            .require_workspace(args.project_id, args.workspace_id)
            .await?;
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
                "Supply expected_revision for subsequent execution pages"
            )
        );
        let expression = match args.section {
            ExecutionSection::FinalResponse => {
                "json_extract(s.state_json,'$.terminal_output.content')"
            }
            ExecutionSection::Plan => {
                r#"(SELECT json_extract(e.event_envelope,'$.payload.data.payload.content')
                FROM agent_events e WHERE e.agent_run_id=r.id
                AND e.run_attempt_id=s.last_run_attempt_id AND r.provider_id='codex'
                AND json_extract(e.event_envelope,'$.payload.type')='provider_extension'
                AND json_extract(e.event_envelope,'$.payload.data.provider_namespace')='codex'
                AND json_extract(e.event_envelope,'$.payload.data.provider_event')='plan'
                AND json_type(e.event_envelope,'$.payload.data.payload.content')='text'
                ORDER BY e.sequence DESC LIMIT 1)"#
            }
            ExecutionSection::Input => "json_extract(r.request_envelope,'$.input.content')",
            ExecutionSection::Goal => "json_extract(s.state_json,'$.goal.objective')",
        };
        // Only the closed enum selects a SQL expression; caller text is bound.
        let sql = format!(
            "SELECT r.id,r.session_id,r.status,r.projection_status,r.updated_at,s.last_event_sequence,CASE WHEN r.execution_mode IN ('code','review','plan','goal') THEN r.execution_mode END AS execution_mode,NOT EXISTS (SELECT 1 FROM agent_runs newer WHERE newer.session_id=r.session_id AND (newer.created_at>r.created_at OR (newer.created_at=r.created_at AND newer.rowid>r.rowid))) AS is_current_run,json_extract(s.state_json,'$.goal.status') AS goal_status,json_extract(s.state_json,'$.goal.token_budget') AS goal_token_budget,json_extract(s.state_json,'$.goal.tokens_used') AS goal_tokens_used,json_extract(s.state_json,'$.goal.time_used_seconds') AS goal_time_used_seconds,json_extract(s.state_json,'$.last_error.code') AS error_code,CASE WHEN json_type(s.state_json,'$.last_error.kind')='text' THEN json_extract(s.state_json,'$.last_error.kind') END AS error_kind,CASE WHEN json_type(s.state_json,'$.last_error.provider_code')='text' THEN json_extract(s.state_json,'$.last_error.provider_code') END AS error_provider_code,CASE WHEN json_type(s.state_json,'$.last_error.will_retry') IN ('true','false') THEN json_extract(s.state_json,'$.last_error.will_retry') END AS error_will_retry,substr(coalesce({expression},''),?,?) AS content,length(coalesce({expression},'')) AS total FROM agent_runs r LEFT JOIN agent_run_state s ON s.agent_run_id=r.id WHERE r.id=? AND r.workspace_id=?"
        );
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(i64::from(args.offset) + 1)
            .bind(args.limit)
            .bind(args.agent_run_id)
            .bind(args.workspace_id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Run does not exist in this Workspace"))?;
        let sequence = row.try_get::<Option<i64>, _>("last_event_sequence")?;
        let revision = format!(
            "{}:{:?}:{}:{}",
            args.agent_run_id,
            args.section,
            row.try_get::<String, _>("updated_at")?,
            sequence
                .map(|s| s.to_string())
                .unwrap_or_else(|| "missing".into())
        );
        ensure!(
            args.expected_revision
                .as_ref()
                .is_none_or(|expected| expected == &revision),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Conflict,
                "Run changed; restart reading this section"
            )
        );
        let total: i64 = row.try_get("total")?;
        ensure!(
            i64::from(args.offset) <= total,
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "Page offset is outside this section"
            )
        );
        let next = i64::from(args.offset) + i64::from(args.limit);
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
        Ok(
            json!({"agent_run_id":args.agent_run_id,"session_id":row.try_get::<Uuid,_>("session_id")?,"workspace_id":args.workspace_id,"status":row.try_get::<String,_>("status")?,"projection_status":row.try_get::<String,_>("projection_status")?,"is_current_run":row.try_get::<bool,_>("is_current_run")?,"projection_available":sequence.is_some(),"execution_mode":row.try_get::<Option<String>,_>("execution_mode")?,"goal_status":row.try_get::<Option<String>,_>("goal_status")?,"goal_usage":{"token_budget":row.try_get::<Option<i64>,_>("goal_token_budget")?,"tokens_used":row.try_get::<Option<i64>,_>("goal_tokens_used")?,"time_used_seconds":row.try_get::<Option<i64>,_>("goal_time_used_seconds")?},"error_code":row.try_get::<Option<String>,_>("error_code")?,"error_kind":error_kind,"error_provider_code":error_provider_code,"error_will_retry":error_will_retry,"revision":revision,"content":row.try_get::<String,_>("content")?,"offset":args.offset,"total_characters":total,"has_more":next<total,"next_offset":if next<total {Some(next)} else {None},"url":self.config.workspace_url(args.project_id,issue,args.workspace_id),"verification":{"status":"unknown","reason":"Output is an agent report, not independent verification evidence"}}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_mcp::{
        runtime_write,
        runtime_write_tests::{fixture, insert_run},
    };

    #[tokio::test]
    async fn execution_diagnostics_are_additive_allowlisted_and_do_not_expose_messages() {
        let (remote, _, _, target, _) = fixture().await;
        crate::remote_mcp::runtime_write_tests::emit_questions(&remote.pool, &target).await;
        let args = json!({"project_id":target.project_id,"workspace_id":target.workspace_id,"agent_run_id":target.agent_run_id,"section":"final_response"});
        let before = call(&remote, "get_execution", args.clone()).await.unwrap();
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
            let result = call(&remote, "get_execution", args.clone()).await.unwrap();
            assert_eq!(result["error_kind"], kind);
            assert_eq!(result["error_provider_code"], code);
            assert_eq!(result["error_will_retry"], retry);
            assert_eq!(result["error_code"], before["error_code"]);
            assert_eq!(result["status"], before["status"]);
            assert_eq!(result["content"], before["content"]);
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
        let mut args = json!({"project_id":target.project_id,"workspace_id":target.workspace_id,
            "agent_run_id":target.agent_run_id,"section":"plan","limit":3});
        let first = call(&remote, "get_execution", args.clone()).await.unwrap();
        assert_eq!(first["content"], "計画を");
        assert_eq!(first["total_characters"], 5);
        assert_eq!(first["has_more"], true);
        args["offset"] = first["next_offset"].clone();
        args["expected_revision"] = first["revision"].clone();
        let second = call(&remote, "get_execution", args.clone()).await.unwrap();
        assert_eq!(second["content"], "確認");
        assert_eq!(second["has_more"], false);
        sqlx::query("UPDATE agent_run_state SET last_event_sequence=8,last_run_attempt_id=NULL WHERE agent_run_id=?")
            .bind(target.agent_run_id).execute(&remote.pool).await.unwrap();
        assert!(call(&remote, "get_execution", args.clone()).await.is_err());
        args["offset"] = json!(0);
        args.as_object_mut().unwrap().remove("expected_revision");
        let missing = call(&remote, "get_execution", args).await.unwrap();
        assert_eq!(missing["content"], "");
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
            let detail = call(&remote, "get_execution", json!({"project_id":target.project_id,"workspace_id":target.workspace_id,"agent_run_id":run,"section":"input"})).await.unwrap();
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
        let running = call(&remote, "list_workspace_runs", args.clone())
            .await
            .unwrap();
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
        let result = call(&remote, "list_workspace_runs", args).await.unwrap();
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
            let result = call(&remote, "list_workspace_runs", args.clone())
                .await
                .unwrap();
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
        let detail = call(&remote, "get_execution", detail_args.clone())
            .await
            .unwrap();
        assert_eq!(detail["is_current_run"], false);
        assert_eq!(detail["goal_usage"]["tokens_used"], Value::Null);
        let mut foreign_revision = detail_args.clone();
        foreign_revision["agent_run_id"] = json!(target.agent_run_id);
        foreign_revision["expected_revision"] = detail["revision"].clone();
        assert!(
            call(&remote, "get_execution", foreign_revision)
                .await
                .is_err()
        );
        let mut wrong_section = detail_args;
        wrong_section["section"] = json!("goal");
        wrong_section["expected_revision"] = detail["revision"].clone();
        assert!(call(&remote, "get_execution", wrong_section).await.is_err());
        sqlx::query("DELETE FROM agent_runs WHERE id=?")
            .bind(args["cursor"].as_str().unwrap().parse::<Uuid>().unwrap())
            .execute(&remote.pool)
            .await
            .unwrap();
        assert!(call(&remote, "list_workspace_runs", args).await.is_err());
    }
}

#[cfg(test)]
mod token_tests {
    use super::*;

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
