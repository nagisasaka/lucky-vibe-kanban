use anyhow::ensure;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{
    Remote,
    read::{arguments, definition},
};
use crate::routes::sessions::questions as service;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    project_id: Option<Uuid>,
    workspace_id: Option<Uuid>,
    session_id: Option<Uuid>,
    run_id: Option<Uuid>,
    kind: Option<Kind>,
    /// Use get_question for complete content and options.
    /// Items per page (default 20, capped at 50).
    #[serde(default = "super::default_limit")]
    #[schemars(range(min = 1))]
    limit: u64,
    /// Pass next_cursor with the same filters.
    cursor: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    AsyncSpecification,
    BlockingSpecification,
    Approval,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DetailArgs {
    project_id: Uuid,
    workspace_id: Uuid,
    session_id: Uuid,
    agent_run_id: Uuid,
    /// Question ID from list_questions. Answered or expired specification questions are rejected. Approvals can return a status after the request is settled.
    question_id: String,
    /// Use approval for execution approval requests. Reading the request grants no permission to execute it.
    kind: Kind,
    /// Zero-based character offset in the JSON text. Continue with next_offset.
    #[serde(default)]
    offset: u32,
    /// Unicode characters per page (default 8000, capped at 16000).
    #[serde(default = "super::read::text_limit")]
    #[schemars(range(min = 1))]
    limit: u64,
    /// Required after offset zero. Pass revision from the previous page.
    expected_revision: Option<String>,
}

pub(super) struct Question {
    pub id: String,
    pub run: Uuid,
    pub kind: Kind,
    pub content: Value,
    source_identity: Value,
    pub event_id: Option<Uuid>,
    pub delivery_status: Option<String>,
    pub retry_of: Option<Uuid>,
}

impl Question {
    fn delivery_note(&self) -> Option<&'static str> {
        match self.delivery_status.as_deref() {
            Some("unconfirmed") => Some(
                "Delivery unconfirmed. A new request may duplicate delivery. Inspect the Session and explicitly supply retry_of only if authorized.",
            ),
            Some("undelivered") => {
                Some("Interrupted before delivery. Use a new request_id and retry_of to respond.")
            }
            Some("in_progress") => Some("Delivery in progress. Refresh before responding."),
            _ => None,
        }
    }
    fn cursor(&self) -> String {
        format!(
            "{}:{}:{}",
            serde_json::to_string(&self.kind).unwrap(),
            self.run,
            self.id
        )
    }
    pub fn revision(&self) -> String {
        format!(
            "{:x}",
            Sha256::digest(
                json!([
                    self.cursor(),
                    self.content,
                    self.delivery_status,
                    self.retry_of,
                    self.source_identity
                ])
                .to_string()
            )
        )
    }
}

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    vec![
        definition::<ListArgs>(
            "list_questions",
            "List unanswered specification questions and pending execution approval requests. Use get_question for details.",
        ),
        definition::<DetailArgs>(
            "get_question",
            "Read the details of an unanswered specification question or pending execution approval request.",
        ),
    ]
}

pub(super) async fn call(remote: &Remote, name: &str, args: Value) -> anyhow::Result<Value> {
    match name {
        "list_questions" => remote.questions(arguments(args)?).await,
        "get_question" => remote.question(arguments(args)?).await,
        _ => anyhow::bail!("Unknown question read tool"),
    }
}

impl Remote {
    pub(super) async fn pending_questions(
        &self,
        project: Uuid,
        workspace: Uuid,
        session: Uuid,
    ) -> anyhow::Result<(Option<Uuid>, Vec<Question>)> {
        let issue = self.require_runtime_workspace(project, workspace).await?;
        Ok((issue, self.session_questions(workspace, session).await?))
    }

