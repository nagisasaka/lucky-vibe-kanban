//! Project-shared retained resources and Workspace-local disposable files.
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

use git::GitService;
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

/// Provision source publication/Change Manifest storage for registered repositories.
/// Source completion is unconditional; paid Wiki maintenance starts explicitly.
pub async fn ensure_repository_memory(
    pool: &sqlx::SqlitePool,
    repo: &db::models::repo::Repo,
) -> io::Result<()> {
    if db::models::repository_state::RepositoryMemoryStore::existing_for_repository(
        pool, &repo.name, repo.id,
    )
    .await?
    .is_some()
    {
        return Ok(());
    }
    db::models::repository_state::RepositoryMemoryStore::for_repository(pool, &repo.name, repo.id)?
        .initialize_defaults(default_memory_target_branch(repo))
        .await
}

pub fn default_memory_target_branch(repo: &db::models::repo::Repo) -> Option<String> {
    let git = GitService::new();
    repo.default_target_branch.clone().or_else(|| {
        if git.get_branch_oid(&repo.path, "main").is_ok() {
            Some("main".into())
        } else {
            git.get_current_branch(&repo.path).ok()
        }
    })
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

/// Remove only old LVK-generated links; retained/cache/tmp backing data and
/// repository configuration are deliberately left for explicit cleanup.
pub fn retire_repository_links(root: &Path) -> io::Result<()> {
    let _guard = PROVISION_LOCK
        .lock()
        .map_err(|_| io::Error::other("shared resource lock poisoned"))?;
    retire_links_at(
        root,
        &utils::path::get_vibe_kanban_temp_dir().join("shared"),
        true,
        None,
    )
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

fn managed_link_target(link: &Path, base: &Path, legacy: bool) -> io::Result<Option<PathBuf>> {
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
    let id = if legacy {
        identity
            .get(identity.len().saturating_sub(36)..)
            .unwrap_or("")
    } else {
        identity
    };
    let kind = parts[1].as_os_str();
    if Uuid::parse_str(id).is_err()
        || !(kind == "persistent" || kind == "cache" || (legacy && kind == "tmp"))
    {
        return Ok(None);
    }
    Ok(Some(target))
}

fn retire_links_at(root: &Path, base: &Path, legacy: bool, keep: Option<&Path>) -> io::Result<()> {
    // Never traverse user-owned symlink parents while removing obsolete entries.
    for path in [root.join(".lvk"), root.join(".lvk/shared")] {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        }
    }
    for kind in ["persistent", "cache", "tmp"] {
        let link = root.join(".lvk/shared").join(kind);
        if let Some(target) = managed_link_target(&link, base, legacy)?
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
    real_directory(&lvk.anchored_path().join("local"))?;
    let Some(shared) = shared else {
        retire_links_at(&root, base, false, None)?;
        return lvk.verify();
    };
    ensure_storage(shared)?;
    let shared = fs::canonicalize(shared)?;
    retire_links_at(&root, base, false, Some(&shared))?;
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

/// Dedicated Wiki worktrees cannot rewrite tracked ignore configuration.
/// These Git-local runtime-only rules are common to this repository's worktrees;
/// they deliberately do not exclude .lvk/.gitignore or any other configuration.
pub fn ensure_maintenance_runtime_excludes(repo_root: &Path) -> io::Result<()> {
    // info/exclude is shared across worktrees. Exclude only LVK runtime children,
    // never .lvk itself, its .gitignore, or any source/configuration paths.
    // This dedicated-maintenance exception leaves the frozen checkout untouched.
    let common = GitService::new()
        .get_common_dir(repo_root)
        .map_err(io::Error::other)?;
    let info = utils::lvk_directory::LvkDirectory::open_git_info(&common)?;
    utils::lvk_directory::append_runtime_ignore_rules(
        &info.anchored_path().join("exclude"),
        "/.lvk/shared/\n/.lvk/attachments/",
    )?;
    info.verify()?;
    Ok(())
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
mod maintenance_tests {
    use std::process::Command;

    use super::*;

    fn git(root: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn maintenance_prepare_preserves_config_index_and_clean_snapshot_matrix() {
        use db::models::workspace_usage::{OPENWIKI_BOOTSTRAP, OPENWIKI_SYNC};
        for owner in [OPENWIKI_BOOTSTRAP, OPENWIKI_SYNC] {
            for (case, ignore, root_ignored, dirty) in [
                ("absent", None, false, false),
                (
                    "old",
                    Some("# user rules\n/custom/\n/shared/\n"),
                    false,
                    false,
                ),
                ("reordered", Some("/attachments/\n/shared/\n"), false, false),
                ("matching", Some("/shared/\n/attachments/\n"), false, false),
                ("root-ignored", None, true, false),
                (
                    "source-dirty",
                    Some("/shared/\n/attachments/\n"),
                    false,
                    true,
                ),
            ] {
                let tmp = tempfile::tempdir().unwrap();
                let repo = tmp.path().join("repo");
                fs::create_dir_all(repo.join(".lvk")).unwrap();
                git(&repo, &["init", "-b", "main"]);
                fs::write(repo.join("source.txt"), "source\n").unwrap();
                fs::write(
                    repo.join(".gitignore"),
                    if root_ignored {
                        "/.lvk/\n"
                    } else {
                        "# user rules\n"
                    },
                )
                .unwrap();
                fs::write(repo.join(".lvk/custom-config.json"), "{}\n").unwrap();
                if let Some(text) = ignore {
                    fs::write(repo.join(".lvk/.gitignore"), text).unwrap();
                }
                git(&repo, &["add", "."]);
                git(&repo, &["add", "-f", ".lvk/custom-config.json"]);
                git(
                    &repo,
                    &[
                        "-c",
                        "user.name=Fixture",
                        "-c",
                        "user.email=fixture@example.invalid",
                        "commit",
                        "-m",
                        "source",
                    ],
                );
                let source = git(&repo, &["rev-parse", "HEAD"]);
                let tree = tmp.path().join("maintenance");
                git(
                    &repo,
                    &["worktree", "add", "-b", "wiki", tree.to_str().unwrap()],
                );
                let service = GitService::new();
                let index = service.get_git_dir(&tree).unwrap().join("index");
                let before_index = fs::read(&index).unwrap();
                let before_sibling_index = fs::read(repo.join(".git/index")).unwrap();
                let before_config = fs::read(repo.join(".git/config")).unwrap();
                let common_exclude = repo.join(".git/info/exclude");
                fs::write(&common_exclude, "# existing user excludes\n/user-local/\n").unwrap();
                if dirty {
                    fs::write(tree.join("source.txt"), "user edit\n").unwrap();
                }
                ensure_maintenance_runtime_excludes(&tree).unwrap();
                let excludes = fs::read(&common_exclude).unwrap();
                ensure_maintenance_runtime_excludes(&tree).unwrap();
                assert_eq!(
                    fs::read(&common_exclude).unwrap(),
                    excludes,
                    "{owner}/{case}"
                );
                assert_eq!(
                    String::from_utf8(excludes).unwrap(),
                    "# existing user excludes\n/user-local/\n\n# LVK local runtime data\n/.lvk/shared/\n/.lvk/attachments/\n"
                );
                assert_eq!(fs::read(repo.join(".git/config")).unwrap(), before_config);
                assert_eq!(
                    fs::read(tree.join(".lvk/.gitignore")).ok(),
                    ignore.map(|s| s.as_bytes().to_vec()),
                    "{owner}/{case}"
                );
                fs::create_dir_all(tree.join(".lvk/shared/cache")).unwrap();
                fs::write(tree.join(".lvk/shared/cache/output"), "runtime").unwrap();
                fs::create_dir(tree.join(".lvk/attachments")).unwrap();
                fs::write(tree.join(".lvk/attachments/file"), "runtime").unwrap();
                let paths = service
                    .get_diff_file_paths(&tree, &source.parse().unwrap())
                    .unwrap();
                assert_eq!(paths.is_empty(), !dirty, "{owner}/{case}: {paths:?}");
                assert_eq!(
                    service.require_clean_source(&tree, &source).is_ok(),
                    !dirty,
                    "{owner}/{case}"
                );
                assert_eq!(
                    git(&tree, &["--no-optional-locks", "status", "--porcelain"]).is_empty(),
                    !dirty
                );
                assert_eq!(
                    fs::read(&index).unwrap(),
                    before_index,
                    "real index changed: {owner}/{case}"
                );
                assert!(
                    service.require_clean_source(&repo, &source).is_ok(),
                    "target checkout became dirty"
                );
                // Common Git excludes also apply to siblings, but never hide tracked settings/source.
                fs::write(repo.join(".lvk/custom-config.json"), "{\"changed\":true}\n").unwrap();
                fs::write(repo.join(".gitignore"), "# user edit\n").unwrap();
                fs::write(repo.join("source.txt"), "sibling edit\n").unwrap();
                if ignore.is_some() {
                    fs::write(repo.join(".lvk/.gitignore"), "# user edit\n").unwrap();
                }
                let sibling = service
                    .get_diff_file_paths(&repo, &source.parse().unwrap())
                    .unwrap();
                for path in [".gitignore", ".lvk/custom-config.json", "source.txt"] {
                    assert!(sibling.iter().any(|p| p == path), "{path}");
                }
                if ignore.is_some() {
                    assert!(sibling.iter().any(|p| p == ".lvk/.gitignore"));
                }
                assert!(service.require_clean_source(&repo, &source).is_err());
                assert_eq!(
                    fs::read(tree.join(".lvk/.gitignore")).ok(),
                    ignore.map(|s| s.as_bytes().to_vec())
                );
                assert_eq!(git(&tree, &["diff", "--cached"]), "");
                assert_eq!(
                    fs::read(repo.join(".git/index")).unwrap(),
                    before_sibling_index
                );
            }
        }
    }

    #[test]
    fn maintenance_excludes_refuse_symlinks_without_changing_user_data() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init"]);
        let user = tmp.path().join("user");
        fs::write(&user, "user data").unwrap();
        let exclude = repo.join(".git/info/exclude");
        fs::remove_file(&exclude).unwrap();
        std::os::unix::fs::symlink(&user, &exclude).unwrap();
        assert!(ensure_maintenance_runtime_excludes(&repo).is_err());
        assert_eq!(fs::read_to_string(&user).unwrap(), "user data");
        assert!(!repo.join(".lvk/.gitignore").exists());
        fs::remove_file(&exclude).unwrap();
        let info = repo.join(".git/info");
        fs::rename(&info, repo.join(".git/original-info")).unwrap();
        let other = tmp.path().join("other");
        fs::create_dir(&other).unwrap();
        create_directory_link(&other, &info).unwrap();
        assert!(ensure_maintenance_runtime_excludes(&repo).is_err());
        assert!(fs::read_dir(&other).unwrap().next().is_none());
    }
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
        fs::create_dir_all(first.join("repo-a")).unwrap();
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
        assert!(!first.join("repo-a/.lvk").exists());
        assert!(!second.join("repo-b/.lvk").exists());
        assert!(!first.join(".lvk/.gitignore").exists());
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
    fn legacy_retirement_preserves_data_config_and_unknown_links() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("repo");
        fs::create_dir_all(root.join(".lvk/shared")).unwrap();
        fs::write(root.join(".lvk/.gitignore"), "# user rules\n").unwrap();
        let base = tmp.path().join("shared");
        let old = base.join(format!("repo-{}", Uuid::new_v4()));
        for kind in ["persistent", "cache", "tmp"] {
            fs::create_dir_all(old.join(kind)).unwrap();
            fs::write(old.join(kind).join("data"), "preserved").unwrap();
            let target = pathdiff::diff_paths(old.join(kind), root.join(".lvk/shared")).unwrap();
            create_directory_link(&target, &root.join(".lvk/shared").join(kind)).unwrap();
        }
        retire_links_at(&root, &base, true, None).unwrap();
        for kind in ["persistent", "cache", "tmp"] {
            assert!(fs::symlink_metadata(root.join(".lvk/shared").join(kind)).is_err());
            assert_eq!(
                fs::read_to_string(old.join(kind).join("data")).unwrap(),
                "preserved"
            );
        }
        assert_eq!(
            fs::read_to_string(root.join(".lvk/.gitignore")).unwrap(),
            "# user rules\n"
        );
        // Broken managed links can also be retired without touching their targets.
        create_directory_link(&old.join("cache/missing"), &root.join(".lvk/shared/cache")).unwrap();
        retire_links_at(&root, &base, true, None).unwrap();
        assert!(fs::symlink_metadata(root.join(".lvk/shared/cache")).is_ok());
        fs::remove_file(root.join(".lvk/shared/cache")).unwrap();
        fs::remove_file(old.join("cache/data")).unwrap();
        fs::remove_dir(old.join("cache")).unwrap();
        create_directory_link(&old.join("cache"), &root.join(".lvk/shared/cache")).unwrap();
        retire_links_at(&root, &base, true, None).unwrap();
        assert!(fs::symlink_metadata(root.join(".lvk/shared/cache")).is_err());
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
