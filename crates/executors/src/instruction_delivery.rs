//! LVK-owned delivery facts, never a reconstruction of provider system prompts.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    executors::{ExecutorError, codex::client::LogWriter},
    profile::ExecutionMode,
};

pub(crate) const REVIEW_INSTRUCTIONS: &str =
    include_str!("../../../assets/instructions/workspace/review.md");

pub(crate) fn mode_instructions(mode: ExecutionMode) -> String {
    let review = mode == ExecutionMode::Review;
    let mode = match mode {
        ExecutionMode::Code => "CODE",
        ExecutionMode::Review => "REVIEW",
        ExecutionMode::Plan => "PLAN",
        ExecutionMode::Goal => "GOAL",
    };
    let mut instructions = include_str!("../../../assets/instructions/workspace/mode.md")
        .trim_end()
        .replace("{mode}", mode);
    if review {
        instructions.push_str("\n\n");
        instructions.push_str(REVIEW_INSTRUCTIONS.trim_end());
    }
    instructions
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

    pub(crate) async fn finish(
        &mut self,
        writer: &LogWriter,
        accepted: bool,
    ) -> Result<(), ExecutorError> {
        self.status = if accepted { "accepted" } else { "unconfirmed" }.into();
        self.log(writer).await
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_review_has_a_mode_specific_policy() {
        for (mode, name) in [
            (ExecutionMode::Code, "CODE"),
            (ExecutionMode::Plan, "PLAN"),
            (ExecutionMode::Review, "REVIEW"),
            (ExecutionMode::Goal, "GOAL"),
        ] {
            let text = mode_instructions(mode);
            assert!(text.starts_with(&format!("The current LVK execution mode is {name}.")));
            assert!(text.contains("previous Runs are no longer in effect"));
            assert!(text.contains("permissions remain unchanged"));
            assert_eq!(
                text.contains(REVIEW_INSTRUCTIONS.trim_end()),
                mode == ExecutionMode::Review
            );
            if mode != ExecutionMode::Review {
                assert!(text.ends_with("permissions remain unchanged."));
            }
        }
    }
}
