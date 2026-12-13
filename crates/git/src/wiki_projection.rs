//! Build publication objects without moving a ref or modifying the writer's index.
use std::{collections::BTreeMap, ffi::OsString, path::Path};

use git2::{Oid, RepositoryState};

use crate::{GitCli, GitService, GitServiceError};

// The maintenance output is openwiki/ except its user-owned instructions.
// Apply the same pathspec to tracked, untracked, and committed input.
const WIKI: &str = ":(top,literal)openwiki";
const EXCLUDE_INSTRUCTIONS: &str = ":(top,exclude,literal)openwiki/INSTRUCTIONS.md";

fn projection_index(temp: &tempfile::TempDir) -> [(OsString, OsString); 1] {
    [(
        OsString::from("GIT_INDEX_FILE"),
        temp.path().join("index").into_os_string(),
    )]
}

impl GitService {
    pub fn require_wiki_output_commit(
        &self,
        root: &Path,
        writer: &str,
    ) -> Result<(), GitServiceError> {
        let repo = self.open_repo(root)?;
        if repo.state() != RepositoryState::Clean
            || repo.index()?.has_conflicts()
            || repo.head()?.peel_to_commit()?.id() != Oid::from_str(writer)?
        {
            return Err(GitServiceError::InvalidRepository(
                "Wiki writer HEAD or Git operation changed".into(),
            ));
        }
        let status = GitCli::new().git(
            root,
            [
                "status",
                "--porcelain=v1",
                "--untracked-files=all",
                "--",
                WIKI,
                EXCLUDE_INSTRUCTIONS,
            ],
        )?;
        if !status.is_empty() {
            return Err(GitServiceError::WorktreeDirty(
                root.display().to_string(),
                "Wiki output differs from the requested commit".into(),
            ));
        }
        Ok(())
    }

    /// A standalone writer supplies its settled worktree. An integration writer
    /// supplies an immutable commit. Only the validated base is a publication parent.
    pub fn project_wiki_commit(
        &self,
        root: &Path,
        base: &str,
        result: Option<&str>,
        message: &str,
    ) -> Result<String, GitServiceError> {
        let repo = self.open_repo(root)?;
        let parent = repo.find_commit(Oid::from_str(base)?)?;
        if repo.state() != RepositoryState::Clean || repo.index()?.has_conflicts() {
            return Err(GitServiceError::InvalidRepository(
                "Unfinished Git operation during Wiki projection".into(),
            ));
        }
        let writer = if let Some(sha) = result {
            self.require_wiki_output_commit(root, sha)?;
            repo.find_commit(Oid::from_str(sha)?)?
        } else {
            repo.head()?.peel_to_commit()?
        };
        if parent.id() != writer.id() && !repo.graph_descendant_of(writer.id(), parent.id())? {
            return Err(GitServiceError::InvalidRepository(
                "Wiki writer lost its fixed base".into(),
            ));
        }

        let temp = tempfile::tempdir()?;
        let env = projection_index(&temp);
        let git = GitCli::new();
        let index = |args: &[&str]| git.git_with_env(root, args, &env);
        let output_tree = if result.is_some() {
            writer.tree_id()
        } else {
            // Seed tracking from the real index so an already staged addition or
            // deletion is handled just as it is by Git. Only read working files in scope.
            let staged = repo.index()?.write_tree_to(&repo)?.to_string();
            index(&["read-tree", &staged])?;
            let files = index(&[
                "ls-files",
                "--cached",
                "--others",
                "--exclude-standard",
                "-z",
                "--",
                WIKI,
                EXCLUDE_INSTRUCTIONS,
            ])?;
            if !files.is_empty() {
                index(&["add", "-A", "--", WIKI, EXCLUDE_INSTRUCTIONS])?;
            }
            Oid::from_str(index(&["write-tree"])?.trim())?
        };
        let tree = repo.find_tree(output_tree)?;
        if tree
            .get_name("openwiki")
            .is_some_and(|entry| entry.filemode() != 0o040000)
        {
            return Err(GitServiceError::InvalidRepository(
                "Wiki output root must be a directory".into(),
            ));
        }
        let output = output_tree.to_string();
        let entries = git.git(root, ["ls-tree", "-rz", &output, "--", "openwiki"])?;
        for entry in entries.split('\0').filter(|s| !s.is_empty()) {
            let (metadata, path) = entry.split_once('\t').ok_or_else(|| {
                GitServiceError::InvalidRepository("Invalid Git tree entry".into())
            })?;
            if path != "openwiki/INSTRUCTIONS.md"
                && !metadata.starts_with("100644 ")
                && !metadata.starts_with("100755 ")
            {
                return Err(GitServiceError::InvalidRepository(format!(
                    "Non-regular Wiki output: {path}"
                )));
            }
        }
        let diff = git.git(
            root,
            [
                "diff",
                "--no-renames",
                "--name-only",
                "-z",
                base,
                &output,
                "--",
                WIKI,
                EXCLUDE_INSTRUCTIONS,
            ],
        )?;
        if diff.is_empty() {
            return Ok(base.into());
        }
        index(&["read-tree", base])?;
        index(&[
            "restore",
            "--staged",
            "--source",
            &output,
            "--",
            WIKI,
            EXCLUDE_INSTRUCTIONS,
        ])?;
        let projected = index(&["write-tree"])?;
        if projected.trim() == parent.tree_id().to_string() {
            return Ok(base.into());
        }
        self.commit_projected_tree(root, base, projected.trim(), message)
    }

