//! File access below a trusted Linux Workspace. Never resolve symlinks or
//! cross a nested mount, including when a writer replaces an ancestor.
use std::{
    fs::File,
    io,
    os::fd::AsRawFd,
    path::{Component, Path, PathBuf},
};

use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, mkdirat, openat2};

/// Use for a single validated basename only, keeping the parent alive.
pub fn anchor(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

pub fn open_dir(root: &Path, relative: &Path, create: bool) -> io::Result<File> {
    if !root.is_absolute()
        || !relative
            .components()
            .all(|p| matches!(p, Component::Normal(_)))
    {
        return Err(io::Error::other(
            "Workspace requires absolute root and relative path",
        ));
    }
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY;
    let resolve = ResolveFlags::NO_SYMLINKS;
    let mut dir = openat2(CWD, root, flags, Mode::empty(), resolve)?;
    let resolve = resolve | ResolveFlags::BENEATH | ResolveFlags::NO_XDEV;
    if !create && !relative.as_os_str().is_empty() {
        return Ok(openat2(dir, relative, flags, Mode::empty(), resolve)?.into());
    }
    for part in relative {
        if let Err(e) = mkdirat(&dir, part, Mode::RWXU)
            && e != rustix::io::Errno::EXIST
        {
            return Err(e.into());
        }
        dir = openat2(dir, part, flags, Mode::empty(), resolve)?;
    }
    Ok(dir.into())
}

pub fn open_file(root: &Path, relative: &Path) -> io::Result<File> {
    let parent = open_dir(
        root,
        relative
            .parent()
            .ok_or_else(|| io::Error::other("Empty path"))?,
        false,
    )?;
    let name = relative
        .file_name()
        .ok_or_else(|| io::Error::other("Invalid filename"))?;
    let file: File = openat2(
        parent,
        name,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV | ResolveFlags::BENEATH,
    )?
    .into();
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("Not a regular file"));
    }
    Ok(file)
}
