//! Git determines the changed paths. Only those paths may be removed during
//! normal application. On complete loss of the old position the dedicated
//! mirror is replaceable, unlike a Worker worktree or the original repository.
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use git2::{ObjectType, Oid, Repository, Tree};

use super::{
    Layout,
    files::{self, Entry},
};

type Entries = BTreeMap<PathBuf, Entry>;

fn entries(
    layout: &Layout,
    repo: &Repository,
    tree: &Tree<'_>,
    dir: &Path,
    into: &mut Entries,
) -> Result<()> {
    for item in tree {
        let name = item.name_bytes();
        ensure!(
            !name.contains(&b'/') && !matches!(name, b"" | b"." | b".." | b".git"),
            "Unsafe snapshot component"
        );
        let path = dir.join(OsStr::from_bytes(name));
        let mode = item.filemode_raw() as u32;
        let id = item.id();
        if mode == 0o040000 {
            ensure!(
                files::allowed(layout, &path) || files::roots(layout).any(|r| r.starts_with(&path)),
                "Unknown snapshot root"
            );
            entries(layout, repo, &repo.find_tree(id)?, &path, into)?;
        } else {
            ensure!(
                files::allowed(layout, &path) && matches!(mode, 0o100644 | 0o100755 | files::LINK),
                "Invalid snapshot file or mode"
            );
            ensure!(
                repo.odb()?.read_header(id)?.1 == ObjectType::Blob,
                "Expected a blob"
            );
            ensure!(
                into.insert(path, Entry { mode, id }).is_none(),
                "Duplicate entry"
            );
        }
    }
    Ok(())
}

pub(super) fn validate(layout: &Layout, repo: &Repository, tree: &Tree<'_>) -> Result<Entries> {
    let mut map = BTreeMap::new();
    entries(layout, repo, tree, Path::new(""), &mut map)?;
    Ok(map)
}

pub(super) fn verify_tree(
    layout: &Layout,
    repo: &Repository,
    tree: &Tree<'_>,
    full: bool,
) -> Result<()> {
    let expected = validate(layout, repo, tree)?;
    ensure!(
        !full || !has_extra(layout, repo, &expected, None)?,
        "Unexpected mirror files"
    );
    for (path, expected) in expected {
        ensure!(
            files::inspect(layout, repo, &path, false)? == Some(expected),
            "Mirror differs from snapshot"
        );
    }
    Ok(())
}

/// The Main index may still list deleted files, and it need not list
/// Worker-only forced additions. Inspect only existing paths outside the
/// expected tree (or either tree during an interrupted application).
pub(super) fn has_extra(
    layout: &Layout,
    repo: &Repository,
    expected: &Entries,
    pending: Option<&Entries>,
) -> Result<bool> {
    let mut extra = false;
    files::visit(layout, &mut |path| {
        if !expected.contains_key(path)
            && !pending.is_some_and(|other| other.contains_key(path))
            && files::inspect(layout, repo, path, false)?.is_some()
        {
            extra = true;
        }
        Ok(())
    })?;
    Ok(extra)
}

fn differences(
    layout: &Layout,
    repo: &Repository,
    old: Option<Oid>,
    tree: &Tree<'_>,
    expected: &Entries,
) -> Result<BTreeSet<PathBuf>> {
    let mut changes = BTreeSet::new();
    if let Some(old) = old {
        let base = repo.find_commit(old)?.tree()?;
        if base.id() != tree.id() {
            let diff = repo.diff_tree_to_tree(Some(&base), Some(tree), None)?;
            for delta in diff.deltas() {
                let path = delta
                    .new_file()
                    .path()
                    .context("Missing diff path")?
                    .to_path_buf();
                ensure!(files::allowed(layout, &path), "Invalid mirror change");
                changes.insert(path);
            }
        }
    } else {
        // No reliable old membership survives. Drop stale mirror contents
        // only within the allowed roots and never rerun initial copying.
        for root in files::roots(layout) {
            files::walk(layout, &root, &mut |p| {
                changes.insert(p.to_owned());
                Ok(())
            })?;
        }
        changes.extend(expected.keys().cloned());
    }
    Ok(changes)
}

pub(super) struct Plan {
    expected: Entries,
    changes: BTreeSet<PathBuf>,
}

impl Plan {
    // Reject incompatible shape changes before publishing RECEIVED. Otherwise
    // a protected sibling would pin an impossible pending tree indefinitely.
    pub(super) fn prepare(
        layout: &Layout,
        repo: &Repository,
        old: Option<Oid>,
        tree: &Tree<'_>,
    ) -> Result<Self> {
        use crate::confined::{anchor, open_dir};
        let expected = validate(layout, repo, tree)?;
        let changes = differences(layout, repo, old, tree, &expected)?;
        let removable = |path: &Path| changes.contains(path) && !expected.contains_key(path);
        for path in changes.iter().filter(|p| expected.contains_key(*p)) {
            let Some(parent) =
                files::optional(open_dir(&layout.root, path.parent().unwrap(), false))?
            else {
                // A missing component is fine, an existing leaf has to be
                // explicitly deleted by this very same diff.
                for ancestor in path
                    .ancestors()
                    .skip(1)
                    .take_while(|p| files::allowed(layout, p))
                {
                    if let Some(dir) =
                        files::optional(open_dir(&layout.root, ancestor.parent().unwrap(), false))?
                    {
                        let target = anchor(&dir).join(ancestor.file_name().unwrap());
                        ensure!(
                            files::optional(std::fs::symlink_metadata(target))?.is_none()
                                || removable(ancestor),
                            "Protected parent blocks mirror change"
                        );
                        break;
                    }
                }
                continue;
            };
            let target = anchor(&parent).join(path.file_name().unwrap());
            if files::optional(std::fs::symlink_metadata(target))?.is_some_and(|m| m.is_dir()) {
                files::walk(layout, path, &mut |p| {
                    ensure!(removable(p), "Protected contents block mirror change");
                    Ok(())
                })?;
            }
        }
        Ok(Self { expected, changes })
    }

    pub(super) fn apply(self, layout: &Layout, repo: &Repository, full: bool) -> Result<bool> {
        let Self {
            expected,
            mut changes,
        } = self;
        let mut changed = !changes.is_empty();
        if full {
            changes.extend(expected.keys().cloned());
        }
        // Old and new may differ in file/directory shape. Remove tracked leaves
        // first, then create parents. A protected sibling prevents a directory's
        // replacement by a file. A retry sees the same diff, even after crashes.
        for path in changes.iter().rev().filter(|p| !expected.contains_key(*p)) {
            files::remove(layout, path)?;
            #[cfg(test)]
            super::tests::after_edit()?;
        }
        for path in &changes {
            if let Some(&entry) = expected.get(path)
                && files::inspect(layout, repo, path, false)? != Some(entry)
            {
                files::replace(layout, repo, path, entry)?;
                changed = true;
                #[cfg(test)]
                super::tests::after_edit()?;
            }
        }
        for path in &changes {
            ensure!(
                files::inspect(layout, repo, path, false)? == expected.get(path).copied(),
                "Mirror change verification failed"
            );
        }
        ensure!(
            !full || !has_extra(layout, repo, &expected, None)?,
            "Unexpected mirror files"
        );
        Ok(changed)
    }
}
