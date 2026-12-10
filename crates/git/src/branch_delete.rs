use std::path::{Path, PathBuf};

use git2::{ErrorCode, Oid, Reference, Repository};

use crate::{GitCli, GitService, GitServiceError};

fn invalid(message: &str) -> GitServiceError {
    GitServiceError::InvalidRepository(message.into())
}

/// Resolve the exact ref without following symbolic refs.
fn direct_oid(repo: &Repository, name: &str) -> Result<Option<Oid>, GitServiceError> {
    match repo.find_reference(name) {
        Ok(reference) => Ok(Some(
            reference
                .target()
                .ok_or_else(|| invalid("Expected a direct Git ref"))?,
        )),
        Err(error) if error.code() == ErrorCode::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

impl GitService {
    pub fn deletion_branch_oid(
        &self,
        root: &Path,
        name: &str,
    ) -> Result<Option<Oid>, GitServiceError> {
        if !name.starts_with("refs/heads/") || !Reference::is_valid_name(name) {
            return Err(invalid("Expected a full local branch ref"));
        }
        let repo = self.open_repo(root)?;
        let oid = direct_oid(&repo, name)?;
        if let Some(oid) = oid {
            repo.find_commit(oid)?;
        }
        Ok(oid)
    }

    pub fn check_branch_checkouts(
        &self,
        root: &Path,
        name: &str,
        allowed: &[PathBuf],
    ) -> Result<(), GitServiceError> {
        let branch = name
            .strip_prefix("refs/heads/")
            .ok_or_else(|| invalid("Expected a local branch"))?;
        let repo = self.open_repo(root)?;
        if repo.is_bare() && repo.find_reference("HEAD")?.symbolic_target() == Some(name) {
            return Err(invalid("Branch is the bare repository's default HEAD"));
        }
        for entry in GitCli::new().list_worktrees(root)? {
            // Rebase and bisect can reserve a branch with a detached HEAD.
            // If this checkout cannot be inspected, its branch use is unknown.
            if entry.branch.is_none() {
                let checkout = self.open_repo(Path::new(&entry.path))?;
                if checkout.state() != git2::RepositoryState::Clean {
                    return Err(invalid(
                        "A detached worktree has a Git operation in progress",
                    ));
                }
            }
            if entry.branch.as_deref() != Some(branch) {
                continue;
            }
            if !Path::new(&entry.path)
                .canonicalize()
                .is_ok_and(|path| allowed.contains(&path))
            {
                return Err(invalid(
                    "Branch is checked out outside the selected Workspaces",
                ));
            }
        }
        Ok(())
    }

    /// Return one deterministic local witness and its raw ref OID (including annotated tags).
    pub fn retained_branch_witness(
        &self,
        root: &Path,
        source: Oid,
        deleting: &[&str],
    ) -> Result<Option<(String, Oid)>, GitServiceError> {
        let repo = self.open_repo(root)?;
        let mut refs = Vec::new();
        for reference in repo.references()? {
            let reference = reference?;
            let Some(name) = reference.name() else {
                continue;
            };
            if (name.starts_with("refs/heads/") || name.starts_with("refs/tags/"))
                && !deleting.contains(&name)
            {
                refs.push(name.to_owned());
            }
        }
        refs.sort_unstable();
        for name in refs {
            let reference = repo.find_reference(&name)?;
            let (Some(oid), Ok(tip)) = (reference.target(), reference.peel_to_commit()) else {
                continue;
            };
            if tip.id() == source || repo.graph_descendant_of(tip.id(), source)? {
                return Ok(Some((name, oid)));
            }
        }
        Ok(None)
    }

    /// Lock the approved ref and its witness together before removing the approved OID.
    pub fn delete_retained_branch(
        &self,
        root: &Path,
        name: &str,
        source: Oid,
        witness: (&str, Oid),
    ) -> Result<(), GitServiceError> {
        let (retained_ref, retained_oid) = witness;
        if !name.starts_with("refs/heads/")
            || !(retained_ref.starts_with("refs/heads/") || retained_ref.starts_with("refs/tags/"))
            || !Reference::is_valid_name(name)
            || !Reference::is_valid_name(retained_ref)
            || name == retained_ref
        {
            return Err(invalid("Invalid local branch deletion identity"));
        }
        let _guard = self.try_publication_guard(root)?;
        let repo = self.open_repo(root)?;
        // libgit2 commits each locked ref independently, including unlocking
        // unmodified refs. Hold the witness in a separate transaction until
        // the removal commits so its lock cannot be released first.
        let mut witness_lock = repo.transaction()?;
        let mut removal = repo.transaction()?;
        witness_lock.lock_ref(retained_ref)?;
        removal.lock_ref(name)?;
        if direct_oid(&repo, name)? != Some(source)
            || direct_oid(&repo, retained_ref)? != Some(retained_oid)
        {
            return Err(invalid("Approved branch or retention ref changed"));
        }
        let retained_tip = repo.find_reference(retained_ref)?.peel_to_commit()?.id();
        if retained_tip != source && !repo.graph_descendant_of(retained_tip, source)? {
            return Err(invalid(
                "Approved commit is no longer reachable from the retention ref",
            ));
        }
        self.check_branch_checkouts(root, name, &[])?;
        removal.remove(name)?;
        removal.commit()?;
        drop(witness_lock);
        Ok(())
    }
}
