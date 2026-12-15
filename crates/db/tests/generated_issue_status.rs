//! Isolated SQLite regression tests for the durable generated-Issue projection.
use serde_json::json;
use sqlite_test_init as _;
use sqlx::SqlitePool;
use uuid::{Uuid, uuid};

struct Fixture {
    pool: SqlitePool,
    project: Uuid,
    issue: Uuid,
    workspace: Uuid,
    repo: Uuid,
    run: Uuid,
    session: Uuid,
    kind: &'static str,
}
impl Fixture {
    async fn new(kind: &'static str) -> Self {
        Self::new_at(kind, false).await
    }
    async fn new_at(kind: &'static str, historical: bool) -> Self {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let mut migrations = sqlx::migrate!("./migrations");
        if historical {
            migrations.migrations = std::borrow::Cow::Owned(
                migrations
                    .iter()
                    .filter(|m| m.version < 20261027090000)
                    .cloned()
                    .collect(),
            );
        }
        migrations.run(&pool).await.unwrap();
        let f = Self {
            pool,
            project: if historical {
                uuid!("2e066b19-db27-4b8a-943e-ea097aa601c3")
            } else {
                Uuid::new_v4()
            },
            issue: Uuid::new_v4(),
            workspace: Uuid::new_v4(),
            repo: Uuid::new_v4(),
            run: Uuid::new_v4(),
            session: Uuid::new_v4(),
            kind,
        };
        sqlx::query("INSERT INTO projects(id,name) VALUES(?,'fixture')")
            .bind(f.project)
            .execute(&f.pool)
            .await
            .unwrap();
        if historical {
            for (id, name) in [
                (uuid!("a5c46ad0-8877-4a40-92b1-6cf0da2ca939"), "Not Started"),
                (uuid!("b0192391-f941-4a3c-b40b-6fa76b7c83e1"), "In Progress"),
                (uuid!("6815243e-a734-467f-9d6c-08ed3b16b943"), "In Review"),
                (uuid!("07ebedbd-0153-4745-8433-616c5612835e"), "Done"),
                (uuid!("e07a3c96-db2f-40e7-9c50-e8f671524573"), "Cancelled"),
            ] {
                sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order,hidden) VALUES(?,?,?,'fixture',0,?)")
                    .bind(id).bind(f.project).bind(name).bind(name == "Cancelled").execute(&f.pool).await.unwrap();
            }
        } else {
            db::models::project_status::seed_default_statuses(
                &mut f.pool.acquire().await.unwrap(),
                f.project,
            )
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO repos(id,path,name,display_name) VALUES(?,'/fixture','fixture','fixture')",
        )
        .bind(f.repo)
        .execute(&f.pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO workspaces(id,branch,usage,execution_owner) VALUES(?,'fixture','execution_only',?)")
            .bind(f.workspace).bind(json!({"kind":kind,"repository_id":f.repo,"run_id":f.run}).to_string())
            .execute(&f.pool).await.unwrap();
        sqlx::query("INSERT INTO sessions(id,workspace_id) VALUES(?,?)")
            .bind(f.session)
            .bind(f.workspace)
            .execute(&f.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) SELECT ?,?,1,'TEST-1',id,'system',0 FROM local_project_statuses WHERE project_id=? AND name=?")
            .bind(f.issue).bind(f.project).bind(f.project).bind(if historical { "Not Started" } else { "Ready" }).execute(&f.pool).await.unwrap();
        sqlx::query(
            "INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)",
        )
        .bind(f.workspace)
        .bind(f.project)
        .bind(f.issue)
        .execute(&f.pool)
        .await
        .unwrap();
        if kind == "integration" {
            sqlx::query("INSERT INTO integration_runs(id,request_key,project_id,repository_id,storage_identity,target_ref,status,workspace_id,session_id,payload) VALUES(?,?,?,?,'/fixture','refs/heads/main','queued',?,?,?)")
                .bind(f.run).bind(f.run.to_string()).bind(f.project).bind(f.repo).bind(f.workspace).bind(f.session)
                .bind(serde_json::to_string(&db::models::integration::IntegrationPayload { card_id: Some(f.issue), ..Default::default() }).unwrap()).execute(&f.pool).await.unwrap();
        } else if kind == "openwiki_sync" {
            if historical {
                sqlx::query("INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,status,request_envelope) VALUES(?,?,?,?,?,?,1,1,'CODEX','codex','isolated_worktree','/fixture','running','{\"input\":{}}')")
                    .bind(f.run).bind(f.session).bind(f.workspace).bind(Uuid::new_v4()).bind(f.run.to_string())
                    .bind(f.run).execute(&f.pool).await.unwrap();
            } else {
                f.agent(f.run).await;
            }
        }
        f.register().await;
        f
    }
    async fn register(&self) {
        sqlx::query("INSERT INTO generated_issue_workspaces(workspace_id,issue_id,project_id,owner_kind,repository_id,owner_run_id) VALUES(?,?,?,?,?,?)")
            .bind(self.workspace).bind(self.issue).bind(self.project).bind(self.kind).bind(self.repo)
            .bind(self.run.to_string()).execute(&self.pool).await.unwrap();
    }
    async fn agent(&self, run: Uuid) {
        sqlx::query("INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,status,request_envelope,execution_mode) VALUES(?,?,?,?,?,?,1,1,'CODEX','codex','isolated_worktree','/fixture','running','{}','code')")
            .bind(run).bind(self.session).bind(self.workspace).bind(Uuid::new_v4()).bind(run.to_string())
            .bind(self.run).execute(&self.pool).await.unwrap();
    }
    async fn assert_status(&self, expected: &str) {
        let (name, archived): (String, bool) = sqlx::query_as("SELECT s.name,i.archived FROM local_issues i JOIN local_project_statuses s ON s.id=i.status_id WHERE i.id=?")
            .bind(self.issue).fetch_one(&self.pool).await.unwrap();
        assert_eq!(name, expected);
        assert!(!archived, "status projection must never perform archive");
    }
    async fn product_status(&self, status: &str) {
        sqlx::query("UPDATE integration_runs SET status=? WHERE id=?")
            .bind(status)
            .bind(self.run)
            .execute(&self.pool)
            .await
            .unwrap();
    }
    async fn agent_status(&self, run: Uuid, status: &str) {
        sqlx::query("UPDATE agent_runs SET status=? WHERE id=?")
            .bind(status)
            .bind(run)
            .execute(&self.pool)
            .await
            .unwrap();
    }
    async fn result(&self, status: &str) {
        sqlx::query("UPDATE workspaces SET execution_owner=json_set(execution_owner,'$.result',json(?)) WHERE id=?")
            .bind(json!({"status":status,"wiki_commit":"published-sha","no_op":false}).to_string())
            .bind(self.workspace).execute(&self.pool).await.unwrap();
    }
}

