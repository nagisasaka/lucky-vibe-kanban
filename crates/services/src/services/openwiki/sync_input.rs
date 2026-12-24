//! One immutable batch of hints for an explicit Wiki sync.
use std::path::PathBuf;

use anyhow::{Context, ensure};
use sha2::{Digest, Sha256};
use utils::{
    change_manifest::ChangeManifest,
    path::{managed_directory, open_regular, reject_symlinks},
    repository_wiki::{DocumentationState, RepositoryWikiOperation, RepositoryWikiSyncScope},
};
use uuid::Uuid;

fn path(workspace: Uuid) -> PathBuf {
    utils::path::get_vibe_kanban_temp_dir_uninitialized()
        .join("tmp/openwiki-sync")
        .join(workspace.to_string())
        .join("manifests.json")
}
fn digest(
    repo: Uuid,
    workspace: Uuid,
    source: &str,
    target: &str,
    scope: &RepositoryWikiSyncScope,
) -> anyhow::Result<Sha256> {
    Ok(Sha256::new().chain_update(serde_json::to_vec(&(
        repo, workspace, source, target, scope,
    ))?))
}
pub fn prepare(
    repo: Uuid,
    workspace: Uuid,
    source: &str,
    target: &str,
    events: &[ChangeManifest],
    scope: &RepositoryWikiSyncScope,
) -> anyhow::Result<String> {
    let mut hash = digest(repo, workspace, source, target, scope)?;
    for event in events {
        ensure!(
            event.repository_id == repo,
            "Foreign repository Change Manifest"
        );
        event.validate()?;
    }
    if !events.is_empty() {
        use std::io::Write;
        let path = path(workspace);
        let dir = path.parent().unwrap();
        managed_directory(dir)?;
        let bytes = serde_json::to_vec(events)?;
        ensure!(
            bytes.len() <= 128 * 1024 * events.len(),
            "Sync input too large"
        );
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        temp.write_all(&bytes)?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(path)?;
        hash.update(bytes);
    }
    Ok(format!("{:x}", hash.finalize()))
}
pub fn validated_paths(repo: Uuid, state: &DocumentationState) -> anyhow::Result<Vec<PathBuf>> {
    if state.active_operation != RepositoryWikiOperation::Sync {
        return Ok(vec![]);
    }
    let expected = state
        .active_sync_input_digest
        .as_ref()
        .context("Sync digest missing")?;
    let workspace = state
        .maintenance_workspace_id
        .context("Sync owner missing")?;
    let mut hash = digest(
        repo,
        workspace,
        state
            .active_source_commit
            .as_deref()
            .context("Sync source missing")?,
        state
            .target_branch
            .as_deref()
            .context("Sync target missing")?,
        &state.active_sync_scope,
    )?;
    if format!("{:x}", hash.clone().finalize()) == *expected {
        return Ok(vec![]);
    }
    let file = path(workspace);
    std::io::copy(&mut open_regular(&file)?, &mut hash)?;
    ensure!(
        format!("{:x}", hash.finalize()) == *expected,
        "Sync input or maintenance identity changed"
    );
    Ok(vec![file])
}
pub fn cleanup(workspace: Uuid) -> std::io::Result<()> {
    let file = path(workspace);
    let dir = file.parent().unwrap();
    reject_symlinks(dir)?;
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}
#[cfg(test)]
mod tests {
    use utils::change_manifest::SemanticChanges;

    use super::*;

    #[test]
    fn batch_is_complete_bound_and_frozen() {
        let repository = Uuid::new_v4();
        let workspace = Uuid::new_v4();
        let events: Vec<_> = (0..750)
            .map(|i| ChangeManifest {
                version: 1,
                repository_id: repository,
                workspace_id: Uuid::new_v4(),
                event_id: Uuid::new_v4(),
                task_id: None,
                created_at: chrono::Utc::now(),
                base_commit: "a".repeat(40),
                source_commit: "b".repeat(40),
                target_branch: Some("feature".into()),
                changed_paths: vec!["src/service.rs".into()],
                semantics: SemanticChanges {
                    goal: "intent".into(),
                    summary: "Semantic change".into(),
                    decisions: vec![utils::change_manifest::ManifestDecision {
                        decision: if i == 0 {
                            "a".repeat(20_000)
                        } else {
                            format!("判断 {i}")
                        },
                        rationale: None,
                    }],
                    ..Default::default()
                },
            })
            .collect();
        let current = Uuid::new_v4();
        prepare(
            repository,
            current,
            &"c".repeat(40),
            "target",
            &[],
            &RepositoryWikiSyncScope::CurrentSource,
        )
        .unwrap();
        assert!(!path(current).exists());
        let sha = prepare(
            repository,
            workspace,
            &"c".repeat(40),
            "target",
            &events,
            &RepositoryWikiSyncScope::SinceCommit {
                base_commit: "a".repeat(40),
            },
        )
        .unwrap();
        let mut state = DocumentationState {
            active_operation: RepositoryWikiOperation::Sync,
            maintenance_workspace_id: Some(workspace),
            active_source_commit: Some("c".repeat(40)),
            target_branch: Some("target".into()),
            active_sync_input_digest: Some(sha),
            active_sync_scope: RepositoryWikiSyncScope::SinceCommit {
                base_commit: "a".repeat(40),
            },
            ..Default::default()
        };
        let paths = validated_paths(repository, &state).unwrap();
        assert_eq!(paths.len(), 1);
        let batch = std::fs::read(&paths[0]).unwrap();
        assert!(batch.len() > 128 * 1024);
        assert_eq!(
            serde_json::from_slice::<Vec<ChangeManifest>>(&batch).unwrap(),
            events
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(paths[0].metadata().unwrap().permissions().mode() & 0o077, 0);
        }
        assert!(validated_paths(Uuid::new_v4(), &state).is_err());
        state.active_sync_scope = RepositoryWikiSyncScope::CurrentSource;
        assert!(validated_paths(repository, &state).is_err());
        state.active_sync_scope = RepositoryWikiSyncScope::SinceCommit {
            base_commit: "a".repeat(40),
        };
        state.active_source_commit = Some("b".repeat(40));
        assert!(validated_paths(repository, &state).is_err());
        state.active_source_commit = Some("c".repeat(40));
        std::fs::write(path(workspace), b"tampered").unwrap();
        assert!(validated_paths(repository, &state).is_err());

        cleanup(workspace).unwrap();
        assert!(!path(workspace).exists());
        assert!(validated_paths(repository, &state).is_err());
    }
}
