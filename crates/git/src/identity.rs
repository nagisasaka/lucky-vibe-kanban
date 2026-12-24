//! Commit identity follows Git, never a service/login/OS identity.
use std::path::Path;

use git2::{Signature, Time};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{GitCli, GitService, GitServiceError};

/// Ordinary Git defaults. Role-specific overrides and original authors stay with Git.
#[derive(Clone, Default, Deserialize, Serialize, TS, PartialEq, Eq, Debug)]
pub struct GitIdentity {
    pub name: String,
    pub email: String,
}

impl GitIdentity {
    pub fn read(root: &Path) -> Result<Self, GitServiceError> {
        git2::Repository::open(root)?;
        let get = |key| {
            GitCli::new()
                .git(root, ["config", "--get", "--default", "", key])
                .map(|value| value.trim_end_matches('\n').to_owned())
        };
        Ok(Self {
            name: get("user.name")?,
            email: get("user.email")?,
        })
    }

    pub fn save_local(&self, root: &Path) -> Result<(), GitServiceError> {
        let repo = git2::Repository::open(root)?;
        let local = repo.config()?.open_level(git2::ConfigLevel::Local)?;
        for (key, value) in [("user.name", &self.name), ("user.email", &self.email)] {
            if local.get_string(key).as_ref().ok() != Some(value) {
                GitCli::new().git(root, ["config", "--local", key, value])?;
            }
        }
        Ok(())
    }
}

impl GitService {
    /// Only resume initial creation after our identity guard stopped the empty
    /// repository. Never treat an arbitrary existing directory as a new repo.
    pub fn pending_initial_identity_setup(&self, root: &Path) -> Result<bool, GitServiceError> {
        let repo = self.open_repo(root)?;
        // LVK initializes main even when Git's default branch has another name.
        Ok(
            matches!(repo.head(), Err(e) if e.code() == git2::ErrorCode::UnbornBranch)
                && repo.references()?.next().is_none()
                && repo
                    .workdir()
                    .is_some_and(|path| path.canonicalize().ok() == root.canonicalize().ok())
                && repo.commondir().join("lvk-identity-guidance").is_file(),
        )
    }

    /// Resolve through Git itself, including author/committer config, explicit
    /// environment and dates. useConfigOnly disables OS-name/email guessing.
    /// Rebase needs only a committer: its original authors remain untouched.
    pub fn require_commit_identity(
        &self,
        root: &Path,
        preserve_author: bool,
    ) -> Result<(), GitServiceError> {
        self.commit_signatures(root, preserve_author).map(|_| ())
    }

    pub(crate) fn commit_signatures(
        &self,
        root: &Path,
        preserve_author: bool,
    ) -> Result<(Option<Signature<'static>>, Signature<'static>), GitServiceError> {
        let git = GitCli::new();
        let read = |key| -> Result<Signature<'static>, GitServiceError> {
            let ident = git.git(root, ["-c", "user.useConfigOnly=true", "var", key])?;
            let signature = parse_ident(ident.trim())?;
            if signature.name().is_none_or(|name| name.trim().is_empty())
                || signature
                    .email()
                    .is_none_or(|email| email.trim().is_empty())
            {
                return Err(GitServiceError::CommitIdentity("Empty Git identity".into()));
            }
            Ok(signature)
        };
        let required = |key| {
            read(key).map_err(|_| {
                GitServiceError::CommitIdentity(format!(
                    "Missing or invalid Git identity ({}). Set name and email in Git or Repository settings, then retry.",
                    root.display()
                ))
            })
        };
        let author = if preserve_author {
            None
        } else {
            Some(required("GIT_AUTHOR_IDENT")?)
        };
        Ok((author, required("GIT_COMMITTER_IDENT")?))
    }

    pub fn commit_identity_instructions(
        &self,
        root: &Path,
    ) -> Result<Option<String>, GitServiceError> {
        match self.require_commit_identity(root, false) {
            Ok(()) => Ok(None),
            Err(GitServiceError::CommitIdentity(message)) => Ok(Some(format!(
                "{message}\n{}",
                include_str!("../../../assets/instructions/workspace/git-identity.md").trim_end()
            ))),
            Err(error) => Err(error),
        }
    }
}

// `git var` emits NAME <EMAIL> UNIX_SECONDS +/-HHMM. Parse from the right so
// spaces in the person's name are preserved. Git has already applied its own
// validation and precedence rules, including date environment variables.
fn parse_ident(ident: &str) -> Result<Signature<'static>, git2::Error> {
    let invalid = || git2::Error::from_str("Invalid Git identity");
    let (person, date) = ident.rsplit_once("> ").ok_or_else(invalid)?;
    let (name, email) = person.rsplit_once(" <").ok_or_else(invalid)?;
    let (seconds, zone) = date.split_once(' ').ok_or_else(invalid)?;
    let seconds = seconds.parse::<i64>().map_err(|_| invalid())?;
    if zone.len() != 5
        || !matches!(zone.as_bytes()[0], b'+' | b'-')
        || !zone.as_bytes()[1..].iter().all(u8::is_ascii_digit)
    {
        return Err(invalid());
    }
    let hours = zone[1..3].parse::<i32>().map_err(|_| invalid())?;
    let minutes = zone[3..5].parse::<i32>().map_err(|_| invalid())?;
    let offset = (hours * 60 + minutes) * if zone.starts_with('-') { -1 } else { 1 };
    Signature::new(name, email, &Time::new(seconds, offset))
}
