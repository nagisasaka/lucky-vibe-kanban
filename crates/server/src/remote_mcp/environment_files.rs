//! Non-following runtime file access. The caller authorizes the root.
//! Reads can cross mounts. Recursive removal stays on the explicit target's mount.
#[cfg(target_os = "linux")]
use std::{
    ffi::{CStr, CString, OsStr, OsString},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
    path::PathBuf,
};
use std::{
    fs::{self, File, Metadata},
    io::{Read, Seek, SeekFrom},
    path::{Component, Path},
};

use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use utils::mcp_error::Category;

use super::environment::preflight;

pub(super) fn io_error(error: std::io::Error) -> anyhow::Error {
    use std::io::ErrorKind;
    let message: &'static str = match error.kind() {
        ErrorKind::NotFound => "runtime_file_not_found",
        ErrorKind::PermissionDenied => "runtime_file_permission_denied",
        ErrorKind::NotADirectory => "runtime_path_not_directory_or_symlink",
        ErrorKind::UnexpectedEof => "file_changed: unexpected end of file",
        _ => {
            #[cfg(target_os = "linux")]
            if error.raw_os_error() == Some(libc::ELOOP) {
                return super::errors::rejection_with_message(
                    Category::Permission,
                    "runtime_symlink_rejected",
                );
            }
            "runtime_file_io_unavailable"
        }
    };
    let category = match error.kind() {
        ErrorKind::NotFound => Category::NotFound,
        ErrorKind::PermissionDenied => Category::Permission,
        ErrorKind::UnexpectedEof => Category::Conflict,
        ErrorKind::NotADirectory => Category::Validation,
        _ => Category::Internal,
    };
    super::errors::rejection_with_message(category, message)
}

fn validate(args: &Value, keys: &[&str]) -> Result<()> {
    let object = args
        .as_object()
        .context("runtime file arguments must be an object")?;
    preflight!(
        Category::Validation,
        object.keys().all(|key| keys.contains(&key.as_str())),
        "unknown runtime file argument"
    );
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenPolicy {
    Filesystem,
    ProcessCwd,
    WorkspaceUpload,
}

#[cfg(target_os = "linux")]
fn fd_path(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

#[cfg(target_os = "linux")]
fn open_at(parent: &File, name: &OsStr, flags: libc::c_int) -> Result<File> {
    let name = CString::new(name.as_bytes()).context("runtime path contains NUL")?;
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io_error(std::io::Error::last_os_error()));
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[cfg(target_os = "linux")]
fn open_at2(parent: &File, name: &CStr, flags: libc::c_int, resolve: u64) -> std::io::Result<File> {
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (flags | libc::O_CLOEXEC) as u64;
    how.resolve = resolve;
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            parent.as_raw_fd(),
            name.as_ptr(),
            &how,
            std::mem::size_of_val(&how),
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd as i32) })
}

#[cfg(target_os = "linux")]
pub(super) fn inspect_at(parent: &File, name: &OsStr) -> Result<File> {
    open_at(parent, name, libc::O_PATH | libc::O_NOFOLLOW)
}

#[cfg(target_os = "linux")]
pub(super) fn reopen(file: &File) -> Result<File> {
    // Reopen the pinned inode after checking its type.
    File::open(fd_path(file)).map_err(io_error)
}

#[cfg(target_os = "linux")]
pub(super) fn directory_entries(dir: &File) -> Result<fs::ReadDir> {
    fs::read_dir(fd_path(dir)).map_err(io_error)
}

#[cfg(not(target_os = "linux"))]
fn directory_entries(_dir: &File) -> Result<fs::ReadDir> {
    anyhow::bail!("runtime file access requires Linux")
}

#[cfg(target_os = "linux")]
pub(super) fn filesystem_type(file: &File) -> Result<libc::c_long> {
    let mut filesystem = std::mem::MaybeUninit::<libc::statfs>::uninit();
    if unsafe { libc::fstatfs(file.as_raw_fd(), filesystem.as_mut_ptr()) } != 0 {
        return Err(io_error(std::io::Error::last_os_error()));
    }
    Ok(unsafe { filesystem.assume_init() }.f_type)
}

#[cfg(target_os = "linux")]
pub(super) fn is_kernel_filesystem(kind: libc::c_long) -> bool {
    matches!(kind, libc::PROC_SUPER_MAGIC | libc::SYSFS_MAGIC)
}

#[cfg(target_os = "linux")]
fn kernel_filesystem(file: &File) -> Result<bool> {
    filesystem_type(file).map(is_kernel_filesystem)
}

#[cfg(not(target_os = "linux"))]
fn kernel_filesystem(_file: &File) -> Result<bool> {
    anyhow::bail!("runtime file access requires Linux")
}

