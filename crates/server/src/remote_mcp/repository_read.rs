use git::repository_read::QueryRequest;
use serde_json::Value;

use super::{
    Remote,
    read::{arguments, definition},
};

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    vec![definition::<QueryRequest>(
        "query_repository",
        "Use source:\"lvk\" for bundled public LVK source (no Project/repository IDs, omit target for the distribution commit). Otherwise explore an authorised Project repository at a commit ref or a live Workspace. Read accepts a line range or 1–8 ranges (up to 200 lines each, with ends clipped to EOF). Inspect per-item status and pass the content revision as expected_revision for each range. List/glob, literal/regex grep (content/files/count), fixed-head log and direct/merge_base/parent/worktree diff. workspace_target compares the recorded target merge base to the live checkout, including local edits. For a pathless diff, use stats:\"summary\" for a budgeted total or stats:\"files\" for pageable line counts. Check stats coverage, exclusions, stop_reason and budgets. Repeat original arguments with next_cursor; it expires on server restart. Workspace reads are non-atomic. Restart on revision mismatch.",
    )]
}
pub(super) async fn call(remote: &Remote, args: Value) -> anyhow::Result<Value> {
    let request: QueryRequest = arguments(args)?;
    let project = match &request {
        QueryRequest::Project(request) => Some(request.project_id),
        QueryRequest::Bundled(_) => None,
    };
    if let Some(project) = project {
        remote.require_project(project).await?;
    }
    let value = crate::repository_read::query(&remote.pool, request).await?;
    if let Some(project) = project {
        remote.require_project(project).await?;
    }
    Ok(value)
}

#[cfg(all(test, unix))]
pub(super) mod tests {
    use std::{fs, path::Path, process::Command};

    use db::models::{
        repo::Repo,
        workspace_repo::{CreateWorkspaceRepo, WorkspaceRepo},
    };
    use git::repository_read::{Filter, Operation, Request, Target};
    use serde_json::json;
    use uuid::Uuid;

    use super::{Remote, *};

    fn git(root: &Path, args: &[&str]) {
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
    }
    pub(in crate::remote_mcp) async fn fixture() -> (tempfile::TempDir, Remote, Value) {
        let (remote, _, _, run, _) = super::super::runtime_write_tests::fixture().await;
        let temp = tempfile::tempdir().unwrap();
        let repo = Repo::find_or_create(&remote.pool, temp.path(), "code-fixture")
            .await
            .unwrap();
        // Use DirectFolder to exercise the other root resolution branch too.
        sqlx::query(
            "UPDATE workspaces SET workspace_kind='direct_folder',container_ref=? WHERE id=?",
        )
        .bind(temp.path().to_str().unwrap())
        .bind(run.workspace_id)
        .execute(&remote.pool)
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
        git(temp.path(), &["init", "-b", "main"]);
        git(temp.path(), &["config", "user.name", "MCP Fixture"]);
        git(
            temp.path(),
            &["config", "user.email", "fixture@example.invalid"],
        );
        fs::create_dir(temp.path().join("src")).unwrap();
        for i in 0..105 {
            fs::write(temp.path().join(format!("src/{i:03}.txt")), "before\n").unwrap();
        }
        fs::write(temp.path().join(".env"), "private-value").unwrap();
        fs::write(temp.path().join("secret.key"), "private-key").unwrap();
        fs::write(temp.path().join("binary.dat"), [0, 1, 2]).unwrap();
        fs::write(
            temp.path().join("huge.txt"),
            "a".repeat(git::reference::MAX_REFERENCE_BYTES + 1),
        )
        .unwrap();
        git(temp.path(), &["add", "."]);
        git(temp.path(), &["commit", "-m", "fixture"]);
        git(temp.path(), &["switch", "-c", "fixture"]);
        (
            temp,
            remote,
            json!({"project_id":run.project_id,"workspace_id":run.workspace_id,"repository_id":repo.id}),
        )
    }

