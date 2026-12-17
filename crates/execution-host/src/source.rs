//! The coding host freezes Git evidence before changing HEAD. Only Main publishes the DB event.
use std::path::Path;

use anyhow::bail;
use git::GitService;
use utils::{
    git_record_paths::GitRecordPaths,
    repository_memory::{
        ChangeManifest, RepositoryMemoryRun, RepositoryMemoryStore, SemanticChanges,
        SourcePublication,
    },
};

pub fn checkpoint(
    store: &RepositoryMemoryStore,
    run: &RepositoryMemoryRun,
    include_manifest: bool,
    base_ref: &str,
    record_paths: &GitRecordPaths,
) -> anyhow::Result<Option<ChangeManifest>> {
    if !run.finalize_source {
        return Ok(None);
    }
    if let Some(publication) = store.source_publication(run.run_id)? {
        return finish_source_publication(run, publication).map(Some);
    }
    let git = GitService::new();
    let head = git.get_head_info(&run.repository_path)?;
    let branch_base = git.get_fork_point(&run.repository_path, base_ref, &head.oid)?;
    let effective_base = if head.branch != run.target_branch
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
        .collect();
    paths.sort();
    if paths.is_empty() {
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

    let publication = SourcePublication {
        commit_message: Some(event.semantics.source_commit_message(
            run.run_id,
            include_manifest,
            record_paths,
        )),
        manifest: event,
        staged_tree: git.stage_source_snapshot(&run.repository_path)?,
    };
    // This record precedes Git mutation; after a crash, no mutable draft or
    // later worktree diff participates in identifying the old task's result.
    store.save_source_publication(&publication)?;
    finish_source_publication(run, publication).map(Some)
}

pub fn git_text(root: &Path, args: &[&str]) -> anyhow::Result<String> {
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

fn finish_source_publication(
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

    Ok(event)
}
