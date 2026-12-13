//! Sync exposes one ordered JSON array of frozen Change Manifests.
//! Earlier Syncs keep their original numbered files and digests.
use std::path::PathBuf;

use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use utils::repository_memory::{
    ChangeManifest, RepositoryMemoryState, RepositoryMemoryStore, RepositoryWikiSyncScope,
};
use uuid::Uuid;

#[derive(Debug, Serialize, Deserialize)]
struct InputManifest {
    version: u32,
    repository_id: Uuid,
    maintenance_workspace_id: Uuid,
    source_commit: String,
    target_branch: String,
    event_ids: Vec<Uuid>,
    #[serde(default)]
    scope: RepositoryWikiSyncScope,
    /// Chunk numbers are their positions, never agent-controlled paths.
    chunks: Vec<String>,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn prepare(
    store: &RepositoryMemoryStore,
    repository_id: Uuid,
    workspace_id: Uuid,
    source: &str,
    target: &str,
    events: &[ChangeManifest],
    scope: &RepositoryWikiSyncScope,
) -> anyhow::Result<String> {
    let mut manifest = InputManifest {
        version: 1,
        repository_id,
        maintenance_workspace_id: workspace_id,
        source_commit: source.into(),
        target_branch: target.into(),
        event_ids: events.iter().map(|event| event.event_id).collect(),
        chunks: vec![],
        scope: scope.clone(),
    };
    for event in events {
        ensure!(
            event.repository_id == repository_id,
            "Foreign repository Change Manifest"
        );
        event.validate()?;
    }
    if !events.is_empty() {
        store.save_sync_batch(workspace_id, events)?;
        manifest.chunks.push(digest(&store.read_sync_chunk(
            workspace_id,
            0,
            events.len(),
        )?));
    }
    store.save_sync_input(workspace_id, None, &manifest)?;
    Ok(digest(&store.read_sync_input(workspace_id, None)?))
}

/// The host derives each path from the same identity and index it verified.
/// No file paths from the input manifest or agent are accepted.
pub fn validated_paths(
    store: &RepositoryMemoryStore,
    repository_id: Uuid,
    state: &RepositoryMemoryState,
) -> anyhow::Result<Vec<PathBuf>> {
    let Some(expected) = &state.active_sync_input_digest else {
        // Backward-compatible in-flight Sync has hints in its immutable request.
        return Ok(Vec::new());
    };
    let workspace = state
        .maintenance_workspace_id
        .context("Sync input owner missing")?;
    let bytes = store.read_sync_input(workspace, None)?;
    ensure!(&digest(&bytes) == expected, "Sync input manifest changed");
    let manifest: InputManifest = serde_json::from_slice(&bytes)?;
    ensure!(
        manifest.version == 1
            && manifest.repository_id == repository_id
            && manifest.maintenance_workspace_id == workspace
            && Some(manifest.source_commit.as_str()) == state.active_source_commit.as_deref()
            && Some(manifest.target_branch.as_str()) == state.target_branch.as_deref()
            && manifest.scope == state.active_sync_scope,
        "Sync input identity does not match maintenance ownership"
    );
    let mut paths = Vec::with_capacity(manifest.chunks.len());
    for (index, sha) in manifest.chunks.iter().enumerate() {
        let number = u32::try_from(index)?;
        let count = if manifest.chunks.len() == 1 {
            manifest.event_ids.len()
        } else {
            1
        };
        ensure!(
            digest(&store.read_sync_chunk(workspace, number, count)?) == *sha,
            "Sync input chunk {index} changed"
        );
        paths.push(store.sync_input_path(workspace, Some(number)));
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use utils::repository_memory::SemanticChanges;

    use super::*;

    #[test]
    fn batch_is_complete_bound_and_frozen() {
        let temp = tempfile::tempdir().unwrap();
        let store = RepositoryMemoryStore::at_artifacts(temp.path()).unwrap();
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
                    decisions: vec![utils::repository_memory::MemoryDecision {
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
            &store,
            repository,
            current,
            &"c".repeat(40),
            "target",
            &[],
            &RepositoryWikiSyncScope::CurrentSource,
        )
        .unwrap();
        let input: InputManifest =
            serde_json::from_slice(&store.read_sync_input(current, None).unwrap()).unwrap();
        assert!(input.event_ids.is_empty() && input.chunks.is_empty());

        let sha = prepare(
            &store,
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
        let mut state = RepositoryMemoryState {
            maintenance_workspace_id: Some(workspace),
            active_source_commit: Some("c".repeat(40)),
            target_branch: Some("target".into()),
            active_sync_input_digest: Some(sha),
            active_sync_scope: RepositoryWikiSyncScope::SinceCommit {
                base_commit: "a".repeat(40),
            },
            ..Default::default()
        };
        let paths = validated_paths(&store, repository, &state).unwrap();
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
        let bytes = store.read_sync_input(workspace, None).unwrap();
        let manifest: InputManifest = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(manifest.chunks.len(), 1);
        assert!(validated_paths(&store, Uuid::new_v4(), &state).is_err());
        state.active_sync_scope = RepositoryWikiSyncScope::CurrentSource;
        assert!(validated_paths(&store, repository, &state).is_err());
        state.active_sync_scope = RepositoryWikiSyncScope::SinceCommit {
            base_commit: "a".repeat(40),
        };
        state.active_source_commit = Some("b".repeat(40));
        assert!(validated_paths(&store, repository, &state).is_err());
        state.active_source_commit = Some("c".repeat(40));
        std::fs::write(store.sync_input_path(workspace, Some(0)), b"tampered").unwrap();
        assert!(validated_paths(&store, repository, &state).is_err());

        // Existing in-flight records still reference one immutable file per event.
        let old = Uuid::new_v4();
        let mut legacy = InputManifest {
            maintenance_workspace_id: old,
            chunks: vec![],
            ..manifest
        };
        legacy.event_ids.truncate(2);
        for (i, event) in events[..2].iter().enumerate() {
            let index = Some(i as u32);
            store
                .save_sync_input(old, index, &serde_json::json!({"change_manifest":event}))
                .unwrap();
            legacy
                .chunks
                .push(digest(&store.read_sync_input(old, index).unwrap()));
        }
        store.save_sync_input(old, None, &legacy).unwrap();
        state.maintenance_workspace_id = Some(old);
        state.active_sync_input_digest = Some(digest(&store.read_sync_input(old, None).unwrap()));
        assert_eq!(
            validated_paths(&store, repository, &state).unwrap().len(),
            2
        );
    }

    #[test]
    fn manual_sync_empty_input_and_missing_file_are_distinct() {
        let temp = tempfile::tempdir().unwrap();
        let store = RepositoryMemoryStore::at_artifacts(temp.path()).unwrap();
        let repo = Uuid::new_v4();
        let workspace = Uuid::new_v4();
        let sha = prepare(
            &store,
            repo,
            workspace,
            &"a".repeat(40),
            "main",
            &[],
            &RepositoryWikiSyncScope::CurrentSource,
        )
        .unwrap();
        let mut state = RepositoryMemoryState {
            maintenance_workspace_id: Some(workspace),
            active_source_commit: Some("a".repeat(40)),
            target_branch: Some("main".into()),
            active_sync_input_digest: Some(sha),
            active_sync_scope: RepositoryWikiSyncScope::CurrentSource,
            ..Default::default()
        };
        assert!(validated_paths(&store, repo, &state).unwrap().is_empty());
        state.maintenance_workspace_id = Some(Uuid::new_v4());
        assert!(validated_paths(&store, repo, &state).is_err());
    }
}
