//! The execution host commits once. Main stores optional evidence for the resulting commit.
use anyhow::Context;
use git::{GitCli, GitService, GitServiceError};
use utils::{
    git_record_paths::GitRecordPaths,
    repository_memory::{
        ChangeManifest, RepositoryMemoryRun, RepositoryMemoryStore, SemanticChanges, SourceWarning,
    },
};

pub fn checkpoint(
    store: &RepositoryMemoryStore,
    run: &RepositoryMemoryRun,
    include_manifest: bool,
    base_ref: &str,
    record_paths: &GitRecordPaths,
) -> Result<Option<ChangeManifest>, SourceWarning> {
    if !run.finalize_source {
        return Ok(None);
    }
    // Preserve unusable drafts for inspection, but do not require the coding
    // host to repair an artifact before that host is allowed to run again.
    let (draft, problem) = match store.read_draft(run.run_id) {
        Ok(Some(draft)) => (Some(draft), None),
        Ok(None) => (None, Some("missing")),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            tracing::warn!(run_id = %run.run_id, %error, "Invalid semantic draft preserved");
            (None, Some("invalid"))
        }
        Err(_) => {
            return Err(SourceWarning::Commit(
                "変更意図の下書きを読み取れませんでした".into(),
            ));
        }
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

    let message = semantics.source_commit_message(run.run_id, include_manifest, record_paths);
    GitService::new()
        .commit(&run.repository_path, &message)
        .map_err(|error| {
            let reason = match error {
                GitServiceError::CommitIdentity(_) => "Git のコミット作成者設定を確認してください",
                GitServiceError::InvalidRepository(ref msg) if msg.starts_with("git status") => {
                    "git status に失敗しました"
                }
                GitServiceError::InvalidRepository(ref msg) if msg.starts_with("git add") => {
                    "git add に失敗しました"
                }
                _ => "git commit に失敗しました。Git hook の拒否などを確認してください",
            };
            SourceWarning::Commit(reason.into())
        })?;
    manifest(run, base_ref, semantics).map_err(|error| SourceWarning::Manifest(error.to_string()))
}

fn manifest(
    run: &RepositoryMemoryRun,
    base_ref: &str,
    semantics: SemanticChanges,
) -> anyhow::Result<Option<ChangeManifest>> {
    let git = GitService::new();
    let head = git
        .get_head_info(&run.repository_path)
        .context("HEAD の取得に失敗しました")?;
    let branch_base = git
        .get_fork_point(&run.repository_path, base_ref, &head.oid)
        .context("分岐点の取得に失敗しました")?;
    let effective_base = if head.branch != run.target_branch
        && git
            .is_ancestor(&run.repository_path, &run.base_commit, &branch_base)
            .context("分岐点の照合に失敗しました")?
    {
        // Rebase/merge may have incorporated upstream source and Wiki since
        // launch. Attribute only this workspace's remaining branch changes.
        branch_base
    } else if git
        .is_ancestor(&run.repository_path, &run.base_commit, &head.oid)
        .context("開始コミットの照合に失敗しました")?
    {
        run.base_commit.clone()
    } else {
        branch_base
    };
    let paths = GitCli::new()
        .committed_paths(&run.repository_path, &effective_base, &head.oid)
        .context("変更パスの取得に失敗しました")?;
    if paths.is_empty() {
        return Ok(None);
    }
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
    event.validate().context("Manifest の検証に失敗しました")?;
    Ok(Some(event))
}