#[tokio::test]
async fn generated_issue_changes_publish_once_after_successful_commit() {
    use db::models::{
        integration::IntegrationRun,
        workspace::Workspace,
        workspace_usage::{WorkspaceExecutionResult, WorkspaceExecutionTerminalStatus},
    };

    for (kind, expected) in [("openwiki_sync", "done"), ("integration", "in_progress")] {
        let f = Fixture::new(kind).await;
        let (send, events) = std::sync::mpsc::channel();
        let _guard = db::domain_events::register(
            &f.pool,
            std::sync::Arc::new(move |batch| send.send(batch).unwrap()),
        );
        if kind == "openwiki_sync" {
            f.agent_status(f.run, "succeeded").await;
            let result = WorkspaceExecutionResult {
                status: WorkspaceExecutionTerminalStatus::Succeeded,
                completed_at: chrono::Utc::now(),
                error: None,
                wiki_commit: Some("published".into()),
                no_op: false,
            };
            let save = || {
                Workspace::save_execution_result(&f.pool, f.workspace, kind, Some(f.run), &result)
            };
            // Force a commit-time rejection after the trigger and event snapshot.
            sqlx::raw_sql("CREATE TABLE invalid(id BLOB REFERENCES workspaces(id) DEFERRABLE INITIALLY DEFERRED);
                CREATE TRIGGER reject AFTER UPDATE OF execution_owner ON workspaces BEGIN
                    INSERT INTO invalid VALUES(randomblob(16)); END;")
                .execute(&f.pool).await.unwrap();
            let ui = db::ui_changes::subscribe(&f.pool, db::ui_changes::UiChange::Workspaces);
            assert!(db::commit_definitely_rejected(&save().await.unwrap_err()));
            assert!(ui.has_changed().unwrap());
            f.assert_status("In Progress").await;
            assert!(events.try_recv().is_err());
            sqlx::query("DROP TRIGGER reject")
                .execute(&f.pool)
                .await
                .unwrap();
            save().await.unwrap();
            save().await.unwrap();
        } else {
            f.product_status("blocked").await;
            f.assert_status("In Review").await;
            for _ in 0..2 {
                IntegrationRun::request_cancel(&f.pool, f.run)
                    .await
                    .unwrap();
            }
        }
        let batch = events.try_recv().unwrap();
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].name(), "issue.status_changed");
        let current = batch[0].issue.as_ref().unwrap();
        assert_eq!(current.issue_id, f.issue);
        assert_eq!(current.status, expected);
        assert!(events.try_recv().is_err());
    }
}

