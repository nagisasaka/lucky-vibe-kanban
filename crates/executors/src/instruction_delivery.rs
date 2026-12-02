//! LVK-owned delivery facts, never a reconstruction of provider system prompts.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    executors::{ExecutorError, codex::client::LogWriter},
    profile::ExecutionMode,
};

pub(crate) const REVIEW_INSTRUCTIONS: &str = concat!(
    "LVK REVIEW mode applies to this Run only: review and investigate the requested target and scope, using the user's requested report content. ",
    "If essential scope is missing, clarify it. Return findings, evidence, risks and verification limits in the normal conversation, then stop. ",
    "Keep Git-tracked product code unchanged during this Run. Product implementation requires a separate explicit instruction. ",
    "Workspace-local reproduction code, scripts, fixtures and tests are allowed when needed for the investigation; distinguish temporary investigation artifacts from proposed product changes. ",
    "REVIEW alone does not authorize adopting, merging or publishing product changes, or changing shared environments or live data. ",
    "Preserve existing permissions and approval boundaries; REVIEW does not bypass or guarantee external approval. ",
    "Put any decisions requiring human input immediately after the conclusion; use a blockquote with [!DECISION] alone on its first quoted line and the choice on subsequent quoted lines, sparingly for pending choices, not warnings or settled constraints. A bold marker in a normal paragraph is not an alert. Express confirmed human intent with an ordinary quote and a bold explicit label (e.g. > **Human intent**); omit empty decision sections. ",
    "Do not automatically post results to Issue comments or require a new report artifact."
);

pub(crate) const GOAL_INSTRUCTIONS: &str = concat!(
    "LVK GOAL mode applies to this Run only. Check the current agreed specification, related work, code, local guidance and available tools. ",
    "Choose how to reach the objective. Give direct work, native subagents in this Workspace, child Issue delegation owned by a subagent via stdio MCP to another Workspace, and combinations equal standing. Judge success by outcomes and total cost regardless of agent or Issue counts. ",
    "Compare coupling and independently acceptable results, time and opportunity cost, available slots and compute, handoff and integration costs, and the value of visibility, intervention, independent review and durable history. Reuse suitable Issues, Workspaces and Sessions. Revisit the choice as needed and briefly record meaningful decisions in existing records. ",
    "The objective, agreed scope, human limits and budgets, permissions and effective settings take precedence. Off and concurrency caps apply to native subagents. Respect any wider restrictions on parallel work and Workspace launches. Authorized Workspace delegation, including direct delegation, uses LVK capacity and the child Workspace’s own settings. ",
    "When splitting work, clarify workstream and end-to-end acceptance criteria and coordinate shared contracts and edits. A delegating subagent owns the child specification, filing or reuse, launch, tracking, questions, review, fixes, rechecks and acceptance. Use Ready for delegated implementation already authorized by the parent scope. TODO allows REVIEW only. Propose work outside agreed scope for approval. ",
    "The main agent integrates the results and verifies the whole Goal against the agreed criteria. Report evidence and any unmet or unverified criteria. Use existing recovery and approval paths. Distinguish Goal completion, Run outcome and commit from formal integration or deployment."
);

pub(crate) fn mode_declaration(mode: ExecutionMode) -> String {
    let mode = match mode {
        ExecutionMode::Code => "CODE",
        ExecutionMode::Review => "REVIEW",
        ExecutionMode::Plan => "PLAN",
        ExecutionMode::Goal => "GOAL",
    };
    format!(
        "The effective LVK mode for this Run is {mode}. Previous temporary LVK mode instructions for other modes have expired. Current {mode} instructions still apply, with the latest version taking precedence. Follow the current request and preserve all still-valid human specifications, constraints, permissions and approval requirements."
    )
}

pub(crate) fn mode_policy(mode: ExecutionMode) -> Option<&'static str> {
    match mode {
        ExecutionMode::Review => Some(REVIEW_INSTRUCTIONS),
        ExecutionMode::Goal => Some(GOAL_INSTRUCTIONS),
        ExecutionMode::Code | ExecutionMode::Plan => None,
    }
}

pub(crate) fn mode_instructions(mode: ExecutionMode) -> String {
    let declaration = mode_declaration(mode);
    match mode_policy(mode) {
        Some(policy) => format!("{declaration}\n\n{policy}"),
        None => declaration,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstructionDelivery {
    pub id: String,
    pub route: String,
    pub role: String,
    pub reason: String,
    pub native_session_id: Option<String>,
    pub content: String,
    pub status: String,
}

impl InstructionDelivery {
    pub fn new(
        route: &str,
        role: &str,
        reason: &str,
        session: Option<&str>,
        content: String,
    ) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            route: route.into(),
            role: role.into(),
            reason: reason.into(),
            native_session_id: session.map(str::to_owned),
            content,
            status: "attempted".into(),
        }
    }

    pub async fn log(&self, writer: &LogWriter) -> Result<(), ExecutorError> {
        writer
            .log_raw(
                &serde_json::json!({
                    "type":"lvk_instruction_delivery", "lvk_instruction_delivery":self
                })
                .to_string(),
            )
            .await
    }
}

