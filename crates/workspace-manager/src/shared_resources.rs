//! Project-shared retained resources and Workspace-local disposable files.
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

use uuid::Uuid;

static PROVISION_LOCK: Mutex<()> = Mutex::new(());
const KINDS: [&str; 2] = ["persistent", "cache"];
const SHARED_README: &[u8] = include_bytes!("../../../assets/project-shared-readme.md");

/// Provision only LVK-owned, non-Git Workspace roots. Callers must respect
/// External/DirectFolder ownership and the execution's existing write policy.
pub fn ensure_for_workspace(root: &Path, project_id: Option<Uuid>) -> io::Result<()> {
    let shared = project_id.map(utils::path::project_shared_resources_dir);
    ensure_at(root, shared.as_deref())
}

/// Project settings own external storage, never a user's checkout.
pub fn ensure_project_storage(project_id: Uuid) -> io::Result<()> {
    let _guard = PROVISION_LOCK
        .lock()
        .map_err(|_| io::Error::other("shared resource lock poisoned"))?;
    ensure_storage(&utils::path::project_shared_resources_dir(project_id))
}

fn real_directory(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let metadata = fs::symlink_metadata(path)?;
            if metadata.is_dir() && !metadata.file_type().is_symlink() {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "Shared directory conflicts with an existing path: {}",
                    path.display()
                )))
            }
        }
        Err(error) => Err(error),
    }
}

fn ensure_storage(shared: &Path) -> io::Result<()> {
    let parent = shared
        .parent()
        .ok_or_else(|| io::Error::other("missing shared parent"))?;
    fs::create_dir_all(
        parent
            .parent()
            .ok_or_else(|| io::Error::other("missing shared base"))?,
    )?;
    real_directory(parent)?;
    real_directory(shared)?;
    for kind in KINDS {
        real_directory(&shared.join(kind))?;
    }
    Ok(())
}

fn validate_link(link: &Path, target: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(link) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
        Ok(meta) if meta.file_type().is_symlink() && fs::canonicalize(link)? == target => Ok(true),
        Ok(_) => Err(io::Error::other(format!(
            "LVK shared link conflicts with an existing path; move it manually before retrying: {}",
            link.display()
        ))),
    }
}

fn normalized_absolute(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                result.pop();
            }
            part => result.push(part.as_os_str()),
        }
    }
    result
}

fn managed_link_target(link: &Path, base: &Path) -> io::Result<Option<PathBuf>> {
    let target = match fs::read_link(link) {
        Ok(target) => target,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::InvalidInput
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let parent = fs::canonicalize(
        link.parent()
            .ok_or_else(|| io::Error::other("missing link parent"))?,
    )?;
    let target = normalized_absolute(&parent.join(target));
    let base = fs::canonicalize(base).unwrap_or_else(|_| base.to_path_buf());
    let Ok(relative) = target.strip_prefix(&base) else {
        return Ok(None);
    };
    let parts: Vec<_> = relative.components().collect();
    if parts.len() != 2 {
        return Ok(None);
    }
    let Some(identity) = parts[0].as_os_str().to_str() else {
        return Ok(None);
    };
    let id = identity;
    let kind = parts[1].as_os_str();
    if Uuid::parse_str(id).is_err() || !(kind == "persistent" || kind == "cache") {
        return Ok(None);
    }
    Ok(Some(target))
}

fn retire_links_at(root: &Path, base: &Path, keep: Option<&Path>) -> io::Result<()> {
    // Never traverse user-owned symlink parents while removing obsolete entries.
    for path in [root.join(".lvk"), root.join(".lvk/shared")] {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        }
    }
    for kind in KINDS {
        let link = root.join(".lvk/shared").join(kind);
        if let Some(target) = managed_link_target(&link, base)?
            && keep.is_none_or(|keep| target != keep.join(kind))
        {
            fs::remove_file(link)?;
        }
    }
    Ok(())
}

fn ensure_at(root: &Path, shared: Option<&Path>) -> io::Result<()> {
    ensure_at_with_base(
        root,
        shared,
        &utils::path::get_vibe_kanban_temp_dir().join("project-shared"),
    )
}

