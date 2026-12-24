//! The execution host commits once. Main stores optional evidence for the resulting commit.
use std::path::Path;

use anyhow::Context;
use git::{GitCli, GitService, GitServiceError};
use utils::{
    change_manifest::{self, ChangeManifest, RepoStart, SemanticChanges, SourceWarning},
    git_record_paths::GitRecordPaths,
};
use uuid::Uuid;

#[allow(clippy::too_many_arguments)]
pub fn checkpoint(
    run_id: Uuid,
    workspace_id: Uuid,
    issue: Option<Uuid>,
    repository_id: Uuid,
    start: &RepoStart,
    root: &Path,
    drafts: &Path,
    include_manifest: bool,
    base_ref: &str,
    record_paths: &GitRecordPaths,
) -> Result<Option<ChangeManifest>, SourceWarning> {
    let draft_path = change_manifest::draft_path(drafts, repository_id);
    let (draft, problem) = match change_manifest::take_draft(&draft_path) {
        Ok(Some(draft)) => (Some(draft), None),
        Ok(None) => (None, Some("missing")),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            tracing::warn!(run_id = %run_id, %error, "Invalid semantic draft");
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
            run_id = %run_id, draft_path = %draft_path.display(), problem,
            "Source checkpoint lacks valid semantic evidence"
        );
        SemanticChanges {
            goal: "Task intent was not recorded by the coding host.".into(),
            summary: format!("Checkpoint source changes (semantic draft {problem})"),
            unresolved_questions: vec![format!(
                "Coding run {} has a {problem} semantic draft. This host-generated checkpoint records Git changes only; task intent, change rationale and test results are unknown. Review the source before relying on this event as semantic evidence.",
                run_id
            )],
            ..Default::default()
        }
    });

    let message = semantics.source_commit_message(include_manifest, record_paths);
    GitService::new().commit(root, &message).map_err(|error| {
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
    let manifest = || -> anyhow::Result<Option<ChangeManifest>> {
        let git = GitService::new();
        let head = git
            .get_head_info(root)
            .context("HEAD の取得に失敗しました")?;
        let branch_base = git
            .get_fork_point(root, base_ref, &head.oid)
            .context("分岐点の取得に失敗しました")?;
        let effective_base = if head.branch != start.target_branch
            && git
                .is_ancestor(root, &start.head, &branch_base)
                .context("分岐点の照合に失敗しました")?
        {
            // Rebase/merge may have incorporated upstream source and Wiki since
            // launch. Attribute only this workspace's remaining branch changes.
            branch_base
        } else if git
            .is_ancestor(root, &start.head, &head.oid)
            .context("開始コミットの照合に失敗しました")?
        {
            start.head.clone()
        } else {
            branch_base
        };
        let paths = GitCli::new()
            .committed_paths(root, &effective_base, &head.oid)
            .context("変更パスの取得に失敗しました")?;
        if paths.is_empty() {
            return Ok(None);
        }
        let event = ChangeManifest {
            version: 1,
            event_id: run_id,
            repository_id,
            workspace_id,
            task_id: issue,
            created_at: chrono::Utc::now(),
            base_commit: effective_base,
            source_commit: head.oid,
            target_branch: Some(start.target_branch.clone()),
            changed_paths: paths,
            semantics,
        };
        event.validate().context("Manifest の検証に失敗しました")?;
        Ok(Some(event))
    };
    manifest().map_err(|error| SourceWarning::Manifest(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_updates_are_not_part_of_the_attempt() {
        for operation in ["rebase", "merge"] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let git = |args: &[&str]| GitCli::new().git(root, args).unwrap().trim().to_string();
            git(&["init", "-b", "main"]);
            git(&["config", "user.name", "Fixture"]);
            git(&["config", "user.email", "fixture@example.invalid"]);
            git(&["commit", "--allow-empty", "-m", "base"]);
            let start = RepoStart {
                head: git(&["rev-parse", "HEAD"]),
                target_branch: "main".into(),
            };
            git(&["checkout", "-b", "task"]);
            std::fs::write(root.join("feature"), "work").unwrap();
            git(&["add", "feature"]);
            git(&["commit", "-m", "work"]);
            git(&["checkout", "main"]);
            std::fs::write(root.join("upstream"), "published").unwrap();
            git(&["add", "upstream"]);
            git(&["commit", "-m", "upstream"]);
            let published = git(&["rev-parse", "HEAD"]);
            git(&["checkout", "task"]);
            git(&[operation, "main"]);
            let run = Uuid::new_v4();
            let repo = Uuid::new_v4();
            let drafts = tempfile::tempdir().unwrap();
            let draft = change_manifest::draft_path(drafts.path(), repo);
            std::fs::write(&draft, "invalid").unwrap();
            let event = checkpoint(
                run,
                Uuid::new_v4(),
                None,
                repo,
                &start,
                root,
                drafts.path(),
                false,
                "main",
                &GitRecordPaths::default(),
            )
            .unwrap()
            .unwrap();
            assert!(!draft.exists());
            assert_eq!(event.event_id, run);
            assert_eq!(event.base_commit, published);
            assert_eq!(event.changed_paths, ["feature"]);
        }
    }
}