#[tokio::test]
async fn generated_sync_publication_is_distinct_from_agent_success_and_archive() {
    let f = Fixture::new("openwiki_sync").await;
    f.assert_status("In Progress").await;
    for status in [
        "awaiting_input",
        "awaiting_approval",
        "failed",
        "cancelled",
        "crashed",
        "audit_failed",
    ] {
        f.agent_status(f.run, status).await;
        f.assert_status("In Review").await;
        f.agent_status(f.run, "running").await;
        f.assert_status("In Progress").await;
    }
    f.agent_status(f.run, "succeeded").await;
    f.assert_status("In Progress").await;
    f.result("failed").await; // publication failed despite successful generation
    f.assert_status("In Review").await;
    sqlx::query("UPDATE local_issues SET updated_at='2100-01-01 00:00:00.000' WHERE id=?")
        .bind(f.issue)
        .execute(&f.pool)
        .await
        .unwrap();
    f.result("succeeded").await;
    f.assert_status("Done").await;
    let (revision, completed_before_revision): (String, bool) =
        sqlx::query_as("SELECT updated_at,completed_at < updated_at FROM local_issues WHERE id=?")
            .bind(f.issue)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(revision, "2100-01-01 00:00:00.001");
    assert!(completed_before_revision);
    // Late or duplicate observations never undo publication or rewrite history.
    f.agent_status(f.run, "failed").await;
    f.result("succeeded").await;
    f.assert_status("Done").await;
    let status: String = sqlx::query_scalar("SELECT status FROM agent_runs WHERE id=?")
        .bind(f.run)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(status, "failed");
}

#[tokio::test]
async fn generated_integration_resume_ignores_old_agent_and_post_publication_failures() {
    let f = Fixture::new("integration").await;
    f.assert_status("In Progress").await;
    for status in [
        "blocked",
        "failed",
        "cancelled",
        "recovery_required",
        "succeeded",
    ] {
        f.product_status(status).await;
        f.assert_status("In Review").await;
        f.product_status("integrating").await;
        f.assert_status("In Progress").await;
    }
    let old = Uuid::new_v4();
    let new = Uuid::new_v4();
    f.agent(old).await;
    f.agent(new).await;
    for agent in [old, new] {
        sqlx::query("UPDATE integration_runs SET agent_run_id=? WHERE id=?")
            .bind(agent)
            .bind(f.run)
            .execute(&f.pool)
            .await
            .unwrap();
        f.agent_status(agent, "awaiting_approval").await;
        f.assert_status("In Review").await;
        f.agent_status(agent, "running").await;
        f.assert_status("In Progress").await;
    }
    f.agent_status(old, "cancelled").await;
    f.assert_status("In Progress").await;
    f.agent_status(new, "failed").await;
    f.assert_status("In Review").await;
    // Host validation is a new phase; a prior conflict Agent is no longer its
    // execution authority, even if its late terminal notification arrives now.
    f.product_status("validating").await;
    f.assert_status("In Progress").await;
    f.agent_status(new, "failed").await;
    f.assert_status("In Progress").await;
    sqlx::query("UPDATE integration_runs SET status='post_processing',payload=json_set(payload,'$.published',json('true')) WHERE id=?")
        .bind(f.run).execute(&f.pool).await.unwrap();
    f.assert_status("Done").await;
    f.product_status("recovery_required").await;
    f.assert_status("Done").await;
}

