//! Snapshot identity is the Git mode and hash of raw bytes (or readlink
//! bytes). Worker membership determines the expected paths.
use std::{
    ffi::OsStr,
    fs::{self, File, Permissions},
    io::{self, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{PermissionsExt, symlink},
    },
    path::Path,
    process::Stdio,
};

use anyhow::{Context, Result, ensure};
use git2::{Index, IndexEntry, IndexTime, ObjectType, Oid, Repository};
use tempfile::NamedTempFile;

use super::Layout;
use crate::confined::{anchor, open_dir, open_file};

const LOCAL: &str = ".lvk/local";
const LINK: u32 = 0o120000;
// Stream larger files through Git's raw object plumbing. This is a buffer
// choice, not a transfer limit. Small files avoid a subprocess per file.
const INLINE: u64 = 1 << 20;

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
struct Entry {
    pub mode: u32,
    pub id: Oid,
}

fn allowed(layout: &Layout, path: &Path) -> bool {
    (path.starts_with(LOCAL) && path != Path::new(LOCAL)
        || layout
            .repos
            .iter()
            .any(|name| path.starts_with(name) && path != Path::new(name)))
        && path
            .as_os_str()
            .as_bytes()
            .split(|&b| b == b'/')
            .all(|p| !matches!(p, b"" | b"." | b".." | b".git"))
}

fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) || error.raw_os_error() == Some(libc::ELOOP) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn blob(repo: &Repository, bytes: &[u8]) -> Result<Oid> {
    // The writer would otherwise recompress even unchanged loose objects
    // on every scan. Hash raw bytes first, including for duplicate worktrees.
    let id = Oid::hash_object(ObjectType::Blob, bytes)?;
    if !repo.odb()?.exists(id) {
        repo.blob(bytes)?;
    }
    Ok(id)
}

fn regular(repo: &Repository, mut file: File) -> Result<Oid> {
    // A growing file must not keep a final scan alive indefinitely.
    let size = file.metadata()?.len();
    if size <= INLINE {
        let mut data = Vec::with_capacity(size as usize);
        file.take(size).read_to_end(&mut data)?;
        return blob(repo, &data);
    }
    let mut git = super::command()?;
    git.current_dir(repo.path())
        .arg("hash-object")
        .arg("--no-filters");
    git.arg("-w");
    let mut child = git
        .arg("--stdin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let copied = io::copy(
        &mut Read::by_ref(&mut file).take(size),
        &mut child.stdin.take().unwrap(),
    );
    let output = child.wait_with_output()?;
    copied?;
    ensure!(output.status.success(), "Cannot hash snapshot content");
    Ok(Oid::from_str(std::str::from_utf8(&output.stdout)?.trim())?)
}

fn inspect(layout: &Layout, repo: &Repository, path: &Path) -> Result<Option<Entry>> {
    #[cfg(test)]
    super::tests::READS.with(|reads| reads.set(reads.get() + 1));
    let Some(parent) = optional(open_dir(&layout.root, path.parent().unwrap(), false))? else {
        return Ok(None);
    };
    let target = anchor(&parent).join(path.file_name().unwrap());
    let Some(meta) = optional(fs::symlink_metadata(&target))? else {
        return Ok(None);
    };
    if meta.is_symlink() {
        let text = fs::read_link(target)?;
        return Ok(Some(Entry {
            mode: LINK,
            id: blob(repo, text.as_os_str().as_bytes())?,
        }));
    }
    if !meta.is_file() {
        return Ok(None);
    }
    let file = open_file(&layout.root, path)?;
    let mode = if file.metadata()?.permissions().mode() & 0o100 == 0 {
        0o100644
    } else {
        0o100755
    };
    Ok(Some(Entry {
        mode,
        id: regular(repo, file)?,
    }))
}

/// Walk only supplied roots. In particular never recurse through .git or a
/// link to any shared or host directory.
fn warn(path: &Path, error: &io::Error, warnings: &mut Vec<String>) {
    if !matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    ) {
        warnings.push(format!("{}: {error}", path.display()));
    }
}

