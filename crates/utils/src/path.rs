use std::path::{Path, PathBuf};

/// Directory name for storing attachments in worktrees
pub const LVK_ATTACHMENTS_DIR: &str = ".lvk/attachments";

/// Directories that should always be skipped regardless of gitignore.
/// .git is not in .gitignore but should never be watched.
pub const ALWAYS_SKIP_DIRS: &[&str] = &[".git", "node_modules"];

/// Runtime subtrees, relative to an agent/repository root. Never exclude all of .lvk.
pub const LVK_RUNTIME_DIRS: &[&str] = &[".lvk/shared", ".lvk/attachments"];

/// Match complete path components; ordinary shared/attachments directories remain visible.
pub fn is_lvk_runtime_path(path: &Path) -> bool {
    let parts: Vec<_> = path
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(p) => p.to_str(),
            _ => None,
        })
        .collect();
    parts
        .windows(2)
        .any(|pair| pair[0] == ".lvk" && matches!(pair[1], "shared" | "attachments"))
}

pub fn should_skip_path(path: &Path) -> bool {
    is_lvk_runtime_path(path)
        || path.components().any(|c| match c {
            std::path::Component::Normal(p) => {
                p.to_str().is_some_and(|p| ALWAYS_SKIP_DIRS.contains(&p))
            }
            _ => false,
        })
}

/// Core storage guidance accompanies the host-provided writable roots, including resumes.
pub const WORKSPACE_LOCAL_GUIDANCE: &str = "When this execution permits writes, put untracked working artifacts in .lvk/local/ relative to the Workspace common root. Sessions in this Workspace share local; other Workspaces do not. Run or Session completion and normal restarts do not delete it. Physical deletion of an LVK-managed Workspace deletes local with it; preserve needed results elsewhere first. Readonly executions must use their already permitted temporary locations and obey existing write restrictions. This guidance grants no write permission. External/DirectFolder user directories do not have managed Workspace isolation or deletion guarantees.";

pub const SHARED_RESOURCE_GUIDANCE: &str = "LVK Project shared storage: .lvk/shared/persistent/ and .lvk/shared/cache/ are relative to the Workspace common root, outside every repository. When writes are permitted, use persistent for user-retained data and cache for reproducible reusable data. The backing storage is outside the Workspace and survives Workspace deletion. Workspaces in the same Project share it regardless of selected repositories; different Projects do not. There is no Project shared tmp. Use .lvk/local/ for agent temporary files only when this execution permits writes. Never commit shared contents or expose secrets, or change/delete shared data being used by other work. Repository Memory and openwiki remain repository-owned.";

/// Convert absolute paths to relative paths based on worktree path
/// This is a robust implementation that handles symlinks and edge cases
pub fn make_path_relative(path: &str, worktree_path: &str) -> String {
    tracing::trace!("Making path relative: {} -> {}", path, worktree_path);

    let path_obj = normalize_macos_private_alias(Path::new(&path));
    let worktree_path_obj = normalize_macos_private_alias(Path::new(worktree_path));

    if let Ok(relative_path) = path_obj.strip_prefix(&worktree_path_obj) {
        let result = relative_path.to_string_lossy().to_string();
        tracing::trace!("Successfully made relative: '{}' -> '{}'", path, result);
        if result.is_empty() {
            return ".".to_string();
        }
        return result;
    }

    // If path is already relative, return as is. This check must happen after
    // strip_prefix because Windows treats POSIX-style paths like /tmp/foo as
    // relative, while agent logs can still report paths in that format.
    if path_obj.is_relative() {
        return path.to_string();
    }

    if !path_obj.exists() || !worktree_path_obj.exists() {
        return path.to_string();
    }

    // canonicalize may fail if paths don't exist
    let canonical_path = std::fs::canonicalize(&path_obj);
    let canonical_worktree = std::fs::canonicalize(&worktree_path_obj);

    match (canonical_path, canonical_worktree) {
        (Ok(canon_path), Ok(canon_worktree)) => {
            tracing::debug!(
                "Trying canonical path resolution: '{}' -> '{}', '{}' -> '{}'",
                path,
                canon_path.display(),
                worktree_path,
                canon_worktree.display()
            );

            match canon_path.strip_prefix(&canon_worktree) {
                Ok(relative_path) => {
                    let result = relative_path.to_string_lossy().to_string();
                    tracing::debug!(
                        "Successfully made relative with canonical paths: '{}' -> '{}'",
                        path,
                        result
                    );
                    if result.is_empty() {
                        return ".".to_string();
                    }
                    result
                }
                Err(e) => {
                    tracing::debug!(
                        "Failed to make canonical path relative: '{}' relative to '{}', error: {}, returning original",
                        canon_path.display(),
                        canon_worktree.display(),
                        e
                    );
                    path.to_string()
                }
            }
        }
        _ => {
            tracing::debug!(
                "Could not canonicalize paths (paths may not exist): '{}', '{}', returning original",
                path,
                worktree_path
            );
            path.to_string()
        }
    }
}