#[cfg(target_os = "linux")]
fn open_with_policy(root: &Path, path: &str, directory: bool, policy: OpenPolicy) -> Result<File> {
    preflight!(
        Category::Validation,
        !Path::new(path).is_absolute(),
        "path must be relative to the allowed root"
    );
    let parts: Vec<_> = Path::new(path)
        .components()
        .filter(|p| *p != Component::CurDir)
        .collect();
    preflight!(
        Category::Permission,
        parts.iter().all(|p| matches!(p, Component::Normal(_))),
        "path traversal is forbidden"
    );
    preflight!(
        Category::Validation,
        root.is_absolute(),
        "runtime root must be absolute"
    );
    let root_parts: Vec<_> = root
        .components()
        .filter(|part| *part != Component::RootDir)
        .collect();
    preflight!(
        Category::Validation,
        root_parts
            .iter()
            .all(|part| matches!(part, Component::Normal(_))),
        "runtime root must be canonical"
    );
    let workspace_upload = policy == OpenPolicy::WorkspaceUpload;
    let root_len = root_parts.len();
    let parts: Vec<_> = if workspace_upload {
        root_parts
    } else {
        root_parts.into_iter().chain(parts).collect()
    };
    // Walk the configured root too: an ancestor replaced after configuration
    // must not redirect access through a symlink outside the granted region.
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open("/")
        .map_err(io_error)?;
    for (index, part) in parts.iter().enumerate() {
        let dir = index < root_len || index + 1 < parts.len() || directory;
        let flags = libc::O_NOFOLLOW
            | if dir {
                libc::O_RDONLY | libc::O_DIRECTORY
            } else {
                libc::O_PATH
            };
        // Each component is opened relative to a pinned parent. Renaming a
        // component or swapping it for a symlink cannot redirect this walk.
        file = open_at(&file, part.as_os_str(), flags)?;
    }
    if workspace_upload {
        let name = CString::new(path).context("Workspace path contains NUL")?;
        // Resolve the whole relative path beneath the pinned root, including
        // across concurrent renames. Bind mounts can alias excluded trees.
        file = open_at2(
            &file,
            &name,
            libc::O_PATH,
            libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_XDEV,
        )
        .map_err(|error| {
            if matches!(error.raw_os_error(), Some(libc::EXDEV) | Some(libc::EAGAIN)) {
                super::errors::rejection_with_message(
                    Category::Permission,
                    "Workspace path crosses a mount or changed during resolution",
                )
            } else {
                io_error(error)
            }
        })?;
    }
    let metadata = file.metadata().map_err(io_error)?;
    preflight!(
        Category::Validation,
        policy == OpenPolicy::Filesystem || !kernel_filesystem(&file)?,
        "runtime_kernel_filesystem_denied"
    );
    preflight!(
        Category::Permission,
        !metadata.file_type().is_symlink(),
        "runtime_symlink_rejected"
    );
    preflight!(
        Category::Validation,
        if directory {
            metadata.is_dir()
        } else {
            metadata.is_file()
        },
        "only regular files/directories are supported"
    );
    if workspace_upload {
        use std::os::unix::fs::MetadataExt;
        preflight!(
            Category::Permission,
            metadata.nlink() == 1,
            "Workspace uploads do not accept hard-linked files"
        );
    }
    if directory {
        Ok(file)
    } else {
        // O_PATH allowed type inspection without opening a device/FIFO. Reopen
        // the pinned regular inode, never its potentially substituted pathname.
        reopen(&file)
    }
}

#[cfg(not(target_os = "linux"))]
fn open_with_policy(
    _root: &Path,
    _path: &str,
    _directory: bool,
    _policy: OpenPolicy,
) -> Result<File> {
    anyhow::bail!("runtime file access requires Linux")
}

pub(super) fn open(root: &Path, path: &str, directory: bool) -> Result<File> {
    open_with_policy(root, path, directory, OpenPolicy::Filesystem)
}

pub(super) fn read_workspace_upload(root: &Path, path: &str, limit: u64) -> Result<Vec<u8>> {
    let file = open_with_policy(root, path, false, OpenPolicy::WorkspaceUpload)?;
    let metadata = file.metadata().map_err(io_error)?;
    preflight!(
        Category::Validation,
        metadata.len() <= limit,
        "Workspace file exceeds 20 MiB"
    );
    let mut bytes = Vec::new();
    (&file)
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    preflight!(
        Category::Validation,
        bytes.len() as u64 <= limit,
        "Workspace file exceeds 20 MiB"
    );
    preflight!(
        Category::Conflict,
        stamp(&metadata) == stamp(&file.metadata().map_err(io_error)?)
            && bytes.len() as u64 == metadata.len(),
        "Workspace file changed during reading"
    );
    Ok(bytes)
}

pub(super) fn open_directory(root: &Path, path: &str) -> Result<File> {
    open_with_policy(root, path, true, OpenPolicy::ProcessCwd)
}

#[cfg(target_os = "linux")]
pub(super) fn stamp(meta: &Metadata) -> Value {
    use std::os::unix::fs::MetadataExt;
    json!({"device":meta.dev(),"inode":meta.ino(),"size":meta.len(),"mtime_sec":meta.mtime(),"mtime_nsec":meta.mtime_nsec(),"ctime_sec":meta.ctime(),"ctime_nsec":meta.ctime_nsec()})
}
#[cfg(not(target_os = "linux"))]
pub(super) fn stamp(meta: &Metadata) -> Value {
    json!({"size":meta.len()})
}

pub(super) fn same_file(before: &Value, after: &Value) -> bool {
    before["device"] == after["device"] && before["inode"] == after["inode"]
}

pub(super) fn unchanged_or_grew(before: &Value, after: &Value) -> bool {
    before == after
        || before["size"]
            .as_u64()
            .zip(after["size"].as_u64())
            .is_some_and(|(old, new)| new > old)
}

fn number(args: &Value, key: &str, default: u64, max: u64) -> Result<u64> {
    let value = match args.get(key) {
        Some(value) => value
            .as_u64()
            .context("runtime numeric argument must be an unsigned integer")?,
        None => default,
    };
    preflight!(
        Category::Validation,
        value <= max,
        "runtime numeric argument exceeds maximum"
    );
    Ok(value)
}
fn path(args: &Value) -> Result<&str> {
    args.get("path")
        .map_or(Ok("."), |v| v.as_str().context("path must be a string"))
}

