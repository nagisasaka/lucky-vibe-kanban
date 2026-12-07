//! Repository-memory lifecycle attached to LVK's existing Git and shared-folder
//! services. No model client: semantic drafts come from the active coding host.
//! Missing or invalid drafts produce an explicitly incomplete source checkpoint so that
//! the next coding host can still run; intent and validation are never inferred.
use std::{collections::HashSet, path::Path};

use anyhow::{Context, bail};
use db::models::{repo::Repo, repository_state::RepositoryMemoryStore, workspace::Workspace};
use git::GitService;
use utils::{
    git_record_paths::GitRecordPaths,
    repository_memory::{ChangeManifest, RepositoryMemoryRun, SemanticChanges, SourcePublication},
};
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
    let state = store.state().await?;
    if workspace.is_execution_only() && state.maintenance_workspace_id == Some(workspace.id) {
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

pub fn canonical_wiki_path(path: &str) -> bool {
    path == "openwiki" || path.starts_with("openwiki/")
}

/// Detect committed AND uncommitted changes, including renamed/deleted Wiki
/// files. Never discard them; reject completion/integration with a clear error.
pub fn guard_normal_workspace(
    git: &GitService,
    root: &Path,
    base: &str,
) -> anyhow::Result<Vec<String>> {
    let commit = base.parse().context("invalid frozen Git base")?;
    let mut paths: Vec<_> = git
        .get_diff_file_paths(root, &commit)?
        .into_iter()
        .collect();
    paths.sort();
    // A rename out of openwiki/ must not bypass a new-path-only file list.
    if paths.iter().any(|path| canonical_wiki_path(path))
        || !git
            .get_diffs(root, &commit, Some(&["openwiki"]))?
            .is_empty()
    {
        bail!(
            "Normal workspace modified canonical openwiki/. Source commit/integration is blocked; review and move Wiki edits to repository maintenance. No files were discarded."
        );
    }
    Ok(paths)
}

/// Called before consuming a queued follow-up. Immutable event identity makes
/// terminal notification replay harmless; a failed write can be retried.
pub async fn complete_coding_run(
    store: &RepositoryMemoryStore,
    run: &RepositoryMemoryRun,
    include_manifest: bool,
) -> anyhow::Result<Option<ChangeManifest>> {
    let _lock = store.try_workspace_completion_lock(run.workspace_id)?;
    store.save_run(run).await?;
    let result = async {
        let event = complete_coding_run_inner(store, run, include_manifest).await?;
        // Both the immutable DB event and the exact Git tree precede cleanup.
        if let Some(event) = &event
            && let Some(publication) = store.source_publication(run.run_id)?
        {
            let mut expected = publication.manifest;
            expected.source_commit = event.source_commit.clone();
            if expected != *event
                || git_text(
                    &run.repository_path,
                    &["rev-parse", &format!("{}^{{tree}}", event.source_commit)],
                )? != publication.staged_tree
            {
                bail!(
                    "Recovery snapshot differs from the confirmed Git/DB result; artifacts retained"
                );
            }
        }
        let keep_draft = store.read_draft(run.run_id).is_err();
        store
            .cleanup_coding(run.run_id, keep_draft)
            .context("Source completed; artifact cleanup pending")?;
        Ok(event)
    }
    .await;
    store
        .record_coding_result(run, result.as_ref().err().map(|error| format!("{error:#}")))
        .await?;
    result
}

/// Reconcile successful turns before follow-up dispatch or source integration.
/// Exclude the incoming run before a new host can modify the worktree; replay
/// dropped notifications in order without attributing later edits to old runs.
/// Return the latest source summary for merge/push/PR callers.
pub async fn complete_successful_coding_runs(
    pool: &sqlx::SqlitePool,
    store: &RepositoryMemoryStore,
    workspace_id: Uuid,
    next_run_id: Option<Uuid>,
    include_manifest: bool,
) -> anyhow::Result<Option<String>> {
    if Workspace::find_by_id(pool, workspace_id)
        .await?
        .is_some_and(|w| w.is_direct_folder())
    {
        return Ok(None);
    }
    let succeeded: HashSet<Uuid> = sqlx::query_scalar(
        "SELECT id FROM agent_runs WHERE workspace_id = ? AND status = 'succeeded'",
    )
    .bind(workspace_id)
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect();
    let mut runs: Vec<_> = store
        .runs()
        .await?
        .into_iter()
        .filter(|run| {
            run.workspace_id == workspace_id
                && Some(run.run_id) != next_run_id
                && succeeded.contains(&run.run_id)
        })
        .collect();
    runs.sort_by_key(|run| (run.created_at, run.run_id));
    let mut summary = None;
    for run in runs {
        // A terminal subscriber may already be completing this run. A brief,
        // bounded wait avoids making normal immediate follow-ups fail on it.
        for attempt in 0..3 {
            let (owned_store, context) = (store.clone(), run.clone());
            let result = tokio::task::spawn_blocking(move || {
                tokio::runtime::Handle::current().block_on(complete_coding_run(
                    &owned_store,
                    &context,
                    include_manifest,
                ))
            })
            .await?;
            match result {
                Ok(event) => {
                    if let Some(event) = event {
                        summary = match store.source_git_paths(&run).await {
                            Ok(paths) => Some(event.semantics.commit_message(&paths)),
                            Err(error) => {
                                tracing::warn!(run_id = %run.run_id, %error, "Cannot project completed source summary");
                                committed_source_subject(&run, &event)
                            }
                        };
                    }
                    break;
                }
                Err(error) if attempt < 2 && error.downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::WouldBlock) => {
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
                Err(error) => return Err(error).with_context(|| format!(
                    "Successful run {} has unfinished source/Manifest publication. Inspect the publication error before continuing or integrating source (semantic draft: {}); source files were preserved",
                    run.run_id, run.draft_path.display()
                )),
            }
        }
    }
    Ok(summary)
}

async fn complete_coding_run_inner(
    store: &RepositoryMemoryStore,
    run: &RepositoryMemoryRun,
    include_manifest: bool,
) -> anyhow::Result<Option<ChangeManifest>> {
    if let Some(existing) = store.event(run.run_id).await? {
        if existing.repository_id != run.repository_id || existing.workspace_id != run.workspace_id
        {
            bail!("Final Manifest does not belong to this Run's repository/Workspace");
        }
        return Ok(Some(existing));
    }
    if store.completed_without_change(run.run_id).await? {
        return Ok(None);
    }
    if !run.finalize_source {
        store.mark_no_source_change(run.run_id).await?;
        return Ok(None);
    }
    if let Some(publication) = store.source_publication(run.run_id)? {
        return finish_source_publication(store, run, publication)
            .await
            .map(Some);
    }
    let git = GitService::new();
    let head = git.get_head_info(&run.repository_path)?;
    let branch_base = git.get_fork_point(&run.repository_path, &run.target_branch, &head.oid)?;
    // A direct-folder workspace can be on the integrated branch itself; its
    // current merge base would hide committed Wiki edits made by this run.
    let checked_out_branch = git.get_head_info(&run.repository_path)?.branch;
    let guard_base = if checked_out_branch == run.target_branch {
        &run.base_commit
    } else {
        &branch_base
    };
    guard_normal_workspace(&git, &run.repository_path, guard_base)?;
    let effective_base = if checked_out_branch != run.target_branch
        && git.is_ancestor(&run.repository_path, &run.base_commit, &branch_base)?
    {
        // Rebase/merge may have incorporated upstream source and Wiki since
        // launch. Attribute only this workspace's remaining branch changes.
        branch_base
    } else if git.is_ancestor(&run.repository_path, &run.base_commit, &head.oid)? {
        run.base_commit.clone()
    } else {
        branch_base
    };
    let mut paths: Vec<_> = git
        .get_diff_file_paths(&run.repository_path, &effective_base.parse()?)?
        .into_iter()
        .filter(|path| !canonical_wiki_path(path))
        .collect();
    paths.sort();
    if paths.is_empty() {
        store.mark_no_source_change(run.run_id).await?;
        return Ok(None);
    }
    // Preserve unusable drafts for inspection, but do not require the coding
    // host to repair an artifact before that host is allowed to run again.
    // Frozen publications, Git guards and immutable events remain strict.
    let (draft, problem) = match store.read_draft(run.run_id) {
        Ok(Some(draft)) => (Some(draft), None),
        Ok(None) => (None, Some("missing")),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            tracing::warn!(run_id = %run.run_id, %error, "Invalid semantic draft preserved");
            (None, Some("invalid"))
        }
        Err(error) => return Err(error.into()),
    };
    let semantics = draft.unwrap_or_else(|| {
        let problem = problem.expect("absent draft has a diagnostic");
        tracing::warn!(
            run_id = %run.run_id, draft_path = %run.draft_path.display(), problem,
            "Source checkpoint lacks valid semantic evidence"
        );
        SemanticChanges {
            goal: "Task intent was not recorded by the coding host.".into(),
            summary: format!("Checkpoint source changes (semantic draft {problem})"),
            unresolved_questions: vec![format!(
                "Coding run {} has a {problem} semantic draft. This host-generated checkpoint records Git changes only; task intent, change rationale and test results are unknown. Any existing draft was preserved. Review the source before relying on this event as semantic evidence.",
                run.run_id
            )],
            ..Default::default()
        }
    });
    let event = ChangeManifest {
        version: 1,
        event_id: run.run_id,
        repository_id: run.repository_id,
        workspace_id: run.workspace_id,
        task_id: run.task_id,
        created_at: chrono::Utc::now(),
        base_commit: effective_base,
        source_commit: head.oid,
        target_branch: Some(run.target_branch.clone()),
        changed_paths: paths,
        semantics,
    };
    let paths = store.source_git_paths(run).await?;
    let publication = SourcePublication {
        commit_message: Some(event.semantics.source_commit_message(
            run.run_id,
            include_manifest,
            &paths,
        )),
        manifest: event,
        staged_tree: git.stage_source_snapshot(&run.repository_path)?,
    };
    // This record precedes Git mutation; after a crash, no mutable draft or
    // later worktree diff participates in identifying the old task's result.
    store.save_source_publication(&publication)?;
    finish_source_publication(store, run, publication)
        .await
        .map(Some)
}