// Only .lvk/local lacks a Git index.
fn walk_local(
    layout: &Layout,
    dir: &Path,
    warnings: &mut Vec<String>,
    visit: &mut impl FnMut(&Path, &mut Vec<String>) -> Result<()>,
) -> Result<()> {
    let entries = match open_dir(&layout.root, dir, false).and_then(|fd| fs::read_dir(anchor(&fd)))
    {
        Ok(entries) => entries,
        Err(e) => {
            warn(dir, &e, warnings);
            return Ok(());
        }
    };
    for item in entries {
        let item = match item {
            Ok(i) => i,
            Err(e) => {
                warn(dir, &e, warnings);
                continue;
            }
        };
        if item.file_name() == ".git" {
            continue;
        }
        let path = dir.join(item.file_name());
        let kind = match item.file_type() {
            Ok(t) => t,
            Err(e) => {
                warn(&path, &e, warnings);
                continue;
            }
        };
        if kind.is_dir() {
            walk_local(layout, &path, warnings, visit)?;
        } else if kind.is_file() || kind.is_symlink() {
            ensure!(allowed(layout, &path), "Invalid Workspace path");
            visit(&path, warnings)?;
        }
    }
    Ok(())
}

pub(super) fn snapshot(
    layout: &Layout,
    repo: &Repository,
    warnings: &mut Vec<String>,
) -> Result<Oid> {
    let mut index = Index::new()?;
    let mut add = |path: &Path, warnings: &mut Vec<String>| -> Result<()> {
        let entry = match inspect(layout, repo, path) {
            Ok(entry) => entry,
            Err(e) => match e.downcast_ref::<io::Error>() {
                Some(io)
                    if !matches!(
                        io.kind(),
                        io::ErrorKind::StorageFull | io::ErrorKind::BrokenPipe
                    ) =>
                {
                    warn(path, io, warnings);
                    return Ok(());
                }
                _ => return Err(e),
            },
        };
        if let Some(Entry { id, mode }) = entry {
            // Verify reused objects before writing the tree, while the ODB
            // error can still distinguish corruption from an I/O failure.
            repo.find_blob(id)?;
            let time = IndexTime::new(0, 0);
            index.add(&IndexEntry {
                ctime: time,
                mtime: time,
                dev: 0,
                ino: 0,
                mode,
                uid: 0,
                gid: 0,
                file_size: 0,
                id,
                flags: 0,
                flags_extended: 0,
                path: path.as_os_str().as_bytes().to_vec(),
            })?;
        }
        Ok(())
    };
    visit(layout, true, warnings, &mut add)?;
    warnings.sort();
    warnings.dedup();
    Ok(index.write_tree_to(repo)?)
}

fn visit(
    layout: &Layout,
    include_untracked: bool,
    warnings: &mut Vec<String>,
    add: &mut impl FnMut(&Path, &mut Vec<String>) -> Result<()>,
) -> Result<()> {
    for name in &layout.repos {
        let dir = open_dir(&layout.root, Path::new(name), false)?;
        let pointer = fs::symlink_metadata(anchor(&dir).join(".git"))?;
        ensure!(
            pointer.is_file() || pointer.is_dir(),
            "Expected an owned worktree"
        );
        let mut command = super::command()?;
        command.current_dir(anchor(&dir)).env("LC_ALL", "C").args([
            "--no-optional-locks",
            "ls-files",
            "--cached",
            "--deduplicate",
            "-z",
        ]);
        if include_untracked {
            command.args(["--others", "--exclude-standard"]);
        }
        let output = command.output()?;
        let diagnostics = String::from_utf8_lossy(&output.stderr);
        ensure!(
            output.status.success(),
            "Cannot enumerate {name}: {diagnostics}"
        );
        // Git can successfully list the rest after skipping an unreadable
        // directory. Keep its diagnostic without walking the worktree again.
        for line in diagnostics
            .lines()
            .filter(|line| line.starts_with("warning: "))
        {
            if line.ends_with(": No such file or directory") || line.ends_with(": Not a directory")
            {
                continue;
            }
            if let Some((path, reason)) = line
                .strip_prefix("warning: could not open directory '")
                .and_then(|line| line.rsplit_once("': "))
            {
                warnings.push(format!("{name}/{path}: {reason}"));
            } else {
                warnings.push(format!("{name}: {line}"));
            }
        }
        for bytes in output.stdout.split(|&b| b == 0).filter(|b| !b.is_empty()) {
            // Git lists an untracked nested repository as a directory.
            if bytes.ends_with(b"/") {
                continue;
            }
            let relative = Path::new(OsStr::from_bytes(bytes));
            ensure!(relative.is_relative(), "Invalid Git path");
            let path = Path::new(name).join(relative);
            ensure!(allowed(layout, &path), "Invalid snapshot path");
            add(&path, warnings)?;
        }
    }
    if include_untracked {
        walk_local(layout, Path::new(LOCAL), warnings, add)?;
    }
    Ok(())
}