pub(super) fn list(root: &Path, args: Value) -> Result<Value> {
    validate(&args, &["path", "limit", "offset", "snapshot"])?;
    let path = path(&args)?;
    let directory = open(root, path, true)?;
    let before = stamp(&directory.metadata().map_err(io_error)?);
    let limit = number(&args, "limit", 100, u64::MAX)?.min(500) as usize;
    preflight!(Category::Validation, limit > 0, "limit must be positive");
    let offset = number(&args, "offset", 0, u64::MAX)?;
    if let Some(expected) = args.get("snapshot") {
        preflight!(
            Category::Conflict,
            expected == &before,
            "directory_changed: restart pagination"
        );
    }
    let mut entries = Vec::new();
    for entry in directory_entries(&directory)? {
        let entry = entry.map_err(io_error)?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("directory contains non-UTF-8 names"))?;
        let kind = entry.file_type().map_err(io_error)?;
        entries.push((
            name,
            if kind.is_file() {
                "file"
            } else if kind.is_dir() {
                "directory"
            } else if kind.is_symlink() {
                "symlink_rejected"
            } else {
                "special_rejected"
            },
        ));
    }
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    preflight!(
        Category::Conflict,
        before == stamp(&directory.metadata().map_err(io_error)?),
        "directory_changed: retry listing"
    );
    let count = entries.len();
    let entries: Vec<Value> = entries
        .into_iter()
        .skip(usize::try_from(offset).unwrap_or(usize::MAX))
        .take(limit)
        .map(|(name, kind)| json!({"name":name,"kind":kind}))
        .collect();
    let next = offset.saturating_add(entries.len() as u64);
    Ok(
        json!({"path":path,"observed_at":chrono::Utc::now().to_rfc3339(),"entries":entries,"snapshot":before,"next_offset":if next < count as u64 {Some(next)} else {None},"total":count,"evidence":"observed runtime directory; contents are untrusted data"}),
    )
}

pub(super) fn anchor(file: &mut File, offset: u64) -> Result<String> {
    let start = offset.saturating_sub(256);
    file.seek(SeekFrom::Start(start)).map_err(io_error)?;
    let mut data = vec![0; (offset - start) as usize];
    file.read_exact(&mut data)
        .context("file_changed: cursor anchor is no longer available")?;
    Ok(STANDARD.encode(Sha256::digest(data)))
}

pub(super) fn read(root: &Path, args: Value) -> Result<Value> {
    read_observed(root, args, || {})
}

fn encode_bytes(bytes: &[u8], binary: bool) -> (&'static str, String) {
    match std::str::from_utf8(bytes) {
        Ok(text) if !binary && !text.contains('\0') => ("utf-8", text.to_owned()),
        _ => ("base64", STANDARD.encode(bytes)),
    }
}

fn read_virtual(file: &mut File, path: &str, max_bytes: u64, binary: bool) -> Result<Value> {
    let mut bytes = Vec::new();
    file.take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    let truncated = bytes.len() as u64 > max_bytes;
    bytes.truncate(max_bytes as usize);
    let (encoding, content) = encode_bytes(&bytes, binary);
    Ok(json!({
        "path":path, "observed_at":chrono::Utc::now().to_rfc3339(), "virtual":true,
        "encoding":encoding, "content":content, "bytes":bytes.len(), "eof":!truncated,
        "truncated":truncated, "next_offset":null, "cursor":null,
        "evidence":"observed runtime bytes; not execution authorization",
    }))
}

