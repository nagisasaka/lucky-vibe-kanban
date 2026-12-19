use git::repository_read::QueryRequest;
use serde_json::Value;

use super::{
    Remote,
    read::{arguments, definition},
};

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    vec![definition::<QueryRequest>(
        "query_repository",
        "Inspect source code, file structure, history and changes in a Repository or local Workspace. For a Worker Workspace, use a collected commit on Main. Supports file listings, glob, grep, file reads, Git log, diffs and line change counts.\n\nFilter log by first-parent traversal (first_parent), committer time in the half-open interval [since, until), author, committer, full commit message and file path. To find daily boundary SHAs, use the same fixed head with first_parent=true, until and limit=1. See Auto-merge history for publication times. Diff statistics exclude private paths.\n\nSet `source:\"lvk\"` to inspect the public LVK source bundled in the image.",
    )]
}
fn query_error(error: anyhow::Error) -> anyhow::Error {
    use utils::mcp_error::{Category, Diagnostic, Outcome};

    use crate::bundled_source::SourceError;

    let Some(reason) = error.downcast_ref::<SourceError>() else {
        return error;
    };
    macro_rules! unavailable {
        ($reason:literal) => {
            concat!(
                $reason,
                " Retrying in the same server process will not help.",
                " Omit source and specify project_id and repository_id to read a registered Project repository instead."
            )
        };
    }
    let message = match reason {
        SourceError::UnknownRevision => unavailable!(
            "The LVK build revision is unknown, so matching source cannot be identified."
        ),
        SourceError::Missing => unavailable!("This environment has no bundled LVK source."),
        SourceError::Shallow => unavailable!("Bundled LVK source history is incomplete (shallow)."),
        SourceError::Mismatch => {
            unavailable!("Bundled LVK source does not match the running build.")
        }
        SourceError::Unreadable => unavailable!("Bundled LVK source cannot be read."),
    };
    Diagnostic {
        message,
        recovery: "use_project_repository",
        ..Diagnostic::new(Category::Unavailable, Outcome::Failed)
    }
    .into()
}

