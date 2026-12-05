//! LVK-owned state shares one root on every launch and build profile.
use std::{
    io,
    path::{Path, PathBuf},
};

use directories::ProjectDirs;

pub fn default_instance_dir() -> PathBuf {
    ProjectDirs::from("com", "luckyvibekanban", "lucky-vibe-kanban")
        .expect("OS didn't give us a home directory")
        .data_dir()
        .to_path_buf()
}

fn configured_override() -> Option<PathBuf> {
    std::env::var_os("LVK_INSTANCE_DIR").map(PathBuf::from)
}

/// Pure projection for DB-only observers, which must never access the filesystem.
pub fn instance_dir_uninitialized() -> PathBuf {
    configured_override().unwrap_or_else(default_instance_dir)
}

pub fn instance_dir() -> PathBuf {
    let root = instance_dir_read_only().expect("Invalid LVK instance directory");
    std::fs::create_dir_all(&root).expect("Failed to create LVK instance directory");
    root
}

/// Resolve the root (including prospective paths) without initialising it.
pub fn instance_dir_read_only() -> io::Result<PathBuf> {
    let stable = default_instance_dir();
    let configured = configured_override();
    let isolated = std::env::var_os("LVK_REQUIRE_ISOLATED_INSTANCE").is_some();
    resolve_instance_dir(configured.as_deref(), &stable, isolated)
}

/// Legacy stdio discovery can read an explicitly selected instance, including
/// the stable root, even when its parent requires isolation for server launches.
pub fn instance_dir_for_stdio() -> io::Result<PathBuf> {
    let configured = configured_override();
    let isolated =
        configured.is_none() && std::env::var_os("LVK_REQUIRE_ISOLATED_INSTANCE").is_some();
    resolve_instance_dir(configured.as_deref(), &default_instance_dir(), isolated)
}

/// Managed development restart and preview ownership require an explicit root.
pub fn explicit_instance_dir_read_only() -> io::Result<Option<PathBuf>> {
    configured_override()
        .map(|_| instance_dir_read_only()?.canonicalize())
        .transpose()
}

fn resolve_instance_dir(
    configured: Option<&Path>,
    stable: &Path,
    isolated: bool,
) -> io::Result<PathBuf> {
    if isolated && configured.is_none() {
        return Err(io::Error::other(
            "Set LVK_INSTANCE_DIR to an absolute path for a dedicated instance",
        ));
    }
    let requested = configured.unwrap_or(stable);
    if !requested.is_absolute() {
        return Err(io::Error::other("LVK_INSTANCE_DIR must be absolute"));
    }
    let root = resolve_missing(requested)?;
    let resolved_stable = resolve_missing(stable)?;
    let overlaps = |left: &Path, right: &Path| left.starts_with(right) || right.starts_with(left);
    if (isolated || (requested != stable && requested != resolved_stable))
        && overlaps(&root, &resolved_stable)
    {
        return Err(io::Error::other(
            "Instance overlaps the default stable instance",
        ));
    }
    for name in ["data", "runtime", "ports"] {
        let path = root.join(name);
        if resolve_missing(&path)? != path {
            return Err(io::Error::other(format!(
                "Instance directory {name} resolves outside its expected location"
            )));
        }
    }
    Ok(root)
}

// Resolve existing ancestors before appending missing components. Dangling
// symlinks are errors, so writes cannot create an unexpected symlink target.
fn resolve_missing(path: &Path) -> io::Result<PathBuf> {
    match path.symlink_metadata() {
        Ok(_) => path.canonicalize(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let parent = path.parent().ok_or(error)?;
            let mut resolved = resolve_missing(parent)?;
            if let Some(name) = path.file_name() {
                resolved.push(name);
            } else if path.ends_with("..") {
                resolved.pop();
            } else {
                return Err(io::Error::other("Invalid instance path"));
            }
            Ok(resolved)
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_and_explicit_roots_resolve_without_creating_paths() {
        let fixture = tempfile::tempdir().unwrap();
        let base = fixture.path().canonicalize().unwrap();
        let stable = base.join("stable");
        let dev = base.join("dev");
        let preview = base.join("preview");
        for (requested, expected, isolated) in [
            (None, &stable, false),
            (Some(stable.as_path()), &stable, false),
            (Some(dev.as_path()), &dev, true),
            (Some(preview.as_path()), &preview, true),
        ] {
            assert_eq!(
                resolve_instance_dir(requested, &stable, isolated).unwrap(),
                *expected
            );
            assert!(!expected.exists());
        }
        assert!(resolve_instance_dir(None, &stable, true).is_err());
        assert!(resolve_instance_dir(Some(&stable), &stable, true).is_err());
        assert!(resolve_instance_dir(Some(Path::new("relative")), &stable, false).is_err());
        assert!(resolve_instance_dir(Some(&base), &stable, false).is_err());
        assert!(resolve_instance_dir(Some(&stable.join("child")), &stable, false).is_err());
        assert!(!stable.exists());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_stable_aliases_and_managed_subdirectory_redirects() {
        use std::os::unix::fs::symlink;

        let fixture = tempfile::tempdir().unwrap();
        let base = fixture.path().canonicalize().unwrap();
        let stable = base.join("stable");
        let dev = base.join("dev");
        std::fs::create_dir(&stable).unwrap();
        std::fs::create_dir(&dev).unwrap();
        let alias = base.join("alias");
        symlink(&stable, &alias).unwrap();
        assert!(resolve_instance_dir(Some(&alias), &stable, false).is_err());
        assert!(resolve_instance_dir(Some(&alias.join("missing")), &stable, false).is_err());
        for name in ["data", "runtime", "ports"] {
            let path = dev.join(name);
            symlink(&stable, &path).unwrap();
            assert!(resolve_instance_dir(Some(&dev), &stable, true).is_err());
            std::fs::remove_file(path).unwrap();
        }
        symlink(base.join("missing"), dev.join("data")).unwrap();
        assert!(resolve_instance_dir(Some(&dev), &stable, true).is_err());
    }
}