    /// Append only new, frozen archive blobs to the supplied publication parent.
    /// Never run worktree filters or stage files from the writer's checkout.
    pub fn project_issue_archive(
        &self,
        root: &Path,
        base: &str,
        files: &BTreeMap<String, String>,
        message: &str,
    ) -> Result<String, GitServiceError> {
        let repo = self.open_repo(root)?;
        let parent = repo.find_commit(Oid::from_str(base)?)?;
        if repo.state() != RepositoryState::Clean || repo.index()?.has_conflicts() {
            return Err(GitServiceError::InvalidRepository(
                "Unfinished Git operation during Issue archive projection".into(),
            ));
        }
        if files.is_empty() {
            return Ok(base.into());
        }
        let tree = parent.tree()?;
        for directory in ["docs", "docs/changes"] {
            if tree
                .get_path(Path::new(directory))
                .is_ok_and(|entry| entry.filemode() != 0o040000)
            {
                return Err(GitServiceError::InvalidRepository(format!(
                    "Issue archive directory is occupied: {directory}"
                )));
            }
        }
        let mut entries = Vec::new();
        for (path, content) in files {
            if !path
                .strip_prefix("docs/changes/")
                .is_some_and(|file| file.ends_with(".md") && !file.contains(['/', '\\', '\0']))
                || tree.get_path(Path::new(path)).is_ok()
            {
                return Err(GitServiceError::InvalidRepository(format!(
                    "Invalid or occupied Issue archive path: {path}"
                )));
            }
            let oid = repo.blob(content.as_bytes())?;
            entries.extend_from_slice(format!("100644 {oid}\t{path}\0").as_bytes());
        }
        let temp = tempfile::tempdir()?;
        let env = projection_index(&temp);
        let git = GitCli::new();
        git.git_with_env(root, ["read-tree", base], &env)?;
        git.git_with_stdin(
            root,
            ["update-index", "--add", "-z", "--index-info"],
            Some(&env),
            &entries,
        )?;
        let projected = git.git_with_env(root, ["write-tree"], &env)?;
        self.commit_projected_tree(root, base, projected.trim(), message)
    }