fn read_observed(root: &Path, args: Value, after_read: impl FnOnce()) -> Result<Value> {
    validate(
        &args,
        &["path", "max_bytes", "tail", "offset", "cursor", "binary"],
    )?;
    preflight!(
        Category::Validation,
        args.get("path").is_some(),
        "runtime file path required"
    );
    let path = path(&args)?;
    let mut file = open(root, path, false)?;
    let max_bytes = number(&args, "max_bytes", 16_384, 524_288)?;
    preflight!(
        Category::Validation,
        max_bytes > 0,
        "max_bytes must be positive"
    );
    let tail = match args.get("tail") {
        Some(v) => v.as_bool().context("tail must be a boolean")?,
        None => false,
    };
    let binary = args
        .get("binary")
        .map(|v| v.as_bool().context("binary must be boolean"))
        .transpose()?
        .unwrap_or(false);
    if kernel_filesystem(&file)? {
        preflight!(
            Category::Validation,
            !tail && args.get("offset").is_none() && args.get("cursor").is_none(),
            "virtual_file_position_unsupported"
        );
        return read_virtual(&mut file, path, max_bytes, binary);
    }
    let before = stamp(&file.metadata().map_err(io_error)?);
    let size = before["size"].as_u64().unwrap();
    preflight!(
        Category::Validation,
        !(tail && args.get("cursor").is_some()),
        "tail and cursor cannot be combined"
    );
    preflight!(
        Category::Validation,
        !(args.get("offset").is_some() && (tail || args.get("cursor").is_some())),
        "offset cannot be combined with tail or cursor"
    );
    let mut offset = if tail {
        size.saturating_sub(max_bytes)
    } else {
        number(&args, "offset", 0, u64::MAX)?
    };
    if let Some(cursor) = args.get("cursor") {
        preflight!(
            Category::Validation,
            cursor["path"].as_str() == Some(path),
            "cursor path mismatch"
        );
        preflight!(
            Category::Validation,
            same_file(&cursor["snapshot"], &before),
            "file_rotated: restart reading"
        );
        offset = cursor["offset"].as_u64().context("invalid cursor offset")?;
        let old_size = cursor["snapshot"]["size"]
            .as_u64()
            .context("invalid cursor snapshot")?;
        preflight!(
            Category::Conflict,
            size >= old_size && size >= offset,
            "file_truncated: restart reading"
        );
        preflight!(
            Category::Conflict,
            cursor["anchor"].as_str() == Some(anchor(&mut file, offset)?.as_str()),
            "file_changed: cursor anchor differs; restart reading"
        );
        preflight!(
            Category::Conflict,
            unchanged_or_grew(&cursor["snapshot"], &before),
            "file_changed: same-size rewrite; restart reading"
        );
    }
    preflight!(
        Category::Validation,
        offset <= size,
        "offset exceeds current file size"
    );
    // Inspect at most one character on each side of the requested byte range.
    let start = offset.saturating_sub(3);
    file.seek(SeekFrom::Start(start)).map_err(io_error)?;
    let mut window = Vec::new();
    (&mut file)
        .take((offset - start + max_bytes + 3).min(size - start))
        .read_to_end(&mut window)
        .map_err(io_error)?;
    let mut first = (offset - start) as usize;
    preflight!(
        Category::Conflict,
        first <= window.len(),
        "file_truncated: restart reading"
    );
    let mut end = (first + max_bytes as usize).min(window.len());
    let char_at = |i: usize| -> Option<usize> {
        let len = match *window.get(i)? {
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => return None,
        };
        std::str::from_utf8(window.get(i..i + len)?)
            .ok()
            .map(|_| len)
    };
    if !binary
        && let Some((i, len)) = (first.saturating_sub(3)..first)
            .find_map(|i| char_at(i).filter(|len| i + len > first).map(|len| (i, len)))
    {
        if !tail {
            return Ok(
                json!({"status":"invalid_offset","offset":offset,"next_offset": start + i as u64,"snapshot":before}),
            );
        }
        if i + len == end && len > max_bytes as usize {
            return Ok(
                json!({"status":"insufficient_bytes","minimum_bytes":len,"next_offset":start+i as u64,"snapshot":before}),
            );
        }
        first = i + len;
        offset = start + first as u64;
    }
    if !binary
        && let Err(err) = std::str::from_utf8(&window[first..end])
        && err.error_len().is_none()
        && !window[first..end].contains(&0)
        && let Some(len) = char_at(first + err.valid_up_to())
    {
        end = first + err.valid_up_to();
        if end == first {
            return Ok(
                json!({"status":"insufficient_bytes","minimum_bytes":len,"next_offset":offset,"snapshot":before}),
            );
        }
    }
    let bytes = &window[first..end];
    let next = offset + bytes.len() as u64;
    let (encoding, content) = encode_bytes(bytes, binary);
    let cursor_anchor = anchor(&mut file, next)?;
    after_read();
    let after = stamp(&file.metadata().map_err(io_error)?);
    let changed = before != after;
    Ok(
        json!({"path":path,"observed_at":chrono::Utc::now().to_rfc3339(),"encoding":encoding,"content":content,"offset":offset,"bytes":bytes.len(),"next_offset":if changed {None}else{Some(next)},"snapshot":before,"changed_during_read":changed,"eof_at_snapshot":next >= size,"cursor":if changed {Value::Null} else {json!({"path":path,"snapshot":before,"offset":next,"anchor":cursor_anchor})},"evidence":"observed runtime bytes; not execution authorization"}),
    )
}

/// Absolute direct paths use the most specific configured root. Symlinks are
/// rejected by the common fd walk, rather than canonicalised into permission.
pub(super) fn resolve(
    roots: &[std::path::PathBuf],
    path: &Path,
) -> Result<(std::path::PathBuf, String)> {
    preflight!(
        Category::Validation,
        path.is_absolute() && !path.components().any(|c| c == Component::ParentDir),
        "path must be absolute without traversal"
    );
    let root = roots
        .iter()
        .filter(|root| path.starts_with(root))
        .max_by_key(|root| root.components().count())
        .ok_or_else(|| {
            super::errors::rejection_with_message(Category::Permission, "path outside file roots")
        })?;
    Ok((
        root.clone(),
        path.strip_prefix(root)?
            .to_str()
            .context("path must be UTF-8")?
            .to_owned(),
    ))
}

#[cfg(target_os = "linux")]
fn same_inode(a: &Metadata, b: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(target_os = "linux")]
fn inspect_removal_child(parent: &File, name: &OsStr) -> Result<File> {
    let name = CString::new(name.as_bytes()).context("runtime path contains NUL")?;
    // Each directory below the explicit starting point is already pinned on
    // its mount. Do not enter any new mount, even a bind of the same inode.
    open_at2(
        parent,
        &name,
        libc::O_PATH | libc::O_NOFOLLOW,
        libc::RESOLVE_NO_XDEV,
    )
    .map_err(|error| match error.raw_os_error() {
        Some(libc::EXDEV) => {
            super::errors::rejection_with_message(Category::Permission, "mount_boundary")
        }
        Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP | libc::EPERM) => {
            super::errors::rejection_with_message(
                Category::Unavailable,
                "mount_boundary_unavailable",
            )
        }
        _ => io_error(error),
    })
}

