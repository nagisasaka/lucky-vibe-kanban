//! Append frozen Issue documents to an immutable publication candidate.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use anyhow::{Context, ensure};
use db::models::integration::{
    IntegrationArchivePublication, IntegrationIssueSnapshot, IntegrationRun,
};
use utils::git_record_paths::GitRecordPaths;
use uuid::Uuid;

#[path = "issue_archive_body.rs"]
mod body;
pub(super) use body::public_origin;

const NOTICE: &str = "当時の意図を示す資料であり、現在の仕様・実行許可・実装完了の証明ではない";

#[derive(Default)]
struct Projection<'a> {
    origin: Option<&'a str>,
    paths: GitRecordPaths,
}

impl<'a> Projection<'a> {
    fn new(run: &'a IntegrationRun) -> Self {
        let mut paths = GitRecordPaths::default();
        // Only registered repositories are frozen here. The Auto-merge
        // candidate path has no bearing on the adopted Issue's original text.
        for (id, root) in &run.payload.issue_archive_repository_roots {
            paths.add_repository(root, *id, run.repository_id);
        }
        Self {
            origin: run.payload.issue_archive_public_origin.as_deref(),
            paths,
        }
    }

    fn body(&self, text: &str) -> String {
        self.paths
            .project(&body::project(text, self.origin))
            .into_owned()
    }

    fn issue_body(&self, snapshot: &IntegrationIssueSnapshot) -> String {
        let mut markdown = self.body(&snapshot.body);
        for (heading, value) in [
            (
                "Acceptance Criteria",
                snapshot.acceptance_criteria.as_deref(),
            ),
            ("Acceptance Result", snapshot.acceptance_result.as_deref()),
        ] {
            if let Some(text) = value.filter(|text| !text.trim().is_empty()) {
                if !markdown.is_empty() && !markdown.ends_with("\n\n") {
                    if !markdown.ends_with('\n') {
                        markdown.push('\n');
                    }
                    markdown.push('\n');
                }
                let heading_start = markdown.len();
                markdown.push_str("## ");
                markdown.push_str(heading);
                markdown.push_str("\n\n");
                body::expose_appended_heading(&mut markdown, heading_start);
                markdown.push_str(&self.body(text));
            }
        }
        markdown
    }
}

fn document(
    snapshot: &IntegrationIssueSnapshot,
    projection: &Projection<'_>,
) -> anyhow::Result<(String, String)> {
    ensure!(
        !snapshot.simple_id.is_empty()
            && snapshot
                .simple_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "Invalid Issue display ID"
    );
    let frozen = chrono::DateTime::parse_from_rfc3339(&snapshot.frozen_at)?;
    let date = frozen.with_timezone(&chrono::Utc).format("%Y-%m-%d");
    let short = &snapshot.issue_id.simple().to_string()[..8];
    let path = format!("docs/changes/{date}-{}-{short}.md", snapshot.simple_id);
    // JSON strings are valid YAML scalars. Never interpolate a title as YAML syntax.
    let content = format!(
        "---\nissue_id: {}\nissue: {}\ntitle: {}\nversion_id: {}\nversion_revision: {}\nfrozen_at: {}\n---\n\n> {NOTICE}\n\n{}",
        snapshot.issue_id,
        serde_json::to_string(&snapshot.simple_id)?,
        serde_json::to_string(&projection.paths.project(&snapshot.title))?,
        snapshot.version_id,
        snapshot.version_revision,
        serde_json::to_string(&snapshot.frozen_at)?,
        projection.issue_body(snapshot),
    );
    Ok((path, content))
}