#[tokio::test]
async fn generated_status_respects_operator_cancellation_and_duplicate_success() {
    let f = Fixture::new("openwiki_sync").await;
    sqlx::query("UPDATE local_issues SET status_id=(SELECT id FROM local_project_statuses WHERE project_id=? AND name='Cancelled') WHERE id=?")
        .bind(f.project).bind(f.issue).execute(&f.pool).await.unwrap();
    f.result("succeeded").await;
    f.assert_status("Cancelled").await;
    // A separate fixture checks reopening after success, without cancellation.
    let f = Fixture::new("openwiki_sync").await;
    f.result("succeeded").await;
    sqlx::query("UPDATE local_issues SET status_id=(SELECT id FROM local_project_statuses WHERE project_id=? AND name='In Review') WHERE id=?")
        .bind(f.project).bind(f.issue).execute(&f.pool).await.unwrap();
    f.result("succeeded").await;
    f.assert_status("In Review").await;
}

#[tokio::test]
async fn generated_status_requires_provenance_owner_repository_and_link() {
    for mutation in ["ordinary", "owner", "repository", "link", "historical"] {
        let f = Fixture::new("openwiki_sync").await;
        match mutation {
            "ordinary" => {
                sqlx::query("DELETE FROM generated_issue_workspaces")
                    .execute(&f.pool)
                    .await
                    .unwrap();
            }
            "historical" => {
                sqlx::query("DELETE FROM generated_issue_status")
                    .execute(&f.pool)
                    .await
                    .unwrap();
            }
            "owner" => {
                sqlx::query("UPDATE generated_issue_workspaces SET owner_run_id=?")
                    .bind(Uuid::new_v4().to_string())
                    .execute(&f.pool)
                    .await
                    .unwrap();
            }
            "repository" => {
                sqlx::query("UPDATE generated_issue_workspaces SET repository_id=?")
                    .bind(Uuid::new_v4())
                    .execute(&f.pool)
                    .await
                    .unwrap();
            }
            "link" => {
                sqlx::query("DELETE FROM local_workspace_links")
                    .execute(&f.pool)
                    .await
                    .unwrap();
            }
            _ => unreachable!(),
        }
        f.result("succeeded").await;
        f.assert_status("In Progress").await;
    }
}

#[tokio::test]
async fn generated_status_migration_does_not_opt_in_or_repair_existing_issues() {
    let f = Fixture::new_at("openwiki_sync", true).await;
    f.result("succeeded").await;
    sqlx::query("UPDATE workspaces SET usage='interactive' WHERE id=?")
        .bind(f.workspace)
        .execute(&f.pool)
        .await
        .unwrap();
    f.assert_status("Not Started").await;
    sqlx::migrate!("./migrations").run(&f.pool).await.unwrap();
    f.result("succeeded").await;
    f.assert_status("Ready").await;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM generated_issue_status")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn generated_status_missing_destination_never_uses_an_unrelated_column() {
    let f = Fixture::new("openwiki_sync").await;
    sqlx::query("DELETE FROM local_project_statuses WHERE project_id=? AND name='Done'")
        .bind(f.project)
        .execute(&f.pool)
        .await
        .unwrap();
    f.result("succeeded").await;
    f.assert_status("In Progress").await;
    let status: String = sqlx::query_scalar("SELECT projected_status FROM generated_issue_status")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(status, "in progress");
}

