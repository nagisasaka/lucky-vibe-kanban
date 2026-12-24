//! Repository-memory lifecycle attached to LVK's existing Git and shared-folder
//! services. No model client: semantic drafts come from the active coding host.
//! Missing or invalid drafts produce an explicitly incomplete source checkpoint so that
//! the next coding host can still run; intent and validation are never inferred.
use std::path::Path;

use anyhow::bail;
use db::models::{repo::Repo, repository_state::RepositoryMemoryStore, workspace::Workspace};
use git::GitService;
use utils::repository_memory::{ChangeManifest, RepositoryMemoryRun, SourceWarning};
use uuid::Uuid;

#[allow(clippy::too_many_arguments)]
pub async fn begin_coding_run(
    pool: &sqlx::SqlitePool,
    repo: &Repo,
    workspace: &Workspace,
    run_id: Uuid,
    root: &Path,
    target_branch: &str,
    finalize_source: bool,
) -> anyhow::Result<Option<RepositoryMemoryRun>> {
    if workspace.is_direct_folder() {
        return Ok(None);
    }
    let Some(store) =
        RepositoryMemoryStore::existing_for_repository(pool, &repo.name, repo.id).await?
    else {
        return Ok(None);
    };
    if workspace.is_execution_only()
        && store.state().await?.maintenance_workspace_id == Some(workspace.id)
    {
        return Ok(None);
    }
    if let Some(existing) = store.run(run_id).await? {
        return Ok(Some(existing));
    }
    let base_commit = GitService::new().get_head_info(root)?.oid;
    let run = RepositoryMemoryRun {
        run_id,
        repository_id: repo.id,
        workspace_id: workspace.id,
        // Manifest history associates current Issues through their Workspace link.
        task_id: sqlx::query_scalar(
            "SELECT issue_id FROM local_workspace_links WHERE workspace_id = ?",
        )
        .bind(workspace.id)
        .fetch_optional(pool)
        .await?,
        created_at: chrono::Utc::now(),
        base_commit,
        target_branch: target_branch.into(),
        repository_path: root.into(),
        draft_path: store.draft_path(run_id),
        finalize_source,
    };
    store.save_run(&run).await?;
    Ok(Some(run))
}

pub async fn complete_coding_run(
    store: &RepositoryMemoryStore,
    run: &RepositoryMemoryRun,
    include_manifest: bool,
) -> Result<Option<ChangeManifest>, SourceWarning> {
    if !run.finalize_source {
        return Ok(None);
    }
    let paths = store
        .source_git_paths(run)
        .await
        .map_err(|_| SourceWarning::Commit("コミット用のパスを確認できませんでした".into()))?;
    let event = execution_host::source::checkpoint(
        store,
        run,
        include_manifest,
        &run.target_branch,
        &paths,
    )?;
    if let Some(event) = &event {
        store.publish_event(event).await.map_err(|error| {
            tracing::warn!(%error, run_id=%run.run_id,"Cannot store Change Manifest");
            SourceWarning::Manifest("DB への保存に失敗しました".into())
        })?;
    }
    if let Err(error) = store.cleanup_coding(run.run_id, store.read_draft(run.run_id).is_err()) {
        tracing::warn!(%error,"Cannot remove semantic draft");
    }
    Ok(event)
}