    #[tokio::test]
    async fn repo_ref_shared_service_authorizes_and_reproduces_without_branch_workspace() {
        let (temp, remote, ids) = fixture().await;
        let request:Request=serde_json::from_value(json!({"project_id":ids["project_id"],"repository_id":ids["repository_id"],"target":{"mode":"commit","ref":"main"},"operation":{"kind":"read","path":"src/000.txt","start_line":1,"end_line":1}})).unwrap();
        let input = serde_json::to_value(&request).unwrap();
        let result = call(&remote, input.clone()).await.unwrap();
        assert_eq!(result["items"][0]["lines"][0], "before");
        assert_eq!(result["source_head"].as_str().unwrap().len(), 40);
        let mut invalid = input.clone();
        invalid["operation"] = json!({"kind":"grep","query":"valid","syntax":"literal",
            "case_sensitive":true,"output":"count","context_lines":3});
        let error = call(&remote, invalid).await.unwrap_err();
        let diagnostic = super::super::errors::diagnostic(&error, false);
        assert_eq!(diagnostic.category, utils::mcp_error::Category::Validation);
        assert_eq!(diagnostic.message, "context_lines must be between 0 and 2");
        let shared = crate::repository_read::read(&remote.pool, request.clone())
            .await
            .unwrap();
        for key in [
            "items",
            "revision",
            "source_head",
            "base_commit",
            "end_commit",
            "snapshot",
        ] {
            assert_eq!(shared[key], result[key]);
        }
        std::fs::write(temp.path().join("tracked-observation.txt"), "live\n").unwrap();
        let live_args = json!({
            "project_id":ids["project_id"],"repository_id":ids["repository_id"],
            "target":{"mode":"workspace","workspace_id":ids["workspace_id"]},
            "operation":{"kind":"diff","comparison":"worktree","stats":"summary"},
        });
        let before_observation = chrono::Utc::now();
        let live = call(&remote, live_args).await.unwrap();
        let observation = live["observed_at"]
            .as_str()
            .unwrap()
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap();
        assert!(observation >= before_observation);
        assert!(observation <= chrono::Utc::now());
        assert_eq!(live["end_kind"], "workspace_observation");
        assert_eq!(live["stats"]["known_text_additions"], 1);
        // No main Workspace: the fixture Workspace checks out `fixture` only.
        let mut bad = request.clone();
        bad.repository_id = Uuid::new_v4();
        assert!(
            call(&remote, serde_json::to_value(&bad).unwrap())
                .await
                .is_err()
        );
        bad = request.clone();
        bad.project_id = Uuid::new_v4();
        assert!(
            call(&remote, serde_json::to_value(&bad).unwrap())
                .await
                .is_err()
        );
        bad = request.clone();
        bad.target = Target::Workspace {
            workspace_id: Uuid::new_v4(),
        };
        assert!(
            call(&remote, serde_json::to_value(&bad).unwrap())
                .await
                .is_err()
        );
        let mut list = request.clone();
        list.operation = Operation::List {
            filter: Filter::default(),
        };
        list.limit = 1;
        let first = call(&remote, serde_json::to_value(&list).unwrap())
            .await
            .unwrap();
        list.cursor = Some(first["next_cursor"].as_str().unwrap().into());
        list.operation = Operation::List {
            filter: Filter {
                directory_prefix: Some("src".into()),
                ..Default::default()
            },
        };
        assert!(
            call(&remote, serde_json::to_value(&list).unwrap())
                .await
                .is_err()
        );
        let index = std::fs::read(temp.path().join(".git/index")).unwrap();
        call(&remote, input).await.unwrap();
        assert_eq!(
            std::fs::read(temp.path().join(".git/index")).unwrap(),
            index
        );
        let diff = json!({"project_id":ids["project_id"],"repository_id":ids["repository_id"],"target":{"mode":"workspace","workspace_id":ids["workspace_id"]},"operation":{"kind":"diff","comparison":"workspace_target","stats":"summary"}});
        let target = call(&remote, diff.clone()).await.unwrap();
        assert_eq!(target["base_commit"], first["source_head"]);
        assert_eq!(target["target_commit"], first["source_head"]);
        git(temp.path(), &["switch", "main"]);
        assert!(call(&remote, diff).await.is_err());
        // Unlinking the only Project association revokes subsequent commit reads.
        sqlx::query("DELETE FROM workspace_repos WHERE repo_id=?")
            .bind(request.repository_id)
            .execute(&remote.pool)
            .await
            .unwrap();
        assert!(
            call(&remote, serde_json::to_value(&request).unwrap())
                .await
                .is_err()
        );
    }
    #[test]
    fn remote_catalogue_has_read_only_typed_tool() {
        let t = tools().remove(0);
        assert_eq!(t.name, "query_repository");
        let value = serde_json::to_value(t).unwrap();
        assert_eq!(value["annotations"]["readOnlyHint"], true);
        let schema = &value["inputSchema"]["$defs"]["Request"];
        for field in [
            "project_id",
            "repository_id",
            "target",
            "operation",
            "cursor",
            "expected_revision",
        ] {
            assert!(schema["properties"].get(field).is_some());
        }
        let variants = value["inputSchema"]["$defs"]["Operation"]["oneOf"]
            .as_array()
            .unwrap();
        let grep = variants
            .iter()
            .find(|variant| variant["properties"]["kind"]["const"] == "grep")
            .unwrap();
        assert_eq!(grep["properties"]["context_lines"]["maximum"], 2);
    }
}