    fn commit_projected_tree(
        &self,
        root: &Path,
        base: &str,
        tree: &str,
        message: &str,
    ) -> Result<String, GitServiceError> {
        self.require_commit_identity(root, false)?;
        let git = GitCli::new();
        // commit-tree requires an explicit signing flag even with commit.gpgSign enabled.
        let signing = git.git(
            root,
            [
                "config",
                "--type=bool",
                "--default=false",
                "--get",
                "commit.gpgSign",
            ],
        )?;
        let mut args = vec![
            "-c",
            "user.useConfigOnly=true",
            "commit-tree",
            tree,
            "-p",
            base,
            "-m",
            message,
        ];
        if signing.trim() == "true" {
            args.push("-S");
        }
        Ok(git.git(root, args)?.trim().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn git(root: &Path, args: &[&str]) -> String {
        GitCli::new().git(root, args).unwrap().trim().to_string()
    }

    #[test]
    #[ignore = "requires ssh-keygen and Git with SSH signing support"]
    fn projection_honors_git_signing_for_both_writer_modes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        let key = temp.path().join("fixture-key");
        assert!(
            std::process::Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                .arg(&key)
                .status()
                .unwrap()
                .success()
        );
        fs::create_dir_all(root.join("openwiki")).unwrap();
        let root = root.as_path();
        git(root, &["init"]);
        git(root, &["config", "user.name", "Fixture"]);
        git(root, &["config", "user.email", "fixture@example.invalid"]);
        git(root, &["config", "commit.gpgSign", "false"]);
        git(root, &["commit", "--allow-empty", "-m", "base"]);
        let base = git(root, &["rev-parse", "HEAD"]);
        fs::write(root.join("openwiki/index.md"), "new").unwrap();
        git(root, &["add", "openwiki"]);
        git(root, &["commit", "-m", "writer"]);
        let writer = git(root, &["rev-parse", "HEAD"]);
        let service = GitService::new();
        let unsigned = service
            .project_wiki_commit(root, &base, Some(&writer), "wiki")
            .unwrap();
        assert!(!git(root, &["cat-file", "-p", &unsigned]).contains("\ngpgsig "));
        let signers = temp.path().join("allowed-signers");
        fs::write(
            &signers,
            format!(
                "fixture@example.invalid {}",
                fs::read_to_string(key.with_extension("pub")).unwrap()
            ),
        )
        .unwrap();
        git(root, &["config", "gpg.format", "ssh"]);
        git(root, &["config", "user.signingKey", key.to_str().unwrap()]);
        git(
            root,
            &[
                "config",
                "gpg.ssh.allowedSignersFile",
                signers.to_str().unwrap(),
            ],
        );
        git(root, &["config", "commit.gpgSign", "true"]);
        for result in [Some(writer.as_str()), None] {
            let signed = service
                .project_wiki_commit(root, &base, result, "wiki")
                .unwrap();
            git(root, &["verify-commit", &signed]);
            assert_eq!(git(root, &["rev-parse", &format!("{signed}^")]), base);
        }
        let files = BTreeMap::from([("docs/changes/adopted.md".into(), "frozen body".into())]);
        let archive = service
            .project_issue_archive(root, &writer, &files, "archive")
            .unwrap();
        git(root, &["verify-commit", &archive]);
        assert_eq!(git(root, &["rev-parse", &format!("{archive}^")]), writer);
        git(root, &["config", "user.signingKey", "missing-key"]);
        assert!(
            service
                .project_issue_archive(root, &writer, &files, "archive")
                .is_err()
        );
        assert!(
            service
                .project_wiki_commit(root, &base, Some(&writer), "wiki")
                .is_err()
        );
        assert_eq!(git(root, &["rev-parse", "HEAD"]), writer);
    }

    #[test]
    fn committed_and_worktree_outputs_have_only_the_verified_parent() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        git(root, &["init"]);
        git(root, &["config", "commit.gpgSign", "false"]);
        git(root, &["config", "user.name", "Fixture"]);
        git(root, &["config", "user.email", "fixture@example.invalid"]);
        for (path, content) in [
            ("AGENTS.md", "adopted"),
            ("openwiki/INSTRUCTIONS.md", "human"),
            ("openwiki/old", "retire"),
            ("openwiki/index.md", "adopted"),
            (".github/workflows/openwiki-update.yml", "adopted workflow"),
            (".codex/config.toml", "existing config"),
        ] {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        git(root, &["add", "."]);
        git(root, &["update-index", "--chmod=+x", "AGENTS.md"]);
        git(root, &["commit", "-m", "verified code"]);
        let base = git(root, &["rev-parse", "HEAD"]);
        fs::write(root.join("AGENTS.md"), "setup").unwrap();
        fs::write(root.join("CLAUDE.md"), "generated").unwrap();
        fs::write(root.join("future-setup"), "unknown").unwrap();
        fs::remove_file(root.join(".codex/config.toml")).unwrap();
        fs::write(
            root.join(".github/workflows/openwiki-update.yml"),
            "changed",
        )
        .unwrap();
        fs::write(root.join("openwiki/INSTRUCTIONS.md"), "temporary").unwrap();
        git(root, &["add", "-A"]);
        git(root, &["commit", "-m", "private setup"]);
        let setup = git(root, &["rev-parse", "HEAD"]);
        let service = GitService::new();
        assert_eq!(
            service
                .project_wiki_commit(root, &base, Some(&setup), "noop")
                .unwrap(),
            base
        );
        fs::write(root.join("openwiki/index.md"), "updated").unwrap();
        git(root, &["mv", "openwiki/old", "outside"]);
        fs::write(root.join("openwiki/new"), "new").unwrap();
        assert!(service.require_wiki_output_commit(root, &setup).is_err());
        let staged = git(root, &["write-tree"]);
        let dirty = service
            .project_wiki_commit(root, &base, None, "wiki")
            .unwrap();
        assert_eq!(git(root, &["write-tree"]), staged);
        assert_eq!(git(root, &["rev-parse", "HEAD"]), setup);
        git(root, &["add", "-A"]);
        git(root, &["commit", "-m", "private wiki"]);
        let writer = git(root, &["rev-parse", "HEAD"]);
        fs::write(root.join("extra-dirty"), "ignored by projection").unwrap();
        let published = service
            .project_wiki_commit(root, &base, Some(&writer), "wiki")
            .unwrap();
        assert_eq!(
            git(root, &["rev-parse", &format!("{dirty}^{{tree}}")]),
            git(root, &["rev-parse", &format!("{published}^{{tree}}")])
        );
        assert_eq!(git(root, &["show", "-s", "--format=%P", &published]), base);
        assert_eq!(
            git(
                root,
                &["rev-list", "--count", &format!("{base}..{published}")]
            ),
            "1"
        );
        assert_eq!(
            git(
                root,
                &["diff", "--no-renames", "--name-status", &base, &published]
            ),
            "M\topenwiki/index.md\nA\topenwiki/new\nD\topenwiki/old"
        );
        assert_eq!(git(root, &["rev-parse", "HEAD"]), writer);
    }
}
