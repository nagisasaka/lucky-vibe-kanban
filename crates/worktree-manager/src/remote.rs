//! Linux Worker storage. The caller supplies the admitted assignment and
//! serializes operations per Workspace. No Main paths or application DB here.
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::ErrorKind,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

use anyhow::{Result, ensure};
use git::{
    GitCli, bundle,
    confined::{anchor, open_dir},
    workspace_snapshot::{self, Layout},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{WorktreeCleanup, WorktreeManager};

mod archive;
pub use archive::{pack, unpack_extras};
#[cfg(test)]
mod tests;

const CACHE: &str = "refs/lvk/cache";

pub fn base_ref(workspace: Uuid) -> String {
    format!("refs/lvk/base/{workspace}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Repository {
    pub id: Uuid,
    pub worktree_name: String,
    pub branch: String,
    pub start: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Placement {
    pub workspace: Uuid,
    pub generation: i64,
    pub project: Option<Uuid>,
    pub repos: Vec<Repository>,
}

impl Placement {
    fn validate(&self) -> Result<()> {
        ensure!(!self.repos.is_empty(), "No assigned repositories");
        let mut names = HashSet::new();
        let mut ids = HashSet::new();
        for repo in &self.repos {
            let name = repo.worktree_name.as_str();
            ensure!(
                !name.is_empty()
                    && !name.contains(['/', '\0'])
                    && !matches!(name, "." | ".." | ".git" | ".lvk" | "AGENTS.md")
                    && names.insert(name)
                    && ids.insert(repo.id),
                "Invalid Repository placement"
            );
            ensure!(
                !repo.branch.is_empty()
                    && !repo.branch.starts_with('-')
                    && !repo.branch.starts_with("refs/")
                    && repo.branch != "HEAD",
                "Invalid Workspace branch"
            );
            GitCli::new().git(
                Path::new("/"),
                ["check-ref-format", &format!("refs/heads/{}", repo.branch)],
            )?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct Worker {
    /// Local instance-owned directory, never taken from the remote command.
    pub storage: PathBuf,
}

fn missing(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e.into()),
        Ok(_) => Ok(false),
    }
}

/// Only for an unpublished directory reserved by this placement. Its files
/// may include incomplete Git pointers. Removing them before re-adding the
/// worktrees lets Git registrations be cleaned by exact path, without pruning
/// registrations or deleting branches in other Workspaces.
pub async fn restart_placement(root: &Path) -> Result<()> {
    let parent = root
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Missing placement parent"))?;
    fs::create_dir_all(parent)?;
    let relative = root.strip_prefix(parent)?;
    if !missing(root)? {
        open_dir(parent, relative, false)?;
        tokio::fs::remove_dir_all(root).await?;
    }
    open_dir(parent, relative, true)?;
    Ok(())
}

impl Worker {
    fn assignment(&self, p: &Placement) -> PathBuf {
        self.storage
            .join("workspaces")
            .join(format!("{}-{}", p.workspace, p.generation))
    }

    pub fn root(&self, p: &Placement) -> PathBuf {
        self.assignment(p).join("files")
    }

    pub fn store(&self, p: &Placement) -> PathBuf {
        self.assignment(p).join("sync.git")
    }

    pub fn bare(&self, id: Uuid) -> PathBuf {
        self.storage.join("repositories").join(format!("{id}.git"))
    }

    fn checkout_path(&self, p: &Placement, repo: &Repository) -> Result<PathBuf> {
        let path = self.root(p).join(&repo.worktree_name);
        open_dir(&path, Path::new(""), false)?;
        ensure!(
            WorktreeManager::owned_worktree_or_absent(&self.bare(repo.id), &path)?,
            "Invalid Worker checkout"
        );
        Ok(path)
    }

    /// Ownership is required for progress, but a rebase may detach HEAD.
    pub fn layout(&self, p: &Placement) -> Result<Layout> {
        p.validate()?;
        for repo in &p.repos {
            self.checkout_path(p, repo)?;
        }
        Ok(Layout {
            root: self.root(p),
            store: self.store(p),
            repos: p.repos.iter().map(|r| r.worktree_name.clone()).collect(),
        })
    }

    pub fn heads(&self, p: &Placement) -> Result<BTreeMap<Uuid, String>> {
        p.validate()?;
        p.repos
            .iter()
            .map(|repo| {
                let path = self.checkout_path(p, repo)?;
                let sha = bundle::head(&path, &repo.branch)?;
                ensure!(bundle::healthy(&path, &sha), "Incomplete Worker history");
                Ok((repo.id, sha))
            })
            .collect()
    }

    pub fn development_bundle(
        &self,
        p: &Placement,
        id: Uuid,
        sha: &str,
        have: &[String],
        file: &Path,
    ) -> Result<bool> {
        p.validate()?;
        let repo = p
            .repos
            .iter()
            .find(|repo| repo.id == id)
            .ok_or_else(|| anyhow::anyhow!("Unassigned Repository"))?;
        let path = self.checkout_path(p, repo)?;
        ensure!(
            bundle::head(&path, &repo.branch)? == sha,
            "Worker branch changed during collection"
        );
        bundle::create(&path, sha, have, file)
    }

    pub fn offer(&self, repo: &Repository) -> Result<Vec<String>> {
        let bare = self.bare(repo.id);
        if missing(&bare)? {
            return Ok(Vec::new());
        }
        // A read-only offer may race another placement. Individual Git refs
        // are atomic and import rechecks the prerequisites under lock.
        open_dir(&bare, Path::new(""), false)?;
        if missing(&bare.join("HEAD"))? {
            return Ok(vec![]);
        }
        let branches = GitCli::new().git(
            &bare,
            [
                "for-each-ref",
                "--format=%(refname)",
                "refs/heads/",
                "refs/lvk/base/",
            ],
        )?;
        let refs = std::iter::once(CACHE)
            .chain(branches.lines())
            .collect::<Vec<_>>();
        bundle::offer(&bare, &refs, &repo.start)
    }

    /// Directory locks cover initial creation as well as repeated requests.
    async fn lock_directory(&self, path: PathBuf, create: bool) -> Result<File> {
        let storage = self.storage.clone();
        tokio::task::spawn_blocking(move || {
            let directory = open_dir(&storage, path.strip_prefix(&storage)?, create)?;
            directory.lock()?;
            Ok(directory)
        })
        .await?
    }

    pub async fn place(&self, p: &Placement, bundles: &Path, archive: &Path) -> Result<()> {
        self.place_with_snapshot(p, bundles, archive, None).await
    }

    /// A move overlays the latest snapshot on a fresh checkout, then installs
    /// newly supplied copies. Never reapply either on a lost placement reply.
    pub async fn place_with_snapshot(
        &self,
        p: &Placement,
        bundles: &Path,
        archive: &Path,
        snapshot: Option<(&Path, &str)>,
    ) -> Result<()> {
        p.validate()?;
        ensure!(
            self.storage.is_absolute(),
            "Expected absolute Worker storage"
        );
        fs::create_dir_all(&self.storage)?;
        let root = self.root(p);
        let assignment = self.assignment(p);
        let _placement = self.lock_directory(assignment.clone(), true).await?;
        let ready = assignment.join("placed");
        if !missing(&ready)? {
            // A lost reply must never cause automatic redistribution of copies.
            self.layout(p)?;
            return Ok(());
        }
        // Reserve the entire staging area before creating any directories
        // inside it. A directory alone does not prove that LVK owns its data.
        let placing = assignment.join("placing");
        if missing(&placing)? {
            ensure!(
                missing(&root)? && missing(&self.store(p))?,
                "Unowned Worker placement directory"
            );
            // Never adopt a branch left by a different Workspace, even if
            // its worktree happens to have a detached HEAD.
            for repo in &p.repos {
                let bare = self.bare(repo.id);
                let _lock = self.lock_directory(bare.clone(), true).await?;
                ensure!(
                    missing(&bare.join("HEAD"))? || !has_branch(&bare, &repo.branch)?,
                    "Workspace branch already exists"
                );
            }
            File::create_new(&placing)?;
        }
        restart_placement(&root).await?;
        for repo in &p.repos {
            let bare = self.bare(repo.id);
            let lock = self.lock_directory(bare.clone(), true).await?;
            let path = root.join(&repo.worktree_name);
            let file = bundles.join(repo.id.to_string());
            let repo = repo.clone();
            let workspace = p.workspace;
            tokio::task::spawn_blocking(move || {
                let _lock = lock;
                checkout(&bare, &path, workspace, &repo, &file)
            })
            .await??;
        }
        if let Some((bundle_file, tip)) = snapshot {
            let layout = self.layout(p)?;
            let bundle_file = bundle_file.to_owned();
            let tip = tip.to_owned();
            tokio::task::spawn_blocking(move || {
                // Seed TIP with the source history so the next capture can
                // continue it, even if Setup or copies change no files.
                if !missing(&layout.store)? {
                    fs::remove_dir_all(&layout.store)?;
                }
                fs::create_dir(&layout.store)?;
                let cli = GitCli::new();
                cli.git(&layout.store, ["init", "--bare", "--template="])?;
                bundle::import(&layout.store, &tip, &bundle_file)?;
                workspace_snapshot::restore(&layout, &tip)?;
                cli.git(&layout.store, ["update-ref", workspace_snapshot::TIP, &tip])?;
                Ok::<_, anyhow::Error>(())
            })
            .await??;
        }
        let archive = archive.to_owned();
        let placement = p.clone();
        let destination = root.clone();
        tokio::task::spawn_blocking(move || unpack_extras(&placement, &destination, &archive))
            .await??;
        open_dir(&root, Path::new(".lvk/local"), true)?;
        if let Some(id) = p.project {
            let shared = open_dir(&root, Path::new(".lvk/shared"), true)?;
            for kind in ["cache", "persistent"] {
                let relative = Path::new("project-shared").join(id.to_string()).join(kind);
                open_dir(&self.storage, &relative, true)?;
                let target = self.storage.join(relative);
                let link = anchor(&shared).join(kind);
                if missing(&link)? {
                    symlink(&target, link)?;
                } else {
                    ensure!(
                        fs::read_link(link)? == target,
                        "Unexpected shared directory"
                    );
                }
            }
        }
        fs::rename(placing, ready)?;
        Ok(())
    }

    /// Explicit target refresh never changes a worktree or another
    /// Workspace's base, even for a shared Repository.
    pub async fn update_base(&self, p: &Placement, repo: &Repository, file: &Path) -> Result<()> {
        p.validate()?;
        let assigned = p
            .repos
            .iter()
            .find(|r| r.id == repo.id)
            .ok_or_else(|| anyhow::anyhow!("Unassigned Repository"))?;
        self.checkout_path(p, assigned)?;
        let bare = self.bare(repo.id);
        let lock = self.lock_directory(bare.clone(), false).await?;
        let file = file.to_owned();
        let start = repo.start.clone();
        let reference = base_ref(p.workspace);
        tokio::task::spawn_blocking(move || {
            let _lock = lock;
            if !bundle::healthy(&bare, &start) {
                bundle::import(&bare, &start, &file)?;
            }
            GitCli::new().git(&bare, ["update-ref", "--no-deref", &reference, &start])?;
            Ok(())
        })
        .await?
    }

    /// Must be called only for an authorized Archive request, after running
    /// its script. Never clean up a rescued/expired assignment on reconnect.
    pub async fn remove(&self, p: &Placement) -> Result<()> {
        p.validate()?;
        let assignment = self.assignment(p);
        if missing(&assignment)? {
            ensure!(self.absent(p)?, "Incomplete Worker cleanup");
            return Ok(());
        }
        let _lock = self.lock_directory(assignment.clone(), false).await?;
        ensure!(
            !missing(&assignment.join("placed"))? || !missing(&assignment.join("placing"))?,
            "Unknown Worker placement"
        );
        let root = self.root(p);
        if !missing(&root)? {
            open_dir(&root, Path::new(""), false)?;
        }
        for repo in &p.repos {
            let cli = GitCli::new();
            let bare = self.bare(repo.id);
            let _lock = self.lock_directory(bare.clone(), false).await?;
            let path = root.join(&repo.worktree_name);
            WorktreeManager::owned_worktree_or_absent(&bare, &path)?;
            WorktreeManager::cleanup_worktree(&WorktreeCleanup::new(path, Some(bare.clone())))
                .await?;
            if has_branch(&bare, &repo.branch)? {
                // Git refuses a branch still checked out in another worktree.
                cli.delete_branch(&bare, &repo.branch)?;
            }
            cli.git(
                &bare,
                ["update-ref", "--no-deref", "-d", &base_ref(p.workspace)],
            )?;
        }
        if !missing(&assignment)? {
            open_dir(&assignment, Path::new(""), false)?;
            fs::remove_dir_all(assignment)?;
        }
        ensure!(self.absent(p)?, "Incomplete Worker cleanup");
        Ok(())
    }

    pub fn absent(&self, p: &Placement) -> Result<bool> {
        p.validate()?;
        if !missing(&self.assignment(p))? {
            return Ok(false);
        }
        for repo in &p.repos {
            let bare = self.bare(repo.id);
            open_dir(&bare, Path::new(""), false)?;
            let path = self.root(p).join(&repo.worktree_name);
            if has_branch(&bare, &repo.branch)?
                || has_ref(&bare, &base_ref(p.workspace))?
                || GitCli::new()
                    .list_worktrees(&bare)?
                    .iter()
                    .any(|entry| Path::new(&entry.path) == path)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn has_branch(bare: &Path, branch: &str) -> Result<bool> {
    has_ref(bare, &format!("refs/heads/{branch}"))
}

fn has_ref(bare: &Path, name: &str) -> Result<bool> {
    Ok(GitCli::new()
        .git(bare, ["for-each-ref", "--format=%(refname)", name])?
        .lines()
        .any(|r| r == name))
}

fn checkout(
    bare: &Path,
    path: &Path,
    workspace: Uuid,
    repo: &Repository,
    file: &Path,
) -> Result<()> {
    let cli = GitCli::new();
    if missing(&bare.join("HEAD"))? {
        cli.git(bare, ["init", "--bare", "--template="])?;
    }
    ensure!(
        cli.git(bare, ["rev-parse", "--is-bare-repository"])?.trim() == "true",
        "Expected shared bare Repository"
    );
    if !bundle::healthy(bare, &repo.start) {
        bundle::import(bare, &repo.start, file)?;
    }
    fs::create_dir(path)?;
    WorktreeManager::force_cleanup_worktree_metadata(bare, path)?;
    // Reuse only the original start if an earlier add already created
    // the branch. Git rejects a branch checked out in another Workspace.
    if !has_branch(bare, &repo.branch)? {
        cli.git(bare, ["branch", &repo.branch, &repo.start])?;
    }
    cli.git(
        bare,
        [
            "worktree".as_ref(),
            "add".as_ref(),
            path.as_os_str(),
            repo.branch.as_ref(),
        ],
    )?;
    ensure!(
        bundle::head(path, &repo.branch)? == repo.start,
        "Unexpected initial branch"
    );
    cli.git(
        bare,
        [
            "update-ref",
            "--no-deref",
            &base_ref(workspace),
            &repo.start,
        ],
    )?;
    cli.git(bare, ["update-ref", "--no-deref", CACHE, &repo.start])?;
    Ok(())
}