    pub(super) async fn session_questions(
        &self,
        workspace: Uuid,
        session: Uuid,
    ) -> anyhow::Result<Vec<Question>> {
        let member: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=? AND workspace_id=?)",
        )
        .bind(session)
        .bind(workspace)
        .fetch_one(&self.pool)
        .await?;
        ensure!(
            member,
            super::errors::rejection_with_message(
                utils::mcp_error::Category::NotFound,
                "Session does not exist in this Workspace"
            )
        );
        let mut questions = Vec::new();
        // Preserve the existing answer reconciliation and attempt-expiry rules.
        // This service only reconciles existing receipts; it never launches work.
        for question in service::pending(&self.pool, session).await.map_err(|_| {
            anyhow::anyhow!("Question state unavailable; inspect this Session in LVK")
        })? {
            questions.push(Question { retry_of:question.retry_of, event_id: None, source_identity: Value::Null, id:question.id,run:question.agent_run_id,kind:Kind::AsyncSpecification,content:json!({"title":question.title,"options":question.options,"free_text_allowed":true}),delivery_status:question.delivery_status });
        }
        for event in service::pending_blocking(&self.pool, workspace).await? {
            if event["session_id"] != json!(session) {
                continue;
            }
            let run: Uuid = serde_json::from_value(event["agent_run_id"].clone())
                .map_err(|_| anyhow::anyhow!("Question audit is incomplete"))?;
            let data = &event["payload"]["data"];
            let (kind, id) = match event["payload"]["type"].as_str() {
                Some("input_requested") => (Kind::BlockingSpecification, data["input_id"].as_str()),
                Some("approval_requested") => (Kind::Approval, data["approval_id"].as_str()),
                _ => continue,
            };
            let id = id.ok_or_else(|| anyhow::anyhow!("Question audit lacks a stable ID"))?;
            questions.push(Question {
                event_id: event["event_id"].as_str().and_then(|id| id.parse().ok()),
                source_identity: json!([event["run_attempt_id"], event["event_id"]]),
                id: id.into(),
                run,
                kind,
                content: if kind == Kind::Approval {
                    super::execution_approvals::content(&self.pool, &event).await?
                } else {
                    data.clone()
                },
                delivery_status: event["delivery_status"].as_str().map(str::to_owned),
                retry_of: event["retry_of"].as_str().and_then(|id| id.parse().ok()),
            });
        }
        questions.sort_by_key(Question::cursor);
        Ok(questions)
    }

    async fn questions(&self, args: ListArgs) -> anyhow::Result<Value> {
        let limit = super::read::page_limit(args.limit, 50)?;
        if let Some(p) = args.project_id {
            self.require_project(p).await?;
        }
        let sql = format!(
            "{} SELECT s.id,w.id,w.project_id,w.issue_id FROM sessions s JOIN visible w ON w.id=s.workspace_id WHERE (?2 IS NULL OR w.project_id=?2) AND (?3 IS NULL OR w.id=?3) AND (?4 IS NULL OR s.id=?4) AND (?5 IS NULL OR EXISTS (SELECT 1 FROM agent_runs r WHERE r.session_id=s.id AND r.id=?5)) ORDER BY s.id",
            super::read::VISIBLE_WORKSPACES
        );
        let sessions: Vec<(Uuid, Uuid, Option<Uuid>, Option<Uuid>)> =
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(self.visible_projects())
                .bind(args.project_id)
                .bind(args.workspace_id)
                .bind(args.session_id)
                .bind(args.run_id)
                .fetch_all(&self.pool)
                .await?;
        ensure!(
            args.session_id.is_none() || !sessions.is_empty(),
            super::errors::rejection(utils::mcp_error::Category::NotFound)
        );
        let mut items = Vec::new();
        let mut after = args.cursor.is_none();
        let mut last = None;
        for (session, workspace, project, issue) in sessions {
            for question in self.session_questions(workspace, session).await? {
                if args.run_id.is_some_and(|r| r != question.run)
                    || args.kind.is_some_and(|k| k != question.kind)
                {
                    continue;
                }
                let key = question.cursor();
                if !after {
                    after = args.cursor.as_ref() == Some(&key);
                    continue;
                }
                if items.len() == limit as usize {
                    return Ok(json!({"items":items,"has_more":true,"next_cursor":last}));
                }
                let title = question.content["title"]
                    .as_str()
                    .or_else(|| question.content["prompt"].as_str())
                    .or_else(|| question.content["tool_name"].as_str())
                    .unwrap_or("Execution approval");
                items.push(json!({"question_id":question.id,"kind":question.kind,"run_id":question.run,"session_id":session,"workspace_id":workspace,"issue_id":issue,"project_id":project,"scope":question.content["scope"],"state":question.content["state"],"title_preview":title.chars().take(500).collect::<String>(),"preview_truncated":title.chars().count()>500,"revision":question.revision(),"delivery_status":question.delivery_status,"retry_of":question.retry_of,"delivery_note":question.delivery_note(),"requires_lvk":question.content["requires_lvk"]==true,"url":self.workspace_link(project,issue,workspace)}));
                last = Some(key);
            }
        }
        ensure!(
            after,
            super::errors::rejection(utils::mcp_error::Category::Conflict)
        );
        Ok(json!({"items":items,"has_more":false,"next_cursor":null}))
    }

    async fn question(&self, args: DetailArgs) -> anyhow::Result<Value> {
        let limit = super::read::page_limit(args.limit, 16000)?;
        ensure!(
            args.offset == 0 || args.expected_revision.is_some(),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "Supply expected_revision for subsequent question pages"
            )
        );
        let (issue, questions) = self
            .pending_questions(args.project_id, args.workspace_id, args.session_id)
            .await?;
        let question = questions.into_iter().find(|q| {
            q.run == args.agent_run_id && q.id == args.question_id && q.kind == args.kind
        });
        let state = if args.kind == Kind::Approval {
            Some(super::execution_approvals::status(self,json!({"project_id":args.project_id,"workspace_id":args.workspace_id,"session_id":args.session_id,"agent_run_id":args.agent_run_id,"approval_id":args.question_id})).await?)
        } else {
            None
        };
        let Some(question) = question else {
            return state.ok_or_else(||anyhow::anyhow!("Question is answered, expired, or belongs to another target; refresh pending questions"));
        };
        let revision = question.revision();
        ensure!(
            args.expected_revision
                .as_ref()
                .is_none_or(|expected| expected == &revision),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Conflict,
                "Question state changed; refresh before answering"
            )
        );
        let text = serde_json::to_string(&question.content)?;
        let total = text.chars().count();
        ensure!(
            args.offset as usize <= total,
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "Question page offset is outside the content"
            )
        );
        let end = (args.offset as usize + limit as usize).min(total);
        Ok(
            json!({"approval_status":state,"question_id":question.id,"kind":question.kind,"run_id":question.run,"session_id":args.session_id,"workspace_id":args.workspace_id,"project_id":(!args.project_id.is_nil()).then_some(args.project_id),"revision":revision,"format":"json","content":text.chars().skip(args.offset as usize).take(limit as usize).collect::<String>(),"offset":args.offset,"has_more":end<total,"next_offset":if end<total {Some(end)} else {None},"requires_lvk":question.content["requires_lvk"]==true,"delivery_status":question.delivery_status,"retry_of":question.retry_of,"delivery_note":question.delivery_note(),"url":self.workspace_link((!args.project_id.is_nil()).then_some(args.project_id),issue,args.workspace_id)}),
        )
    }
}
