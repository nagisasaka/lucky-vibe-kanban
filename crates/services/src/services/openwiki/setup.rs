//! Prepare the private writer checkout. Only the projected Git tree is published.
use std::{fs, io::Write, path::Path};

use anyhow::{Context, ensure};
use utils::repository_memory::reject_symlinks;

use super::management::INSTRUCTIONS;

fn require_regular(path: &Path, metadata: &fs::Metadata) -> anyhow::Result<()> {
    ensure!(
        metadata.is_file(),
        "Invalid maintenance file: {}",
        path.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            metadata.nlink() == 1,
            "Hard-linked maintenance file: {}",
            path.display()
        );
    }
    Ok(())
}

fn write_private_file(path: &Path, content: &[u8]) -> anyhow::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("Missing parent")?)?;
    file.write_all(content)?;
    file.persist(path)?;
    Ok(())
}

/// Upstream can write through instruction aliases. Isolate a repository-local
/// alias before launch and reject paths that would touch another checkout.
fn isolate_instruction(root: &Path, name: &str) -> anyhow::Result<()> {
    let path = root.join(name);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if metadata.is_symlink() {
        let target = path.canonicalize()?;
        ensure!(
            target.starts_with(root.canonicalize()?),
            "Instruction link escapes the maintenance repository: {name}"
        );
        require_regular(&target, &target.metadata()?)?;
        write_private_file(&path, &fs::read(target)?)?;
    } else {
        require_regular(&path, &metadata)?;
        if metadata.permissions().readonly() {
            write_private_file(&path, &fs::read(&path)?)?;
        }
    }
    Ok(())
}

pub(super) fn check_wiki_tree(root: &Path) -> anyhow::Result<()> {
    let wiki = root.join("openwiki");
    reject_symlinks(&wiki)?;
    if !wiki.try_exists()? {
        return Ok(());
    }
    let mut directories = vec![wiki];
    while let Some(dir) = directories.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                directories.push(entry.path());
            } else {
                require_regular(&entry.path(), &fs::symlink_metadata(entry.path())?)?;
            }
        }
    }
    Ok(())
}

pub fn prepare(root: &Path, instructions: &str) -> anyhow::Result<()> {
    reject_symlinks(root)?;
    check_wiki_tree(root)?;
    let workflow = root.join(".github/workflows/openwiki-update.yml");
    reject_symlinks(&workflow)?;
    if workflow.try_exists()? {
        require_regular(&workflow, &workflow.metadata()?)?;
    }
    for name in ["AGENTS.md", "CLAUDE.md"] {
        isolate_instruction(root, name)?;
    }
    fs::create_dir_all(root.join("openwiki"))?;
    write_private_file(&root.join(INSTRUCTIONS), instructions.as_bytes())
}

pub fn verify_instructions(root: &Path, instructions: &str) -> anyhow::Result<()> {
    let path = root.join(INSTRUCTIONS);
    reject_symlinks(&path)?;
    require_regular(&path, &path.metadata()?)?;
    ensure!(
        path.metadata()?.len() == instructions.len() as u64
            && fs::read(&path)? == instructions.as_bytes(),
        "Frozen OpenWiki instructions changed"
    );
    Ok(())
}