#[cfg(target_os = "linux")]
fn removal_failure(relative: &Path, error: &anyhow::Error) -> Value {
    let relative = if relative.as_os_str().is_empty() {
        Path::new(".")
    } else {
        relative
    };
    let path = relative.to_str().map_or_else(
        || relative.as_os_str().as_bytes().escape_ascii().to_string(),
        str::to_owned,
    );
    json!({"relative_path":path,"reason":super::errors::message(error)})
}

#[cfg(target_os = "linux")]
fn remove_pinned_entry(parent: &File, name: &OsStr, meta: &Metadata) -> Result<()> {
    let entry = fd_path(parent).join(name);
    let current = fs::symlink_metadata(&entry).map_err(io_error)?;
    preflight!(
        Category::Conflict,
        same_inode(meta, &current),
        "target_conflict: changed during recursive deletion"
    );
    if meta.is_dir() {
        fs::remove_dir(entry).map_err(io_error)
    } else {
        fs::remove_file(entry).map_err(io_error)
    }
}

#[cfg(target_os = "linux")]
struct RemovalDirectory {
    name: OsString,
    file: File,
    meta: Metadata,
    entries: fs::ReadDir,
    failures_before: usize,
}

#[cfg(target_os = "linux")]
impl RemovalDirectory {
    fn new(name: OsString, file: File, meta: Metadata, failures_before: usize) -> Result<Self> {
        let entries = directory_entries(&file)?;
        Ok(Self {
            name,
            file,
            meta,
            entries,
            failures_before,
        })
    }
}

#[cfg(target_os = "linux")]
fn remove_tree(parent: &File, name: &OsStr, file: File, meta: Metadata) -> Result<Vec<Value>> {
    let mut failures = Vec::new();
    let mut relative = PathBuf::new();
    let mut directories = vec![RemovalDirectory::new(name.to_owned(), file, meta, 0)?];
    while let Some(directory) = directories.last_mut() {
        let result = match directory.entries.next() {
            Some(Ok(entry)) => {
                let name = entry.file_name();
                relative.push(&name);
                let child = inspect_removal_child(&directory.file, &name).and_then(|file| {
                    let meta = file.metadata().map_err(io_error)?;
                    if meta.is_dir() {
                        RemovalDirectory::new(name, file, meta, failures.len()).map(Some)
                    } else {
                        remove_pinned_entry(&directory.file, &name, &meta).map(|()| None)
                    }
                });
                match child {
                    Ok(Some(child)) => {
                        directories.push(child);
                        continue;
                    }
                    Ok(None) => Ok(()),
                    Err(error) => Err(error),
                }
            }
            next => {
                let directory = directories.pop().expect("current directory");
                if let Some(Err(error)) = next {
                    Err(io_error(error))
                } else if failures.len() != directory.failures_before {
                    Ok(())
                } else {
                    let parent = directories.last().map_or(parent, |dir| &dir.file);
                    remove_pinned_entry(parent, &directory.name, &directory.meta)
                }
            }
        };
        // Entries that disappeared while we were scanning need no removal.
        if let Err(error) = result
            && (relative.as_os_str().is_empty()
                || super::errors::diagnostic(&error, false).category != Category::NotFound)
        {
            failures.push(removal_failure(&relative, &error));
        }
        relative.pop();
    }
    Ok(failures)
}