pub async fn check_workspace_source(
    pool: &sqlx::SqlitePool,
    workspace: &Workspace,
) -> anyhow::Result<()> {
    if workspace.is_direct_folder() {
        bail!("Direct folder workspaces do not support LVK Git integration");
    }
    let active: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agent_runs WHERE workspace_id = ? AND status IN ('pending','starting','running','awaiting_input','awaiting_approval','cancelling')")
        .bind(workspace.id).fetch_one(pool).await?;
    if active > 0 {
        bail!("Finish the active coding run before integrating source");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use utils::{git_record_paths::GitRecordPaths, repository_memory::SemanticChanges};

    use super::*;

    fn git_command(root: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().into()
    }

    fn repository(root: &Path) {
        std::fs::create_dir_all(root.join("openwiki")).unwrap();
        git_command(root, &["init", "-b", "main"]);
        git_command(root, &["config", "user.email", "test@example.invalid"]);
        git_command(root, &["config", "user.name", "LVK test"]);
        std::fs::write(root.join("source.txt"), "original source\n").unwrap();
        std::fs::write(root.join("openwiki/index.md"), "canonical snapshot\n").unwrap();
        git_command(root, &["add", "."]);
        git_command(root, &["commit", "-m", "base"]);
    }

    fn run(store: &RepositoryMemoryStore, root: &Path) -> RepositoryMemoryRun {
        let run_id = Uuid::new_v4();
        let workspace_id = Uuid::new_v4();
        RepositoryMemoryRun {
            run_id,
            repository_id: store.repository_id(),
            workspace_id,
            task_id: None,
            created_at: chrono::Utc::now(),
            base_commit: GitService::new().get_head_info(root).unwrap().oid,
            target_branch: "main".into(),
            repository_path: root.into(),
            draft_path: store.draft_path(run_id),
            finalize_source: true,
        }
    }

    #[tokio::test]
    async fn wiki_disabled_source_completion_preserves_intent_and_existing_commits() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        repository(&root);
        let store = RepositoryMemoryStore::at_artifacts(temp.path()).unwrap();
        assert!(!store.state().await.unwrap().openwiki_enabled());
        let semantics = SemanticChanges {
            goal: "Keep LVK thin; development context belongs to the coding session".into(),
            summary: "Remove duplicated development memory".into(),
            decisions: vec![utils::repository_memory::MemoryDecision {
                decision: "Retain file Manifests independently of Wiki".into(),
                rationale: Some("Auto-merge needs confirmed design intent beyond the diff".into()),
            }],
            rejected_alternatives: vec![utils::repository_memory::RejectedAlternative {
                alternative: "Replace memory with another handoff store".into(),
                reason: Some("It would retain the maintenance cost being removed".into()),
            }],
            ..Default::default()
        };
        for (already_committed, include_manifest) in [(false, false), (false, true), (true, true)] {
            let context = run(&store, &root);
            std::fs::write(
                root.join("source.txt"),
                format!("{already_committed} {include_manifest}\n"),
            )
            .unwrap();
            std::fs::write(&context.draft_path, serde_json::to_vec(&semantics).unwrap()).unwrap();
            let existing = already_committed.then(|| {
                git_command(&root, &["add", "source.txt"]);
                git_command(&root, &["commit", "-m", "Agent-authored source commit"]);
                git_command(&root, &["rev-parse", "HEAD"])
            });
            let event = complete_coding_run(&store, &context, include_manifest)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(event.semantics, semantics);
            let message = git_command(&root, &["log", "-1", "--format=%B"]);
            if already_committed {
                assert_eq!(message, "Agent-authored source commit");
            } else {
                assert_eq!(
                    message,
                    semantics.source_commit_message(
                        context.run_id,
                        include_manifest,
                        &GitRecordPaths::default()
                    )
                );
                assert!(!message.contains(&event.source_commit));
            }
            assert_eq!(event.base_commit, context.base_commit);
            assert_eq!(
                event.source_commit,
                git_command(&root, &["rev-parse", "HEAD"])
            );
            if let Some(existing) = existing {
                assert_eq!(event.source_commit, existing);
            }
            assert_eq!(
                store.event(context.run_id).await.unwrap(),
                Some(event.clone())
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn source_commit_projects_known_roots() {
        use db::models::{
            workspace::CreateWorkspace,
            workspace_repo::{CreateWorkspaceRepo, WorkspaceRepo},
        };
        use utils::repository_memory::{
            MemoryDecision, MemoryTest, MemoryTestResult, RejectedAlternative,
            RepositoryMemoryStore as ArtifactStore,
        };

        let temp = tempfile::tempdir().unwrap();
        let registered = temp.path().join("registered/repo");
        let peer = registered.join("nested");
        let workspace_root = temp.path().join("runtime/workspace");
        let worktree = workspace_root.join("repo");
        repository(&registered);
        std::fs::create_dir_all(&workspace_root).unwrap();
        git_command(
            &registered,
            &[
                "worktree",
                "add",
                "-b",
                "feature",
                worktree.to_str().unwrap(),
            ],
        );
        let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        db::run_migrations(&pool).await.unwrap();
        let repo = Repo::find_or_create(&pool, &registered, "Repo")
            .await
            .unwrap();
        let other = Repo::find_or_create(&pool, &peer, "Nested").await.unwrap();
        let workspace_id = Uuid::new_v4();
        Workspace::create(
            &pool,
            &CreateWorkspace {
                branch: "feature".into(),
                name: None,
            },
            workspace_id,
        )
        .await
        .unwrap();
        WorkspaceRepo::create_many(
            &pool,
            workspace_id,
            &[repo.id, other.id].map(|repo_id| CreateWorkspaceRepo {
                repo_id,
                target_branch: "main".into(),
            }),
        )
        .await
        .unwrap();
        Workspace::update_container_ref(&pool, workspace_id, workspace_root.to_str().unwrap())
            .await
            .unwrap();
        let store = RepositoryMemoryStore::with_artifacts(
            &pool,
            repo.id,
            ArtifactStore::at_artifacts(temp.path()).unwrap(),
        );

        std::fs::create_dir(worktree.join("資料")).unwrap();
        std::fs::write(worktree.join("資料/設定.toml"), "enabled = true\n").unwrap();
        let registered = registered.display();
        let worktree_root = worktree.display();
        let workspace_root = workspace_root.display();
        let peer = peer.display();
        let other_id = other.id;
        let leading = "a".repeat(181);
        let semantics = SemanticChanges {
            summary: format!("{leading} {registered}/file.txt beyond the subject"),
            goal: format!("設定は{worktree_root}/資料/設定.tomlにある"),
            behavioral_changes: vec![format!(
                "[{registered}/docs/guide.md](https://example.test/guide)"
            )],
            architectural_changes: vec![format!("Report {workspace_root}/.lvk/report.md")],
            invariants_affected: vec![format!("Keep {registered}")],
            decisions: vec![MemoryDecision {
                decision: format!("Use {worktree_root}/src/lib.rs"),
                rationale: Some(format!("See {peer}/README.md")),
            }],
            rejected_alternatives: vec![RejectedAlternative {
                alternative: format!("Copy {registered}/extra.md"),
                reason: Some(format!("Requires {worktree_root}/build.rs")),
            }],
            unresolved_questions: vec![format!("Check {workspace_root}/notes.txt")],
            tests: vec![
                MemoryTest {
                    summary: Some(format!("Checked {registered}/tests/cases.rs")),
                    command: None,
                    result: MemoryTestResult::Passed,
                },
                MemoryTest {
                    summary: None,
                    command: Some(format!("check --cwd={worktree_root}")),
                    result: MemoryTestResult::NotRun,
                },
            ],
        };
        let draft = serde_json::to_vec(&semantics).unwrap();
        for include_manifest in [false, true] {
            let mut context = run(&store, &worktree);
            context.workspace_id = workspace_id;
            std::fs::write(worktree.join("source.txt"), format!("{include_manifest}\n")).unwrap();
            std::fs::write(&context.draft_path, &draft).unwrap();

            complete_coding_run(&store, &context, include_manifest)
                .await
                .unwrap();
            let expected_subject: String = format!("{leading} file.txt beyond the subject")
                .chars()
                .take(200)
                .collect();
            let message = git_command(&worktree, &["log", "-1", "--format=%B"]);
            assert_eq!(message.lines().next().unwrap(), expected_subject);
            for root in [
                registered.to_string(),
                worktree_root.to_string(),
                workspace_root.to_string(),
            ] {
                assert!(!message.contains(&root));
            }
            let event = store.event(context.run_id).await.unwrap().unwrap();
            assert_eq!(event.semantics, semantics);
            assert_eq!(
                event.source_commit,
                git_command(&worktree, &["rev-parse", "HEAD"])
            );
            let expected_trailer = format!("LVK-Memory-Source: {}", context.run_id);
            assert!(message.ends_with(&expected_trailer));
            if include_manifest {
                for expected in [
                    "設定は資料/設定.tomlにある",
                    "file.txt beyond the subject",
                    "[docs/guide.md](https://example.test/guide)",
                    "Report [workspace]/.lvk/report.md",
                    "Keep .",
                    "Use src/lib.rs",
                    "Copy extra.md",
                    "Requires build.rs",
                    "Check [workspace]/notes.txt",
                    "Checked tests/cases.rs",
                    "check --cwd=.",
                    &format!("See [repo:{other_id}]/README.md"),
                ] {
                    assert!(message.contains(expected), "missing {expected}");
                }
            } else {
                assert_eq!(message, format!("{expected_subject}\n\n{expected_trailer}"));
            }
        }
    }

    #[tokio::test]
    async fn control_run_does_not_commit_existing_dirty_source_or_require_a_draft() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        repository(&root);
        let persistent = temp.path().join("persistent");
        std::fs::create_dir(&persistent).unwrap();
        let store = RepositoryMemoryStore::at_artifacts(&persistent).unwrap();
        let mut context = run(&store, &root);
        context.finalize_source = false;
        std::fs::write(root.join("source.txt"), "uncommitted work").unwrap();
        assert!(
            complete_coding_run(&store, &context, false)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            git_command(&root, &["rev-parse", "HEAD"]),
            context.base_commit
        );
        assert!(!git_command(&root, &["status", "--porcelain"]).is_empty());
        assert!(store.events().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn missing_draft_checkpoints_direct_folder_source_without_inventing_semantics() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        repository(&root);
        let persistent = temp.path().join("persistent");
        std::fs::create_dir(&persistent).unwrap();
        let store = RepositoryMemoryStore::at_artifacts(&persistent).unwrap();
        let context = run(&store, &root);
        std::fs::write(root.join("source.txt"), "updated direct-folder source").unwrap();
        let event = complete_coding_run(&store, &context, false)
            .await
            .unwrap()
            .unwrap();
        assert!(!context.draft_path.exists());
        assert_eq!(event.changed_paths, vec!["source.txt"]);
        assert!(event.semantics.summary.contains("semantic draft missing"));
        assert!(event.semantics.unresolved_questions[0].contains(&context.run_id.to_string()));
        assert!(
            !event.semantics.unresolved_questions[0].contains(context.draft_path.to_str().unwrap())
        );
        assert!(event.semantics.tests.is_empty());
        assert!(event.semantics.behavioral_changes.is_empty());
        assert!(event.semantics.decisions.is_empty());
        assert_eq!(
            git_command(&root, &["rev-parse", "HEAD"]),
            event.source_commit
        );
        assert_eq!(
            git_command(&root, &["log", "-1", "--format=%s"]),
            event.semantics.commit_message(&GitRecordPaths::default())
        );
    }

    #[tokio::test]
    async fn invalid_draft_is_preserved_and_checkpoints_without_inventing_semantics() {
        for draft in [
            "not JSON",
            r#"{"goal":"test","summary":""}"#,
            r#"{"summary":42}"#,
        ] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("repo");
            repository(&root);
            let store = RepositoryMemoryStore::at_artifacts(temp.path()).unwrap();
            let context = run(&store, &root);
            std::fs::write(root.join("source.txt"), "updated source").unwrap();
            std::fs::write(&context.draft_path, draft).unwrap();
            let event = complete_coding_run(&store, &context, false)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(std::fs::read_to_string(&context.draft_path).unwrap(), draft);
            assert_eq!(event.changed_paths, vec!["source.txt"]);
            assert!(event.semantics.summary.contains("semantic draft invalid"));
            assert!(
                !event.semantics.unresolved_questions[0]
                    .contains(context.draft_path.to_str().unwrap())
            );
            assert!(event.semantics.tests.is_empty());
            assert!(event.semantics.decisions.is_empty());
        }
    }

    #[tokio::test]
    async fn wiki_only_run_keeps_existing_commit_on_the_target_branch() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        repository(&root);
        let persistent = temp.path().join("persistent");
        std::fs::create_dir(&persistent).unwrap();
        let store = RepositoryMemoryStore::at_artifacts(&persistent).unwrap();
        let context = run(&store, &root);
        std::fs::write(root.join("openwiki/index.md"), "agent-authored Wiki page").unwrap();
        git_command(&root, &["commit", "-am", "Edit Wiki page"]);
        let commit = git_command(&root, &["rev-parse", "HEAD"]);
        let event = complete_coding_run(&store, &context, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event.changed_paths, ["openwiki/index.md"]);
        assert_eq!(event.source_commit, commit);
        assert_eq!(git_command(&root, &["rev-parse", "HEAD"]), commit);
    }

    #[tokio::test]
    async fn parallel_workspace_rebases_published_wiki_without_claiming_upstream_changes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        repository(&root);
        let persistent = temp.path().join("persistent");
        std::fs::create_dir(&persistent).unwrap();
        let store = RepositoryMemoryStore::at_artifacts(&persistent).unwrap();
        let b_path = temp.path().join("b");
        git_command(
            &root,
            &["worktree", "add", "-b", "b", b_path.to_str().unwrap()],
        );
        let context = run(&store, &b_path);
        // A has integrated and the single writer published a newer Wiki.
        std::fs::write(root.join("a.txt"), "integrated A").unwrap();
        git_command(&root, &["add", "a.txt"]);
        git_command(&root, &["commit", "-m", "A source"]);
        std::fs::write(root.join("openwiki/index.md"), "Wiki after A\n").unwrap();
        git_command(&root, &["commit", "-am", "Wiki after integrated A"]);
        assert_eq!(
            std::fs::read_to_string(b_path.join("openwiki/index.md")).unwrap(),
            "canonical snapshot\n"
        );
        std::fs::write(b_path.join("b.txt"), "source B").unwrap();
        git_command(&b_path, &["add", "b.txt"]);
        git_command(&b_path, &["commit", "-m", "B source"]);
        git_command(&b_path, &["rebase", "main"]);
        std::fs::write(
            &context.draft_path,
            serde_json::to_vec(&SemanticChanges {
                summary: "B source".into(),
                goal: "B".into(),
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();
        let event = complete_coding_run(&store, &context, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event.changed_paths, vec!["b.txt"]);
        assert_eq!(
            std::fs::read_to_string(b_path.join("openwiki/index.md")).unwrap(),
            "Wiki after A\n"
        );
        assert!(b_path.join("a.txt").is_file() && b_path.join("b.txt").is_file());
        assert_eq!(
            std::fs::read_to_string(root.join("openwiki/index.md")).unwrap(),
            "Wiki after A\n"
        );
    }

    #[tokio::test]
    async fn no_change_checkpoint_and_mixed_wiki_renames_keep_their_own_paths() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        repository(&root);
        let store = RepositoryMemoryStore::at_artifacts(temp.path()).unwrap();
        let a = run(&store, &root);
        assert!(
            complete_coding_run(&store, &a, false)
                .await
                .unwrap()
                .is_none()
        );
        assert!(store.events().await.unwrap().is_empty());
        assert!(!temp.path().join("knowledge/verification-starts").exists());
        assert!(!temp.path().join("knowledge/verifications").exists());
        assert!(!temp.path().join("knowledge/workspace-memory").exists());
        std::fs::write(root.join("next-task.txt"), "not the previous run").unwrap();
        let b = run(&store, &root);
        git_command(&root, &["mv", "openwiki/index.md", "moved.md"]);
        let event = complete_coding_run(&store, &b, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            event.changed_paths,
            ["moved.md", "next-task.txt", "openwiki/index.md"]
        );
        assert_eq!(
            event.source_commit,
            git_command(&root, &["rev-parse", "HEAD"])
        );
        let c = run(&store, &root);
        git_command(&root, &["mv", "moved.md", "openwiki/page.md"]);
        let event = complete_coding_run(&store, &c, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event.changed_paths, ["moved.md", "openwiki/page.md"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn empty_index_after_add_skips_hook_and_preserves_agent_manifest() -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;

        for agent_commit in [false, true] {
            let temp = tempfile::tempdir()?;
            let root = temp.path().join("repo");
            repository(&root);
            let store = RepositoryMemoryStore::at_artifacts(temp.path())?;
            let context = run(&store, &root);
            if agent_commit {
                std::fs::write(root.join("agent.txt"), "committed")?;
                git_command(&root, &["add", "agent.txt"]);
                git_command(&root, &["commit", "-m", "agent"]);
            }
            let head = git_command(&root, &["rev-parse", "HEAD"]);
            let hook = root.join(".git/hooks/pre-commit");
            std::fs::write(&hook, "#!/bin/sh\ntouch .git/called\nexit 1\n")?;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))?;

            if agent_commit {
                let file = root.join("source.txt");
                std::fs::write(&file, "staged edit")?;
                git_command(&root, &["add", "source.txt"]);
                std::fs::write(file, "original source\n")?;
                assert_eq!(
                    git_command(&root, &["status", "--porcelain"]),
                    "MM source.txt"
                );
            } else {
                std::fs::create_dir(root.join("node_modules"))?;
                std::fs::write(root.join("node_modules/dependency"), "excluded")?;
                assert_eq!(
                    git_command(&root, &["status", "--porcelain"]),
                    "?? node_modules/"
                );
            }

            let event = complete_coding_run(&store, &context, false).await.unwrap();
            assert!(!root.join(".git/called").exists());
            assert_eq!(git_command(&root, &["rev-parse", "HEAD"]), head);
            assert_eq!(store.event(context.run_id).await?, event);
            if agent_commit {
                let event = event.unwrap();
                assert_eq!(event.source_commit, head);
                assert_eq!(event.changed_paths, ["agent.txt"]);
            } else {
                assert!(event.is_none());
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn hook_output_and_rejection_follow_real_commits() -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("repo");
        repository(&root);
        let store = RepositoryMemoryStore::at_artifacts(temp.path())?;
        let hook = root.join(".git/hooks/pre-commit");
        std::fs::write(
            &hook,
            "#!/bin/sh\necho generated > output\necho formatted > source.txt\ngit add output source.txt\necho unstaged > other\n",
        )?;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))?;
        let a = run(&store, &root);
        std::fs::write(root.join("source.txt"), "initial edit")?;
        let event = complete_coding_run(&store, &a, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            event.source_commit,
            git_command(&root, &["rev-parse", "HEAD"])
        );
        assert_eq!(event.changed_paths, ["output", "source.txt"]);
        assert_eq!(
            git_command(&root, &["show", "HEAD:source.txt"]),
            "formatted"
        );
        let b = run(&store, &root);
        std::fs::remove_file(&hook)?;
        git_command(&root, &["add", "other"]);
        git_command(&root, &["commit", "-m", "agent"]);
        let head = git_command(&root, &["rev-parse", "HEAD"]);
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n")?;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))?;
        std::fs::write(root.join("source.txt"), "fix me")?;
        assert!(matches!(
            complete_coding_run(&store, &b, false).await,
            Err(SourceWarning::Commit(_))
        ));
        assert_eq!(git_command(&root, &["rev-parse", "HEAD"]), head);
        assert_eq!(std::fs::read_to_string(root.join("source.txt"))?, "fix me");
        assert!(store.event(b.run_id).await?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn manifest_git_and_database_errors_keep_commits() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("repo");
        repository(&root);
        let store = RepositoryMemoryStore::at_artifacts(temp.path())?;
        for git_failure in [true, false] {
            let mut context = run(&store, &root);
            if git_failure {
                context.target_branch = "missing".into();
            } else {
                let db = sqlx::SqlitePool::connect(&format!(
                    "sqlite:{}",
                    temp.path().join("memory-fixture.sqlite").display()
                ))
                .await?;
                sqlx::query("CREATE TRIGGER fail_manifest BEFORE INSERT ON repository_change_manifests BEGIN SELECT RAISE(ABORT,'fixture'); END").execute(&db).await?;
                db.close().await;
            }
            std::fs::write(root.join("source.txt"), git_failure.to_string())?;
            assert!(matches!(
                complete_coding_run(&store, &context, false).await,
                Err(SourceWarning::Manifest(_))
            ));
            assert_ne!(
                git_command(&root, &["rev-parse", "HEAD"]),
                context.base_commit
            );
            assert_eq!(
                git_command(&root, &["show", "HEAD:source.txt"]),
                git_failure.to_string()
            );
            assert!(store.event(context.run_id).await?.is_none());
        }
        Ok(())
    }
}
