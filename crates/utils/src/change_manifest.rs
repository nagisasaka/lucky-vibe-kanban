//! Change Manifest data and the temporary handoff from the coding agent.
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::{
    git_record_paths::GitRecordPaths,
    path::{managed_directory, open_regular, reject_symlinks},
};

const MAX_RECORD_BYTES: u64 = 128 * 1024;
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct SemanticChanges {
    pub goal: String,
    pub summary: String,
    #[serde(default)]
    pub behavioral_changes: Vec<String>,
    #[serde(default)]
    pub architectural_changes: Vec<String>,
    #[serde(default)]
    pub invariants_affected: Vec<String>,
    #[serde(default)]
    pub decisions: Vec<ManifestDecision>,
    #[serde(default)]
    pub rejected_alternatives: Vec<RejectedAlternative>,
    #[serde(default)]
    pub unresolved_questions: Vec<String>,
    #[serde(default)]
    pub tests: Vec<ManifestTest>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ManifestDecision {
    pub decision: String,
    pub rationale: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct RejectedAlternative {
    pub alternative: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ManifestTest {
    pub command: Option<String>,
    pub result: ManifestTestResult,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestTestResult {
    Passed,
    Failed,
    NotRun,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct ChangeManifest {
    pub version: u32,
    pub event_id: Uuid,
    pub repository_id: Uuid,
    pub workspace_id: Uuid,
    pub task_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub base_commit: String,
    pub source_commit: String,
    pub target_branch: Option<String>,
    pub changed_paths: Vec<String>,
    #[serde(flatten)]
    pub semantics: SemanticChanges,
}

/// Discovery deliberately returns references rather than unbounded semantic bodies. Publication continues to use the strict reader.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ManifestReference {
    pub event_id: Uuid,
    pub repository_id: Uuid,
    pub workspace_id: Uuid,
    pub base_commit: String,
    pub source_commit: String,
    pub target_branch: Option<String>,
    pub created_at: DateTime<Utc>,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ManifestDiscoveryError {
    pub event_id: Uuid,
    pub error: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
pub struct ManifestDiscoveryPage {
    pub records: Vec<ManifestReference>,
    pub errors: Vec<ManifestDiscoveryError>,
    // Lexical filename cursor; errors also advance it, never hide later items.
    pub next_after: Option<String>,
}

impl ChangeManifest {
    pub fn validate(&self) -> io::Result<()> {
        if self.version != 1 || !commit_id(&self.base_commit) || !commit_id(&self.source_commit) {
            return Err(invalid(
                "Unsupported manifest version or invalid Git identity",
            ));
        }
        if self.changed_paths.iter().any(|path| {
            Path::new(path).is_absolute()
                || path.split(['/', '\\']).any(|part| part == "..")
                || path.contains('\0')
        }) {
            return Err(invalid("Invalid repository-relative changed path"));
        }
        self.semantics.validate()
    }
}

impl SemanticChanges {
    pub fn validate(&self) -> io::Result<()> {
        if self.summary.trim().is_empty()
            || self.summary.len() > 4096
            || self.goal.len() > 8192
            || serde_json::to_vec(self)?.len() > MAX_RECORD_BYTES as usize / 2
        {
            return Err(invalid(
                "Semantic summary is empty or exceeds the draft limit",
            ));
        }
        Ok(())
    }

    /// Project the same semantic record to a short human Git message. Never
    /// append a conversation transcript, evidence payload or machine metadata.
    pub fn commit_message(&self, paths: &GitRecordPaths) -> String {
        Self::subject(&paths.project(&self.summary))
    }

    fn subject(summary: &str) -> String {
        summary
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(200)
            .collect()
    }
    /// Only the host's normal source commit uses this projection. The DB
    /// Manifest stays authoritative; Git bodies are never parsed back into it.
    pub fn source_commit_message(&self, include_manifest: bool, paths: &GitRecordPaths) -> String {
        let summary = paths.project(&self.summary);
        let mut message = Self::subject(&summary);
        if include_manifest {
            let show_summary = summary.trim() != message;
            let section = |message: &mut String, title: &str, entries: Vec<String>| {
                let entries: Vec<_> = entries
                    .into_iter()
                    .filter(|s| !s.trim().is_empty())
                    .collect();
                if entries.is_empty() {
                    return;
                }
                message.push_str(&format!("\n\n{title}\n"));
                for entry in entries {
                    message.push_str("- ");
                    message.push_str(&paths.project(&entry).replace('\n', "\n  "));
                    message.push('\n');
                }
                message.pop();
            };
            section(&mut message, "Purpose", vec![self.goal.clone()]);
            // The subject has its historical 200-character projection. Preserve
            // the complete semantic summary in the body, including longer intent.
            if show_summary {
                section(&mut message, "Summary", vec![self.summary.clone()]);
            }
            section(
                &mut message,
                "Behavioral changes",
                self.behavioral_changes.clone(),
            );
            section(
                &mut message,
                "Architectural changes",
                self.architectural_changes.clone(),
            );
            section(&mut message, "Invariants", self.invariants_affected.clone());
            section(
                &mut message,
                "Decisions and reasons",
                self.decisions
                    .iter()
                    .map(|d| match &d.rationale {
                        Some(reason) if !reason.trim().is_empty() => {
                            format!("{}\nReason: {}", d.decision, reason)
                        }
                        _ => d.decision.clone(),
                    })
                    .collect(),
            );
            section(
                &mut message,
                "Rejected alternatives",
                self.rejected_alternatives
                    .iter()
                    .map(|a| match &a.reason {
                        Some(reason) if !reason.trim().is_empty() => {
                            format!("{}\nReason: {}", a.alternative, reason)
                        }
                        _ => a.alternative.clone(),
                    })
                    .collect(),
            );
            section(
                &mut message,
                "Unresolved questions",
                self.unresolved_questions.clone(),
            );
            section(
                &mut message,
                "Verification summary",
                self.tests
                    .iter()
                    .map(|t| {
                        let result = match t.result {
                            ManifestTestResult::Passed => "Passed",
                            ManifestTestResult::Failed => "Failed",
                            ManifestTestResult::NotRun => "Not run",
                        };
                        match t
                            .summary
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .or(t.command.as_deref().filter(|c| !c.trim().is_empty()))
                        {
                            Some(summary) => format!("{result}: {summary}"),
                            None => result.to_owned(),
                        }
                    })
                    .collect(),
            );
        }
        message
    }
}

pub(crate) fn commit_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Public, run-scoped diagnoses. Do not put raw Git output or DB errors here.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SourceWarning {
    Commit(String),
    Unknown,
    Manifest(String),
}

pub fn auto_commit_warning_id(attempt: Uuid) -> Uuid {
    use sha2::{Digest, Sha256};
    let hash = Sha256::new()
        .chain_update(b"lvk:auto-commit-warning:v1")
        .chain_update(attempt.as_bytes())
        .finalize();
    Uuid::from_bytes(hash[..16].try_into().expect("UUID digest"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceStart {
    pub issue: Option<Uuid>,
    pub repos: BTreeMap<Uuid, RepoStart>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoStart {
    pub head: String,
    pub target_branch: String,
}

pub fn draft_dir(attempt: Uuid) -> PathBuf {
    crate::path::get_vibe_kanban_temp_dir_uninitialized()
        .join("tmp/change-manifests")
        .join(attempt.to_string())
}

pub fn draft_path(dir: &Path, repo: Uuid) -> PathBuf {
    dir.join(format!("{repo}.json"))
}

pub fn discard_drafts(dir: &Path) {
    if let Err(error) = reject_symlinks(dir).and_then(|_| std::fs::remove_dir_all(dir))
        && error.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(%error,?dir,"Failed to remove Attempt drafts");
    }
}

pub fn take_draft(path: &Path) -> io::Result<Option<SemanticChanges>> {
    use std::io::Read;
    let file = match open_regular(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    file.take(MAX_RECORD_BYTES + 1).read_to_end(&mut bytes)?;
    if let Err(error) = std::fs::remove_file(path) {
        tracing::warn!(%error, "Cannot unlink draft");
    }
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        return Err(invalid("Draft is too large"));
    }
    let draft: SemanticChanges = serde_json::from_slice(&bytes).map_err(invalid)?;
    draft.validate()?;
    Ok(Some(draft))
}

pub fn draft_instructions(dir: &Path, repos: &[(Uuid, PathBuf)]) -> io::Result<String> {
    managed_directory(dir)?;
    let paths: Vec<_> = repos
        .iter()
        .map(|(id, root)| {
            serde_json::json!({
            "repository_path":root,"draft_path":draft_path(dir,*id)
            })
        })
        .collect();
    Ok(format!(
        "{}\n{}",
        include_str!("../../../assets/instructions/workspace/change-manifest.md"),
        serde_json::to_string_pretty(&paths)?
    ))
}
fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_event() -> ChangeManifest {
        ChangeManifest {
            version: 1,
            event_id: Uuid::new_v4(),
            repository_id: Uuid::new_v4(),
            workspace_id: Uuid::new_v4(),
            task_id: None,
            created_at: Utc::now(),
            base_commit: "a".repeat(40),
            source_commit: "b".repeat(40),
            target_branch: Some("main".into()),
            changed_paths: vec!["src/app.rs".into()],
            semantics: SemanticChanges {
                summary: "fix: preserve repository boundaries".into(),
                ..Default::default()
            },
        }
    }

    #[test]
    fn readable_source_message_preserves_semantics_without_metadata_or_test_payloads() {
        let mut manifest = fixture_event();
        let reason = format!("{}最後の重要な設計理由", "理由\n".repeat(7600));
        manifest.semantics = SemanticChanges {
            goal: "GitHub上でも人とAIが変更の目的を読めるようにする".into(),
            summary: format!("feat: preserve intent {}", "意図".repeat(120)),
            behavioral_changes: vec!["既定OFF、ONで意味情報を併記".into()],
            architectural_changes: vec!["ファイルManifestを正本にする".into()],
            invariants_affected: vec!["再試行では固定済み本文を維持".into()],
            decisions: vec![ManifestDecision {
                decision: "本文を固定する".into(),
                rationale: Some(reason.clone()),
            }],
            rejected_alternatives: vec![RejectedAlternative {
                alternative: "本文からManifestを復元".into(),
                reason: Some("二重管理を避ける".into()),
            }],
            unresolved_questions: vec!["実運用での効果は未検証".into()],
            tests: vec![
                ManifestTest {
                    command: Some("do not copy detailed command payload".into()),
                    result: ManifestTestResult::Passed,
                    summary: Some("代表例が成功".into()),
                },
                ManifestTest {
                    command: None,
                    result: ManifestTestResult::NotRun,
                    summary: Some("実GitHubは範囲外".into()),
                },
                ManifestTest {
                    command: Some("cargo test --lib".into()),
                    result: ManifestTestResult::Passed,
                    summary: None,
                },
                ManifestTest {
                    command: Some("pnpm run check".into()),
                    result: ManifestTestResult::Failed,
                    summary: Some(" \n\t".into()),
                },
                ManifestTest {
                    command: Some(" \t".into()),
                    result: ManifestTestResult::NotRun,
                    summary: Some(" \n".into()),
                },
            ],
        };
        manifest.validate().unwrap();
        let short = manifest
            .semantics
            .source_commit_message(false, &GitRecordPaths::default());
        assert_eq!(
            short,
            manifest
                .semantics
                .commit_message(&GitRecordPaths::default())
        );
        let message = manifest
            .semantics
            .source_commit_message(true, &GitRecordPaths::default());
        assert_eq!(message.lines().next(), short.lines().next());
        for value in [
            &manifest.semantics.goal,
            &manifest.semantics.summary,
            &reason,
            &manifest.semantics.behavioral_changes[0],
            &manifest.semantics.architectural_changes[0],
            &manifest.semantics.invariants_affected[0],
            &manifest.semantics.unresolved_questions[0],
        ] {
            assert!(message.contains(&value.replace('\n', "\n  ")));
        }
        assert!(message.contains("二重管理を避ける"));
        assert!(message.contains("Passed: 代表例が成功"));
        assert!(message.contains("Not run: 実GitHubは範囲外"));
        assert!(message.contains("Passed: cargo test --lib"));
        assert!(message.contains("Failed: pnpm run check"));
        assert!(message.ends_with("\n- Not run"));
        assert!(!message.contains("detailed command payload"));
        assert!(!message.contains(&manifest.source_commit));
        assert!(!message.contains(&manifest.base_commit));
    }

    #[test]
    fn manifest_validation_and_commit_projection() {
        let mut a = fixture_event();
        a.validate().unwrap();
        assert_eq!(
            a.semantics.commit_message(&GitRecordPaths::default()),
            "fix: preserve repository boundaries"
        );
        a.changed_paths.push("../secret".into());
        assert!(a.validate().is_err());
        a.changed_paths.clear();
        a.version = 2;
        assert!(a.validate().is_err());
        assert!(
            serde_json::from_str::<SemanticChanges>(
                r#"{"goal":"x","summary":"y","transcript":"raw"}"#
            )
            .is_err()
        );
    }
}