/// Pin the parent, reject special/aliased targets, then change its directory entry.
/// This is a trusted operational boundary, not isolation from concurrent OS writers.
#[cfg(target_os = "linux")]
pub(super) fn change(
    roots: &[std::path::PathBuf],
    protected_paths: &[std::path::PathBuf],
    action: &str,
    target: &Path,
    content: Option<&str>,
    expected: Option<&Value>,
    recursive: bool,
) -> Result<Value> {
    use std::io::Write;
    resolve(roots, target)?;
    preflight!(
        Category::Validation,
        matches!(action, "write" | "delete"),
        "Unknown file change action"
    );
    super::environment::protect_workspace(target, protected_paths, action == "delete")?;
    let parent = target.parent().context("Cannot change filesystem root")?;
    let name = target
        .file_name()
        .context("Cannot change filesystem root")?;
    // Walking from / validates even configured ancestors; root itself may be a target.
    let directory = open(
        Path::new("/"),
        parent
            .strip_prefix("/")?
            .to_str()
            .context("path must be UTF-8")?,
        true,
    )?;
    let pinned_parent = fd_path(&directory);
    let actual = fs::read_link(&pinned_parent).map_err(io_error)?.join(name);
    preflight!(
        Category::Conflict,
        actual == target,
        "path changed during resolution; reobserve"
    );
    resolve(roots, &actual)?;
    super::environment::protect_workspace(&actual, protected_paths, action == "delete")?;
    let entry = pinned_parent.join(name);
    let before = match fs::symlink_metadata(&entry) {
        Ok(meta) => {
            preflight!(
                Category::Validation,
                meta.is_file() || meta.is_dir(),
                "only regular files/directories are supported"
            );
            Some(meta)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(io_error(e)),
    };
    if let Some(expected) = expected {
        preflight!(
            Category::Conflict,
            before.as_ref().is_some_and(|m| stamp(m) == *expected),
            "target_conflict: identity changed; reobserve"
        );
    }
    if action == "write" {
        preflight!(
            Category::Validation,
            before.as_ref().is_none_or(|m| m.is_file()),
            "write target must be a regular file"
        );
        let content = content.context("Write content required")?;
        let mut temp = tempfile::NamedTempFile::new_in(&pinned_parent)?;
        if let Some(meta) = &before {
            temp.as_file().set_permissions(meta.permissions())?;
        }
        temp.write_all(content.as_bytes())?;
        temp.as_file().sync_all()?;
        // Catch normal concurrent replacement; this is not a compare-and-swap syscall.
        let current = fs::symlink_metadata(&entry).ok();
        preflight!(
            Category::Conflict,
            current.as_ref().map(stamp) == before.as_ref().map(stamp),
            "target_conflict: changed before replacement"
        );
        temp.persist(&entry).map_err(|e| e.error)?;
        return Ok(match fs::metadata(entry) {
            Ok(meta) => {
                json!({"path":target,"status":"written","bytes":content.len(),"snapshot":stamp(&meta)})
            }
            Err(_) => {
                json!({"path":target,"status":"uncertain","message":"Replacement completed but final observation unavailable; reobserve before retrying"})
            }
        });
    }
    let Some(meta) = before else {
        return Ok(json!({"path":target,"status":"not_found","deleted":false}));
    };
    if meta.is_dir() && recursive {
        let failures = inspect_at(&directory, name)
            .and_then(|dir| {
                let current = dir.metadata().map_err(io_error)?;
                preflight!(
                    Category::Conflict,
                    stamp(&meta) == stamp(&current),
                    "target_conflict: changed before recursive deletion"
                );
                remove_tree(&directory, name, dir, current)
            })
            .unwrap_or_else(|error| vec![removal_failure(Path::new("."), &error)]);
        return if failures.is_empty() {
            Ok(json!({"path":target,"status":"deleted","deleted":true}))
        } else {
            Ok(json!({
                "path":target,"status":"failed","deleted":false,"partial_possible":true,
                "message":failures[0]["reason"], "failures":failures,
            }))
        };
    }
    let result = if meta.is_dir() {
        fs::remove_dir(&entry)
    } else {
        fs::remove_file(&entry)
    };
    match result {
        Ok(()) => Ok(json!({"path":target,"status":"deleted","deleted":true})),
        Err(e) => Ok(
            json!({"path":target,"status":"failed","deleted":false,"partial_possible":false,"message":io_error(e).to_string()}),
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    #[cfg(target_os = "linux")]
    #[test]
    fn kernel_filesystem_reads_are_bounded_and_keep_upload_and_cwd_policy() {
        let proc = Path::new("/proc");
        let sys = Path::new("/sys");
        assert_eq!(fs::metadata(proc.join("version")).unwrap().len(), 0);
        let whole = read(proc, json!({"path":"version"})).unwrap();
        assert!(whole["content"].as_str().unwrap().contains("Linux"));
        assert_eq!(whole["eof"], true);
        assert_eq!(whole["truncated"], false);
        assert_eq!(
            read(proc, json!({"path":"version","max_bytes":whole["bytes"]})).unwrap()["eof"],
            true
        );
        let truncated = read(proc, json!({"path":"version","max_bytes":4,"binary":true})).unwrap();
        assert_eq!(truncated["bytes"], 4);
        assert_eq!(truncated["encoding"], "base64");
        assert_eq!(truncated["eof"], false);
        assert_eq!(truncated["truncated"], true);
        assert!(truncated["cursor"].is_null());
        for args in [
            json!({"path":"version","offset":0}),
            json!({"path":"version","tail":true}),
            json!({"path":"version","cursor":{}}),
        ] {
            assert_eq!(
                super::super::errors::message(&read(proc, args).unwrap_err()),
                "virtual_file_position_unsupported"
            );
        }
        assert!(read(proc, json!({"path":"self/status"})).is_err());
        assert!(list(proc, json!({})).is_ok());
        assert!(list(sys, json!({})).is_ok());
        for error in [
            read_workspace_upload(proc, "version", 1024).unwrap_err(),
            open_directory(proc, ".").unwrap_err(),
            open_directory(sys, ".").unwrap_err(),
        ] {
            assert_eq!(
                super::super::errors::message(&error),
                "runtime_kernel_filesystem_denied"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn recursive_delete_unlinks_symlinks_without_following() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("tree");
        let preserved = dir.path().join("keep");
        fs::create_dir_all(tree.join("nested")).unwrap();
        fs::write(tree.join("nested/log"), b"data").unwrap();
        fs::create_dir_all(&preserved).unwrap();
        fs::write(preserved.join("secret"), b"preserved").unwrap();
        symlink(&preserved, tree.join("alias")).unwrap();
        let result = change(
            &[dir.path().to_owned()],
            &[],
            "delete",
            &tree,
            None,
            None,
            true,
        )
        .unwrap();
        assert_eq!(result["status"], "deleted");
        assert!(!tree.exists());
        assert_eq!(fs::read(preserved.join("secret")).unwrap(), b"preserved");
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "run inside a private user and mount namespace with permission to mount"]
    fn recursive_delete_stops_at_directory_file_and_other_fs_mounts() {
        use std::{os::unix::fs::MetadataExt, ptr};

        struct Mount(CString);
        impl Mount {
            fn new(source: &CStr, target: &Path, kind: &CStr, flags: libc::c_ulong) -> Self {
                let target = CString::new(target.as_os_str().as_bytes()).unwrap();
                let result = unsafe {
                    libc::mount(
                        source.as_ptr(),
                        target.as_ptr(),
                        kind.as_ptr(),
                        flags,
                        ptr::null(),
                    )
                };
                assert_eq!(result, 0, "mount: {}", std::io::Error::last_os_error());
                Self(target)
            }
        }
        impl Drop for Mount {
            fn drop(&mut self) {
                // Drop before attempting to remove the temporary directory.
                unsafe { libc::umount2(self.0.as_ptr(), libc::MNT_DETACH) };
            }
        }

        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        let tree = root.join("tree");
        let source = root.join("source");
        let bind_dir = tree.join("bind-dir");
        let bind_file = tree.join("bind-file");
        let tmpfs = tree.join("tmpfs");
        for dir in [&source, &bind_dir, &tmpfs] {
            fs::create_dir_all(dir).unwrap();
        }
        let data = source.join("data");
        fs::write(&data, b"protected").unwrap();
        fs::write(&bind_file, []).unwrap();
        fs::write(tree.join("ordinary"), b"delete me").unwrap();

        let source_name = CString::new(source.as_os_str().as_bytes()).unwrap();
        let data_name = CString::new(data.as_os_str().as_bytes()).unwrap();
        let _bind_dir = Mount::new(&source_name, &bind_dir, c"", libc::MS_BIND);
        let _bind_file = Mount::new(&data_name, &bind_file, c"", libc::MS_BIND);
        let _tmpfs = Mount::new(c"tmpfs", &tmpfs, c"tmpfs", 0);
        fs::write(tmpfs.join("data"), b"protected").unwrap();
        let dev = |path| fs::metadata(path).unwrap().dev();
        assert_eq!(dev(&tree), dev(&bind_dir));
        assert_eq!(dev(&tree), dev(&bind_file));
        assert_ne!(dev(&tree), dev(&tmpfs));

        assert_eq!(
            read(root, json!({"path":"tree/bind-file"})).unwrap()["content"],
            "protected"
        );
        let delete =
            |path: &Path| change(&[root.to_owned()], &[], "delete", path, None, None, true);
        let result = delete(&tree).unwrap();
        assert_eq!(result["status"], "failed");
        assert_eq!(result["partial_possible"], true);
        let failures = result["failures"].as_array().unwrap();
        assert_eq!(failures.len(), 3);
        for name in ["bind-dir", "bind-file", "tmpfs"] {
            assert!(failures.contains(&json!({"relative_path":name,"reason":"mount_boundary"})));
        }
        assert_eq!(fs::read(&data).unwrap(), b"protected");
        assert_eq!(fs::read(&bind_file).unwrap(), b"protected");
        assert_eq!(fs::read(tmpfs.join("data")).unwrap(), b"protected");
        assert!(!tree.join("ordinary").exists());

        // An explicit mount root can be entered, though the OS keeps the mount
        // point itself until it is unmounted.
        assert_eq!(delete(&tmpfs).unwrap()["status"], "failed");
        assert!(!tmpfs.join("data").exists());
        assert!(tmpfs.is_dir());
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn rejects_replaced_root_ancestor() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("parent");
        let root = parent.join("root");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("log"), b"permitted").unwrap();
        let first = read(&root, json!({"path":"log"})).unwrap();
        assert!(first["observed_at"].as_str().is_some());
        assert!(
            list(&root, json!({})).unwrap()["observed_at"]
                .as_str()
                .is_some()
        );
        fs::rename(&parent, dir.path().join("moved")).unwrap();
        symlink(dir.path().join("moved"), &parent).unwrap();
        assert!(read(&root, json!({"path":"log"})).is_err());
        assert!(list(&root, json!({})).is_err());
    }
    #[test]
    fn validates_input_without_relying_on_mcp_schema() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("log"), b"text").unwrap();
        for args in [
            json!({}),
            json!({"path":"log","tail":"yes"}),
            json!({"path":"log","extra":true}),
            json!({"path":"log","max_bytes":-1}),
            json!({"path":"log","tail":true,"offset":0}),
        ] {
            assert!(read(dir.path(), args).is_err());
        }
        assert!(list(dir.path(), json!({"extra":true})).is_err());
        assert!(list(dir.path(), json!([])).is_err());
        let missing = read(dir.path(), json!({"path":"missing"})).unwrap_err();
        assert_eq!(
            super::super::errors::message(&missing),
            "runtime_file_not_found"
        );
        let denied = io_error(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert_eq!(
            super::super::errors::message(&denied),
            "runtime_file_permission_denied"
        );
    }

    use super::*;
    #[test]
    fn tail_incremental_rotation_truncation_and_binary() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("app.log");
        fs::write(&p, b"abcdefgh").unwrap();
        let first = read(
            dir.path(),
            json!({"path":"app.log","tail":true,"max_bytes":4}),
        )
        .unwrap();
        assert_eq!(first["content"], "efgh");
        fs::OpenOptions::new()
            .append(true)
            .open(&p)
            .unwrap()
            .write_all(b"ijk")
            .unwrap();
        let second = read(
            dir.path(),
            json!({"path":"app.log","cursor":first["cursor"]}),
        )
        .unwrap();
        assert_eq!(second["content"], "ijk");
        fs::write(&p, b"a").unwrap();
        assert!(
            read(
                dir.path(),
                json!({"path":"app.log","cursor":second["cursor"]})
            )
            .unwrap_err()
            .to_string()
            .contains("truncated")
        );
        fs::rename(&p, dir.path().join("old.log")).unwrap();
        fs::write(&p, [0, 255, 1]).unwrap();
        assert!(
            read(
                dir.path(),
                json!({"path":"app.log","cursor":first["cursor"]})
            )
            .unwrap_err()
            .to_string()
            .contains("rotated")
        );
        assert_eq!(
            read(dir.path(), json!({"path":"app.log"})).unwrap()["encoding"],
            "base64"
        );
    }
    #[test]
    fn listing_pagination_and_bounds() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["z", "a", "b"] {
            fs::write(dir.path().join(name), b"text").unwrap();
        }
        let page = list(dir.path(), json!({"limit":2})).unwrap();
        assert_eq!(page["entries"][0]["name"], "a");
        let next = list(
            dir.path(),
            json!({"limit":2,"offset":page["next_offset"],"snapshot":page["snapshot"]}),
        )
        .unwrap();
        assert_eq!(next["entries"][0]["name"], "z");
        fs::write(dir.path().join("c"), b"").unwrap();
        assert!(list(dir.path(), json!({"snapshot":page["snapshot"]})).is_err());
        assert!(read(dir.path(), json!({"path":"a","max_bytes":524289})).is_err());
        assert!(list(dir.path(), json!({"limit":0})).is_err());
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn rejects_traversal_symlinks_special_and_missing() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), b"text").unwrap();
        symlink("a", dir.path().join("link")).unwrap();
        symlink("/etc", dir.path().join("outside")).unwrap();
        for path in [
            "../a",
            "/etc/passwd",
            "link",
            "outside/passwd",
            "missing",
            ".",
        ] {
            assert!(read(dir.path(), json!({"path":path})).is_err(), "{path}");
        }
        let socket = std::os::unix::net::UnixListener::bind(dir.path().join("socket")).unwrap();
        assert!(read(dir.path(), json!({"path":"socket"})).is_err());
        drop(socket);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn rejects_fifo_without_blocking_and_denied_file() {
        use std::{
            ffi::CString,
            os::unix::{ffi::OsStrExt, fs::PermissionsExt},
        };
        let dir = tempfile::tempdir().unwrap();
        let fifo = CString::new(dir.path().join("fifo").as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(read(dir.path(), json!({"path":"fifo"})).is_err());
        let denied = dir.path().join("denied");
        fs::write(&denied, b"private").unwrap();
        fs::set_permissions(&denied, fs::Permissions::from_mode(0o0)).unwrap();
        // Root bypasses DAC; regular deployments exercise the permission error.
        if unsafe { libc::geteuid() } != 0 {
            assert!(read(dir.path(), json!({"path":"denied"})).is_err());
        }
    }

    #[test]
    #[ignore = "allocation measurement; run alone to exclude other fixture RSS"]
    fn runtime_response_allocation_is_bounded() {
        fn rss() -> usize {
            fs::read_to_string("/proc/self/status")
                .unwrap()
                .lines()
                .find_map(|line| line.strip_prefix("VmRSS:"))
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap()
                .parse::<usize>()
                .unwrap()
                * 1024
        }
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("log"), vec![1; 524288]).unwrap();
        let before = rss();
        let read = read(dir.path(), json!({"path":"log","max_bytes":524288})).unwrap();
        let response = rmcp::model::CallToolResult::structured(read);
        let serialized = serde_json::to_vec(&response).unwrap();
        let after = rss();
        eprintln!(
            "512 KiB escaped response: {} JSON bytes; retained RSS delta {} bytes",
            serialized.len(),
            after.saturating_sub(before)
        );
        assert!(serialized.len() < 8 * 1024 * 1024);
        assert!(after.saturating_sub(before) < 64 * 1024 * 1024);
    }

    #[test]
    fn utf8_reads_preserve_boundaries_and_changed_snapshots_invalidate_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        fs::write(&path, "あいう").unwrap();
        let fragment = read(dir.path(), json!({"path":"log","max_bytes":1})).unwrap();
        assert_eq!(fragment["minimum_bytes"], 3);
        let page = read(dir.path(), json!({"path":"log","max_bytes":5})).unwrap();
        assert_eq!(page["content"], "あ");
        assert_eq!(page["next_offset"], 3);
        assert_eq!(
            read(dir.path(), json!({"path":"log","offset":1})).unwrap()["next_offset"],
            0
        );
        assert_eq!(
            read(dir.path(), json!({"path":"log","tail":true,"max_bytes":5})).unwrap()["content"],
            "う"
        );
        assert_eq!(
            read(
                dir.path(),
                json!({"path":"log","max_bytes":1,"binary":true})
            )
            .unwrap()["encoding"],
            "base64"
        );
        let changed = read_observed(dir.path(), json!({"path":"log"}), || {
            fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(b"appended")
                .unwrap();
        })
        .unwrap();
        assert_eq!(changed["changed_during_read"], true);
        assert!(changed["cursor"].is_null());
    }

    #[test]
    fn cursor_rejects_rewritten_anchor_and_wrong_path() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("log"), b"original").unwrap();
        let page = read(dir.path(), json!({"path":"log"})).unwrap();
        fs::write(dir.path().join("log"), b"rewritten and longer").unwrap();
        assert!(
            read(dir.path(), json!({"path":"log","cursor":page["cursor"]}))
                .unwrap_err()
                .to_string()
                .contains("file_changed")
        );
        fs::write(dir.path().join("another"), b"original").unwrap();
        assert!(
            read(
                dir.path(),
                json!({"path":"another","cursor":page["cursor"]})
            )
            .unwrap_err()
            .to_string()
            .contains("path mismatch")
        );
    }
}
