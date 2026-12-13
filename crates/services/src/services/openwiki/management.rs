//! OpenWiki owns its generated maintenance region, except explicit configuration.
use std::path::Path;

use anyhow::ensure;
use git::GitService;
use utils::repository_memory::reject_symlinks;

pub const INSTRUCTIONS: &str = "openwiki/INSTRUCTIONS.md";
pub const IGNORE: &str = ".openwikiignore";
pub const DEFAULT_IGNORE: &str = include_str!("../../../../../assets/openwiki-ignore");

pub fn configuration_path(path: &str) -> bool {
    matches!(path, INSTRUCTIONS | IGNORE)
}

/// Enumerate the frozen maintenance region without guessing ownership from content.
/// Markerless indexes are included; configuration survives rebuild and deletion.
pub fn generated_paths(root: &Path, source: &str) -> anyhow::Result<Vec<String>> {
    let snapshot = GitService::new().snapshot(root, source)?;
    let mut paths = Vec::new();
    for entry in snapshot.entries()? {
        if entry.path.starts_with("openwiki/") && !configuration_path(&entry.path) {
            ensure!(
                matches!(entry.mode, 0o100644 | 0o100755),
                "OpenWiki maintenance path is not a regular file: {}",
                entry.path
            );
            paths.push(entry.path);
        }
    }
    Ok(paths)
}

pub fn remove_generated(root: &Path, source: &str) -> anyhow::Result<Vec<String>> {
    let paths = generated_paths(root, source)?;
    // Check the complete set before mutating any files.
    for path in &paths {
        reject_symlinks(&root.join(path))?;
    }
    for path in &paths {
        let path = root.join(path);
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    // Remove only empty parents of maintenance files. Otherwise upstream
    // index synchronisation would recreate obsolete, empty taxonomy directories.
    let wiki = root.join("openwiki");
    for path in &paths {
        let absolute = root.join(path);
        let mut parent = absolute.parent();
        while let Some(directory) = parent.filter(|directory| *directory != wiki) {
            reject_symlinks(directory)?;
            match std::fs::remove_dir(directory) {
                Ok(()) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
                    ) => {}
                Err(error) => return Err(error.into()),
            }
            parent = directory.parent();
        }
    }
    Ok(paths)
}