pub(super) async fn call(remote: &Remote, args: Value) -> anyhow::Result<Value> {
    let mut request: QueryRequest = arguments(args)?;
    let (project, limit) = match &mut request {
        QueryRequest::Project(request) => (Some(request.project_id), &mut request.limit),
        QueryRequest::Bundled(request) => (None, &mut request.limit),
    };
    *limit = (*limit).min(50);
    if let Some(project) = project {
        remote.require_project(project).await?;
    }
    let value = crate::repository_read::query(&remote.pool, request)
        .await
        .map_err(query_error)?;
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
        list.limit = usize::MAX;
        let capped = call(&remote, serde_json::to_value(&list).unwrap())
            .await
            .unwrap();
        assert_eq!(capped["items"].as_array().unwrap().len(), 50);
        list.limit = 50;
        list.cursor = Some(capped["next_cursor"].as_str().unwrap().into());
        let continued = call(&remote, serde_json::to_value(&list).unwrap())
            .await
            .unwrap();
        assert_eq!(continued["items"].as_array().unwrap().len(), 50);
        assert_ne!(continued["items"][0], capped["items"][0]);
        list.cursor = None;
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
    #[tokio::test]
    async fn filtered_log_cursor_uses_effective_limit_and_original_filters() {
        let (temp, remote, ids) = fixture().await;
        let repo = git2::Repository::open(temp.path()).unwrap();
        let sig = git2::Signature::now("Example", "test@example.invalid").unwrap();
        let mut parent = repo.head().unwrap().peel_to_commit().unwrap();
        let tree = parent.tree().unwrap();
        for i in 0..52 {
            let message = if i == 1 { "skip" } else { "match" };
            let id = repo
                .commit(Some("HEAD"), &sig, &sig, message, &tree, &[&parent])
                .unwrap();
            parent = repo.find_commit(id).unwrap();
        }
        let mut args = json!({
            "project_id":ids["project_id"],"repository_id":ids["repository_id"],
            "target":{"mode":"commit","ref":"fixture"},"limit":100,
            "operation":{"kind":"log","first_parent":true,"message":"match"}
        });
        let first = call(&remote, args.clone()).await.unwrap();
        assert_eq!(first["budgets"]["item_limit"], 50);
        assert_eq!(first["items"].as_array().unwrap().len(), 50);
        assert_eq!(first["stop_reason"], "item_limit");
        args["limit"] = json!(50);
        args["cursor"] = first["next_cursor"].clone();
        let last = call(&remote, args.clone()).await.unwrap();
        assert_eq!(last["items"].as_array().unwrap().len(), 1);
        assert_eq!(last["complete"], true);
        assert_eq!(last["page_revision"], first["page_revision"]);
        args["operation"]["message"] = json!("skip");
        assert!(call(&remote, args).await.is_err());
    }

    #[tokio::test]
    async fn worker_workspace_requires_commit_target_even_when_a_local_path_exists() {
        let (_root, fixture, ids) = fixture().await;
        let id = Uuid::parse_str(ids["workspace_id"].as_str().unwrap()).unwrap();
        // Simulate an in-progress placement with the old local source still present.
        sqlx::query("UPDATE workspaces SET workspace_kind='worktree',container_ownership='managed' WHERE id=?")
            .bind(id).execute(&fixture.pool).await.unwrap();
        db::models::workspace_assignment::Assignment::assign(
            &fixture.pool,
            id,
            Uuid::new_v4(),
            Uuid::new_v4(),
        )
        .await
        .unwrap();
        let (mut remote, auth, _provider) = super::super::tests::fixture().await;
        remote.pool = fixture.pool;
        let external = super::super::environment_tests::serve(remote, auth).await;
        let mut request = json!({
            "project_id":ids["project_id"], "repository_id":ids["repository_id"],
            "target":{"mode":"commit","ref":"main"},
            "operation":{"kind":"read","path":"src/000.txt","start_line":1,"end_line":1}
        });
        let read = external
            .call("valid", "query_repository", request.clone())
            .await;
        assert_eq!(
            read["structuredContent"]["items"][0]["lines"][0], "before",
            "{read}"
        );
        request["target"] = json!({"mode":"workspace","workspace_id":id});
        let denied = external.call("valid", "query_repository", request).await;
        assert_eq!(denied["isError"], true, "{denied}");
    }

    #[tokio::test]
    async fn repository_read_remote_catalog_and_large_text_paging() {
        let (repo, fixture, ids) = fixture().await;
        let first_line = b"match first \xe2\x82\r\n";
        let mut source = first_line.to_vec();
        source.extend(std::iter::repeat_n(b'x', 5 * 1024 * 1024));
        source.extend_from_slice(b" match \xe2\x82");
        fs::write(repo.path().join("src/large.txt"), &source).unwrap();
        git(repo.path(), &["add", "src/large.txt"]);
        git(repo.path(), &["commit", "-m", "large malformed text"]);
        let (mut remote, auth, provider) = super::super::tests::fixture().await;
        remote.pool = fixture.pool;
        remote.environment = Some(std::sync::Arc::new(
            super::super::environment::Environment::new(super::super::environment_tests::settings(
                repo.path(),
            ))
            .unwrap(),
        ));
        let external = super::super::environment_tests::serve(remote, auth).await;

        let (status, tools) = external.rpc("valid", "tools/list", json!({})).await;
        assert_eq!(status, 200);
        assert!(
            tools["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == "query_repository")
        );

        let mut request = json!({
            "project_id":ids["project_id"],"repository_id":ids["repository_id"],
            "target":{"mode":"commit","ref":"main"},"limit":1,
            "operation":{"kind":"grep","query":"e","syntax":"literal","case_sensitive":true,
                "output":"content","filter":{"glob":"src/000.txt"}},
        });
        let first = external
            .call("valid", "query_repository", request.clone())
            .await;
        assert_eq!(first["isError"], false, "{first}");
        let continuation = first["structuredContent"]["next_cursor"].as_str().unwrap();
        let mut legacy: Value = serde_json::from_str(continuation).unwrap();
        assert_eq!(legacy["version"], 5);
        assert_eq!(legacy["item"], 0);
        assert_eq!(legacy["match_byte"], 5);
        // Version 4 stored the absolute byte offset of the match in item.
        legacy["version"] = json!(4);
        legacy["item"] = legacy
            .as_object_mut()
            .unwrap()
            .remove("match_byte")
            .unwrap();
        legacy["content_revision"] = Value::Null;
        request["cursor"] = json!(legacy.to_string());
        let rejected = external
            .call("valid", "query_repository", request.clone())
            .await;
        assert_eq!(rejected["isError"], true, "{rejected}");
        assert_eq!(
            rejected["structuredContent"]["error"]["category"],
            "validation"
        );
        assert!(
            rejected
                .to_string()
                .contains("Foreign cursor or query mismatch")
        );

        request["cursor"] = json!(continuation);
        let resumed = external.call("valid", "query_repository", request).await;
        assert_eq!(resumed["isError"], false, "{resumed}");
        assert_eq!(resumed["structuredContent"]["items"][0]["column"], 6);
        assert_eq!(resumed["structuredContent"]["complete"], true);

        let filesystem = external
            .value(
                "query_filesystem",
                json!({
                    "project_id":ids["project_id"],"action":"grep","path":repo.path(),
                    "query":"match","syntax":"literal","case_sensitive":true,"output":"content",
                    "context_lines":1,"filter":{"glob":"src/large.txt"}
                }),
            )
            .await;
        assert_eq!(filesystem["items"].as_array().unwrap().len(), 2);
        assert_eq!(filesystem["items"][0]["context"][0], "match first �");

        for target in [
            json!({"mode":"commit","ref":"fixture"}),
            json!({"mode":"workspace","workspace_id":ids["workspace_id"]}),
        ] {
            let mut request = json!({
                "project_id":ids["project_id"],"repository_id":ids["repository_id"],
                "target":target,"limit":1,
                "operation":{"kind":"grep","query":"match","syntax":"literal","case_sensitive":true,
                    "output":"content","context_lines":1,"filter":{"glob":"src/large.txt"}},
            });
            let first = external
                .call("valid", "query_repository", request.clone())
                .await;
            assert_eq!(first["isError"], false, "{first}");
            let first = &first["structuredContent"];
            assert_eq!(first["items"][0]["line"], 1);
            assert_eq!(first["items"][0]["invalid_utf8"], true);
            assert_eq!(first["scan_bytes_charged"], source.len());
            assert!(first["budgets"]["maximum_source_bytes"].is_null());
            request["cursor"] = first["next_cursor"].clone();

            let second = external
                .call("valid", "query_repository", request.clone())
                .await;
            assert_eq!(second["isError"], false, "{second}");
            let second = &second["structuredContent"];
            assert_eq!(second["items"][0]["line"], 2);
            assert_eq!(second["items"][0]["column"], 5 * 1024 * 1024 + 2);
            assert_eq!(second["complete"], true);

            for (index, page) in [first, second].into_iter().enumerate() {
                for field in [
                    "line",
                    "column",
                    "end_column_exclusive",
                    "matched",
                    "context",
                    "context_start_line",
                    "context_truncated",
                    "invalid_utf8",
                ] {
                    assert_eq!(
                        page["items"][0][field], filesystem["items"][index][field],
                        "{field}"
                    );
                }
            }

            request.as_object_mut().unwrap().remove("cursor");
            request["operation"] = json!({"kind":"read","ranges":[{"path":"src/large.txt",
                "start_line":2,"end_line":3,"expected_revision":second["items"][0]["revision"]}]});
            let read = external.call("valid", "query_repository", request).await;
            assert_eq!(read["isError"], false, "{read}");
            let item = &read["structuredContent"]["items"][0];
            assert_eq!(item["original_line_bytes"], source.len() - first_line.len());
            assert_eq!(item["invalid_utf8"], true);
            assert_eq!(item["total_lines"], 2);
            assert_eq!(item["actual_end_line"], 2);
        }
        provider.abort();
    }

    #[test]
    fn bundled_source_failures_reach_mcp_text_and_diagnostics() {
        use utils::mcp_error::{Category, Outcome};

        use super::super::errors;
        use crate::bundled_source::SourceError::*;

        for (reason, expected) in [
            (UnknownRevision, "build revision is unknown"),
            (Missing, "no bundled LVK source"),
            (Shallow, "history is incomplete"),
            (Mismatch, "does not match the running build"),
            (Unreadable, "cannot be read"),
        ] {
            let error =
                query_error(anyhow::Error::new(reason).context("/private/path: raw git error"));
            let message = errors::message(&error);
            let diagnostic = errors::diagnostic(&error, false);
            assert_eq!(diagnostic.category, Category::Unavailable);
            assert_eq!(diagnostic.outcome, Outcome::Failed);
            assert_eq!(diagnostic.recovery, "use_project_repository");
            assert_eq!(diagnostic.message, message);
            assert!(message.contains(expected), "{message}");
            assert!(message.contains("Retrying in the same server process will not help"));
            assert!(message.contains("project_id and repository_id"));
            assert!(!message.contains("/private/path"));
            assert!(!message.contains("raw git error"));
        }
    }

    #[tokio::test]
    #[ignore = "requires a known build revision and a missing LVK_SOURCE_PATH"]
    async fn repository_read_remote_reports_cached_missing_source() {
        let (remote, auth, provider) = super::super::tests::fixture().await;
        let external = super::super::environment_tests::serve(remote, auth).await;
        let mut previous = None;
        for _ in 0..2 {
            let reply = external
                .call(
                    "valid",
                    "query_repository",
                    json!({
                        "source":"lvk","operation":{"kind":"list"}
                    }),
                )
                .await;
            assert_eq!(reply["isError"], true, "{reply}");
            let message = reply["content"][0]["text"].as_str().unwrap();
            let error = &reply["structuredContent"]["error"];
            assert_eq!(error["category"], "unavailable");
            assert_eq!(error["message"], message);
            assert!(message.contains("no bundled LVK source"), "{message}");
            if let Some(first) = previous.replace(message.to_owned()) {
                assert_eq!(first, message);
            }
        }
        provider.abort();
    }

    #[tokio::test]
    #[ignore = "requires LVK_SOURCE_PATH with a matching bundled source checkout"]
    async fn repository_read_remote_uses_matching_bundled_commit() {
        let (remote, auth, provider) = super::super::tests::fixture().await;
        let external = super::super::environment_tests::serve(remote, auth).await;
        let read = external.call("valid", "query_repository", json!({
            "source":"lvk","operation":{"kind":"read","path":"AGENTS.md","start_line":1,"end_line":1}
        })).await;
        assert_eq!(read["isError"], false, "{read}");
        let read = &read["structuredContent"];
        assert_eq!(read["source"]["build_revision"], env!("LVK_BUILD_REVISION"));
        assert_eq!(read["source_head"], env!("LVK_BUILD_REVISION"));
        assert_eq!(read["items"][0]["lines"][0], "# Repository Guidelines");
        assert!(read["budgets"]["maximum_source_bytes"].is_null());
        let grep = external.call("valid", "query_repository", json!({
            "source":"lvk","operation":{"kind":"grep","query":"^# Repository Guidelines$",
                "syntax":"regex","case_sensitive":true,"output":"content","filter":{"glob":"AGENTS.md"}}
        })).await;
        assert_eq!(grep["isError"], false, "{grep}");
        assert_eq!(
            grep["structuredContent"]["items"][0]["revision"],
            read["items"][0]["revision"]
        );
        assert_eq!(grep["structuredContent"]["items"][0]["line"], 1);
        provider.abort();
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
        let log = variants
            .iter()
            .find(|v| v["properties"]["kind"]["const"] == "log")
            .unwrap();
        for name in [
            "first_parent",
            "since",
            "until",
            "author",
            "committer",
            "message",
            "path",
        ] {
            assert!(log["properties"][name]["description"].is_string(), "{name}");
        }
        for name in ["Request", "BundledRequest"] {
            assert!(
                value["inputSchema"]["$defs"][name]["properties"]["limit"]
                    .get("maximum")
                    .is_none()
            );
        }
        let grep = variants
            .iter()
            .find(|variant| variant["properties"]["kind"]["const"] == "grep")
            .unwrap();
        assert_eq!(grep["properties"]["context_lines"]["maximum"], 2);
        let read = variants
            .iter()
            .find(|variant| variant["properties"]["kind"]["const"] == "read")
            .unwrap();
        assert!(read["properties"]["ranges"].get("maxItems").is_none());
        assert!(
            read["description"]
                .as_str()
                .unwrap()
                .contains("original_line_bytes")
        );
    }
}