#[tokio::test]
async fn generated_integration_post_processing_cannot_override_manual_cancel_or_reopen() {
    for name in ["Cancelled", "In Review"] {
        let f = Fixture::new("integration").await;
        if name == "In Review" {
            sqlx::query("UPDATE integration_runs SET payload=json_set(payload,'$.published',json('true')) WHERE id=?")
                .bind(f.run).execute(&f.pool).await.unwrap();
            f.assert_status("Done").await;
        }
        sqlx::query("UPDATE local_issues SET status_id=(SELECT id FROM local_project_statuses WHERE project_id=? AND name=?) WHERE id=?")
            .bind(f.project).bind(name).bind(f.issue).execute(&f.pool).await.unwrap();
        sqlx::query("UPDATE integration_runs SET payload=json_set(payload,'$.published',json('true')) WHERE id=?")
            .bind(f.run).execute(&f.pool).await.unwrap();
        db::models::integration::IntegrationRun::complete_cards(
            &f.pool,
            f.run,
            &Default::default(),
        )
        .await
        .unwrap();
        db::models::integration::IntegrationRun::complete_cards(
            &f.pool,
            f.run,
            &Default::default(),
        )
        .await
        .unwrap();
        f.assert_status(name).await;
    }
}

#[tokio::test]
async fn generated_sync_published_noop_completes_without_a_commit() {
    let f = Fixture::new("openwiki_sync").await;
    f.agent_status(f.run, "succeeded").await;
    sqlx::query("UPDATE workspaces SET execution_owner=json_set(execution_owner,'$.result',json('{\"status\":\"succeeded\",\"wiki_commit\":null,\"no_op\":true}')) WHERE id=?")
        .bind(f.workspace).execute(&f.pool).await.unwrap();
    f.assert_status("Done").await;
}

#[tokio::test]
async fn generated_status_is_independent_of_manual_issue_archive() {
    let f = Fixture::new("openwiki_sync").await;
    sqlx::query("UPDATE local_issues SET archived=1 WHERE id=?")
        .bind(f.issue)
        .execute(&f.pool)
        .await
        .unwrap();
    for (result, expected) in [("failed", "In Review"), ("succeeded", "Done")] {
        f.result(result).await;
        let (status, archived): (String, bool) = sqlx::query_as("SELECT s.name,i.archived FROM local_issues i JOIN local_project_statuses s ON s.id=i.status_id WHERE i.id=?")
            .bind(f.issue).fetch_one(&f.pool).await.unwrap();
        assert_eq!(status, expected);
        assert!(archived);
    }
}

#[tokio::test]
async fn generated_status_upgrade_enrols_active_owner_without_bulk_status_repair() {
    for (agent_status, known_mode) in [("running", true), ("running", false), ("succeeded", true)] {
        let f = Fixture::new_at("openwiki_sync", true).await;
        if known_mode {
            let turn = Uuid::new_v4();
            let attempt = Uuid::new_v4();
            sqlx::query("INSERT INTO agent_turns(id,agent_run_id,request_id,intent,input_message) VALUES(?,?,?,'initial','{}')")
                .bind(turn).bind(f.run).bind(Uuid::new_v4()).execute(&f.pool).await.unwrap();
            sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,attempt_number,mode,transport,schema_version,payload_version,capability_snapshot,request_envelope) VALUES(?,?,?,?,?,1,'launch','app_server_jsonrpc',1,1,'{}',?)")
                .bind(attempt).bind(f.run).bind(turn).bind(Uuid::new_v4()).bind(attempt.to_string())
                .bind(json!({"executor_config": {"execution_mode": "code"}}).to_string())
                .execute(&f.pool).await.unwrap();
        }
        f.agent_status(f.run, agent_status).await;
        sqlx::migrate!("./migrations").run(&f.pool).await.unwrap();
        f.assert_status("Ready").await;
        if agent_status == "running" {
            f.agent_status(f.run, "awaiting_approval").await;
            f.assert_status(if known_mode { "In Review" } else { "Ready" })
                .await;
            f.agent_status(f.run, "running").await;
            f.assert_status(if known_mode { "In Progress" } else { "Ready" })
                .await;
        }
        f.result("succeeded").await;
        f.assert_status("Done").await;
    }
}

