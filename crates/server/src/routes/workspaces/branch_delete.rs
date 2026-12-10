//! A permanent deletion may drop only an approved local ref whose commit survives.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use git::{GitService, GitServiceError};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::SqliteConnection;
use uuid::Uuid;
use workspace_manager::WorkspaceDeletionContext;

use crate::error::ApiError;

pub(crate) const MANAGED_FILES_WARNING: &str = "Deleting a managed Workspace also removes local files and uncommitted work in its work directory, even when Git branches are kept.";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct BranchTarget {
    repository_ids: BTreeSet<Uuid>,
    workspace_ids: BTreeSet<Uuid>,
    #[serde(skip)]
    path: PathBuf,
    #[serde(skip)]
    storage: PathBuf,
    #[cfg(unix)]
    #[serde(skip)]
    storage_file_id: (u64, u64),
    #[serde(skip)]
    checkouts: BTreeSet<PathBuf>,
    #[serde(rename = "ref")]
    name: String,
    oid: Option<String>,
    retained_ref: Option<String>,
    retained_oid: Option<String>,
}

impl BranchTarget {
    fn matches_storage(&self, git: &GitService) -> bool {
        if git.storage_identity(&self.path).ok().as_ref() != Some(&self.storage) {
            return false;
        }
        #[cfg(unix)]
        if storage_file_id(&self.storage).ok() != Some(self.storage_file_id) {
            return false;
        }
        true
    }

    fn outcome(&self, status: &str, reason: Option<&str>) -> Value {
        json!({
            "repository_ids":self.repository_ids,
            "workspace_ids":self.workspace_ids,
            "ref":self.name,
            "oid":self.oid,
            "status":status,
            "reason":reason
        })
    }
}

#[cfg(unix)]
fn storage_file_id(path: &Path) -> std::io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = path.metadata()?;
    Ok((metadata.dev(), metadata.ino()))
}

fn conflict(message: &str) -> ApiError {
    ApiError::Conflict(message.into())
}

pub(crate) fn check_checkout(path: &Path, git: &GitService) -> Result<Option<PathBuf>, ApiError> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Ok(entry) if entry.is_dir() => {}
        _ => return Err(conflict("Cannot verify the selected worktree")),
    }
    let busy = git
        .has_unfinished_worktree_operation(path)
        .map_err(|_| conflict("Cannot verify worktree Git state"))?;
    if busy {
        return Err(conflict(
            "The selected worktree has a Git operation in progress",
        ));
    }
    let local_files = git
        .worktree_has_files_to_preserve(path)
        .map_err(|_| conflict("Cannot verify local worktree files"))?;
    if local_files {
        return Err(conflict(
            "The selected worktree contains local changes, untracked or ignored files, assume-unchanged/skip-worktree index entries, or populated submodules",
        ));
    }
    Ok(Some(path.canonicalize().map_err(|_| {
        conflict("Cannot resolve the selected worktree")
    })?))
}

