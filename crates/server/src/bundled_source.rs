//! Image-owned public reference source. No Project registration or host-path API.
use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
};

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub(crate) struct SourceInfo {
    pub path: PathBuf,
    pub build_revision: String,
    pub commit: String,
    pub history_scope: &'static str,
}

#[derive(Debug, Clone, Copy, thiserror::Error)]
pub(crate) enum SourceError {
    #[error("LVK build revision is unknown; matching bundled source unavailable")]
    UnknownRevision,
    #[error("Bundled LVK source is missing from this environment")]
    Missing,
    #[error("Bundled LVK source history is shallow")]
    Shallow,
    #[error("Bundled LVK source does not match binary build revision")]
    Mismatch,
    #[error("Bundled LVK source cannot be read")]
    Unreadable,
}

type SourceResult = Result<SourceInfo, SourceError>;

/// Validate once per server process; distribution validates the full repository.
/// Neither startup nor questions fetch from the network.
pub(crate) fn current() -> SourceResult {
    static SOURCE: OnceLock<SourceResult> = OnceLock::new();
    SOURCE
        .get_or_init(|| {
            let path = std::env::var_os("LVK_SOURCE_PATH")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/opt/lvk/source"));
            inspect(&path, env!("LVK_BUILD_REVISION"))
        })
        .clone()
}

fn inspect(path: &Path, revision: &str) -> SourceResult {
    if revision.len() != 40 || !revision.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(SourceError::UnknownRevision);
    }
    let expected = git2::Oid::from_str(revision).map_err(|_| SourceError::UnknownRevision)?;
    let path = path.canonicalize().map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => SourceError::Missing,
        _ => SourceError::Unreadable,
    })?;
    let repo = git2::Repository::open(&path).map_err(|_| SourceError::Unreadable)?;
    if repo.is_shallow() {
        return Err(SourceError::Shallow);
    }
    let head = repo
        .head()
        .and_then(|head| head.peel_to_commit())
        .map_err(|_| SourceError::Unreadable)?
        .id();
    if head != expected {
        return Err(SourceError::Mismatch);
    }
    Ok(SourceInfo {
        path,
        build_revision: revision.to_owned(),
        commit: head.to_string(),
        history_scope: "all ancestors of the distribution commit; no promise of all branches or tags",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_source_requires_matching_known_revision_and_complete_history() {
        let temp = tempfile::tempdir().unwrap();
        let revision = "0".repeat(40);
        assert!(matches!(
            inspect(&temp.path().join("absent"), &revision),
            Err(SourceError::Missing)
        ));
        assert!(matches!(
            inspect(temp.path(), &revision),
            Err(SourceError::Unreadable)
        ));
        let repo = git2::Repository::init(temp.path()).unwrap();
        assert!(matches!(
            inspect(temp.path(), &revision),
            Err(SourceError::Unreadable)
        ));
        let sig = git2::Signature::now("Fixture", "fixture@example.invalid").unwrap();
        std::fs::write(temp.path().join("guide.md"), "before\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("guide.md")).unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let first = repo
            .commit(
                Some("HEAD"),
                &sig,
                &sig,
                "Author explains the original problem",
                &tree,
                &[],
            )
            .unwrap();
        let parent = repo.find_commit(first).unwrap();
        let second = repo
            .commit(
                Some("HEAD"),
                &sig,
                &sig,
                "Current release",
                &tree,
                &[&parent],
            )
            .unwrap();
        let info = inspect(temp.path(), &second.to_string()).unwrap();
        assert_eq!(info.commit, second.to_string());
        assert!(matches!(
            inspect(temp.path(), ""),
            Err(SourceError::UnknownRevision)
        ));
        assert!(matches!(
            inspect(temp.path(), &first.to_string()),
            Err(SourceError::Mismatch)
        ));
        std::fs::write(repo.path().join("shallow"), format!("{second}\n")).unwrap();
        assert!(matches!(
            inspect(temp.path(), &second.to_string()),
            Err(SourceError::Shallow)
        ));
    }
}
