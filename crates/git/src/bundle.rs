//! A receiver advertises only commits it can actually read. The same exchange
//! serves initial placement, progress snapshots, and final Git history.
//! Import never publishes a ref. The caller rechecks ownership before publication.
use std::{
    fs,
    os::unix::fs::symlink,
    path::Path,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};

use crate::GitCli;

const EXPORT: &str = "refs/lvk/transfer";

fn oid(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64) && sha.bytes().all(|c| c.is_ascii_hexdigit())
}

/// Check reachable commits, trees and blobs, even when the ref itself survives
/// loss of an object. Do not consult the worktree or refresh its index.
pub fn healthy(repo: &Path, sha: &str) -> bool {
    oid(sha)
        && GitCli::new()
            .git(repo, ["--no-replace-objects", "cat-file", "-t", sha])
            .is_ok_and(|kind| kind.trim() == "commit")
        && GitCli::executable_path().is_some_and(|git| {
            Command::new(git)
                .current_dir(repo)
                .args([
                    "--no-replace-objects",
                    "rev-list",
                    "--objects",
                    "--no-object-names",
                    "--missing=error",
                    sha,
                    "--",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
}

pub fn offer(repo: &Path, refs: &[&str], wanted: &str) -> Result<Vec<String>> {
    ensure!(oid(wanted), "Invalid requested commit");
    if healthy(repo, wanted) {
        return Ok(vec![wanted.to_owned()]);
    }
    let mut have = Vec::new();
    for reference in refs {
        ensure!(reference.starts_with("refs/"), "Expected a full ref");
        if let Ok(output) = GitCli::new().git(repo, ["show-ref", "--verify", "--hash", reference]) {
            let sha = output.trim();
            if !have.iter().any(|s| s == sha) && healthy(repo, sha) {
                have.push(sha.to_owned());
            }
        }
    }
    Ok(have)
}

/// Produce a single-head bundle. A short-lived bare view advertises the exact
/// requested commit without writing a temporary ref into the source, leaking
/// other branch names, or racing changes to its current branch.
pub fn create(repo: &Path, tip: &str, have: &[String], file: &Path) -> Result<bool> {
    ensure!(healthy(repo, tip), "Source history incomplete");
    if have.iter().any(|s| s == tip) {
        return Ok(false);
    }
    let cli = GitCli::new();
    let view = tempfile::tempdir()?;
    let dir = view.path();
    let format = if tip.len() == 40 { "sha1" } else { "sha256" };
    cli.git(
        dir,
        [
            "init",
            "--bare",
            "--template=",
            &format!("--object-format={format}"),
        ],
    )?;
    let objects = git2::Repository::open(repo)?
        .commondir()
        .join("objects")
        .canonicalize()?;
    symlink(objects, dir.join("source"))?;
    fs::write(dir.join("objects/info/alternates"), "../source\n")?;
    cli.git(dir, ["update-ref", EXPORT, tip])?;
    let mut args = vec!["bundle".into(), "create".into(), "-".into(), EXPORT.into()];
    for sha in have {
        if oid(sha)
            && let Ok(base) = cli.git(dir, ["merge-base", tip, sha])
            && oid(base.trim())
        {
            // A receiver may have a divergent history after amend or reset.
            args.push(format!("^{}", base.trim()));
        }
    }
    let tmp = tempfile::NamedTempFile::new_in(file.parent().context("Missing bundle directory")?)?;
    let output = Command::new(GitCli::executable_path().context("Git executable missing")?)
        .current_dir(dir)
        .args(args)
        .stdout(tmp.as_file().try_clone()?)
        .output()?;
    ensure!(
        output.status.success(),
        "Bundle creation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    tmp.persist(file)?;
    Ok(true)
}

pub fn import(repo: &Path, tip: &str, file: &Path) -> Result<()> {
    ensure!(oid(tip), "Invalid incoming commit");
    let path = std::path::absolute(file)?;
    let path = path.as_os_str();
    let cli = GitCli::new();
    let heads = cli.git(repo, ["bundle".as_ref(), "list-heads".as_ref(), path])?;
    ensure!(
        heads.trim() == format!("{tip} {EXPORT}"),
        "Unexpected bundle heads"
    );
    cli.git(repo, ["bundle".as_ref(), "verify".as_ref(), path])?;
    cli.git(
        repo,
        [
            "-c".as_ref(),
            "transfer.fsckObjects=true".as_ref(),
            "bundle".as_ref(),
            "unbundle".as_ref(),
            path,
        ],
    )?;
    ensure!(healthy(repo, tip), "Incomplete history after import");
    Ok(())
}

/// Refuse detached HEAD or a symbolic branch alias.
pub fn head(worktree: &Path, branch: &str) -> Result<String> {
    let cli = GitCli::new();
    let reference = format!("refs/heads/{branch}");
    cli.git(worktree, ["check-ref-format", &reference])?;
    ensure!(
        cli.git(worktree, ["symbolic-ref", "--no-recurse", "HEAD"])?
            .trim()
            == reference,
        "Unexpected Workspace branch"
    );
    let repo = git2::Repository::open(worktree)?;
    ensure!(!repo.is_bare(), "Expected a checked out Workspace");
    Ok(repo
        .find_reference(&reference)?
        .target()
        .context("Expected a direct branch")?
        .to_string())
}

/// Only called under the Main Workspace mutation lock after validating
/// membership and the linked worktree's owner. A retry also repairs the index
/// if interrupted between the CAS and read-tree. No worktree files are written.
pub fn accept_head(worktree: &Path, branch: &str, sha: &str) -> Result<()> {
    let old = head(worktree, branch)?;
    ensure!(healthy(worktree, sha), "Collected history incomplete");
    let cli = GitCli::new();
    cli.git(
        worktree,
        [
            "update-ref",
            "--no-deref",
            &format!("refs/heads/{branch}"),
            sha,
            &old,
        ],
    )?;
    cli.git(worktree, ["read-tree", "--reset", sha])?;
    ensure!(
        head(worktree, branch)? == sha,
        "Workspace branch changed during collection"
    );
    Ok(())
}