/// The query also covers approved Auto-merges that are queued and have no workspace reservation.
async fn check_protection(
    conn: &mut SqliteConnection,
    git: &GitService,
    target: &BranchTarget,
    deleting: &BTreeSet<Uuid>,
) -> Result<(), ApiError> {
    let short = target.name.trim_start_matches("refs/heads/");
    let candidates: Vec<(String, Option<Uuid>, bool)> = sqlx::query_as(
        "SELECT r.path, w.id, EXISTS(SELECT 1 FROM pull_requests p WHERE p.workspace_id=w.id AND (p.repo_id=r.id OR p.repo_id IS NULL) AND p.pr_status='open')
         FROM workspace_repos wr JOIN repos r ON r.id=wr.repo_id JOIN workspaces w ON w.id=wr.workspace_id
         WHERE w.branch IN (?1,?2) OR wr.target_branch IN (?1,?2)
         UNION ALL SELECT path,NULL,0 FROM repos WHERE default_target_branch IN (?1,?2)
         UNION ALL
         SELECT r.path,NULL,0 FROM pull_requests p JOIN repos r ON r.id=p.repo_id
         WHERE p.pr_status='open' AND p.target_branch_name IN (?1,?2)",
    ).bind(short).bind(&target.name).fetch_all(&mut *conn).await?;
    for (path, workspace, open_pr) in candidates {
        if (open_pr || workspace.is_none_or(|id| !deleting.contains(&id)))
            && git
                .storage_identity(Path::new(&path))
                .map_err(|_| conflict("Cannot verify a repository using this branch name"))?
                == target.storage
        {
            return Err(conflict(
                "Branch is protected by a Workspace, repository default or open pull request",
            ));
        }
    }
    let storage = target
        .storage
        .to_str()
        .ok_or_else(|| conflict("Cannot compare Git storage identities"))?;
    let integration: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM integration_runs i WHERE i.storage_identity=?1
           AND i.status NOT IN ('succeeded','failed','cancelled')
           AND (i.target_ref=?2 OR EXISTS(SELECT 1 FROM json_each(i.payload,'$.sources') s
                 WHERE json_extract(s.value,'$.branch') IN (?2,?3))))",
    )
    .bind(storage)
    .bind(&target.name)
    .bind(short)
    .fetch_one(conn)
    .await?;
    if integration {
        return Err(conflict("Branch is used by an unfinished Auto-merge"));
    }
    Ok(())
}

pub(crate) async fn prepare(
    conn: &mut SqliteConnection,
    contexts: &[WorkspaceDeletionContext],
) -> Result<Vec<BranchTarget>, ApiError> {
    let git = GitService::new();
    let deleting = contexts
        .iter()
        .map(|context| context.workspace_id)
        .collect();
    let mut targets = BTreeMap::new();
    for context in contexts {
        let name = format!("refs/heads/{}", context.branch_name);
        for repo in &context.repositories {
            let storage = git
                .storage_identity(&repo.path)
                .map_err(|_| conflict("Cannot verify the selected Git repository"))?;
            #[cfg(unix)]
            let storage_file_id =
                storage_file_id(&storage).map_err(|_| conflict("Cannot identify Git storage"))?;
            let target = targets
                .entry((storage.clone(), name.clone()))
                .or_insert_with(|| BranchTarget {
                    repository_ids: BTreeSet::new(),
                    workspace_ids: BTreeSet::new(),
                    path: repo.path.clone(),
                    storage,
                    #[cfg(unix)]
                    storage_file_id,
                    checkouts: BTreeSet::new(),
                    name: name.clone(),
                    oid: None,
                    retained_ref: None,
                    retained_oid: None,
                });
            target.repository_ids.insert(repo.id);
            target.workspace_ids.insert(context.workspace_id);
            if let Some(root) = &context.workspace_dir
                && let Some(checkout) = check_checkout(&repo.worktree_dir(root), &git)?
            {
                target.checkouts.insert(checkout);
            }
        }
    }
    let names: Vec<_> = targets.keys().cloned().collect();
    for target in targets.values_mut() {
        let oid = git
            .deletion_branch_oid(&target.path, &target.name)
            .map_err(|_| conflict("Cannot verify the selected local branch"))?;
        let Some(oid) = oid else { continue };
        check_protection(conn, &git, target, &deleting).await?;
        let checkouts = target.checkouts.iter().cloned().collect::<Vec<_>>();
        git.check_branch_checkouts(&target.path, &target.name, &checkouts)
            .map_err(|_| {
                conflict("Branch checkout is outside the selected Workspaces or cannot be verified")
            })?;
        let deleting_refs = names
            .iter()
            .filter(|(storage, _)| storage == &target.storage)
            .map(|(_, name)| name.as_str())
            .collect::<Vec<_>>();
        let (retained_ref, retained_oid) = git
            .retained_branch_witness(&target.path, oid, &deleting_refs)
            .map_err(|_| conflict("Cannot verify retained commit history"))?
            .ok_or_else(|| {
                conflict("No retained local branch or tag contains the selected branch tip")
            })?;
        target.oid = Some(oid.to_string());
        target.retained_ref = Some(retained_ref);
        target.retained_oid = Some(retained_oid.to_string());
    }
    Ok(targets.into_values().collect())
}