#[tokio::test]
async fn generated_status_upgrade_preserves_reopened_published_active_issue() {
    let f = Fixture::new_at("integration", true).await;
    sqlx::query("UPDATE integration_runs SET status='post_processing',payload=json_set(payload,'$.published',json('true')) WHERE id=?")
        .bind(f.run).execute(&f.pool).await.unwrap();
    sqlx::query("UPDATE local_issues SET status_id=(SELECT id FROM local_project_statuses WHERE project_id=? AND name='In Review') WHERE id=?")
        .bind(f.project).bind(f.issue).execute(&f.pool).await.unwrap();
    sqlx::migrate!("./migrations").run(&f.pool).await.unwrap();
    f.assert_status("In Review").await;
    f.product_status("succeeded").await;
    db::models::integration::IntegrationRun::complete_cards(&f.pool, f.run, &Default::default())
        .await
        .unwrap();
    f.assert_status("In Review").await;
}

#[tokio::test]
async fn generated_status_legacy_dedicated_card_preserves_whole_issue_cancellation() {
    let f = Fixture::new_at("integration", true).await;
    sqlx::query("UPDATE local_issues SET status_id=(SELECT id FROM local_project_statuses WHERE project_id=? AND name='Cancelled') WHERE id=?")
        .bind(f.project).bind(f.issue).execute(&f.pool).await.unwrap();
    sqlx::migrate!("./migrations").run(&f.pool).await.unwrap();
    sqlx::query("UPDATE integration_runs SET payload=json_set(payload,'$.published',json('true')) WHERE id=?")
        .bind(f.run).execute(&f.pool).await.unwrap();
    db::models::integration::IntegrationRun::complete_cards(&f.pool, f.run, &Default::default())
        .await
        .unwrap();
    f.assert_status("Cancelled").await;
}

#[tokio::test]
async fn generated_completion_consumes_publication_while_issue_is_in_manual_column() {
    for kind in ["openwiki_sync", "integration"] {
        let f = Fixture::new(kind).await;
        let custom = Uuid::new_v4();
        sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order,hidden) VALUES(?,?,'Shipped','blue',1000,1)")
            .bind(custom).bind(f.project).execute(&f.pool).await.unwrap();
        sqlx::query("UPDATE local_issues SET status_id=? WHERE id=?")
            .bind(custom)
            .bind(f.issue)
            .execute(&f.pool)
            .await
            .unwrap();
        let complete = || async {
            match kind {
                "openwiki_sync" => f.result("succeeded").await,
                _ => {
                    sqlx::query("UPDATE integration_runs SET payload=json_set(payload,'$.published',json('true')) WHERE id=?")
                        .bind(f.run).execute(&f.pool).await.unwrap();
                }
            }
        };
        complete().await;
        f.assert_status("Shipped").await;
        let recorded: (Option<String>, Option<String>) = sqlx::query_as(
            "SELECT s.projected_status,i.completed_at FROM generated_issue_status s
             JOIN generated_issue_workspaces g ON g.workspace_id=s.workspace_id
             JOIN local_issues i ON i.id=g.issue_id WHERE s.workspace_id=?",
        )
        .bind(f.workspace)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        assert_eq!(recorded, (Some("done".into()), None));

        sqlx::query("UPDATE local_issues SET status_id=(SELECT id FROM local_project_statuses WHERE project_id=? AND kind='ready') WHERE id=?")
            .bind(f.project).bind(f.issue).execute(&f.pool).await.unwrap();
        complete().await;
        f.assert_status("Ready").await;
    }
}
