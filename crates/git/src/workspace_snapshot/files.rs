//! Snapshot identity is the Git mode and hash of raw bytes (or readlink
//! bytes). Worker membership determines the expected paths.
use std::{
    collections::HashMap,
    ffi::OsStr,
    fs::{self, File, Permissions},
    io::{self, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
    },
    path::Path,
    process::Stdio,
};

use anyhow::{Context, Result, ensure};
use git2::{
    Delta, DiffOptions, ErrorClass, Index, IndexEntry, IndexTime, ObjectType, Oid, Repository,
};
use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
use tempfile::NamedTempFile;

use super::Layout;
use crate::confined::{anchor, open_dir};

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

fn regular(repo: &Repository, mut file: File, size: u64) -> Result<Oid> {
    // A growing file must not keep a final scan alive indefinitely.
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

// Snapshot reads can cross mounts. Restore still uses confined::open_dir.
fn snapshot_dir(layout: &Layout, path: &Path) -> io::Result<File> {
    Ok(openat2(
        CWD,
        layout.root.join(path),
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )?
    .into())
}

fn inspect(layout: &Layout, repo: &Repository, path: &Path) -> Result<Option<IndexEntry>> {
    #[cfg(test)]
    super::tests::READS.with(|reads| reads.set(reads.get() + 1));
    let Some(parent) = optional(snapshot_dir(layout, path.parent().unwrap()))? else {
        return Ok(None);
    };
    let target = anchor(&parent).join(path.file_name().unwrap());
    let Some(meta) = optional(fs::symlink_metadata(&target))? else {
        return Ok(None);
    };
    let (meta, mode, id) = if meta.is_symlink() {
        let text = fs::read_link(target)?;
        (meta, LINK, blob(repo, text.as_os_str().as_bytes())?)
    } else if meta.is_file() {
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(target)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Ok(None);
        }
        let mode = if meta.mode() & 0o100 == 0 {
            0o100644
        } else {
            0o100755
        };
        let id = regular(repo, file, meta.len())?;
        (meta, mode, id)
    } else {
        return Ok(None);
    };
    Ok(Some(IndexEntry {
        ctime: IndexTime::new(meta.ctime() as i32, meta.ctime_nsec() as u32),
        mtime: IndexTime::new(meta.mtime() as i32, meta.mtime_nsec() as u32),
        dev: meta.dev() as u32,
        ino: meta.ino() as u32,
        mode,
        uid: meta.uid(),
        gid: meta.gid(),
        file_size: meta.len() as u32,
        id,
        flags: 0,
        flags_extended: 0,
        path: path.as_os_str().as_bytes().to_vec(),
    }))
}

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
    let entries = match snapshot_dir(layout, dir).and_then(|fd| fs::read_dir(anchor(&fd))) {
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

// Only the sync repository sees these overrides. The diff must hash exactly
// the bytes that inspect() stores, even under development-tree attributes.
fn prepare_diff(repo: &Repository, layout: &Layout) -> Result<()> {
    const RAW: &[u8] = b"* -text -crlf -eol -ident -filter -working-tree-encoding\n";
    let attributes = repo.path().join("info/attributes");
    if optional(fs::read(&attributes))?.as_deref() != Some(RAW) {
        fs::create_dir_all(repo.path().join("info"))?;
        fs::write(attributes, RAW)?;
    }
    repo.set_workdir(&layout.root, false)?;
    Ok(())
}

// libgit2 reports the worktree path on open failures, but a pathless
// OS error on a short read while hashing. Index writes can also fail with
// ErrorClass::Os and must still abort capture.
fn worktree_read_error(repo: &Repository, error: &git2::Error) -> bool {
    error.class() == ErrorClass::Os
        && (error
            .message()
            .starts_with("error reading file for hashing")
            || repo
                .workdir()
                .is_some_and(|root| error.message().contains(root.to_string_lossy().as_ref())))
}

fn reusable_entries(
    layout: &Layout,
    repo: &Repository,
    previous: &Path,
) -> Result<HashMap<Vec<u8>, IndexEntry>> {
    let mut entries = HashMap::new();
    let cache = repo.path().join("index");
    let Some(meta) = optional(fs::symlink_metadata(&cache))? else {
        return Ok(entries);
    };
    ensure!(meta.is_file(), "Invalid snapshot index");
    // Keep libgit2's stat refresh and lock files private to this attempt.
    // Rename preserves the timestamp used for racily clean entries.
    fs::rename(cache, previous)?;
    let mut index = match Index::open(previous) {
        Ok(index) => index,
        Err(e) if e.class() == ErrorClass::Index => return Ok(entries),
        Err(e) => return Err(e.into()),
    };
    prepare_diff(repo, layout)?;
    repo.set_index(&mut index)?;
    let mut opts = DiffOptions::new();
    opts.include_unmodified(true)
        .include_unreadable(true)
        .skip_binary_check(true)
        .enable_fast_untracked_dirs(true)
        .update_index(true);
    let diff = match repo.diff_index_to_workdir(Some(&index), Some(&mut opts)) {
        Ok(diff) => diff,
        Err(e) if worktree_read_error(repo, &e) => {
            #[cfg(test)]
            super::tests::FALLBACKS.with(|count| count.set(count.get() + 1));
            return Ok(entries);
        }
        Err(e) => return Err(e.into()),
    };
    for delta in diff.deltas() {
        if delta.status() == Delta::Unmodified
            && let Some(path) = delta.old_file().path()
            && let Some(entry) = index.get_path(path, 0)
        {
            entries.insert(entry.path.clone(), entry);
        }
    }
    Ok(entries)
}

pub(super) fn snapshot(
    layout: &Layout,
    repo: &Repository,
    warnings: &mut Vec<String>,
) -> Result<Oid> {
    // Pin the sync store's diff semantics independently of host Git settings.
    let mut local = repo.config()?.open_level(git2::ConfigLevel::Local)?;
    for key in ["core.trustctime", "core.filemode", "core.symlinks"] {
        if !matches!(local.get_bool(key), Ok(true)) {
            local.set_bool(key, true)?;
        }
    }
    let scratch = tempfile::tempdir_in(repo.path())?;
    let mut reusable = reusable_entries(layout, repo, &scratch.path().join("previous"))?;
    // Rebuild membership from today's enumeration, even on an idle tick.
    let next = scratch.path().join("next");
    let mut index = Index::open(&next)?;
    let mut add = |path: &Path, warnings: &mut Vec<String>| -> Result<()> {
        if let Some(entry) = reusable.remove(path.as_os_str().as_bytes()) {
            index.add(&entry)?;
            return Ok(());
        }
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
        if let Some(entry) = entry {
            index.add(&entry)?;
        }
        Ok(())
    };
    visit(layout, true, warnings, &mut add)?;
    warnings.sort();
    warnings.dedup();
    // A ref update or publication may still fail. Even then the next
    // capture compares its complete tree against TIP, never against this cache.
    let tree = index.write_tree_to(repo)?;
    index.write()?;
    fs::rename(next, repo.path().join("index"))?;
    Ok(tree)
}

fn visit(
    layout: &Layout,
    include_untracked: bool,
    warnings: &mut Vec<String>,
    add: &mut impl FnMut(&Path, &mut Vec<String>) -> Result<()>,
) -> Result<()> {
    for name in &layout.repos {
        let dir = if include_untracked {
            snapshot_dir(layout, Path::new(name))?
        } else {
            open_dir(&layout.root, Path::new(name), false)?
        };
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