/// Select the most recently introduced current blob in candidate ancestry.
/// Topological order keeps later saves ahead of their ancestors even across merges.
fn latest_archive(
    repo: &git2::Repository,
    parent: &str,
    issue: Uuid,
) -> anyhow::Result<Option<String>> {
    let commit = repo.find_commit(git2::Oid::from_str(parent)?)?;
    let tree = commit.tree()?;
    let mut matches = BTreeMap::new();
    if let Ok(directory) = tree.get_path(Path::new("docs/changes")) {
        for entry in &repo.find_tree(directory.id())? {
            if entry.kind() != Some(git2::ObjectType::Blob) {
                continue;
            }
            let blob = repo.find_blob(entry.id())?;
            let Ok(text) = std::str::from_utf8(blob.content()) else {
                continue;
            };
            let Some((header, rest)) = text
                .strip_prefix("---\n")
                .and_then(|s| s.split_once("\n---\n"))
            else {
                continue;
            };
            let Ok(metadata) = serde_yaml::from_str::<serde_yaml::Value>(header) else {
                continue;
            };
            if metadata
                .get("issue_id")
                .and_then(|v| v.as_str())
                .and_then(|id| Uuid::parse_str(id).ok())
                != Some(issue)
            {
                continue;
            }
            ensure!(
                entry.filemode() == 0o100644,
                "Invalid Issue archive file mode"
            );
            let body = rest
                .strip_prefix(&format!("\n> {NOTICE}\n\n"))
                .context("Invalid existing Issue archive body envelope")?;
            let path = format!(
                "docs/changes/{}",
                entry.name().context("Invalid archive path")?
            );
            matches.insert(path, (entry.id(), body.to_owned()));
        }
    }
    if matches.is_empty() {
        return Ok(None);
    }
    let mut history = repo.revwalk()?;
    history.set_sorting(git2::Sort::TOPOLOGICAL)?;
    history.push(commit.id())?;
    for oid in history {
        let commit = repo.find_commit(oid?)?;
        let current = commit.tree()?;
        let parents = commit
            .parents()
            .map(|p| p.tree())
            .collect::<Result<Vec<_>, _>>()?;
        let introduced: Vec<_> = matches
            .iter()
            .filter(|(path, (oid, _))| {
                current
                    .get_path(Path::new(path))
                    .is_ok_and(|e| e.id() == *oid)
                    && !parents
                        .iter()
                        .any(|t| t.get_path(Path::new(path)).is_ok_and(|e| e.id() == *oid))
            })
            .collect();
        ensure!(introduced.len() <= 1, "Ambiguous latest Issue archive");
        if let Some((_, (_, body))) = introduced.first() {
            return Ok(Some(body.clone()));
        }
    }
    anyhow::bail!("Missing Issue archive history")
}

/// Select additions only. An equivalent previous document and its original
/// metadata remain in the parent's tree unchanged.
fn planned_documents(
    run: &IntegrationRun,
    repo: &git2::Repository,
    parent: &str,
) -> anyhow::Result<BTreeMap<String, String>> {
    ensure!(
        !run.payload.sources.is_empty(),
        "No adopted Issue snapshots"
    );
    let projection = Projection::new(run);
    let mut paths = BTreeSet::new();
    let mut files = BTreeMap::new();
    for source in &run.payload.sources {
        let snapshot = source
            .issue_snapshot
            .as_ref()
            .context("Missing frozen Issue snapshot")?;
        ensure!(
            snapshot.issue_id == source.selection.card_id,
            "Issue snapshot selection mismatch"
        );
        let (mut path, content) = document(snapshot, &projection)?;
        ensure!(paths.insert(path.clone()), "Duplicate Issue archive path");
        if let Some(body) = latest_archive(repo, parent, snapshot.issue_id)? {
            if projection.body(&body) == projection.issue_body(snapshot) {
                continue;
            }
            path = format!("{}-{}.md", path.trim_end_matches(".md"), run.id);
        }
        ensure!(
            files.insert(path, content).is_none(),
            "Duplicate Issue archive path"
        );
    }
    Ok(files)
}

fn message(run: &IntegrationRun) -> anyhow::Result<String> {
    let mut text = "Archive adopted Issue intent\n".to_owned();
    for source in &run.payload.sources {
        let s = source
            .issue_snapshot
            .as_ref()
            .context("Missing frozen Issue snapshot")?;
        text.push_str(&format!(
            "\nLVK-Issue: {}\nLVK-Issue-UUID: {}",
            s.simple_id, s.issue_id
        ));
    }
    Ok(text)
}

/// The caller persists the complete receipt together with publication intent.
/// A failure before that point can leave unreachable Git objects only.
pub(super) fn project(
    git: &git::GitService,
    run: &mut IntegrationRun,
    root: &Path,
    request_id: Uuid,
    parent: &str,
) -> anyhow::Result<String> {
    if !run.payload.issue_archive_enabled {
        return Ok(parent.into());
    }
    let repo = git2::Repository::open(root)?;
    if let Some(receipt) = &run.payload.archive_publication {
        ensure!(
            receipt.request_id == request_id && receipt.parent_commit == parent,
            "Issue archive request or parent changed"
        );
        let saved = receipt
            .commit
            .as_ref()
            .context("Incomplete Issue archive receipt")?;
        let commit = repo.find_commit(git2::Oid::from_str(saved)?)?;
        ensure!(
            receipt.tree.as_deref() == Some(commit.tree_id().to_string().as_str())
                && (saved == parent
                    || (commit.parent_count() == 1 && commit.parent_id(0)?.to_string() == parent)),
            "Issue archive receipt does not match its Git commit"
        );
        return Ok(saved.clone());
    }
    let files = planned_documents(run, &repo, parent)?;
    let result = git.project_issue_archive(root, parent, &files, &message(run)?)?;
    let commit = repo.find_commit(git2::Oid::from_str(&result)?)?;
    run.payload.archive_publication = Some(IntegrationArchivePublication {
        request_id,
        parent_commit: parent.into(),
        tree: Some(commit.tree_id().to_string()),
        commit: Some(result.clone()),
    });
    Ok(result)
}

#[cfg(test)]
#[path = "issue_archive_tests.rs"]
mod tests;