fn git_text(root: &Path, args: &[&str]) -> anyhow::Result<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()?;
    if !output.status.success() {
        bail!("Cannot verify source publication Git identity");
    }
    Ok(String::from_utf8(output.stdout)?.trim().into())
}

/// A successful event names the exact source commit, but it can also refer
/// to an agent-authored commit. Reuse only a subject with this run's trailer.
fn committed_source_subject(run: &RepositoryMemoryRun, event: &ChangeManifest) -> Option<String> {
    let message = git_text(
        &run.repository_path,
        &[
            "show",
            "-s",
            "--no-show-signature",
            "--format=%s%x00%(trailers:key=LVK-Memory-Source,valueonly,unfold)",
            &event.source_commit,
            "--",
        ],
    )
    .ok()?;
    let (subject, trailer) = message.split_once('\0')?;
    (!subject.trim().is_empty() && trailer.trim() == run.run_id.to_string()).then(|| subject.into())
}

async fn finish_source_publication(
    store: &RepositoryMemoryStore,
    run: &RepositoryMemoryRun,
    publication: SourcePublication,
) -> anyhow::Result<ChangeManifest> {
    let mut event = publication.manifest;
    if event.repository_id != run.repository_id || event.workspace_id != run.workspace_id {
        bail!("Source publication does not belong to this workspace/repository");
    }
    let root = &run.repository_path;
    let before = event.source_commit.clone();
    let marker = format!("LVK-Memory-Source: {}", run.run_id);
    let original_tree = git_text(root, &["rev-parse", &format!("{before}^{{tree}}")])?;
    if original_tree != publication.staged_tree {
        let range = format!("{before}..HEAD");
        let matches = git_text(
            root,
            &[
                "log",
                "--format=%H",
                "--fixed-strings",
                "--grep",
                &marker,
                &range,
                "--",
            ],
        )?;
        let matches: Vec<_> = matches.lines().collect();
        let commit = match matches.as_slice() {
            [commit] => (*commit).to_string(),
            [] => {
                let message = publication.commit_message.unwrap_or_else(|| {
                    // Older publications without a saved message use their original projection.
                    event.semantics.source_commit_message(
                        run.run_id,
                        false,
                        &GitRecordPaths::default(),
                    )
                });
                GitService::new().commit_staged_snapshot(
                    root,
                    &message,
                    &before,
                    &publication.staged_tree,
                )?;
                git_text(root, &["rev-parse", "HEAD"])?
            }
            _ => {
                bail!("Ambiguous source publication identity; inspect Git history before retrying")
            }
        };
        let parents = git_text(root, &["show", "-s", "--format=%P", &commit])?;
        let tree = git_text(root, &["rev-parse", &format!("{commit}^{{tree}}")])?;
        if parents != before || tree != publication.staged_tree {
            bail!(
                "Source publication parent/tree differs from its frozen checkpoint; no event was acknowledged"
            );
        }
        event.source_commit = commit;
    }
    store.publish_event(&event).await?;
    Ok(event)
}

