//! Read local merge evidence; publication remains exclusively in formal Integration.
use anyhow::ensure;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use super::{
    Remote,
    evidence_read::Target,
    read::{arguments, definition, page},
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    project_id: Option<Uuid>,
    issue_id: Option<Uuid>,
    workspace_id: Option<Uuid>,
    repository_id: Option<Uuid>,
    /// Workspace archive state. Omit or use false for active Workspaces, true for archived, "all" for both.
    #[serde(default)]
    archived: api_types::IssueArchiveFilter,
    /// Items per page (default 20, capped at 50).
    #[serde(default = "super::default_limit")]
    #[schemars(range(min = 1))]
    limit: u64,
    /// Pass next_cursor with the same filters. Supply at least one of project_id, issue_id, workspace_id or repository_id. Evidence is local and does not use a remote fetch. For a stopped Wiki writer, source_commit is the reusable pre-maintenance Code commit, or null when unavailable.
    cursor: Option<Uuid>,
}
const MEMBERS: &str = "SELECT wr.id,wr.workspace_id,wr.repo_id,l.project_id FROM workspace_repos wr JOIN workspaces w ON w.id=wr.workspace_id JOIN local_workspace_links l ON l.workspace_id=wr.workspace_id JOIN local_issues i ON i.id=l.issue_id AND i.project_id=l.project_id WHERE lower(hex(l.project_id)) IN (SELECT value FROM json_each(?1)) AND (?2 IS NULL OR l.project_id=?2) AND (?3 IS NULL OR i.id=?3) AND (?4 IS NULL OR wr.workspace_id=?4) AND (?5 IS NULL OR wr.repo_id=?5) AND (?6 IS NULL OR w.archived=?6)";
pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    vec![definition::<ListArgs>(
        "list_merge_statuses",
        "Check whether Workspace changes have been merged into the target branch. Returns source and target branches, commit IDs, and merge status.",
    )]
}
pub(super) async fn call(remote: &Remote, _name: &str, args: Value) -> anyhow::Result<Value> {
    remote.merge_list(arguments(args)?).await
}
impl Remote {
    pub(super) async fn merge_status(&self, target: Target) -> anyhow::Result<Value> {
        let source = self.evidence_source(&target).await?;
        let issue = self
            .require_workspace(target.project_id, target.workspace_id)
            .await?;
        let root = source.root().ok();
        let branch = source.workspace.branch.clone();
        let target_branch = source.target_branch.clone();
        let observation = match root.clone() {
            Some(root) => {
                let branch = branch.clone();
                let target_branch = target_branch.clone();
                tokio::task::spawn_blocking(move || {
                    git::GitService::new().reference_merge_observation(
                        &root,
                        &branch,
                        &target_branch,
                    )
                })
                .await
                .ok()
                .and_then(Result::ok)
            }
            None => None,
        };
        let mut result = json!({"workspace_id":target.workspace_id,"repository_id":target.repository_id,"issue_id":issue,"target_branch":target_branch,"status":"unknown","reason":"Checkout, refs or status unavailable, changed, or unsupported","target_observation":"local_refs_without_fetch","wiki":"not_observed"});
        let code = services::services::integration_admission::wiki_code_candidates(
            &self.pool,
            &source.repo,
            &[target.workspace_id],
        )
        .await?
        .remove(&target.workspace_id);
        if let Some(code) = code {
            let head = git::GitService::new()
                .get_branch_oid(&source.repo.path, &target_branch)
                .ok();
            result["source_commit"] = json!(code);
            result["target_commit"] = json!(head);
            result["git"] = json!(observation);
            result["reason"] = json!(
                "Wiki writer HEAD is not reusable. Select the recorded pre-maintenance Code commit explicitly."
            );
            if let (Some(code), Some(head)) = (code, head) {
                if let Ok(included) =
                    git::GitService::new().is_ancestor(&source.repo.path, &code, &head)
                {
                    result["status"] = json!(if included { "included" } else { "unmerged" });
                }
            }
        } else if let (Some(observation), Some(root)) = (observation, root) {
            let rows=sqlx::query("SELECT DISTINCT r.id,json_extract(r.payload,'$.result_commit') AS result_commit FROM integration_runs r,json_each(r.payload,'$.sources') s WHERE r.project_id=? AND r.repository_id=? AND r.target_ref=? AND json_extract(r.payload,'$.published')=1 AND json_extract(s.value,'$.selection.workspace_id')=? AND json_extract(s.value,'$.selection.card_id')=? AND json_extract(s.value,'$.commit')=? ORDER BY r.updated_at DESC,r.id DESC LIMIT 51")
                .bind(target.project_id).bind(target.repository_id).bind(format!("refs/heads/{target_branch}")).bind(target.workspace_id.to_string()).bind(issue.to_string()).bind(&observation.source_head).fetch_all(&self.pool).await?;
            let more = rows.len() > 50;
            let receipts = rows
                .into_iter()
                .take(50)
                .map(|row| {
                    Ok((
                        row.try_get::<Uuid, _>("id")?,
                        row.try_get::<Option<String>, _>("result_commit")?,
                    ))
                })
                .collect::<Result<Vec<_>, sqlx::Error>>()?;
            // Old direct/PR records do not pin their source head. Keep this
            // ambiguity explicit instead of treating their presence as success.
            let legacy_commits:Vec<Option<String>>=sqlx::query_scalar("SELECT merge_commit FROM merges WHERE workspace_id=? AND repo_id=? AND target_branch_name=? AND merge_type='direct' UNION ALL SELECT merge_commit_sha FROM pull_requests WHERE workspace_id=? AND repo_id=? AND target_branch_name=? AND pr_status='merged' LIMIT 51")
                .bind(target.workspace_id).bind(target.repository_id).bind(&target_branch).bind(target.workspace_id).bind(target.repository_id).bind(&target_branch).fetch_all(&self.pool).await?;
            let legacy = !legacy_commits.is_empty();
            let checked = observation.clone();
            let target_branch2 = target_branch.clone();
            let evidence = tokio::task::spawn_blocking(move || {
                let git = git::GitService::new();
                let mut found = None;
                let mut unavailable = false;
                for (id, commit) in receipts {
                    match commit.map(|commit| git.is_ancestor(&root, &commit, &checked.target_head))
                    {
                        Some(Ok(true)) => {
                            found = Some(id);
                            break;
                        }
                        Some(Ok(false)) => {}
                        _ => unavailable = true,
                    }
                }
                // A later/unreadable legacy publication may itself be a squash
                // of this source. One older ancestor cannot resolve that ambiguity.
                let after_legacy_publication = !legacy_commits.is_empty()
                    && legacy_commits.len() <= 50
                    && legacy_commits.into_iter().all(|commit| {
                        commit.is_some_and(|commit| {
                            commit != checked.source_head
                                && git
                                    .is_ancestor(&root, &commit, &checked.source_head)
                                    .unwrap_or(false)
                                && git
                                    .is_ancestor(&root, &commit, &checked.target_head)
                                    .unwrap_or(false)
                        })
                    });
                let stable = git
                    .reference_merge_observation(&root, &branch, &target_branch2)
                    .is_ok_and(|now| now == checked);
                (found, unavailable, stable, after_legacy_publication)
            })
            .await
            .map_err(|_| anyhow::anyhow!("Merge inspection interrupted; refresh this read"))?;
            let dirty = observation.tracked_changes + observation.untracked_changes > 0;
            let (status, reason) = if !evidence.2 {
                ("unknown", "Repository changed during inspection")
            } else if observation.operation_in_progress || observation.conflicts > 0 {
                ("unknown", "Git operation or conflicts require inspection")
            } else if dirty {
                ("unmerged", "Uncommitted or untracked changes remain")
            } else if observation.source_in_target_history || evidence.0.is_some() {
                (
                    "included",
                    "Current committed source has target-history evidence",
                )
            } else if evidence.3 && !more && !evidence.1 {
                (
                    "unmerged",
                    "New source commits follow an observed legacy publication",
                )
            } else if legacy || more || evidence.1 {
                (
                    "unknown",
                    "Merge history cannot establish publication of this source head",
                )
            } else {
                (
                    "unmerged",
                    "Current source is outside observed target history with no matching formal publication",
                )
            };
            result["status"] = json!(status);
            result["reason"] = json!(reason);
            result["source_commit"] = json!(observation.source_head);
            result["target_commit"] = json!(observation.target_head);
            result["git"] = serde_json::to_value(observation)?;
            result["matching_auto_merge_id"] = json!(evidence.0);
            result["publication_records_incomplete"] = json!(more);
            result["legacy_merge_history_present"] = json!(legacy);
            result["post_legacy_publication_changes_observed"] = json!(evidence.3);
        } else if !source.workspace.is_direct_folder() {
            // A removed checkout can still have retained local refs. These pins
            // identify the candidate; they cannot establish cleanliness or inclusion.
            let path = source.repo.path;
            let (head, target) = tokio::task::spawn_blocking(move || {
                let git = git::GitService::new();
                (
                    git.get_branch_oid(&path, &branch).ok(),
                    git.get_branch_oid(&path, &target_branch).ok(),
                )
            })
            .await?;
            result["source_commit"] = json!(head);
            result["target_commit"] = json!(target);
        }
        self.evidence_link(&target, &mut result).await?;
        Ok(result)
    }
    async fn merge_list(&self, args: ListArgs) -> anyhow::Result<Value> {
        ensure!(
            args.project_id.is_some()
                || args.issue_id.is_some()
                || args.workspace_id.is_some()
                || args.repository_id.is_some(),
            super::errors::rejection(utils::mcp_error::Category::Validation)
        );
        if let Some(id) = args.project_id {
            self.require_project(id).await?;
        }
        let limit = super::read::page_limit(args.limit, 50)?;
        if let Some(cursor) = args.cursor {
            // SQL fragments are constants; project and cursor values remain bound.
            let sql = format!("SELECT EXISTS(SELECT 1 FROM ({MEMBERS}) WHERE id=?7)");
            let exists: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(self.visible_projects())
                .bind(args.project_id)
                .bind(args.issue_id)
                .bind(args.workspace_id)
                .bind(args.repository_id)
                .bind(args.archived.value())
                .bind(cursor)
                .fetch_one(&self.pool)
                .await?;
            ensure!(
                exists,
                super::errors::rejection_with_message(
                    utils::mcp_error::Category::Conflict,
                    "Stale or foreign merge cursor; restart listing"
                )
            );
        }
        let sql =
            format!("SELECT * FROM ({MEMBERS}) WHERE (?7 IS NULL OR id>?7) ORDER BY id LIMIT ?8");
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(self.visible_projects())
            .bind(args.project_id)
            .bind(args.issue_id)
            .bind(args.workspace_id)
            .bind(args.repository_id)
            .bind(args.archived.value())
            .bind(args.cursor)
            .bind(limit + 1)
            .fetch_all(&self.pool)
            .await?;
        let mut items = Vec::new();
        for row in rows {
            let id: Uuid = row.try_get("id")?;
            if items.len() == limit as usize {
                items.push(json!({"id":id}));
                break;
            }
            let mut result = self
                .merge_status(Target {
                    project_id: row.try_get("project_id")?,
                    workspace_id: row.try_get("workspace_id")?,
                    repository_id: row.try_get("repo_id")?,
                })
                .await?;
            result["id"] = json!(id);
            items.push(result);
        }
        Ok(page(items, limit))
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path, process::Command};