fn stream_blob(repo: &Repository, id: Oid, file: &mut File) -> Result<()> {
    let (size, kind) = repo.odb()?.read_header(id)?;
    ensure!(kind == ObjectType::Blob, "Expected a file in snapshot");
    if size as u64 <= INLINE {
        file.write_all(repo.find_blob(id)?.content())?;
    } else {
        let status = super::command()?
            .current_dir(repo.path())
            .args(["cat-file", "blob", &id.to_string()])
            .stdout(file.try_clone()?)
            .status()?;
        ensure!(status.success(), "Failed to materialize blob");
    }
    Ok(())
}

/// Replace only a single leaf, never recursively delete a directory to make
/// room for a leaf. A non-empty directory may contain untouched initial copies.
fn replace(layout: &Layout, repo: &Repository, path: &Path, entry: Entry) -> Result<()> {
    let parent = open_dir(&layout.root, path.parent().unwrap(), true)?;
    let dir = anchor(&parent);
    let target = dir.join(path.file_name().unwrap());
    if let Some(meta) = optional(fs::symlink_metadata(&target))?
        && meta.is_dir()
    {
        fs::remove_dir(&target).context("Cannot replace non-empty destination directory")?;
    }
    let mut temp = NamedTempFile::new_in(dir)?;
    if entry.mode == LINK {
        let text = repo.find_blob(entry.id)?;
        let tmp = temp.into_temp_path();
        fs::remove_file(&tmp)?;
        symlink(OsStr::from_bytes(text.content()), &tmp)?;
        fs::rename(&tmp, target)?;
    } else {
        stream_blob(repo, entry.id, temp.as_file_mut())?;
        temp.as_file()
            .set_permissions(Permissions::from_mode(entry.mode & 0o777))?;
        temp.persist(&target)?;
    }
    Ok(())
}

fn remove(layout: &Layout, path: &Path) -> Result<()> {
    let mut relative = path.parent().unwrap();
    if let Some(parent) = optional(open_dir(&layout.root, relative, false))? {
        let target = anchor(&parent).join(path.file_name().unwrap());
        if let Some(meta) = optional(fs::symlink_metadata(&target))?
            && !meta.is_dir()
        {
            fs::remove_file(target)?;
        }
    }
    while allowed(layout, relative) {
        let Some(parent) = optional(open_dir(&layout.root, relative.parent().unwrap(), false))?
        else {
            break;
        };
        match fs::remove_dir(anchor(&parent).join(relative.file_name().unwrap())) {
            Ok(()) => relative = relative.parent().unwrap(),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound
                        | io::ErrorKind::NotADirectory
                        | io::ErrorKind::DirectoryNotEmpty
                ) =>
            {
                break;
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

pub(super) fn entries(layout: &Layout, repo: &Repository, tree: &git2::Tree<'_>) -> Result<Index> {
    let mut index = Index::new()?;
    index.read_tree(tree)?;
    for entry in index.iter() {
        let path = Path::new(OsStr::from_bytes(&entry.path));
        ensure!(
            allowed(layout, path) && matches!(entry.mode, 0o100644 | 0o100755 | LINK),
            "Invalid snapshot entry"
        );
        // Read the candidate's objects through libgit2, never its ancestors.
        repo.find_blob(entry.id)?;
    }
    Ok(index)
}

pub(super) fn restore(layout: &Layout, repo: &Repository, tree: &git2::Tree<'_>) -> Result<()> {
    let index = entries(layout, repo, tree)?;
    visit(layout, false, &mut vec![], &mut |path, _| {
        if index.get_path(path, 0).is_none() {
            remove(layout, path)?;
        }
        Ok(())
    })?;
    for entry in index.iter() {
        let path = Path::new(OsStr::from_bytes(&entry.path));
        replace(
            layout,
            repo,
            path,
            Entry {
                id: entry.id,
                mode: entry.mode,
            },
        )?;
    }
    Ok(())
}
