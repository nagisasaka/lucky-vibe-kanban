//! Read-only Git facts for Issue code history. Only fixed objects are used for
//! diff and blame. No checkout, command, filter or write is involved.

use std::{collections::BTreeSet, path::Path};

use anyhow::Result;
use git2::{DiffFindOptions, DiffOptions, FileMode, Oid, Patch, Repository, Tree};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LineRange {
    /// One-based start, exclusive end.
    pub start: u32,
    pub end: u32,
}

impl LineRange {
    fn new(start: u32, count: u32) -> Option<Self> {
        (count != 0).then_some(Self {
            start,
            end: start.saturating_add(count),
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Edit {
    pub path: String,
    pub old_path: Option<String>,
    pub old_blob: Option<String>,
    pub new_blob: Option<String>,
    pub old_lines: Vec<LineRange>,
    pub new_lines: Vec<LineRange>,
    /// False for binary/symlink/submodule, unavailable content and non-text edits.
    pub comparable: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Change {
    pub files: Vec<Edit>,
    pub first_parent_commits: Vec<String>,
    pub merge_paths: BTreeSet<String>,
    pub skipped_paths: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BlamedLines {
    pub commit: String,
    pub path: Option<String>,
    pub original_start: u32,
    pub range: LineRange,
}

pub struct HistoryRepo(Repository);

impl HistoryRepo {
    pub fn open(root: &Path) -> Result<Self> {
        Ok(Self(Repository::open(root)?))
    }

    pub fn ref_head(&self, branch: &str) -> Result<String> {
        // Registered branch names and full local refs are supported; no revision expressions.
        let name = if branch.starts_with("refs/") {
            branch.to_owned()
        } else {
            format!("refs/heads/{branch}")
        };
        Ok(self
            .0
            .find_reference(&name)?
            .peel_to_commit()?
            .id()
            .to_string())
    }

    pub fn workspace_head(&self, root: &Path) -> Result<String> {
        let workspace = Repository::open(root)?;
        anyhow::ensure!(
            std::fs::canonicalize(workspace.commondir())?
                == std::fs::canonicalize(self.0.commondir())?,
            "Workspace belongs to different Git storage"
        );
        Ok(workspace.head()?.peel_to_commit()?.id().to_string())
    }

    pub fn ancestor(&self, earlier: &str, later: &str) -> Result<bool> {
        let earlier = Oid::from_str(earlier)?;
        let later = Oid::from_str(later)?;
        self.0.find_commit(earlier)?;
        self.0.find_commit(later)?;
        Ok(earlier == later || self.0.graph_descendant_of(later, earlier)?)
    }

    pub fn parents(&self, commit: &str) -> Result<Vec<String>> {
        Ok(self
            .0
            .find_commit(Oid::from_str(commit)?)?
            .parent_ids()
            .map(|id| id.to_string())
            .collect())
    }

    pub fn same_tree(&self, left: &str, right: &str) -> Result<bool> {
        let tree = |revision| -> Result<Oid> {
            Ok(self.0.find_commit(Oid::from_str(revision)?)?.tree_id())
        };
        Ok(tree(left)? == tree(right)?)
    }

    pub fn merge_base(&self, target: &str, source: &str) -> Result<String> {
        Ok(self
            .0
            .merge_base(Oid::from_str(target)?, Oid::from_str(source)?)?
            .to_string())
    }

    pub fn blame(&self, base: &str, path: &str, range: LineRange) -> Result<Vec<BlamedLines>> {
        let mut opts = git2::BlameOptions::new();
        opts.newest_commit(Oid::from_str(base)?)
            .min_line(range.start as usize)
            .max_line(range.end.saturating_sub(1) as usize);
        let blame = self.0.blame_file(Path::new(path), Some(&mut opts))?;
        Ok(blame
            .iter()
            .filter_map(|hunk| {
                let start = u32::try_from(hunk.final_start_line()).ok()?;
                let lines = u32::try_from(hunk.lines_in_hunk()).ok()?;
                Some(BlamedLines {
                    commit: hunk.final_commit_id().to_string(),
                    path: hunk.path().and_then(Path::to_str).map(str::to_owned),
                    original_start: u32::try_from(hunk.orig_start_line()).ok()?,
                    range: LineRange::new(start, lines)?,
                })
            })
            .collect())
    }

    pub fn file_blob(&self, commit: &str, path: &str) -> Result<String> {
        let tree = self.0.find_commit(Oid::from_str(commit)?)?.tree()?;
        Ok(tree.get_path(Path::new(path))?.id().to_string())
    }

    pub fn change(&self, base: &str, source: &str) -> Result<Change> {
        let base = Oid::from_str(base)?;
        let source = Oid::from_str(source)?;
        let old_tree = self.0.find_commit(base)?.tree()?;
        let new_tree = self.0.find_commit(source)?.tree()?;
        let mut opts = DiffOptions::new();
        opts.context_lines(0).include_typechange(true);
        let mut diff =
            self.0
                .diff_tree_to_tree(Some(&old_tree), Some(&new_tree), Some(&mut opts))?;
        // Respect Git's rename inference. No copy or whitespace-independent attribution.
        diff.find_similar(Some(DiffFindOptions::new().renames(true)))?;
        let mut result = Change {
            files: Vec::new(),
            first_parent_commits: Vec::new(),
            merge_paths: BTreeSet::new(),
            skipped_paths: 0,
        };
        for (index, delta) in diff.deltas().enumerate() {
            let old_file = delta.old_file();
            let new_file = delta.new_file();
            let Some(path) = [&new_file, &old_file]
                .into_iter()
                .find(|file| !file.id().is_zero())
                .and_then(|file| file.path())
                .and_then(Path::to_str)
            else {
                result.skipped_paths += 1;
                continue;
            };
            let old_path = old_file.path().and_then(Path::to_str).map(str::to_owned);
            if !old_file.id().is_zero() && old_path.is_none() {
                result.skipped_paths += 1;
            }
            let blob_mode = |mode| {
                matches!(
                    mode,
                    FileMode::Blob | FileMode::BlobExecutable | FileMode::BlobGroupWritable
                )
            };
            let mut edit = Edit {
                path: path.to_owned(),
                old_path,
                old_blob: (!old_file.id().is_zero()).then(|| old_file.id().to_string()),
                new_blob: (!new_file.id().is_zero()).then(|| new_file.id().to_string()),
                comparable: false,
                old_lines: Vec::new(),
                new_lines: Vec::new(),
            };
            if (old_file.id().is_zero() || blob_mode(old_file.mode()))
                && (new_file.id().is_zero() || blob_mode(new_file.mode()))
                && let Some(patch) = Patch::from_diff(&diff, index)?
            {
                edit.comparable =
                    !patch.delta().new_file().is_binary() && !patch.delta().old_file().is_binary();
                if edit.comparable {
                    for h in 0..patch.num_hunks() {
                        let (hunk, _) = patch.hunk(h)?;
                        edit.old_lines
                            .extend(LineRange::new(hunk.old_start(), hunk.old_lines()));
                        edit.new_lines
                            .extend(LineRange::new(hunk.new_start(), hunk.new_lines()));
                    }
                }
            }
            result.files.push(edit);
        }
        let mut commits = self.0.revwalk()?;
        commits.simplify_first_parent()?;
        commits.push(source)?;
        commits.hide(base)?;
        for oid in commits {
            let commit = self.0.find_commit(oid?)?;
            if commit.parent_count() > 1 {
                // Side parents and conflict resolutions cannot be attributed to
                // the first-parent Issue solely by reachability.
                let parent = commit.parent(0)?.tree()?;
                result
                    .merge_paths
                    .extend(self.paths(&parent, &commit.tree()?)?);
            } else {
                result.first_parent_commits.push(commit.id().to_string());
            }
        }
        Ok(result)
    }

    fn paths(&self, base: &Tree<'_>, source: &Tree<'_>) -> Result<BTreeSet<String>> {
        let diff = self.0.diff_tree_to_tree(Some(base), Some(source), None)?;
        Ok(diff
            .deltas()
            .flat_map(|delta| [delta.old_file(), delta.new_file()])
            .filter_map(|file| file.path().and_then(Path::to_str).map(str::to_owned))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use git2::{Signature, TreeBuilder};

    use super::*;

    fn commit(
        repo: &Repository,
        branch: &str,
        parent: Option<Oid>,
        make_tree: impl FnOnce(&mut TreeBuilder<'_>),
    ) -> Oid {
        let parent = parent.map(|id| repo.find_commit(id).unwrap());
        let parent_tree = parent.as_ref().map(|commit| commit.tree().unwrap());
        let mut builder = repo.treebuilder(parent_tree.as_ref()).unwrap();
        make_tree(&mut builder);
        let tree = repo.find_tree(builder.write().unwrap()).unwrap();
        let sign = Signature::now("Graph history fixture", "fixture@example.invalid").unwrap();
        repo.commit(
            Some(&format!("refs/heads/{branch}")),
            &sign,
            &sign,
            branch,
            &tree,
            &parent.iter().collect::<Vec<_>>(),
        )
        .unwrap()
    }

    fn put_text(repo: &Repository, tree: &mut TreeBuilder<'_>, path: &str, text: &str) {
        tree.insert(path, repo.blob(text.as_bytes()).unwrap(), 0o100644)
            .unwrap();
    }

    #[test]
    fn extracts_only_net_old_side_ranges_and_uses_fixed_base_for_blame() {
        let root = tempfile::tempdir().unwrap();
        let repo = Repository::init(root.path()).unwrap();
        let history = HistoryRepo::open(root.path()).unwrap();
        let initial = commit(&repo, "source", None, |tree| {
            put_text(&repo, tree, "work", "alpha\nbase\ngamma\ndelta\n");
            put_text(&repo, tree, "other", "leave alone\n");
        });
        let a = commit(&repo, "source", Some(initial), |tree| {
            put_text(&repo, tree, "work", "alpha\nA's line\ngamma\ndelta\n");
            put_text(&repo, tree, "other", "temporary edit\n");
        });
        let fixed = commit(&repo, "source", Some(a), |tree| {
            put_text(
                &repo,
                tree,
                "work",
                "inserted\nalpha\nA's line\ngamma\ndelta\n",
            );
            put_text(&repo, tree, "other", "leave alone\n");
        });
        let b = commit(&repo, "source", Some(fixed), |tree| {
            put_text(
                &repo,
                tree,
                "work",
                "inserted\nalpha\nB's replacement\ngamma\ndelta\n",
            );
        });
        let net = history
            .change(&initial.to_string(), &fixed.to_string())
            .unwrap();
        assert_eq!(net.files.len(), 1);
        assert_eq!(net.files[0].old_lines, [LineRange { start: 2, end: 3 }]);
        let add = history.change(&a.to_string(), &fixed.to_string()).unwrap();
        let work = add.files.iter().find(|edit| edit.path == "work").unwrap();
        assert!(work.old_lines.is_empty());
        assert_eq!(work.new_lines, [LineRange { start: 1, end: 2 }]);
        let later = history.change(&fixed.to_string(), &b.to_string()).unwrap();
        assert_eq!(later.files[0].old_lines, [LineRange { start: 3, end: 4 }]);

        let blamed = history
            .blame(&fixed.to_string(), "work", LineRange { start: 3, end: 4 })
            .unwrap();
        assert_eq!(blamed[0].commit, a.to_string());
        assert_eq!(blamed[0].original_start, 2);
        assert_eq!(blamed[0].range, LineRange { start: 3, end: 4 });
    }

    #[test]
    fn records_rename_identity_and_leaves_binary_to_path_evidence() {
        let root = tempfile::tempdir().unwrap();
        let repo = Repository::init(root.path()).unwrap();
        let history = HistoryRepo::open(root.path()).unwrap();
        let initial = commit(&repo, "source", None, |tree| {
            put_text(&repo, tree, "before", "one\ntwo\nthree\nfour\nfive\n");
            tree.insert("binary", repo.blob(b"a\0b\n").unwrap(), 0o100644)
                .unwrap();
        });
        let moved = commit(&repo, "source", Some(initial), |tree| {
            tree.remove("before").unwrap();
            put_text(&repo, tree, "after", "one\nupdated\nthree\nfour\nfive\n");
            tree.insert("binary", repo.blob(b"a\0c\n").unwrap(), 0o100644)
                .unwrap();
        });
        let change = history
            .change(&initial.to_string(), &moved.to_string())
            .unwrap();
        let text = change
            .files
            .iter()
            .find(|edit| edit.path == "after")
            .unwrap();
        assert_eq!(text.old_path.as_deref(), Some("before"));
        assert_eq!(text.old_lines, [LineRange { start: 2, end: 3 }]);
        let binary = change
            .files
            .iter()
            .find(|edit| edit.path == "binary")
            .unwrap();
        assert!(!binary.comparable);
        assert!(binary.old_lines.is_empty());
    }
}