    use db::models::{
        integration::{IntegrationPayload, IntegrationSelection, IntegrationSource},
        repo::Repo,
        workspace_repo::{CreateWorkspaceRepo, WorkspaceRepo},
    };

    use super::*;
    fn git(root: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().into()
    }
    async fn fixture() -> (tempfile::TempDir, Remote, Target, Uuid) {
        let (remote, _, _, run, issue) = crate::remote_mcp::runtime_write_tests::fixture().await;
        let temp = tempfile::tempdir().unwrap();
        git(temp.path(), &["init", "-b", "main"]);
        git(temp.path(), &["config", "user.name", "Fixture"]);
        git(
            temp.path(),
            &["config", "user.email", "fixture@example.invalid"],
        );
        fs::write(temp.path().join("source.txt"), "base\n").unwrap();
        git(temp.path(), &["add", "source.txt"]);
        git(temp.path(), &["commit", "-m", "base"]);
        git(temp.path(), &["switch", "-c", "fixture"]);
        let repo = Repo::find_or_create(&remote.pool, temp.path(), "merge-fixture")
            .await
            .unwrap();
        WorkspaceRepo::create_many(
            &remote.pool,
            run.workspace_id,
            &[CreateWorkspaceRepo {
                repo_id: repo.id,
                target_branch: "main".into(),
            }],
        )
        .await
        .unwrap();
        sqlx::query(
            "UPDATE workspaces SET workspace_kind='direct_folder',container_ref=? WHERE id=?",
        )
        .bind(temp.path().to_str().unwrap())
        .bind(run.workspace_id)
        .execute(&remote.pool)
        .await
        .unwrap();
        (
            temp,
            remote,
            Target {
                project_id: run.project_id,
                workspace_id: run.workspace_id,
                repository_id: repo.id,
            },
            issue,
        )
    }
    #[tokio::test]
    async fn unaudited_wiki_receipt_cannot_select_code_or_fall_back_to_writer_head() {
        let (temp, remote, target, _) = fixture().await;
        let code = git(temp.path(), &["rev-parse", "HEAD"]);
        git(
            temp.path(),
            &["commit", "--allow-empty", "-m", "private Wiki setup"],
        );
        let writer = git(temp.path(), &["rev-parse", "HEAD"]);
        let id = Uuid::new_v4();
        let history =
            json!([{"input":{"action":"prepare_wiki"},"state":"recorded","candidate_commit":code}]);
        sqlx::query("INSERT INTO integration_runs(id,request_key,project_id,repository_id,storage_identity,target_ref,status,workspace_id,payload)
            VALUES(?,?,?,?,'fixture','refs/heads/main','blocked',?,?)")
            .bind(id).bind(id.to_string()).bind(target.project_id).bind(target.repository_id)
            .bind(target.workspace_id).bind(json!({"history":history,"wiki_enabled":true}).to_string())
            .execute(&remote.pool).await.unwrap();
        let page = call(
            &remote,
            "list_merge_statuses",
            json!({"workspace_id":target.workspace_id}),
        )
        .await
        .unwrap();
        // This historical receipt has no auditable preparation time or Session.
        assert_eq!(page["items"][0]["status"], "unknown");
        assert!(page["items"][0]["source_commit"].is_null());
        assert_eq!(page["items"][0]["git"]["source_head"], writer);
        sqlx::query("UPDATE integration_runs SET payload=json_remove(payload,'$.history[0].candidate_commit') WHERE id=?").bind(id).execute(&remote.pool).await.unwrap();
        let missing = remote.merge_status(target).await.unwrap();
        assert_eq!(missing["status"], "unknown");
        assert!(missing["source_commit"].is_null());
    }

    #[tokio::test]
    async fn merge_reads_pin_current_heads_and_preserve_dirty_unknown_and_publication_states() {
        let (temp, remote, target, issue) = fixture().await;
        let clean = remote.merge_status(target.clone()).await.unwrap();
        assert_eq!(clean["status"], "included");
        assert_eq!(clean["wiki"], "not_observed");
        let list = |filter| call(&remote, "list_merge_statuses", filter);
        let first = list(json!({"project_id":target.project_id,"limit":1}))
            .await
            .unwrap();
        assert_eq!(first["items"][0]["source_commit"], clean["source_commit"]);
        let end = list(json!({"project_id":target.project_id,"cursor":first["items"][0]["id"]}))
            .await
            .unwrap();
        assert_eq!(end["items"], json!([]));
        sqlx::query("UPDATE workspaces SET archived=1 WHERE id=?")
            .bind(target.workspace_id)
            .execute(&remote.pool)
            .await
            .unwrap();
        for filter in [
            json!({"project_id":target.project_id}),
            json!({"project_id":target.project_id,"archived":false}),
        ] {
            assert_eq!(list(filter).await.unwrap()["items"], json!([]));
        }
        assert!(
            list(json!({"project_id":target.project_id,"cursor":first["items"][0]["id"]}))
                .await
                .is_err()
        );
        for archived in [json!(true), json!("all")] {
            let archived_page =
                list(json!({"project_id":target.project_id,"archived":archived,"limit":10000}))
                    .await
                    .unwrap();
            assert_eq!(archived_page["items"].as_array().unwrap().len(), 1);
            assert_eq!(archived_page["items"][0]["id"], first["items"][0]["id"]);
            assert_eq!(archived_page["items"][0]["status"], "included");
        }
        sqlx::query("UPDATE workspaces SET archived=0 WHERE id=?")
            .bind(target.workspace_id)
            .execute(&remote.pool)
            .await
            .unwrap();
        let index = fs::read(temp.path().join(".git/index")).unwrap();
        let marker = temp.path().join("fsmonitor-ran");
        git(
            temp.path(),
            &[
                "config",
                "core.fsmonitor",
                &format!("touch {}", marker.display()),
            ],
        );
        fs::write(temp.path().join(".env"), "private change\n").unwrap();
        let dirty = remote.merge_status(target.clone()).await.unwrap();
        assert_eq!(dirty["status"], "unmerged");
        assert_eq!(dirty["git"]["untracked_changes"], 1);
        assert!(!dirty.to_string().contains("private change"));
        assert!(!marker.exists());
        assert_eq!(fs::read(temp.path().join(".git/index")).unwrap(), index);
        git(temp.path(), &["config", "--unset", "core.fsmonitor"]);
        fs::remove_file(temp.path().join(".env")).unwrap();
        fs::write(temp.path().join("source.txt"), "feature\n").unwrap();
        assert_eq!(
            remote.merge_status(target.clone()).await.unwrap()["git"]["tracked_changes"],
            1
        );
        git(temp.path(), &["add", "source.txt"]);
        git(temp.path(), &["commit", "-m", "feature"]);
        let source = git(temp.path(), &["rev-parse", "HEAD"]);
        assert_eq!(
            remote.merge_status(target.clone()).await.unwrap()["status"],
            "unmerged"
        );
        git(temp.path(), &["switch", "main"]);
        git(temp.path(), &["merge", "--squash", "fixture"]);
        git(temp.path(), &["commit", "-m", "published candidate"]);
        let published = git(temp.path(), &["rev-parse", "HEAD"]);
        git(temp.path(), &["switch", "fixture"]);
        assert_ne!(source, published);
        let payload = IntegrationPayload {
            published: true,
            result_commit: Some(published),
            sources: vec![IntegrationSource {
                selection: IntegrationSelection {
                    card_id: issue,
                    workspace_id: target.workspace_id,
                    expected_commit: source.clone(),
                },
                branch: "fixture".into(),
                commit: source,
                title: "Fixture".into(),
                description: None,
                issue_snapshot: None,
                retry_context: None,
                status_id: Uuid::new_v4(),
                requirements_revision: 1,
                event_ids: vec![],
                related_workspaces: vec![target.workspace_id],
                done_result: None,
            }],
            ..Default::default()
        };
        let integration = Uuid::new_v4();
        sqlx::query("INSERT INTO integration_runs(id,request_key,project_id,repository_id,storage_identity,target_ref,status,payload) VALUES(?,?,?,?, 'fixture','refs/heads/main','succeeded',?)")
            .bind(integration).bind(integration.to_string()).bind(target.project_id).bind(target.repository_id).bind(serde_json::to_string(&payload).unwrap()).execute(&remote.pool).await.unwrap();
        let included = remote.merge_status(target.clone()).await.unwrap();
        assert_eq!(included["status"], "included");
        assert_eq!(included["git"]["source_in_target_history"], false);
        assert_eq!(included["matching_auto_merge_id"], json!(integration));
        fs::write(temp.path().join("source.txt"), "more work\n").unwrap();
        assert_eq!(
            remote.merge_status(target.clone()).await.unwrap()["status"],
            "unmerged"
        );
        git(temp.path(), &["add", "source.txt"]);
        git(temp.path(), &["commit", "-m", "more work"]);
        let newer = remote.merge_status(target.clone()).await.unwrap();
        assert_eq!(newer["status"], "unmerged");
        assert_eq!(newer["matching_auto_merge_id"], Value::Null);
        // Historical row fixture: the retired direct-merge writer no longer exists.
        sqlx::query("INSERT INTO merges(id,workspace_id,repo_id,merge_type,merge_commit,target_branch_name) VALUES(?,?,?,'direct',?,'main')")
            .bind(Uuid::new_v4()).bind(target.workspace_id).bind(target.repository_id).bind(git(temp.path(), &["rev-parse", "main"])).execute(&remote.pool).await.unwrap();
        assert_eq!(
            remote.merge_status(target.clone()).await.unwrap()["status"],
            "unknown"
        );
        git(temp.path(), &["reset", "--hard", "main"]);
        fs::write(
            temp.path().join("source.txt"),
            "work after native publication\n",
        )
        .unwrap();
        git(temp.path(), &["add", "source.txt"]);
        git(temp.path(), &["commit", "-m", "after publication"]);
        let after_publication = remote.merge_status(target.clone()).await.unwrap();
        assert_eq!(after_publication["status"], "unmerged");
        assert_eq!(
            after_publication["post_legacy_publication_changes_observed"],
            true
        );
        // Historical row fixture: the retired direct-merge writer no longer exists.
        sqlx::query("INSERT INTO merges(id,workspace_id,repo_id,merge_type,merge_commit,target_branch_name) VALUES(?,?,?,'direct',?,'main')")
            .bind(Uuid::new_v4()).bind(target.workspace_id).bind(target.repository_id).bind("f".repeat(40)).execute(&remote.pool).await.unwrap();
        // Do not let an older, readable record hide a later ambiguous publication.
        assert_eq!(
            remote.merge_status(target.clone()).await.unwrap()["status"],
            "unknown"
        );
        git(temp.path(), &["config", "core.sparseCheckout", "true"]);
        assert_eq!(
            remote.merge_status(target.clone()).await.unwrap()["status"],
            "unknown"
        );
        git(temp.path(), &["config", "core.sparseCheckout", "false"]);
        git(temp.path(), &["switch", "-c", "different"]);
        assert_eq!(
            remote.merge_status(target.clone()).await.unwrap()["status"],
            "unknown"
        );
        let mut foreign = target;
        foreign.project_id = Uuid::new_v4();
        assert!(remote.merge_status(foreign).await.is_err());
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
}