/// A small host receipt for an unchanged contract, not provider history analysis.
/// Unknown/legacy sessions and a changed contract always get the full injection.
#[derive(Clone, Debug)]
pub struct ResumeInstructions {
    pub allow_reduction: bool,
    pub current: String,
    pub fingerprint: String,
    pub directory: PathBuf,
}

#[derive(Default, Serialize, Deserialize)]
struct Receipt {
    fingerprint: Option<String>,
    last_compaction_id: Option<String>,
    last_compaction_fingerprint: Option<String>,
}

impl ResumeInstructions {
    pub fn new(root: &Path, fixed: &str, current: String) -> Self {
        Self {
            allow_reduction: true,
            current,
            fingerprint: format!("{:x}", Sha256::digest(fixed.as_bytes())),
            directory: root.join(".lvk/attachments/instruction-receipts-v1"),
        }
    }

    fn path(&self, session: &str) -> PathBuf {
        self.directory
            .join(format!("{:x}.json", Sha256::digest(session.as_bytes())))
    }

    fn read(&self, session: &str) -> Receipt {
        std::fs::read(self.path(session))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn matches(&self, session: &str) -> bool {
        self.read(session).fingerprint.as_ref() == Some(&self.fingerprint)
    }

    pub fn invalidate(&self, session: &str) -> std::io::Result<()> {
        let mut receipt = self.read(session);
        receipt.fingerprint = None;
        self.write(session, &receipt)
    }

    pub(crate) fn invalidate_if_present(&self, session: &str) -> std::io::Result<()> {
        if self.path(session).try_exists()? {
            self.invalidate(session)?;
        }
        Ok(())
    }

    pub fn observe_compaction(&self, session: &str, id: &str) -> std::io::Result<()> {
        let mut receipt = self.read(session);
        if receipt.last_compaction_id.as_deref() == Some(id) {
            return Ok(());
        }
        receipt.fingerprint = None;
        receipt.last_compaction_id = Some(id.to_owned());
        receipt.last_compaction_fingerprint = None;
        self.write(session, &receipt)
    }

    pub fn compaction_matches(&self, session: &str, id: &str) -> bool {
        let receipt = self.read(session);
        receipt.last_compaction_id.as_deref() == Some(id)
            && receipt.last_compaction_fingerprint.as_ref() == Some(&self.fingerprint)
    }

    pub fn acknowledge_compaction(&self, session: &str) -> std::io::Result<()> {
        let mut receipt = self.read(session);
        receipt.fingerprint = Some(self.fingerprint.clone());
        receipt.last_compaction_fingerprint = Some(self.fingerprint.clone());
        self.write(session, &receipt)
    }

    pub fn acknowledge(&self, session: &str) -> std::io::Result<()> {
        let mut receipt = self.read(session);
        receipt.fingerprint = Some(self.fingerprint.clone());
        self.write(session, &receipt)
    }

    fn write(&self, session: &str, receipt: &Receipt) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.directory)?;
        let temporary = self.directory.join(format!("{}.tmp", Uuid::new_v4()));
        let bytes = serde_json::to_vec(receipt).map_err(std::io::Error::other)?;
        let result = std::fs::write(&temporary, bytes)
            .and_then(|_| std::fs::rename(&temporary, self.path(session)));
        if result.is_err() {
            let _ = std::fs::remove_file(temporary);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn receipts_are_session_and_contract_scoped_and_uncertain_delivery_invalidates() {
        let dir = tempfile::tempdir().unwrap();
        let one = ResumeInstructions::new(dir.path(), "contract-1", "RUN=1".into());
        assert!(!one.matches("session-1"));
        one.acknowledge("session-1").unwrap();
        assert!(one.matches("session-1"));
        assert!(!one.matches("session-2"));
        let current = ResumeInstructions::new(dir.path(), "contract-1", "RUN=2".into());
        assert!(current.matches("session-1"));
        let changed = ResumeInstructions::new(dir.path(), "contract-2", "RUN=2".into());
        assert!(!changed.matches("session-1"));
        current.invalidate("session-1").unwrap();
        assert!(!one.matches("session-1"));
    }
}
