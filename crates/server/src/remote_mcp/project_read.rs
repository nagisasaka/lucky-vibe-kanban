//! Project navigation over existing Board membership and canonical question state.
use anyhow::ensure;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use super::{
    Remote,
    questions::Kind,
    read::{arguments, definition, page},
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SessionArgs {
    project_id: Option<Uuid>,
    workspace_id: Option<Uuid>,
    issue_id: Option<Uuid>,
    /// Items per page (default 20, capped at 50).
    #[serde(default = "super::default_limit")]
    #[schemars(range(min = 1))]
    limit: u64,
    cursor: Option<Uuid>,
    /// Include only Sessions with a non-terminal run when true.
    #[serde(default)]
    active_only: bool,
}

// Use actual Issue membership as well as the link's Project. The latest-run
// ordering matches the canonical write validator; UUID order is not admission order.
const SESSIONS: &str = "SELECT s.id,s.name,n.session_number,s.workspace_id,w.project_id,w.issue_id,r.id AS agent_run_id,r.status,r.projection_status,w.archived,EXISTS(SELECT 1 FROM agent_runs a WHERE a.session_id=s.id AND a.status NOT IN ('succeeded','failed','cancelled','crashed','audit_failed')) AS active FROM sessions s JOIN visible w ON w.id=s.workspace_id LEFT JOIN numbered_sessions n ON n.session_id=s.id LEFT JOIN agent_runs r ON r.id=(SELECT id FROM agent_runs latest WHERE latest.session_id=s.id ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1) WHERE (?2 IS NULL OR w.project_id=?2) AND (?3 IS NULL OR w.id=?3) AND (?4 IS NULL OR w.issue_id=?4)";

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    vec![definition::<SessionArgs>(
        "list_sessions",
        "List visible Sessions, including unlinked Workspaces. Filter by Project, Issue or Workspace. Returns unresolved question and approval counts without bodies. Use active_only for ongoing work; use list_questions on a selected Session.",
    )]
}

pub(super) async fn call(remote: &Remote, name: &str, args: Value) -> anyhow::Result<Value> {
    match name {
        "list_sessions" => remote.project_sessions(arguments(args)?).await,
        _ => anyhow::bail!("Unknown Project read tool"),
    }
}

impl Remote {
    async fn session_summary(&self, row: &sqlx::sqlite::SqliteRow) -> anyhow::Result<Value> {
        let session: Uuid = row.try_get("id")?;
        let workspace: Uuid = row.try_get("workspace_id")?;
        let issue: Option<Uuid> = row.try_get("issue_id")?;
        let project: Option<Uuid> = row.try_get("project_id")?;
        let questions = self.session_questions(workspace, session).await?;
        let approvals = questions
            .iter()
            .filter(|q| q.kind == Kind::Approval)
            .count();
        Ok(
            json!({"id":session,"session_id":session,"name":row.try_get::<Option<String>,_>("name")?,"session_number":row.try_get::<Option<i64>,_>("session_number")?,"project_id":project,"workspace_id":workspace,"issue_id":issue,"run_id":row.try_get::<Option<Uuid>,_>("agent_run_id")?,"status":row.try_get::<Option<String>,_>("status")?,"projection_status":row.try_get::<Option<String>,_>("projection_status")?,"workspace_archived":row.try_get::<bool,_>("archived")?,"has_nonterminal_run":row.try_get::<bool,_>("active")?,"pending_specification_questions":questions.len()-approvals,"pending_approvals":approvals,"url":self.workspace_link(project,issue,workspace)}),
        )
    }

    async fn project_sessions(&self, args: SessionArgs) -> anyhow::Result<Value> {
        if let Some(id) = args.project_id {
            self.require_project(id).await?;
        }
        let limit = super::read::page_limit(args.limit, 50)?;
        if let Some(cursor) = args.cursor {
            // SESSIONS is constant SQL; project, cursor and filtering values are bound.
            let sql = format!(
                "{} SELECT EXISTS(SELECT 1 FROM ({SESSIONS}) WHERE id=?5 AND (?6=0 OR active))",
                super::read::VISIBLE_WORKSPACES
            );
            let exists: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(self.visible_projects())
                .bind(args.project_id)
                .bind(args.workspace_id)
                .bind(args.issue_id)
                .bind(cursor)
                .bind(args.active_only)
                .fetch_one(&self.pool)
                .await?;
            ensure!(
                exists,
                super::errors::rejection_with_message(
                    utils::mcp_error::Category::Conflict,
                    "Stale or foreign Session cursor; restart listing"
                )
            );
        }
        let sql = format!(
            "{} SELECT * FROM ({SESSIONS}) WHERE (?5=0 OR active) AND (?6 IS NULL OR id>?6) ORDER BY id LIMIT ?7",
            super::read::VISIBLE_WORKSPACES
        );
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(self.visible_projects())
            .bind(args.project_id)
            .bind(args.workspace_id)
            .bind(args.issue_id)
            .bind(args.active_only)
            .bind(args.cursor)
            .bind(limit + 1)
            .fetch_all(&self.pool)
            .await?;
        let mut items = Vec::new();
        for row in rows {
            items.push(self.session_summary(&row).await?);
        }
        Ok(page(items, limit))
    }
}