fn ensure_at_with_base(root: &Path, shared: Option<&Path>, base: &Path) -> io::Result<()> {
    let _guard = PROVISION_LOCK
        .lock()
        .map_err(|_| io::Error::other("shared resource lock poisoned"))?;
    let root = fs::canonicalize(root)?;
    let lvk = utils::lvk_directory::LvkDirectory::open(&root)?;
    lvk.ensure_runtime_ignores()?;
    real_directory(&lvk.anchored_path().join("local"))?;
    let Some(shared) = shared else {
        retire_links_at(&root, base, None)?;
        return lvk.verify();
    };
    ensure_storage(shared)?;
    let shared = fs::canonicalize(shared)?;
    retire_links_at(&root, base, Some(&shared))?;
    let mount = lvk.anchored_path().join("shared");
    real_directory(&mount)?;
    // Check all targets before creating links; never replace user paths.
    for kind in KINDS {
        validate_link(&mount.join(kind), &shared.join(kind))?;
    }
    for kind in KINDS {
        let link = mount.join(kind);
        let target = shared.join(kind);
        if validate_link(&link, &target)? {
            continue;
        }
        let relative = pathdiff::diff_paths(&target, root.join(".lvk/shared"))
            .unwrap_or_else(|| target.clone());
        if let Err(error) = create_directory_link(&relative, &link)
            && (error.kind() != io::ErrorKind::AlreadyExists || !validate_link(&link, &target)?)
        {
            return Err(error);
        }
    }
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(mount.join("README.md"))
    {
        Ok(mut file) => file.write_all(SHARED_README)?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    lvk.verify()
}

#[cfg(unix)]
fn create_directory_link(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn create_directory_link(target: &Path, link: &Path) -> io::Result<()> {
    std::os::windows::fs::symlink_dir(target, link).map_err(|error| io::Error::new(error.kind(), format!("Cannot create LVK directory link; enable Windows Developer Mode or run with symlink privileges: {error}")))
}

/// Only return provisioned directories owned by this Project, never its siblings.
pub fn writable_roots(project_id: Uuid) -> Vec<PathBuf> {
    writable_roots_at(&utils::path::project_shared_resources_dir(project_id))
}

fn writable_roots_at(root: &Path) -> Vec<PathBuf> {
    fn is_real_directory(path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink())
    }
    let Some(parent) = root.parent() else {
        return Vec::new();
    };
    if !is_real_directory(parent) || !is_real_directory(root) {
        return Vec::new();
    }
    let (Ok(parent), Ok(canonical_root)) = (fs::canonicalize(parent), fs::canonicalize(root))
    else {
        return Vec::new();
    };
    if canonical_root.parent() != Some(parent.as_path()) {
        return Vec::new();
    }
    KINDS
        .into_iter()
        .filter_map(|kind| {
            let path = root.join(kind);
            if !is_real_directory(&path) {
                return None;
            }
            let canonical = fs::canonicalize(&path).ok()?;
            // A substituted link must never grant access outside this Project.
            (canonical == canonical_root.join(kind)).then_some(canonical)
        })
        .collect()
}

#[cfg(all(test, unix))]
mod workspace_tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn project_sharing_is_independent_of_repository_selection_and_workspace_lifetime() {
        let tmp = tempdir().unwrap();
        let shared = tmp.path().join("projects/project-a");
        let first = tmp.path().join("first");
        let second = tmp.path().join("second");
        let repo = first.join("repo-a");
        fs::create_dir_all(repo.join(".git/info")).unwrap();
        fs::write(repo.join(".git/info/exclude"), "my-rule\n").unwrap();
        fs::create_dir_all(repo.join(".lvk")).unwrap();
        let user = tmp.path().join("user");
        fs::create_dir(&user).unwrap();
        create_directory_link(&user, &repo.join(".lvk/shared")).unwrap();
        fs::create_dir_all(second.join("repo-b")).unwrap();
        ensure_at(&first, Some(&shared)).unwrap();
        ensure_at(&second, Some(&shared)).unwrap();
        let readme = first.join(".lvk/shared/README.md");
        assert_eq!(fs::read(&readme).unwrap(), SHARED_README);
        fs::write(&readme, "Workspace notes").unwrap();
        fs::remove_file(second.join(".lvk/shared/README.md")).unwrap();
        fs::write(first.join(".lvk/shared/persistent/data"), "retained").unwrap();
        fs::write(first.join(".lvk/local/output"), "scratch").unwrap();
        ensure_at(&first, Some(&shared)).unwrap();
        ensure_at(&second, Some(&shared)).unwrap();
        assert_eq!(fs::read_to_string(readme).unwrap(), "Workspace notes");
        assert_eq!(
            fs::read(second.join(".lvk/shared/README.md")).unwrap(),
            SHARED_README
        );
        assert_eq!(
            fs::read_to_string(first.join(".lvk/local/output")).unwrap(),
            "scratch"
        );
        assert!(!second.join(".lvk/local/output").exists());
        assert_eq!(
            fs::read_to_string(second.join(".lvk/shared/persistent/data")).unwrap(),
            "retained"
        );
        assert_eq!(
            writable_roots_at(&shared),
            KINDS.map(|kind| shared.join(kind))
        );
        assert_eq!(
            fs::read_to_string(repo.join(".git/info/exclude")).unwrap(),
            "my-rule\n"
        );
        assert_eq!(
            fs::canonicalize(repo.join(".lvk/shared")).unwrap(),
            fs::canonicalize(user).unwrap()
        );
        assert!(!second.join("repo-b/.lvk").exists());
        let rules = fs::read_to_string(first.join(".lvk/.gitignore")).unwrap();
        for expected in ["/shared/", "/attachments/"] {
            assert_eq!(rules.lines().filter(|line| *line == expected).count(), 1);
        }
        assert!(!first.join(".lvk/shared/tmp").exists());
        assert!(!shared.join("tmp").exists());
        fs::remove_dir_all(&first).unwrap();
        assert!(shared.join("persistent/data").exists());
        assert!(second.join(".lvk/shared/persistent/data").exists());
    }

    #[test]
    fn projects_are_isolated_and_absent_context_has_only_local() {
        let tmp = tempdir().unwrap();
        for name in ["project-a", "project-b"] {
            let root = tmp.path().join(name);
            fs::create_dir(&root).unwrap();
            let shared = tmp.path().join("projects").join(name);
            ensure_at(&root, Some(&shared)).unwrap();
            fs::write(root.join(".lvk/shared/cache/data"), name).unwrap();
        }
        for name in ["project-a", "project-b"] {
            assert_eq!(
                fs::read_to_string(tmp.path().join(name).join(".lvk/shared/cache/data")).unwrap(),
                name
            );
        }
        let no_project = tmp.path().join("no-project");
        fs::create_dir(&no_project).unwrap();
        ensure_for_workspace(&no_project, None).unwrap();
        assert!(no_project.join(".lvk/local").is_dir());
        assert!(!no_project.join(".lvk/shared").exists());
    }

    #[test]
    fn conflicts_preserve_existing_paths_and_other_project_data() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("workspace");
        fs::create_dir_all(root.join(".lvk/shared")).unwrap();
        fs::write(root.join(".lvk/shared/cache"), "user data").unwrap();
        let shared = tmp.path().join("projects/project-a");
        assert!(ensure_at(&root, Some(&shared)).is_err());
        assert_eq!(
            fs::read_to_string(root.join(".lvk/shared/cache")).unwrap(),
            "user data"
        );
        assert!(!root.join(".lvk/shared/persistent").exists());
        fs::remove_file(root.join(".lvk/shared/cache")).unwrap();
        ensure_at(&root, Some(&shared)).unwrap();
        assert!(ensure_at(&root, Some(&tmp.path().join("projects/project-b"))).is_err());
        assert_eq!(
            fs::canonicalize(root.join(".lvk/shared/cache")).unwrap(),
            shared.join("cache")
        );
    }

    #[test]
    fn writable_roots_reject_redirected_parents_and_children() {
        let tmp = tempdir().unwrap();
        let parent = tmp.path().join("project-shared");
        let root = parent.join(Uuid::new_v4().to_string());
        ensure_storage(&root).unwrap();
        let external = tmp.path().join("external");
        fs::create_dir(&external).unwrap();
        assert_eq!(writable_roots_at(&root), KINDS.map(|kind| root.join(kind)));
        fs::remove_dir(root.join("cache")).unwrap();
        create_directory_link(&external, &root.join("cache")).unwrap();
        assert_eq!(writable_roots_at(&root), vec![root.join("persistent")]);
        fs::remove_file(root.join("cache")).unwrap();
        fs::write(root.join("cache"), "not a directory").unwrap();
        assert_eq!(writable_roots_at(&root), vec![root.join("persistent")]);
        fs::remove_file(root.join("cache")).unwrap();
        fs::remove_dir(root.join("persistent")).unwrap();
        fs::remove_dir(&root).unwrap();
        create_directory_link(&external, &root).unwrap();
        fs::create_dir(external.join("persistent")).unwrap();
        fs::create_dir(external.join("cache")).unwrap();
        assert!(writable_roots_at(&root).is_empty());
        fs::remove_file(&root).unwrap();
        fs::remove_dir(&parent).unwrap();
        create_directory_link(&external, &parent).unwrap();
        for kind in KINDS {
            fs::create_dir(external.join("persistent").join(kind)).unwrap();
        }
        assert!(writable_roots_at(&parent.join("persistent")).is_empty());
        assert!(writable_roots_at(&tmp.path().join("missing/project")).is_empty());
    }

    #[test]
    fn reassociation_and_missing_project_unlink_only_managed_entries() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("workspace");
        fs::create_dir(&root).unwrap();
        let base = tmp.path().join("project-shared");
        let first = base.join(Uuid::new_v4().to_string());
        let second = base.join(Uuid::new_v4().to_string());
        ensure_at_with_base(&root, Some(&first), &base).unwrap();
        fs::write(first.join("persistent/data"), "retained").unwrap();
        ensure_at_with_base(&root, Some(&second), &base).unwrap();
        assert_eq!(
            fs::canonicalize(root.join(".lvk/shared/cache")).unwrap(),
            second.join("cache")
        );
        assert!(first.join("persistent/data").exists());
        ensure_at_with_base(&root, None, &base).unwrap();
        assert!(!root.join(".lvk/shared/persistent").exists());
        assert!(!root.join(".lvk/shared/cache").exists());
        assert!(second.join("persistent").is_dir());
        fs::write(root.join(".lvk/shared/persistent"), "user data").unwrap();
        let external = tmp.path().join("external");
        fs::create_dir(&external).unwrap();
        create_directory_link(&external, &root.join(".lvk/shared/cache")).unwrap();
        ensure_at_with_base(&root, None, &base).unwrap();
        assert_eq!(
            fs::read_to_string(root.join(".lvk/shared/persistent")).unwrap(),
            "user data"
        );
        assert_eq!(
            fs::canonicalize(root.join(".lvk/shared/cache")).unwrap(),
            external
        );
    }

    #[test]
    fn local_and_storage_cannot_be_redirected_by_symlinks() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("workspace");
        fs::create_dir_all(root.join(".lvk")).unwrap();
        let external = tmp.path().join("external");
        fs::create_dir(&external).unwrap();
        create_directory_link(&external, &root.join(".lvk/local")).unwrap();
        assert!(ensure_at(&root, None).is_err());
        fs::remove_file(root.join(".lvk/local")).unwrap();
        let shared = tmp.path().join("projects/project-a");
        fs::create_dir_all(&shared).unwrap();
        create_directory_link(&external, &shared.join("persistent")).unwrap();
        assert!(ensure_at(&root, Some(&shared)).is_err());
        assert!(fs::read_dir(external).unwrap().next().is_none());
    }
}