/// Normalize macOS prefix /private/var/ and /private/tmp/ to their public aliases without resolving paths.
/// This allows prefix normalization to work when the full paths don't exist.
pub fn normalize_macos_private_alias<P: AsRef<Path>>(p: P) -> PathBuf {
    let p = p.as_ref();
    if cfg!(target_os = "macos")
        && let Some(s) = p.to_str()
    {
        if s == "/private/var" {
            return PathBuf::from("/var");
        }
        if let Some(rest) = s.strip_prefix("/private/var/") {
            return PathBuf::from(format!("/var/{rest}"));
        }
        if s == "/private/tmp" {
            return PathBuf::from("/tmp");
        }
        if let Some(rest) = s.strip_prefix("/private/tmp/") {
            return PathBuf::from(format!("/tmp/{rest}"));
        }
    }
    p.to_path_buf()
}

pub fn get_vibe_kanban_temp_dir() -> std::path::PathBuf {
    temp_dir_for_instance(crate::instance::instance_dir())
}

/// Pure path projection for DB-only observers. No stat, mkdir or instance setup.
pub fn get_vibe_kanban_temp_dir_uninitialized() -> PathBuf {
    temp_dir_for_instance(std::env::var_os("LVK_INSTANCE_DIR").map(PathBuf::from))
}

/// Resolve runtime storage without initialising an instance directory.
pub fn get_vibe_kanban_temp_dir_read_only() -> std::io::Result<PathBuf> {
    Ok(temp_dir_for_instance(
        crate::instance::instance_dir_read_only()?,
    ))
}

fn temp_dir_for_instance(root: Option<PathBuf>) -> PathBuf {
    if let Some(root) = root {
        return root.join("runtime");
    }
    let dir_name = if cfg!(debug_assertions) {
        "vibe-kanban-dev"
    } else {
        "vibe-kanban"
    };

    if cfg!(target_os = "macos") {
        // macOS already uses /var/folders/... which is persistent storage
        std::env::temp_dir().join(dir_name)
    } else if cfg!(target_os = "linux") {
        // Linux: use /var/tmp instead of /tmp to avoid RAM usage
        std::path::PathBuf::from("/var/tmp").join(dir_name)
    } else {
        // Windows and other platforms: use temp dir with vibe-kanban subdirectory
        std::env::temp_dir().join(dir_name)
    }
}

/// Project resources are persisted outside managed Workspace roots. Identity is
/// independent of display names and the repositories selected by a Workspace.
pub fn project_shared_resources_dir(project_id: uuid::Uuid) -> PathBuf {
    get_vibe_kanban_temp_dir()
        .join("project-shared")
        .join(project_id.to_string())
}

/// Legacy Repository storage layout, retained only for old-layout fixtures.
/// Runtime provisioning uses `project_shared_resources_dir`; this helper must
/// not create or select shared storage for new executions.
pub fn shared_resources_dir(repo_name: &str, repo_id: uuid::Uuid) -> PathBuf {
    // Keep this a single portable path component and leave room for the UUID
    // within common filesystem component limits (48 UTF-8 chars <= 192 bytes).
    let name: String = repo_name
        .chars()
        .take(48)
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let name = name.trim_matches(['.', '-', '_']);
    let name = if name.is_empty() { "repository" } else { name };
    get_vibe_kanban_temp_dir()
        .join("shared")
        .join(format!("{name}-{repo_id}"))
}