#[cfg(test)]
mod tests {
    use db::models::session::{CreateSession, Session};

    use super::*;
    use crate::remote_mcp::{
        read,
        runtime_write_tests::{emit_questions, fixture, insert_run},
    };

    #[tokio::test]
    async fn project_navigation_is_bounded_scoped_and_observes_direct_answers() {
        let (remote, _, _, target, _) = fixture().await;
        emit_questions(&remote.pool, &target).await;
        for n in 1..=104 {
            let session = Uuid::from_u128(1000 + n);
            Session::create(
                &remote.pool,
                &CreateSession {
                    executor: Some("CODEX".into()),
                    name: None,
                },
                session,
                target.workspace_id,
            )
            .await
            .unwrap();
            let run = Uuid::new_v4();
            insert_run(&remote.pool, session, target.workspace_id, run).await;
            if n % 2 == 1 {
                sqlx::query("UPDATE agent_runs SET status='succeeded' WHERE id=?")
                    .bind(run)
                    .execute(&remote.pool)
                    .await
                    .unwrap();
            }
            sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order) VALUES(?,?,'Status','blue',?)")
                .bind(Uuid::from_u128(2000+n)).bind(target.project_id).bind(n as i64).execute(&remote.pool).await.unwrap();
        }
        let project_args = json!({"project_id":target.project_id});
        let summary = read::call(&remote, "get_project", project_args.clone())
            .await
            .unwrap();
        assert_eq!(summary["session_count"], 105);
        assert_eq!(summary["workspace_count"], 1);
        assert_eq!(summary["statuses"].as_array().unwrap().len(), 105);
        assert_eq!(
            summary["statuses"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s["issue_count"].as_i64().unwrap())
                .sum::<i64>(),
            summary["issue_count"]
        );
        assert!(!summary.to_string().contains("Choose a colour"));
        for tool in ["list_sessions"] {
            let mut args = project_args.clone();
            let mut ids = std::collections::HashSet::new();
            loop {
                let result = call(&remote, tool, args.clone()).await.unwrap();
                let items = result["items"].as_array().unwrap();
                assert!(items.len() <= 20);
                for item in items {
                    assert!(ids.insert(item["id"].as_str().unwrap().to_owned()));
                }
                if result["has_more"] == false {
                    break;
                }
                args["cursor"] = result["next_cursor"].clone();
            }
            assert_eq!(ids.len(), 105);
            args["cursor"] = json!(Uuid::new_v4());
            assert!(call(&remote, tool, args.clone()).await.is_err());
            args.as_object_mut().unwrap().remove("cursor");
            args["project_id"] = json!(Uuid::new_v4());
            assert!(call(&remote, tool, args).await.is_err());
            let mut too_large = project_args.clone();
            too_large["limit"] = json!(51);
            assert_eq!(
                call(&remote, tool, too_large).await.unwrap()["items"]
                    .as_array()
                    .unwrap()
                    .len(),
                50
            );
        }
        for table in ["remote_mcp_operations", "agent_run_commands"] {
            assert_eq!(
                sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
                    "SELECT count(*) FROM {table}"
                )))
                .fetch_one(&remote.pool)
                .await
                .unwrap(),
                0
            );
        }
    }
    #[tokio::test]
    async fn foreign_membership_and_expired_active_cursors_are_rejected() {
        let (remote, _, _, target, issue) = fixture().await;
        let project2 = Uuid::new_v4();
        let status2 = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'Foreign','FOREIGN')")
            .bind(project2)
            .execute(&remote.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order) VALUES(?,?,'Foreign','red',0)").bind(status2).bind(project2).execute(&remote.pool).await.unwrap();
        assert!(
            call(
                &remote,
                "list_project_statuses",
                json!({"project_id":target.project_id,"cursor":status2})
            )
            .await
            .is_err()
        );
        let args =
            json!({"project_id":target.project_id,"cursor":target.session_id,"active_only":true});
        sqlx::query("UPDATE agent_runs SET status='cancelled' WHERE id=?")
            .bind(target.agent_run_id)
            .execute(&remote.pool)
            .await
            .unwrap();
        assert!(call(&remote, "list_sessions", args).await.is_err());
        // A stale local link alone cannot make a moved Issue part of this Project.
        sqlx::query("UPDATE local_issues SET project_id=?,status_id=? WHERE id=?")
            .bind(project2)
            .bind(status2)
            .bind(issue)
            .execute(&remote.pool)
            .await
            .unwrap();
        let summary = read::call(
            &remote,
            "get_project",
            json!({"project_id":target.project_id}),
        )
        .await
        .unwrap();
        assert_eq!(summary["session_count"], 0);
        assert_eq!(summary["workspace_count"], 0);
        assert_eq!(summary["issue_count"], 0);
        assert!(
            call(
                &remote,
                "list_sessions",
                json!({"project_id":target.project_id,"cursor":target.session_id})
            )
            .await
            .is_err()
        );
        let sessions = call(
            &remote,
            "list_sessions",
            json!({"project_id":target.project_id}),
        )
        .await
        .unwrap();
        assert_eq!(sessions["items"], json!([]));
    }
}
