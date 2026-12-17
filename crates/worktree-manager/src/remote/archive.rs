//! The source is a staging directory containing only the extras. The transfer is temporary,
//! never a recovery copy. Explicit ignored files go to the Worker once.
use std::{
    collections::HashSet,
    fs::{self, File, Permissions},
    io::{self, ErrorKind, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{PermissionsExt, symlink},
    },
    path::Path,
};

use anyhow::{Context, Result, ensure};
use git::confined::{anchor, open_dir, open_file};
use tar::{Builder, EntryType, Header};
use tempfile::NamedTempFile;

use super::Placement;

const LOCAL: &str = ".lvk/local";
const ATTACHMENTS: &str = ".lvk/attachments";
const INSTRUCTIONS: &str = "AGENTS.md";

/// Write to an owner-only file. The transfer owner discards the file when
/// delivery completes or fails. Do not put it inside the Workspace.
pub fn pack(p: &Placement, root: &Path, archive: &Path) -> Result<()> {
    p.validate()?;
    ensure!(
        archive.is_absolute() && !archive.starts_with(root),
        "Invalid Archive destination"
    );
    let mut tmp = NamedTempFile::new_in(archive.parent().context("Missing Archive parent")?)?;
    let mut tar = Builder::new(tmp.as_file_mut());
    let dir = open_dir(root, Path::new(""), false)?;
    for repo in &p.repos {
        collect(&mut tar, root, Path::new(&repo.worktree_name))?;
    }
    for path in [LOCAL, ATTACHMENTS] {
        match open_dir(root, Path::new(path), false) {
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            result => {
                result?;
                collect(&mut tar, root, Path::new(path))?;
            }
        }
    }
    if !super::missing(&anchor(&dir).join(INSTRUCTIONS))? {
        append(&mut tar, root, Path::new(INSTRUCTIONS))?;
    }
    tar.finish()?;
    drop(tar);
    tmp.persist(archive)?;
    Ok(())
}

fn collect(tar: &mut Builder<&mut File>, root: &Path, relative: &Path) -> Result<()> {
    let dir = open_dir(root, relative, false)?;
    for entry in fs::read_dir(anchor(&dir))? {
        let item = entry?;
        if item.file_name() == ".git" {
            continue;
        }
        let path = relative.join(item.file_name());
        if item.file_type()?.is_dir() {
            collect(tar, root, &path)?;
        } else {
            append(tar, root, &path)?;
        }
    }
    Ok(())
}

fn append(tar: &mut Builder<&mut File>, root: &Path, relative: &Path) -> Result<()> {
    let parent = open_dir(root, relative.parent().unwrap(), false)?;
    let path = anchor(&parent).join(relative.file_name().unwrap());
    let mut header = Header::new_gnu();
    if fs::symlink_metadata(&path)?.is_symlink() {
        let link = fs::read_link(path)?;
        header.set_entry_type(EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        let text = link.as_os_str().as_bytes();
        if header.set_link_name_literal(text).is_err() {
            // append_link normalizes repeated separators. Retain the exact
            // readlink bytes in a GNU long-link entry instead.
            let mut long = Header::new_gnu();
            long.set_entry_type(EntryType::GNULongLink);
            long.set_size(text.len() as u64 + 1);
            long.set_mode(0o600);
            tar.append_data(&mut long, "@LongLink", text.chain(&b"\0"[..]))?;
        }
        tar.append_data(&mut header, relative, io::empty())?;
    } else {
        let file = open_file(root, relative)?;
        let meta = file.metadata()?;
        header.set_entry_type(EntryType::Regular);
        header.set_mode(meta.permissions().mode() & 0o777);
        header.set_size(meta.len());
        let mut content = file.take(meta.len());
        tar.append_data(&mut header, relative, &mut content)?;
        ensure!(content.limit() == 0, "File truncated during placement");
    }
    Ok(())
}

fn allowed(p: &Placement, path: &Path) -> bool {
    path.as_os_str()
        .as_bytes()
        .split(|b| *b == b'/')
        .all(|c| !matches!(c, b"" | b".." | b"." | b".git"))
        && (path == Path::new(INSTRUCTIONS)
            || [LOCAL, ATTACHMENTS]
                .into_iter()
                .chain(p.repos.iter().map(|r| r.worktree_name.as_str()))
                .any(|base| path.starts_with(base) && path != Path::new(base)))
}

/// Never use tar's bulk extraction. Pin the parent of each admitted member
/// without following or replacing anything already in the checkout.
pub fn unpack_extras(p: &Placement, root: &Path, archive: &Path) -> Result<()> {
    p.validate()?;
    let mut tar = tar::Archive::new(File::open(archive)?);
    let mut seen = HashSet::new();
    for item in tar.entries()? {
        let mut item = item?;
        let path = item.path()?.into_owned();
        ensure!(
            allowed(p, &path) && seen.insert(path.clone()),
            "Unexpected Archive path"
        );
        let kind = item.header().entry_type();
        ensure!(
            kind.is_symlink() || kind.is_file(),
            "Unsupported Archive entry"
        );
        let mut install = || -> Result<()> {
            let parent = open_dir(root, path.parent().unwrap(), true)?;
            let dir = anchor(&parent);
            let dst = dir.join(path.file_name().unwrap());
            if !super::missing(&dst)? {
                return Ok(());
            }
            if kind.is_symlink() {
                let target = item.link_name()?.context("Missing symlink target")?;
                symlink(target, dst)?;
            } else {
                let mut tmp = NamedTempFile::new_in(&dir)?;
                let size = item.size();
                ensure!(
                    io::copy(&mut item, &mut tmp)? == size,
                    "Truncated Archive entry"
                );
                let mode = item.header().mode()? & 0o777;
                tmp.as_file()
                    .set_permissions(Permissions::from_mode(mode))?;
                tmp.persist_noclobber(dst)?;
            }
            Ok(())
        };
        if let Err(error) = install() {
            if !p.repos.iter().any(|r| path.starts_with(&r.worktree_name)) {
                return Err(error);
            }
            tracing::warn!(?path, %error, "Skipping Workspace copy");
        }
    }
    // The tar reader accepts EOF at any entry boundary. Our Builder writes
    // two zero blocks; entries() consumed the first. Require the other one.
    let mut trailer = [0; 512];
    tar.into_inner().read_exact(&mut trailer)?;
    ensure!(trailer == [0; 512], "Missing Archive trailer");
    Ok(())
}