/// Expand leading ~ to user's home directory.
pub fn expand_tilde(path_str: &str) -> std::path::PathBuf {
    shellexpand::tilde(path_str).as_ref().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_paths_match_only_the_lvk_children() {
        for path in [
            ".lvk/shared",
            ".lvk/attachments/a.png",
            "repo/.lvk/shared/cache/a",
        ] {
            assert!(is_lvk_runtime_path(Path::new(path)), "{path}");
        }
        for path in [
            ".lvk",
            ".lvk/.gitignore",
            ".lvk/integration-validation.json",
            ".lvk/preview/vite.config.mjs",
            "src/shared/a",
            "attachments/a",
            ".lvk/shared-config.json",
        ] {
            assert!(!should_skip_path(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn project_resources_use_only_the_stable_project_id() {
        let id = uuid::Uuid::new_v4();
        let root = project_shared_resources_dir(id);
        assert_eq!(
            root,
            get_vibe_kanban_temp_dir()
                .join("project-shared")
                .join(id.to_string())
        );
        assert_ne!(root, project_shared_resources_dir(uuid::Uuid::new_v4()));
        assert_ne!(
            root.parent(),
            shared_resources_dir("repository", id).parent()
        );
    }

    #[test]
    fn shared_resources_name_is_readable_and_uses_the_full_repo_id() {
        let id = uuid::Uuid::parse_str("12b6186f-0781-4e73-a844-178dd9646aa1").unwrap();
        let path = shared_resources_dir("lucky-vibe-kanban", id);
        assert_eq!(
            path,
            get_vibe_kanban_temp_dir()
                .join("shared/lucky-vibe-kanban-12b6186f-0781-4e73-a844-178dd9646aa1")
        );
        assert_ne!(
            path,
            shared_resources_dir("lucky-vibe-kanban", uuid::Uuid::nil())
        );
    }

    #[test]
    fn shared_resources_name_cannot_escape_storage_or_exceed_component_limits() {
        let id = uuid::Uuid::nil();
        let parent = get_vibe_kanban_temp_dir().join("shared");
        for name in [
            "../../another/repo",
            "C:\\repo\\name",
            "repo name:*?",
            "...",
            "",
            &"日".repeat(300),
        ] {
            let path = shared_resources_dir(name, id);
            assert_eq!(path.parent(), Some(parent.as_path()));
            assert!(path.file_name().unwrap().len() <= 255);
            assert!(
                path.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .ends_with(&id.to_string())
            );
        }
        assert_eq!(
            shared_resources_dir("", id).file_name().unwrap(),
            format!("repository-{id}").as_str()
        );
    }

    #[test]
    fn test_make_path_relative() {
        // Test with relative path (should remain unchanged)
        assert_eq!(
            make_path_relative("src/main.rs", "/tmp/test-worktree"),
            "src/main.rs"
        );

        // Test with absolute path (should become relative if possible)
        let test_worktree = "/tmp/test-worktree";
        let absolute_path = format!("{test_worktree}/src/main.rs");
        let result = make_path_relative(&absolute_path, test_worktree);
        assert_eq!(result, "src/main.rs");

        // Test with path outside worktree (should return original)
        assert_eq!(
            make_path_relative("/other/path/file.js", "/tmp/test-worktree"),
            "/other/path/file.js"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_make_path_relative_macos_private_alias() {
        // Simulate a worktree under /var with a path reported under /private/var
        let worktree = "/var/folders/zz/abc123/T/vibe-kanban-dev/worktrees/vk-test";
        let path_under_private = format!(
            "/private/var{}/hello-world.txt",
            worktree.strip_prefix("/var").unwrap()
        );
        assert_eq!(
            make_path_relative(&path_under_private, worktree),
            "hello-world.txt"
        );

        // Also handle the inverse: worktree under /private and path under /var
        let worktree_private = format!("/private{worktree}");
        let path_under_var = format!("{worktree}/hello-world.txt");
        assert_eq!(
            make_path_relative(&path_under_var, &worktree_private),
            "hello-world.txt"
        );
    }
}

/// Allocate portable child directory names without changing occupied placements.
/// IDs, not selection order, break ties. Reserve natural names before aliases so
/// an alias can never displace another repository's ordinary name.
pub fn allocate_workspace_repo_names(
    requested: &[(String, String)],
    occupied: &[String],
) -> std::collections::BTreeMap<String, String> {
    use std::collections::{BTreeMap, HashSet};

    // Conservative on every host: layouts remain safe on case-insensitive
    // Windows/macOS volumes as well as Linux.
    use unicode_normalization::UnicodeNormalization;
    let key = |name: &str| name.nfd().collect::<String>().to_lowercase();
    let mut used: HashSet<String> = occupied.iter().map(|n| key(n)).collect();
    used.extend(
        [
            ".git",
            ".lvk",
            ".agents",
            ".claude",
            "agents.md",
            "claude.md",
        ]
        .map(str::to_owned),
    );
    let mut ordered = requested.to_vec();
    ordered.sort_by(|a, b| a.0.cmp(&b.0));
    let mut result = BTreeMap::new();
    let safe = |name: &str| {
        let stem = name
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end_matches(' ')
            .to_ascii_uppercase();
        let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || stem
                .strip_prefix("COM")
                .or_else(|| stem.strip_prefix("LPT"))
                .is_some_and(|suffix| {
                    matches!(
                        suffix,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                });
        !name.is_empty()
            && name != "."
            && name != ".."
            && name.len() <= 255
            && !name.ends_with(['.', ' '])
            && !device
            && !name
                .chars()
                .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
    };
    for (id, name) in &ordered {
        if safe(name) && used.insert(key(name)) {
            result.insert(id.clone(), name.clone());
        }
    }
    for (id, name) in &ordered {
        if result.contains_key(id) {
            continue;
        }
        // Dots in a device basename such as CON.txt would remain reserved
        // even after appending a suffix; the generated prefix avoids them.
        let mut prefix: String = name
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || "-_ ".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        while prefix.len() > 160 {
            prefix.pop();
        }
        let prefix = prefix.trim_matches(['.', ' ']);
        let prefix = if prefix.is_empty() { "repo" } else { prefix };
        let base = format!("{prefix}--{}", id.replace('-', ""));
        let mut candidate = base.clone();
        let mut suffix = 0;
        while !used.insert(key(&candidate)) {
            suffix += 1;
            candidate = format!("{base}-{suffix}");
        }
        result.insert(id.clone(), candidate);
    }
    result
}

#[cfg(test)]
mod workspace_repo_names_tests {
    use super::allocate_workspace_repo_names as allocate;
    #[test]
    fn stable_portable_placements_preserve_existing_locations() {
        let request = vec![
            ("02".into(), "app".into()),
            ("01".into(), "app".into()),
            ("03".into(), "APP".into()),
            ("04".into(), ".lvk".into()),
            ("05".into(), "CON.txt".into()),
            ("06".into(), "../outside".into()),
            ("07".into(), "api".into()),
        ];
        let a = allocate(&request, &[]);
        let mut reversed = request.clone();
        reversed.reverse();
        assert_eq!(a, allocate(&reversed, &[]));
        assert_eq!(a["01"], "app");
        assert_eq!(a["02"], "app--02");
        assert_eq!(a["07"], "api");
        assert_eq!(
            a.values()
                .map(|n| n.to_lowercase())
                .collect::<std::collections::HashSet<_>>()
                .len(),
            request.len()
        );
        assert!(
            a.values()
                .all(|n| std::path::Path::new(n).components().count() == 1)
        );
        let next = allocate(
            &[("00".into(), "app".into())],
            &a.values().cloned().collect::<Vec<_>>(),
        );
        assert_eq!(next["00"], "app--00");
        let unicode = allocate(
            &[
                ("1".into(), "café".into()),
                ("2".into(), "cafe\u{301}".into()),
            ],
            &[],
        );
        assert_eq!(unicode["1"], "café");
        assert_ne!(unicode["2"], "cafe\u{301}");
        assert!(!a["05"].starts_with("CON."));
        let protected = allocate(
            &[("02".into(), "app".into()), ("03".into(), "app--02".into())],
            &["app".into()],
        );
        assert_eq!(protected["03"], "app--02");
        assert_eq!(protected["02"], "app--02-1");
    }
}