/// The same completion/guard boundary is used by direct merge, push and PR
/// creation. Remote merges must not bypass canonical Wiki ownership or publish
/// source before its semantic outbox record is available.
pub async fn prepare_workspace_source(
    pool: &sqlx::SqlitePool,
    git: &GitService,
    repo: &Repo,
    workspace: &Workspace,
    root: &Path,
    target_branch: &str,
    include_manifest: bool,
) -> anyhow::Result<Option<String>> {
    if workspace.is_direct_folder() {
        bail!("Direct folder workspaces do not support LVK Git integration");
    }
    let Some(store) =
        RepositoryMemoryStore::existing_for_repository(pool, &repo.name, repo.id).await?
    else {
        return Ok(None);
    };
    let base = git.get_base_commit(root, &workspace.branch, target_branch)?;
    guard_normal_workspace(git, root, &base.to_string())?;
    let active: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agent_runs WHERE workspace_id = ? AND status IN ('pending','starting','running','awaiting_input','awaiting_approval','cancelling')")
        .bind(workspace.id).fetch_one(pool).await?;
    if active > 0 {
        bail!("Finish the active coding run before integrating source and its semantic manifest");
    }
    complete_successful_coding_runs(pool, &store, workspace.id, None, include_manifest).await
}

#[cfg(test)]
mod tests {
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
        assert!(!store.state().await.unwrap().enabled);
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
                assert_eq!(committed_source_subject(&context, &event), None);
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
            assert_eq!(
                complete_coding_run(&store, &context, include_manifest)
                    .await
                    .unwrap(),
                Some(event)
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn source_publication_projects_known_roots_before_freezing_git_message() {
        use std::os::unix::fs::PermissionsExt;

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
        let session_id = Uuid::new_v4();
        sqlx::query("INSERT INTO sessions(id,workspace_id) VALUES (?,?)")
            .bind(session_id)
            .bind(workspace_id)
            .execute(&pool)
            .await
            .unwrap();
        let store = RepositoryMemoryStore::with_artifacts(
            &pool,
            repo.id,
            ArtifactStore::at_artifacts(temp.path()).unwrap(),
        );

        std::fs::create_dir(worktree.join("資料")).unwrap();
        std::fs::write(worktree.join("資料/設定.toml"), "enabled = true\n").unwrap();
        let hook = registered.join(".git/hooks/pre-commit");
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

            sqlx::query("INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,request_envelope,status) VALUES (?,?,?,?,?,?,1,1,'CODEX:default','codex','isolated_worktree',?,'{}','succeeded')")
                .bind(context.run_id).bind(session_id).bind(workspace_id)
                .bind(context.run_id).bind(context.run_id.to_string()).bind(context.run_id)
                .bind(worktree.to_str().unwrap()).execute(&pool).await.unwrap();
            if !include_manifest {
                sqlx::query("ALTER TABLE workspace_repos RENAME TO unavailable_workspace_repos")
                    .execute(&pool)
                    .await
                    .unwrap();
                assert!(
                    complete_coding_run(&store, &context, include_manifest)
                        .await
                        .is_err()
                );
                assert!(store.source_publication(context.run_id).unwrap().is_none());
                assert_eq!(
                    git_command(&worktree, &["rev-parse", "HEAD"]),
                    context.base_commit
                );
                sqlx::query("ALTER TABLE unavailable_workspace_repos RENAME TO workspace_repos")
                    .execute(&pool)
                    .await
                    .unwrap();
            }

            // Force a failure after freezing the message but before the Git commit.
            std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(
                complete_coding_run(&store, &context, include_manifest)
                    .await
                    .is_err()
            );
            let frozen = store.source_publication(context.run_id).unwrap().unwrap();
            assert_eq!(frozen.manifest.semantics, semantics);
            assert_eq!(std::fs::read(&context.draft_path).unwrap(), draft);
            let expected_subject: String = format!("{leading} file.txt beyond the subject")
                .chars()
                .take(200)
                .collect();
            let frozen_message = frozen.commit_message.unwrap();
            assert_eq!(frozen_message.lines().next().unwrap(), expected_subject);
            for root in [
                registered.to_string(),
                worktree_root.to_string(),
                workspace_root.to_string(),
            ] {
                assert!(!frozen_message.contains(&root));
            }
            std::fs::remove_file(&hook).unwrap();
            // Root resolution must not be needed to retry an already frozen message.
            Workspace::update_container_ref(&pool, workspace_id, "/dummy/changed-location")
                .await
                .unwrap();
            sqlx::query("ALTER TABLE workspace_repos RENAME TO unavailable_workspace_repos")
                .execute(&pool)
                .await
                .unwrap();
            assert!(store.source_git_paths(&context).await.is_err());
            assert_eq!(
                complete_successful_coding_runs(
                    &pool,
                    &store,
                    workspace_id,
                    None,
                    !include_manifest
                )
                .await
                .unwrap()
                .as_deref(),
                Some(expected_subject.as_str())
            );
            sqlx::query("ALTER TABLE unavailable_workspace_repos RENAME TO workspace_repos")
                .execute(&pool)
                .await
                .unwrap();
            let event = store.event(context.run_id).await.unwrap().unwrap();
            assert_eq!(event.semantics, semantics);
            assert_eq!(
                event.source_commit,
                git_command(&worktree, &["rev-parse", "HEAD"])
            );
            assert_eq!(
                git_command(&worktree, &["log", "-1", "--format=%B"]),
                frozen_message
            );

            let expected_trailer = format!("LVK-Memory-Source: {}", context.run_id);
            assert!(frozen_message.ends_with(&expected_trailer));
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
                    assert!(frozen_message.contains(expected), "missing {expected}");
                }
            } else {
                assert_eq!(
                    frozen_message,
                    format!("{expected_subject}\n\n{expected_trailer}")
                );
            }
            Workspace::update_container_ref(&pool, workspace_id, &workspace_root.to_string())
                .await
                .unwrap();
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
        // A stale diagnostic from an older server must not keep blocking retries.
        store
            .record_coding_result(&context, Some("Missing semantic draft".into()))
            .await
            .unwrap();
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
        // Replayed completion returns the same immutable evidence.
        assert_eq!(
            complete_coding_run(&store, &context, false).await.unwrap(),
            Some(event.clone())
        );
        assert!(store.coding_errors().await.unwrap().is_empty());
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
            assert_eq!(
                complete_coding_run(&store, &context, false).await.unwrap(),
                Some(event)
            );
            assert!(store.coding_errors().await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn direct_folder_on_target_branch_cannot_hide_committed_wiki_edits() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        repository(&root);
        let persistent = temp.path().join("persistent");
        std::fs::create_dir(&persistent).unwrap();
        let store = RepositoryMemoryStore::at_artifacts(&persistent).unwrap();
        let context = run(&store, &root);
        std::fs::write(root.join("openwiki/index.md"), "unexpected edit").unwrap();
        git_command(&root, &["commit", "-am", "unexpected wiki change"]);
        assert!(complete_coding_run(&store, &context, false).await.is_err());
        assert!(store.events().await.unwrap().is_empty());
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
    async fn no_change_checkpoint_does_not_capture_a_later_task_and_wiki_rename_is_rejected() {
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
        assert!(
            complete_coding_run(&store, &a, false)
                .await
                .unwrap()
                .is_none()
        );
        let b = run(&store, &root);
        git_command(&root, &["mv", "openwiki/index.md", "moved.md"]);
        assert!(
            complete_coding_run(&store, &b, false)
                .await
                .unwrap_err()
                .to_string()
                .contains("canonical openwiki")
        );
        assert_eq!(
            GitService::new().get_head_info(&root).unwrap().oid,
            b.base_commit
        );
        assert!(root.join("moved.md").exists());
    }
    #[tokio::test]
    async fn source_commit_outbox_crash_replays_frozen_semantics_not_a_later_task() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        repository(&root);
        git_command(&root, &["checkout", "-b", "feature"]);
        let store = RepositoryMemoryStore::at_artifacts(temp.path()).unwrap();
        let context = run(&store, &root);
        std::fs::write(root.join("source.txt"), "first task\n").unwrap();
        let publication = SourcePublication {
            commit_message: None,
            manifest: ChangeManifest {
                version: 1,
                event_id: context.run_id,
                repository_id: context.repository_id,
                workspace_id: context.workspace_id,
                task_id: context.task_id,
                created_at: context.created_at,
                base_commit: context.base_commit.clone(),
                source_commit: context.base_commit.clone(),
                target_branch: Some("main".into()),
                changed_paths: vec!["source.txt".into()],
                semantics: SemanticChanges {
                    goal: "first task only".into(),
                    summary: "fix: first task".into(),
                    ..Default::default()
                },
            },
            staged_tree: GitService::new().stage_source_snapshot(&root).unwrap(),
        };
        store.save_source_publication(&publication).unwrap();
        GitService::new()
            .commit_staged_snapshot(
                &root,
                &format!("fix: first task\n\nLVK-Memory-Source: {}", context.run_id),
                &context.base_commit,
                &publication.staged_tree,
            )
            .unwrap();
        let first_commit = git_command(&root, &["rev-parse", "HEAD"]);
        // Fail the DB acknowledgement after the Git commit exists. All files
        // and DB connections below belong exclusively to this temporary fixture.
        store.state().await.unwrap();
        let pool = sqlx::SqlitePool::connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(temp.path().join("memory-fixture.sqlite")),
        )
        .await
        .unwrap();
        sqlx::query("CREATE TRIGGER fail_manifest BEFORE INSERT ON repository_change_manifests BEGIN SELECT RAISE(ABORT,'simulated DB save failure'); END")
            .execute(&pool).await.unwrap();
        assert!(complete_coding_run(&store, &context, true).await.is_err());
        assert!(store.event(context.run_id).await.unwrap().is_none());
        assert!(
            store.source_publication(context.run_id).unwrap().is_some(),
            "DB failure must retain the recovery snapshot"
        );
        assert_eq!(git_command(&root, &["rev-parse", "HEAD"]), first_commit);
        sqlx::query("DROP TRIGGER fail_manifest")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
        drop(store);
        let store = RepositoryMemoryStore::at_artifacts(temp.path()).unwrap();
        assert!(!temp.path().join("knowledge/events").exists());
        // Server died after Git, before publishing its event. Another task then
        // committed and the mutable draft was overwritten. Recovery must not
        // derive either source or semantics from that new task.
        std::fs::write(root.join("second.txt"), "second task\n").unwrap();
        git_command(&root, &["add", "second.txt"]);
        git_command(&root, &["commit", "-m", "second task"]);
        let second_commit = git_command(&root, &["rev-parse", "HEAD"]);
        std::fs::write(&context.draft_path, "not even valid JSON").unwrap();
        let event = complete_coding_run(&store, &context, true)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event.source_commit, first_commit);
        assert_eq!(event.changed_paths, vec!["source.txt"]);
        assert_eq!(event.semantics.summary, "fix: first task");
        assert!(store.source_publication(context.run_id).unwrap().is_none());
        assert!(store.run(context.run_id).await.unwrap().is_some());
        assert_eq!(event.created_at, context.created_at);
        assert_eq!(git_command(&root, &["rev-parse", "HEAD"]), second_commit);
        assert_eq!(
            complete_coding_run(&store, &context, true).await.unwrap(),
            Some(event)
        );
        assert_eq!(store.events().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn source_publication_retry_commits_only_frozen_index_and_keeps_later_edits() {
        for include_manifest in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("repo");
            repository(&root);
            git_command(&root, &["checkout", "-b", "feature"]);
            let store = RepositoryMemoryStore::at_artifacts(temp.path()).unwrap();
            let context = run(&store, &root);
            std::fs::write(root.join("source.txt"), "frozen result\n").unwrap();
            let mut publication = SourcePublication {
                commit_message: None,
                manifest: ChangeManifest {
                    version: 1,
                    event_id: context.run_id,
                    repository_id: context.repository_id,
                    workspace_id: context.workspace_id,
                    task_id: context.task_id,
                    created_at: context.created_at,
                    base_commit: context.base_commit.clone(),
                    source_commit: context.base_commit.clone(),
                    target_branch: Some("main".into()),
                    changed_paths: vec!["source.txt".into()],
                    semantics: SemanticChanges {
                        summary: format!("fix: frozen result at {}/source.txt", root.display()),
                        ..Default::default()
                    },
                },
                staged_tree: GitService::new().stage_source_snapshot(&root).unwrap(),
            };
            let message = publication.manifest.semantics.source_commit_message(
                context.run_id,
                include_manifest,
                &GitRecordPaths::default(),
            );
            publication.commit_message = Some(message.clone());
            store.save_source_publication(&publication).unwrap();
            // Crash before Git commit; later unstaged changes are deliberately not
            // swept into the completion commit when the checkpoint is replayed.
            std::fs::write(root.join("source.txt"), "later unstaged edit\n").unwrap();
            std::fs::write(root.join("next.txt"), "later untracked edit\n").unwrap();
            let event = complete_coding_run(&store, &context, !include_manifest)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                git_command(
                    &root,
                    &["show", &format!("{}:source.txt", event.source_commit)]
                ),
                "frozen result"
            );
            assert_eq!(
                std::fs::read_to_string(root.join("source.txt")).unwrap(),
                "later unstaged edit\n"
            );
            assert!(root.join("next.txt").is_file());
            assert!(!git_command(&root, &["status", "--porcelain"]).is_empty());
            assert_eq!(git_command(&root, &["log", "-1", "--format=%B"]), message);
            assert_eq!(
                store.event(context.run_id).await.unwrap(),
                Some(event.clone())
            );
            // Replay after Git/event publication also keeps SHA and message unchanged.
            assert_eq!(
                complete_coding_run(&store, &context, include_manifest)
                    .await
                    .unwrap(),
                Some(event)
            );
        }
    }

    #[tokio::test]
    async fn follow_up_recovers_prior_completion_before_new_source_changes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        repository(&root);
        git_command(&root, &["checkout", "-b", "feature"]);
        let store = RepositoryMemoryStore::at_artifacts(temp.path()).unwrap();
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        // Workspace-kind guards read the real Workspace model. Keep only the
        // agent status feed minimal; all Workspace columns come from migrations.
        db::run_migrations(&pool).await.unwrap();
        sqlx::query("DROP TABLE agent_runs")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE agent_runs (id BLOB PRIMARY KEY, workspace_id BLOB NOT NULL, status TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        let first = run(&store, &root);
        Workspace::create(
            &pool,
            &db::models::workspace::CreateWorkspace {
                branch: "feature".into(),
                name: None,
            },
            first.workspace_id,
        )
        .await
        .unwrap();
        let unrelated_workspace = run(&store, &root);
        let mut failed = run(&store, &root);
        failed.workspace_id = first.workspace_id;
        for (run, status) in [
            (&first, "succeeded"),
            (&unrelated_workspace, "succeeded"),
            (&failed, "failed"),
        ] {
            store.save_run(run).await.unwrap();
            sqlx::query("INSERT INTO agent_runs VALUES (?, ?, ?)")
                .bind(run.run_id)
                .bind(run.workspace_id)
                .bind(status)
                .execute(&pool)
                .await
                .unwrap();
        }
        std::fs::write(root.join("first.txt"), "first result").unwrap();
        let next = Uuid::new_v4();
        std::fs::write(&first.draft_path, "invalid JSON").unwrap();
        // The previous source is checkpointed before a new host can edit it,
        // even when that previous host supplied an invalid semantic draft.
        complete_successful_coding_runs(&pool, &store, first.workspace_id, Some(next), false)
            .await
            .unwrap();
        let first_event = store.event(first.run_id).await.unwrap().unwrap();
        assert_eq!(first_event.changed_paths, vec!["first.txt"]);
        assert!(
            store
                .event(unrelated_workspace.run_id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(store.event(failed.run_id).await.unwrap().is_none());
        assert!(!store.completed_without_change(failed.run_id).await.unwrap());
        assert!(store.coding_errors().await.unwrap().is_empty());

        let mut second = run(&store, &root);
        second.run_id = next;
        second.workspace_id = first.workspace_id;
        second.draft_path = store.draft_path(next);
        store.save_run(&second).await.unwrap();
        sqlx::query("INSERT INTO agent_runs VALUES (?, ?, 'succeeded')")
            .bind(next)
            .bind(second.workspace_id)
            .execute(&pool)
            .await
            .unwrap();
        std::fs::write(root.join("second.txt"), "second result").unwrap();
        complete_successful_coding_runs(&pool, &store, first.workspace_id, Some(next), false)
            .await
            .unwrap();
        assert!(
            store.event(next).await.unwrap().is_none(),
            "incoming run must be excluded"
        );
        std::fs::write(
            &second.draft_path,
            serde_json::to_vec(&SemanticChanges {
                summary: "feat: second".into(),
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            complete_successful_coding_runs(&pool, &store, first.workspace_id, None, false)
                .await
                .unwrap(),
            Some("feat: second".into())
        );
        assert_eq!(store.event(first.run_id).await.unwrap(), Some(first_event));
        assert_eq!(
            store.event(next).await.unwrap().unwrap().changed_paths,
            vec!["second.txt"]
        );
        assert_eq!(store.events().await.unwrap().len(), 2);
        let mut unchanged = run(&store, &root);
        unchanged.workspace_id = first.workspace_id;
        store.save_run(&unchanged).await.unwrap();
        sqlx::query("INSERT INTO agent_runs VALUES (?, ?, 'succeeded')")
            .bind(unchanged.run_id)
            .bind(unchanged.workspace_id)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            complete_successful_coding_runs(&pool, &store, first.workspace_id, None, false)
                .await
                .unwrap(),
            Some("feat: second".into())
        );
        assert!(
            store
                .completed_without_change(unchanged.run_id)
                .await
                .unwrap()
        );
    }

    #[test]
    fn wiki_guard_is_precise() {
        assert!(canonical_wiki_path("openwiki/a.md"));
        assert!(canonical_wiki_path("openwiki"));
        assert!(!canonical_wiki_path("src/openwiki.rs"));
        assert!(!canonical_wiki_path("openwiki-example/a.md"));
    }
}
