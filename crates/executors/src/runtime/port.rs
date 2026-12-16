use std::pin::Pin;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures::Stream;
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use super::{
    AgentRunRequestEnvelope, ContractVersionError, RunAttemptMode, RunAttemptRequest,
    RunAttemptRequestError, validate_current_version,
};

pub const AGENT_RUN_COMMAND_SCHEMA_VERSION: u16 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct AgentRunPortCommandEnvelope {
    pub schema_version: u16,
    pub command_id: Uuid,
    pub idempotency_key: String,
    pub agent_run_id: Uuid,
    pub correlation_id: Uuid,
    pub created_at: DateTime<Utc>,
    pub command: AgentRunPortCommand,
}

impl AgentRunPortCommandEnvelope {
    pub fn validate_current(&self) -> Result<(), AgentRunCommandValidationError> {
        validate_current_version(
            "agent_run_command.schema",
            self.schema_version,
            AGENT_RUN_COMMAND_SCHEMA_VERSION,
        )?;
        if let AgentRunPortCommand::Create { request, attempt } = &self.command {
            attempt.validate_for_run(request)?;
            if request.agent_run_id != self.agent_run_id {
                return Err(AgentRunCommandValidationError::AgentRunIdentityMismatch);
            }
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AgentRunCommandValidationError {
    #[error(transparent)]
    Version(#[from] ContractVersionError),
    #[error(transparent)]
    InvalidAttempt(#[from] RunAttemptRequestError),
    #[error("command AgentRun identity does not match its create request")]
    AgentRunIdentityMismatch,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum AgentRunPortCommand {
    Create {
        request: AgentRunRequestEnvelope,
        attempt: RunAttemptRequest,
    },
    Cancel {
        reason: String,
    },
    InterruptTurn,
    SubmitInput {
        input_id: String,
        content: String,
    },
    ResolveApproval {
        approval_id: String,
        approved: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Steer {
        content: String,
    },
    GoalUpdate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        objective: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<super::AgentGoalStatus>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token_budget: Option<Option<i64>>,
    },
    GoalClear,
    Retry {
        mode: RunAttemptMode,
        run_attempt_id: Uuid,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct AgentRunPortSnapshot {
    pub agent_run_id: Uuid,
    pub state: super::RunState,
}

#[derive(Debug, thiserror::Error)]
pub enum AgentRunPortError {
    #[error("agent run {0} was not found")]
    NotFound(Uuid),
    #[error("agent run port is unavailable: {0}")]
    Unavailable(String),
    #[error("agent run command was rejected: {0}")]
    Rejected(String),
}

pub type AgentEventStream = Pin<Box<dyn Stream<Item = super::AgentEventEnvelope> + Send>>;

/// Execution boundary for managed AgentRuns.
///
/// Implementations own provider adapters and process supervision. Callers
/// receive only canonical state/events and durable command outcomes.
#[async_trait]
pub trait AgentRunPort: Send + Sync {
    async fn create(
        &self,
        request: AgentRunRequestEnvelope,
        attempt: RunAttemptRequest,
    ) -> Result<Uuid, AgentRunPortError>;

    async fn query(&self, agent_run_id: Uuid) -> Result<AgentRunPortSnapshot, AgentRunPortError>;

    async fn control(
        &self,
        command: AgentRunPortCommandEnvelope,
        admitted_attempt: Option<Uuid>,
    ) -> Result<(), AgentRunPortError>;

    async fn subscribe(&self, agent_run_id: Uuid) -> Result<AgentEventStream, AgentRunPortError>;
}