enum RefFailure {
    Refused(&'static str),
    CommitUncertain,
}

impl From<&'static str> for RefFailure {
    fn from(reason: &'static str) -> Self {
        Self::Refused(reason)
    }
}

pub(crate) async fn finish(
    pool: &sqlx::SqlitePool,
    targets: Vec<BranchTarget>,
    cleaned: &BTreeSet<Uuid>,
) -> (Vec<Value>, &'static str) {
    if targets.is_empty() {
        return (Vec::new(), "succeeded");
    }
    let git = GitService::new();
    let mut outcomes = Vec::with_capacity(targets.len());
    let mut status = "succeeded";
    // Recheck registrations under the same SQLite writer barrier used for physical cleanup.
    let mut barrier = pool.begin_with("BEGIN IMMEDIATE").await.ok();
    for target in targets {
        let result = async {
            let conn = barrier
                .as_deref_mut()
                .ok_or("Cannot recheck branch protection")?;
            if !target.workspace_ids.is_subset(cleaned) {
                return Err(RefFailure::Refused("Worktree cleanup did not complete"));
            }
            if !target.matches_storage(&git) {
                return Err(RefFailure::Refused("Git repository identity changed"));
            }
            let current = git
                .deletion_branch_oid(&target.path, &target.name)
                .map_err(|_| "Cannot recheck the approved branch")?
                .map(|oid| oid.to_string());
            if current != target.oid {
                return Err(RefFailure::Refused("Approved branch changed"));
            }
            let (Some(oid), Some(retained_ref), Some(retained_oid)) =
                (&target.oid, &target.retained_ref, &target.retained_oid)
            else {
                return Ok("already_absent");
            };
            check_protection(conn, &git, &target, &BTreeSet::new())
                .await
                .map_err(|_| "Branch is now protected or protection cannot be verified")?;
            git.delete_retained_branch(
                &target.path,
                &target.name,
                oid.parse().map_err(|_| "Invalid approved OID")?,
                (
                    retained_ref,
                    retained_oid.parse().map_err(|_| "Invalid retention OID")?,
                ),
            )
            .map_err(|error| match error {
                GitServiceError::RefDeletionUncertain(_) => RefFailure::CommitUncertain,
                _ => RefFailure::Refused("Could not safely delete the approved ref"),
            })?;
            Ok("deleted")
        }
        .await;
        match result {
            Ok(status) => outcomes.push(target.outcome(status, None)),
            Err(RefFailure::Refused(reason)) => {
                if status == "succeeded" {
                    status = "failed";
                }
                let retained = target.matches_storage(&git)
                    && git
                        .deletion_branch_oid(&target.path, &target.name)
                        .ok()
                        .flatten()
                        .is_some();
                outcomes.push(target.outcome(
                    if retained { "retained" } else { "not_deleted" },
                    Some(reason),
                ));
            }
            Err(RefFailure::CommitUncertain) => {
                let retained = target.matches_storage(&git)
                    && git
                        .deletion_branch_oid(&target.path, &target.name)
                        .ok()
                        .flatten()
                        .map(|oid| oid.to_string())
                        == target.oid;
                if retained {
                    if status == "succeeded" {
                        status = "failed";
                    }
                    outcomes
                        .push(target.outcome("retained", Some("Ref deletion did not take effect")));
                } else {
                    status = "uncertain";
                    outcomes.push(target.outcome(
                        "unconfirmed",
                        Some("Could not verify the result of the Git ref commit"),
                    ));
                }
            }
        }
    }
    (outcomes, status)
}
