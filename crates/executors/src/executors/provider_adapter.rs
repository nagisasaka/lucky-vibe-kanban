//! Provider-neutral entry points for the two direct V1 runtime adapters.
//!
//! Legacy product paths may still use `StandardCodingAgentExecutor`, while the
//! V1 runtime launches the same concrete providers through the narrow API in
//! this module. Native bytes are decoded once here, then mapped to canonical
//! events. Consumers must not parse provider output themselves.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    actions::SelectedSkill,
    approvals::ExecutorApprovalService,
    env::ExecutionEnv,
    executors::{CodingAgent, ExecutorError, SpawnedChild},
    profile::{ExecutorConfig, ExecutorConfigs, runtime_profile_ids_match},
    runtime::{
        AGENT_EVENT_PAYLOAD_VERSION, AGENT_EVENT_SCHEMA_VERSION, AGENT_LIVE_EVENT_SCHEMA_VERSION,
        AgentEvent, AgentEventEnvelope, AgentEventPayload, AgentLiveEvent, AgentLiveEventPayload,
        AgentRunStatus, AgentRuntimeError, AgentRuntimeErrorKind, AgentRuntimeMessageRole,
        AgentRuntimeToolStatus, AgentTransportKind, CapabilitySnapshot, CapabilitySnapshotEntry,
        CapabilitySource, CapabilityState, NativeAuditError, NativeAuditFrame, NativeAuditManifest,
        NativeAuditReplayMapper, NativeAuditVersionSet, ProviderEvent, ProviderSessionReference,
    },
};

/// Everything needed to launch one real provider process without constructing
/// a legacy `ExecutorAction` or routing through `StandardCodingAgentExecutor`.
pub struct DirectProviderLaunchRequest<'a> {
    pub provider: DirectProvider,
    pub executor_config: &'a ExecutorConfig,
    pub intent: DirectIntent,
    pub prompt: &'a str,
    pub provider_session: Option<&'a ProviderSessionReference>,
    pub reset_to_message_id: Option<&'a str>,
    pub selected_skills: &'a [SelectedSkill],
    pub approvals: Arc<dyn ExecutorApprovalService>,
    pub current_dir: &'a Path,
    pub env: &'a ExecutionEnv,
}

/// Resolve the requested profile and launch the provider through its concrete
/// adapter. Profile overrides, approvals, reviews, and Codex selected skills
/// retain the same behavior as the existing product launch path.
pub async fn launch_direct_provider(
    request: DirectProviderLaunchRequest<'_>,
) -> Result<SpawnedChild, ExecutorError> {
    validate_direct_launch(&request)?;

    let profile_id = request.executor_config.profile_id();
    let mut agent = ExecutorConfigs::get_cached()
        .get_coding_agent(&profile_id)
        .ok_or_else(|| ExecutorError::UnknownExecutorType(profile_id.to_string()))?;
    if DirectProvider::from_agent(&agent) != Some(request.provider) {
        return Err(profile_provider_mismatch(
            request.provider,
            request.executor_config,
        ));
    }

    match &mut agent {
        CodingAgent::Codex(agent) => {
            agent.apply_direct_overrides(request.executor_config);
            agent.use_direct_approvals(request.approvals);
            agent
                .launch_direct(
                    request.intent,
                    request.current_dir,
                    request.prompt,
                    provider_session_id(request.provider_session),
                    request.selected_skills,
                    request.env,
                )
                .await
        }
        CodingAgent::ClaudeCode(agent) => {
            agent.apply_direct_overrides(request.executor_config);
            agent.use_direct_approvals(request.approvals);
            agent
                .launch_direct(
                    request.intent,
                    request.current_dir,
                    request.prompt,
                    provider_session_id(request.provider_session),
                    request.reset_to_message_id,
                    request.env,
                )
                .await
        }
        #[cfg(feature = "qa-mode")]
        CodingAgent::QaMock(_) => Err(profile_provider_mismatch(
            request.provider,
            request.executor_config,
        )),
    }
}

fn validate_direct_launch(request: &DirectProviderLaunchRequest<'_>) -> Result<(), ExecutorError> {
    let configured_provider = DirectProvider::from_base_agent(request.executor_config.executor)
        .ok_or_else(|| profile_provider_mismatch(request.provider, request.executor_config))?;
    if configured_provider != request.provider {
        return Err(profile_provider_mismatch(
            request.provider,
            request.executor_config,
        ));
    }

    let profile_id = request.executor_config.profile_id().cache_key();
    if let Some(session) = request.provider_session {
        session.validate_current().map_err(|error| {
            ExecutorError::FollowUpNotSupported(format!(
                "invalid provider session for {}: {error}",
                request.provider.id()
            ))
        })?;
        if session.provider_id != request.provider.id()
            || !runtime_profile_ids_match(&session.runtime_profile_id, &profile_id)
        {
            return Err(ExecutorError::FollowUpNotSupported(format!(
                "provider session does not match {} profile {profile_id}",
                request.provider.id()
            )));
        }
        validate_native_session_id(request.provider, &session.provider_session_id).map_err(
            |error| {
                ExecutorError::FollowUpNotSupported(format!(
                    "invalid provider session for {}: {error}",
                    request.provider.id()
                ))
            },
        )?;
    }

    match request.intent {
        DirectIntent::Initial if request.provider_session.is_some() => {
            return Err(ExecutorError::FollowUpNotSupported(
                "initial launch cannot attach a provider session".to_string(),
            ));
        }
        DirectIntent::FollowUp | DirectIntent::Resume if request.provider_session.is_none() => {
            return Err(ExecutorError::FollowUpNotSupported(format!(
                "{} requires an explicit provider session",
                request.provider.id()
            )));
        }
        _ => {}
    }

    if request.reset_to_message_id.is_some()
        && (request.provider != DirectProvider::ClaudeCode
            || !matches!(
                request.intent,
                DirectIntent::FollowUp | DirectIntent::Resume
            ))
    {
        return Err(ExecutorError::ResetToMessageNotSupported(format!(
            "{} does not support message-level reset for {:?}",
            request.provider.id(),
            request.intent
        )));
    }

    Ok(())
}

fn provider_session_id(session: Option<&ProviderSessionReference>) -> Option<&str> {
    session.map(|session| session.provider_session_id.as_str())
}

fn profile_provider_mismatch(
    provider: DirectProvider,
    executor_config: &ExecutorConfig,
) -> ExecutorError {
    ExecutorError::UnknownExecutorType(format!(
        "direct provider {} does not match executor profile {}",
        provider.id(),
        executor_config.profile_id()
    ))
}

/// Validate an opaque provider-native session identifier before it is persisted
/// or handed to a provider process. Session IDs are intentionally not parsed
/// as UUIDs (providers choose their own format), but control characters and
/// option-like values would be ambiguous on the wire or alter CLI parsing.
/// Provider adapters remain authoritative for the actual existence check.
pub fn validate_native_session_id(
    _provider: DirectProvider,
    session_id: &str,
) -> Result<(), String> {
    let trimmed = session_id.trim();
    if trimmed != session_id {
        return Err("native session id cannot have leading or trailing whitespace".to_string());
    }
    let session_id = trimmed;
    if session_id.is_empty() {
        return Err("native session id cannot be blank".to_string());
    }
    if session_id.chars().any(char::is_control) {
        return Err("native session id contains control characters".to_string());
    }
    Ok(())
}

/// The only provider products included in the V1 adapter gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectProvider {
    Codex,
    ClaudeCode,
}

impl DirectProvider {
    pub const ALL: [Self; 2] = [Self::Codex, Self::ClaudeCode];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::ClaudeCode => "claude_code",
        }
    }

    /// Construct this adapter's native Tool Manager. Provider path and
    /// encoding decisions remain owned by the direct adapter boundary.
    pub fn tool_manager(
        self,
        home_dir: PathBuf,
        project_path: Option<PathBuf>,
        disabled_root: PathBuf,
    ) -> crate::agent_tools::ProviderToolManager {
        crate::agent_tools::ProviderToolManager::new(
            self.into(),
            home_dir,
            project_path,
            disabled_root,
        )
    }

    /// Construct this adapter's native Settings Manager. Provider paths,
    /// schema descriptors, precedence, and native encodings stay behind the
    /// direct-provider boundary.
    pub fn settings_manager(
        self,
        home_dir: PathBuf,
        project_path: Option<PathBuf>,
    ) -> crate::agent_settings::ProviderSettingsManager {
        crate::agent_settings::ProviderSettingsManager::new(self.into(), home_dir, project_path)
    }

    pub const fn from_base_agent(agent: crate::executors::BaseCodingAgent) -> Option<Self> {
        match agent {
            crate::executors::BaseCodingAgent::Codex => Some(Self::Codex),
            crate::executors::BaseCodingAgent::ClaudeCode => Some(Self::ClaudeCode),
            #[cfg(feature = "qa-mode")]
            crate::executors::BaseCodingAgent::QaMock => None,
        }
    }

    pub fn from_agent(agent: &CodingAgent) -> Option<Self> {
        Self::from_base_agent(crate::executors::BaseCodingAgent::from(agent))
    }

    pub const fn transport(self) -> AgentTransportKind {
        match self {
            Self::Codex => AgentTransportKind::AppServerJsonrpc,
            Self::ClaudeCode => AgentTransportKind::StdioRpc,
        }
    }

    pub const fn versions(self) -> DirectAdapterVersions {
        match self {
            Self::Codex => DirectAdapterVersions {
                executable: "codex",
                // The runtime version is reported by app-server initialize;
                // static adapter metadata must not claim a required release.
                runtime: None,
                protocol: Some("rust-v0.144.1"),
                adapter: "codex-adapter-v1",
                mapper: "codex-mapper-v10",
            },
            Self::ClaudeCode => DirectAdapterVersions {
                executable: "claude",
                runtime: None,
                protocol: Some("stream-json-v1"),
                adapter: "claude-code-adapter-v1",
                mapper: "claude-code-mapper-v9",
            },
        }
    }

    pub fn version_set(self) -> NativeAuditVersionSet {
        let versions = self.versions();
        NativeAuditVersionSet {
            audit_schema_version: crate::runtime::NATIVE_AUDIT_SCHEMA_VERSION,
            runtime_version: versions.runtime.map(str::to_owned),
            adapter_version: versions.adapter.to_owned(),
            protocol_version: versions.protocol.map(str::to_owned),
            mapper_version: versions.mapper.to_owned(),
        }
    }

    pub fn capabilities(self, runtime_profile_id: impl Into<String>) -> CapabilitySnapshot {
        let versions = self.versions();
        let states = match self {
            Self::Codex => capability_states(&[
                (
                    crate::runtime::AgentCapability::SessionResume,
                    CapabilityState::Native,
                ),
                (
                    crate::runtime::AgentCapability::Steering,
                    CapabilityState::Native,
                ),
                (
                    crate::runtime::AgentCapability::Approval,
                    CapabilityState::Native,
                ),
                (
                    crate::runtime::AgentCapability::Images,
                    CapabilityState::Native,
                ),
                (
                    crate::runtime::AgentCapability::Review,
                    CapabilityState::Native,
                ),
                (
                    crate::runtime::AgentCapability::Mcp,
                    CapabilityState::Native,
                ),
                (
                    crate::runtime::AgentCapability::Subagents,
                    CapabilityState::Unknown,
                ),
                (
                    crate::runtime::AgentCapability::TokenUsage,
                    CapabilityState::Native,
                ),
                (
                    crate::runtime::AgentCapability::Goal,
                    CapabilityState::Native,
                ),
            ]),
            Self::ClaudeCode => capability_states(&[
                (
                    crate::runtime::AgentCapability::SessionResume,
                    CapabilityState::Native,
                ),
                (
                    crate::runtime::AgentCapability::Steering,
                    CapabilityState::Native,
                ),
                (
                    crate::runtime::AgentCapability::Approval,
                    CapabilityState::Native,
                ),
                (
                    crate::runtime::AgentCapability::Images,
                    CapabilityState::Native,
                ),
                (
                    crate::runtime::AgentCapability::Review,
                    CapabilityState::Native,
                ),
                (
                    crate::runtime::AgentCapability::Mcp,
                    CapabilityState::Native,
                ),
                (
                    crate::runtime::AgentCapability::Subagents,
                    CapabilityState::Native,
                ),
                (
                    crate::runtime::AgentCapability::TokenUsage,
                    CapabilityState::Native,
                ),
                (
                    crate::runtime::AgentCapability::Goal,
                    CapabilityState::Unsupported,
                ),
            ]),
        };
        CapabilitySnapshot {
            schema_version: crate::runtime::CAPABILITY_SNAPSHOT_SCHEMA_VERSION,
            runtime_profile_id: runtime_profile_id.into(),
            provider_id: self.id().to_string(),
            runtime_version: versions.runtime.map(str::to_owned),
            protocol_version: versions.protocol.map(str::to_owned),
            adapter_version: versions.adapter.to_string(),
            resolved_at: Utc::now(),
            capabilities: states,
        }
    }

    pub fn mapper(self) -> DirectProviderMapper {
        DirectProviderMapper {
            provider: self,
            semantics: match self {
                Self::Codex => MapperSemantics::V10,
                Self::ClaudeCode => MapperSemantics::V9,
            },
            scope: Default::default(),
            claude_speech_scope: Default::default(),
            replay_sequence: Default::default(),
        }
    }

    /// Preserve the previous Codex replay mapping.
    pub fn v9_mapper(self) -> DirectProviderMapper {
        DirectProviderMapper {
            provider: self,
            semantics: MapperSemantics::V9,
            scope: Default::default(),
            claude_speech_scope: Default::default(),
            replay_sequence: Default::default(),
        }
    }

    /// Preserve notification/error semantics for existing Native Audit bundles.
    pub fn v8_mapper(self) -> DirectProviderMapper {
        DirectProviderMapper {
            provider: self,
            semantics: MapperSemantics::V8,
            scope: Default::default(),
            claude_speech_scope: Default::default(),
            replay_sequence: Default::default(),
        }
    }

    /// Preserve the published delivery-agnostic question and final-message mapping.
    pub fn v7_mapper(self) -> DirectProviderMapper {
        DirectProviderMapper {
            provider: self,
            semantics: MapperSemantics::V7,
            scope: Default::default(),
            claude_speech_scope: Default::default(),
            replay_sequence: Default::default(),
        }
    }

    /// Preserve replay before explicit turn-plan projection.
    pub fn v6_mapper(self) -> DirectProviderMapper {
        DirectProviderMapper {
            provider: self,
            semantics: MapperSemantics::V6,
            scope: Default::default(),
            claude_speech_scope: Default::default(),
            replay_sequence: Default::default(),
        }
    }

    /// Preserve replay before execution display metadata and cancellation states.
    pub fn v5_mapper(self) -> DirectProviderMapper {
        DirectProviderMapper {
            provider: self,
            semantics: MapperSemantics::V5,
            scope: Default::default(),
            claude_speech_scope: Default::default(),
            replay_sequence: Default::default(),
        }
    }

    /// Preserve replay before context and collaboration observations were added.
    pub fn v4_mapper(self) -> DirectProviderMapper {
        DirectProviderMapper {
            provider: self,
            semantics: MapperSemantics::V4,
            scope: Default::default(),
            claude_speech_scope: Default::default(),
            replay_sequence: Default::default(),
        }
    }

    /// Preserve replay of bundles created before asynchronous question projection.
    pub fn v3_mapper(self) -> DirectProviderMapper {
        DirectProviderMapper {
            provider: self,
            semantics: MapperSemantics::V3,
            scope: Default::default(),
            claude_speech_scope: Default::default(),
            replay_sequence: Default::default(),
        }
    }

    pub fn semantic_mapper(self) -> DirectProviderMapper {
        DirectProviderMapper {
            provider: self,
            semantics: MapperSemantics::V2,
            scope: Default::default(),
            claude_speech_scope: Default::default(),
            replay_sequence: Default::default(),
        }
    }

    /// Retains deterministic replay for Native Audit bundles written before
    /// semantic compaction was introduced. New streams use the current mapper.
    pub fn legacy_mapper(self) -> DirectProviderMapper {
        DirectProviderMapper {
            provider: self,
            semantics: MapperSemantics::V1,
            scope: Default::default(),
            claude_speech_scope: Default::default(),
            replay_sequence: Default::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirectAdapterVersions {
    pub executable: &'static str,
    pub runtime: Option<&'static str>,
    pub protocol: Option<&'static str>,
    pub adapter: &'static str,
    pub mapper: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectIntent {
    Initial,
    FollowUp,
    Review,
    Resume,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DirectControl {
    Cancel,
    Approve {
        request_id: String,
        approved: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Input {
        request_id: String,
        text: String,
    },
    Steer {
        text: String,
    },
    GoalUpdate {
        objective: Option<String>,
        status: Option<crate::runtime::AgentGoalStatus>,
        token_budget: Option<Option<i64>>,
    },
    GoalClear,
}

impl DirectControl {
    fn capability(&self) -> Option<crate::runtime::AgentCapability> {
        match self {
            Self::Cancel => None,
            Self::Approve { .. } => Some(crate::runtime::AgentCapability::Approval),
            Self::Input { .. } => None,
            Self::Steer { .. } => Some(crate::runtime::AgentCapability::Steering),
            Self::GoalUpdate { .. } | Self::GoalClear => {
                Some(crate::runtime::AgentCapability::Goal)
            }
        }
    }
}

/// Encode one provider-native control frame after checking the frozen attempt
/// capability snapshot.  Unsupported/unknown capabilities never fall through
/// to another control shape.
pub fn encode_control(
    provider: DirectProvider,
    snapshot: &CapabilitySnapshot,
    control: DirectControl,
) -> Result<Vec<u8>, DirectControlError> {
    if let Some(capability) = control.capability() {
        require_capability(provider, snapshot, capability, false)?;
    }
    match provider {
        DirectProvider::Codex => super::codex::command_adapter::encode_control(control),
        DirectProvider::ClaudeCode => super::claude::command_adapter::encode_control(control),
    }
    .map_err(DirectControlError::Json)
}

#[derive(Debug, thiserror::Error)]
pub enum DirectControlError {
    #[error(transparent)]
    Capability(#[from] CapabilityGateError),
    #[error(transparent)]
    Json(serde_json::Error),
}

fn capability_states(
    values: &[(crate::runtime::AgentCapability, CapabilityState)],
) -> Vec<CapabilitySnapshotEntry> {
    values
        .iter()
        .map(|(capability, state)| CapabilitySnapshotEntry {
            capability: *capability,
            state: *state,
            source: CapabilitySource::RuntimeProfile,
            emulation_policy: None,
            evidence: Some(serde_json::json!({ "provider_profile": "v1" })),
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CapabilityGateError {
    #[error("capability {capability:?} is unresolved for {provider}")]
    Unresolved {
        provider: String,
        capability: crate::runtime::AgentCapability,
    },
    #[error("capability {capability:?} is unsupported for {provider}")]
    Unsupported {
        provider: String,
        capability: crate::runtime::AgentCapability,
    },
    #[error("emulated capability {capability:?} requires explicit policy approval")]
    EmulationNotAllowed {
        capability: crate::runtime::AgentCapability,
    },
}

pub fn require_capability(
    provider: DirectProvider,
    snapshot: &CapabilitySnapshot,
    capability: crate::runtime::AgentCapability,
    allow_emulated: bool,
) -> Result<(), CapabilityGateError> {
    match snapshot.resolve(capability) {
        CapabilityState::Native => Ok(()),
        CapabilityState::Emulated if allow_emulated => Ok(()),
        CapabilityState::Emulated => Err(CapabilityGateError::EmulationNotAllowed { capability }),
        CapabilityState::Unsupported => Err(CapabilityGateError::Unsupported {
            provider: provider.id().to_string(),
            capability,
        }),
        CapabilityState::Unknown => Err(CapabilityGateError::Unresolved {
            provider: provider.id().to_string(),
            capability,
        }),
    }
}

/// Typed provider semantics produced by the one native-frame decode.
#[derive(Debug, Clone, PartialEq)]
pub enum TypedProviderEvent {
    AgentActivity(crate::runtime::AgentActivity),
    AgentActivities(Vec<crate::runtime::AgentActivity>),
    ClaudeCommentaryConfirmed(Vec<(u64, usize)>),
    Lifecycle(AgentRunStatus),
    TurnResult {
        status: AgentRunStatus,
        output: Option<String>,
        error: Option<AgentRuntimeError>,
    },
    SessionObserved(String),
    Message {
        provider_message_id: Option<String>,
        role: AgentRuntimeMessageRole,
        content: String,
        final_output: bool,
    },
    MessageDelta {
        provider_message_id: String,
        role: AgentRuntimeMessageRole,
        delta: String,
    },
    ThinkingDelta {
        provider_item_id: String,
        delta: String,
    },
    ToolOutputDelta {
        provider_item_id: String,
        delta: String,
    },
    Thinking(String),
    ToolCall {
        id: Option<String>,
        name: String,
        status: AgentRuntimeToolStatus,
        arguments: Option<Value>,
        result: Option<Value>,
    },
    ApprovalRequested {
        id: String,
        tool_call_id: Option<String>,
        tool_name: String,
    },
    ApprovalResolved {
        id: String,
        approved: bool,
        reason: Option<String>,
    },
    InputRequested {
        id: String,
        prompt: String,
    },
    InputResolved {
        id: String,
        answered: bool,
    },
    TokenUsage {
        input_tokens: u64,
        output_tokens: u64,
        cached_input_tokens: Option<u64>,
        context_tokens: Option<u64>,
        model_context_window: Option<u64>,
    },
    GoalUpdated(crate::runtime::AgentGoalState),
    GoalCleared,
    Error(AgentRuntimeError),
    Unknown {
        event_type: String,
        payload: Value,
    },
    AuditOnly {
        event_type: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderEventClass {
    DurableSemantic,
    LiveOnly,
    SnapshotOnly,
    AuditOnly,
}

impl TypedProviderEvent {
    pub fn class(&self) -> ProviderEventClass {
        match self {
            Self::MessageDelta { .. }
            | Self::ThinkingDelta { .. }
            | Self::ToolOutputDelta { .. } => ProviderEventClass::LiveOnly,
            Self::TokenUsage { .. } => ProviderEventClass::SnapshotOnly,
            Self::AuditOnly { .. } | Self::Unknown { .. } => ProviderEventClass::AuditOnly,
            _ => ProviderEventClass::DurableSemantic,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderEventProjection {
    pub durable_events: Vec<AgentEvent>,
    pub live_events: Vec<AgentLiveEvent>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DecodedProviderEvent {
    pub raw: ProviderEvent,
    pub typed: TypedProviderEvent,
}

/// Per-stream provider scoping. Common runtime callers do not inspect native
/// thread identifiers or provider-specific notification names.
pub struct ProviderStreamScope {
    provider: DirectProvider,
    codex: super::codex::agent_scope::AgentScope,
    claude_speech: ClaudeSpeechScope,
}

impl ProviderStreamScope {
    pub fn new(provider: DirectProvider) -> Self {
        Self {
            provider,
            codex: Default::default(),
            claude_speech: Default::default(),
        }
    }
    pub fn apply(&mut self, event: &mut DecodedProviderEvent) {
        if self.provider == DirectProvider::Codex {
            self.codex.apply(event);
        } else {
            self.claude_speech.apply(event);
        }
    }
}

/// Associate only an explicit native tool-use stop with its exact message ID.
/// The raw frame stays in Native Audit; this augments only the projection copy.
#[derive(Debug, Default)]
struct ClaudeSpeechScope {
    current_message: Option<String>,
    tool_use_messages: HashSet<String>,
    current_text_blocks: Vec<(u64, usize)>,
}

impl ClaudeSpeechScope {
    fn apply(&mut self, event: &mut DecodedProviderEvent) {
        let Some(raw) = event.raw.payload_json.as_mut() else {
            return;
        };
        if !raw.get("parent_tool_use_id").is_none_or(Value::is_null) {
            return;
        }
        match raw.get("type").and_then(Value::as_str) {
            Some("stream_event") => match raw.pointer("/event/type").and_then(Value::as_str) {
                Some("message_start") => {
                    self.current_text_blocks.clear();
                    self.current_message = raw
                        .pointer("/event/message/id")
                        .and_then(Value::as_str)
                        .filter(|_| {
                            raw.pointer("/event/message/role").and_then(Value::as_str)
                                == Some("assistant")
                        })
                        .map(str::to_owned);
                    if let Some(id) = &self.current_message {
                        self.tool_use_messages.remove(id);
                    }
                }
                Some("message_delta")
                    if raw
                        .pointer("/event/delta/stop_reason")
                        .and_then(Value::as_str)
                        == Some("tool_use") =>
                {
                    if let Some(id) = &self.current_message {
                        if self.tool_use_messages.len() >= 64 {
                            self.tool_use_messages.clear();
                        }
                        self.tool_use_messages.insert(id.clone());
                        if !self.current_text_blocks.is_empty() {
                            event.typed = TypedProviderEvent::ClaudeCommentaryConfirmed(
                                std::mem::take(&mut self.current_text_blocks),
                            );
                        }
                    }
                }
                Some("message_stop") => {
                    self.current_message = None;
                    self.current_text_blocks.clear();
                }
                _ => {}
            },
            Some("assistant") => {
                let Some(id) = raw
                    .pointer("/message/id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                else {
                    return;
                };
                if self.current_message.as_deref() == Some(id.as_str())
                    && raw
                        .pointer("/message/stop_reason")
                        .is_none_or(Value::is_null)
                    && matches!(
                        &event.typed,
                        TypedProviderEvent::Message {
                            role: AgentRuntimeMessageRole::Assistant,
                            ..
                        }
                    )
                    && let Some(blocks) = raw.pointer("/message/content").and_then(Value::as_array)
                {
                    for (index, block) in blocks.iter().enumerate() {
                        if block.get("type").and_then(Value::as_str) == Some("text") {
                            // The board retains only the newest unread commentary per Run.
                            self.current_text_blocks.clear();
                            self.current_text_blocks.push((event.raw.sequence, index));
                        }
                    }
                }
                if self.tool_use_messages.remove(&id)
                    && matches!(
                        &event.typed,
                        TypedProviderEvent::Message {
                            role: AgentRuntimeMessageRole::Assistant,
                            ..
                        }
                    )
                    && let Some(message) = raw.get_mut("message").and_then(Value::as_object_mut)
                    && message.get("stop_reason").is_none_or(Value::is_null)
                {
                    message.insert("stop_reason".into(), Value::String("tool_use".into()));
                }
            }
            _ => {}
        }
    }
}

#[derive(Debug)]
pub enum ProviderFrameClassification {
    Event {
        class: ProviderEventClass,
        event: Box<DecodedProviderEvent>,
    },
    UnsupportedRequired {
        error: NativeAuditError,
    },
}

impl DirectProvider {
    pub fn classify_native_frame(self, frame: &NativeAuditFrame) -> ProviderFrameClassification {
        match self.decode_native_frame(frame) {
            Ok(event) => ProviderFrameClassification::Event {
                class: event.typed.class(),
                event: Box::new(event),
            },
            Err(error) => ProviderFrameClassification::UnsupportedRequired { error },
        }
    }

    pub fn decode_native_frame(
        self,
        frame: &NativeAuditFrame,
    ) -> Result<DecodedProviderEvent, NativeAuditError> {
        let raw = crate::runtime::DefaultNativeAuditMapper::for_manifest(&fixture_manifest(self))
            .decode(frame)?;
        let typed = classify_payload(self, &raw)?;
        Ok(DecodedProviderEvent { raw, typed })
    }

    pub fn map_provider_event(
        self,
        event: &DecodedProviderEvent,
        manifest: &NativeAuditManifest,
    ) -> Result<Vec<AgentEvent>, NativeAuditError> {
        Ok(project_typed_event(self, event, manifest)?.durable_events)
    }

    pub fn project_provider_event(
        self,
        event: &DecodedProviderEvent,
        manifest: &NativeAuditManifest,
    ) -> Result<ProviderEventProjection, NativeAuditError> {
        project_typed_event(self, event, manifest)
    }
}

/// Replay mapper used by `AuditBundle::replay`; all four adapters share the
/// canonical envelope construction while retaining provider-specific names.
#[derive(Debug)]
pub struct DirectProviderMapper {
    pub provider: DirectProvider,
    semantics: MapperSemantics,
    scope: std::sync::Mutex<super::codex::agent_scope::AgentScope>,
    claude_speech_scope: std::sync::Mutex<ClaudeSpeechScope>,
    replay_sequence: std::sync::Mutex<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MapperSemantics {
    V1,
    V2,
    V3,
    V4,
    V5,
    V6,
    V7,
    V8,
    V9,
    V10,
}

impl NativeAuditReplayMapper for DirectProviderMapper {
    fn versions(&self) -> NativeAuditVersionSet {
        let mut versions = self.provider.version_set();
        let suffix = match self.semantics {
            MapperSemantics::V1 => "v1",
            MapperSemantics::V2 => "v2",
            MapperSemantics::V3 => "v3",
            MapperSemantics::V4 => "v4",
            MapperSemantics::V5 => "v5",
            MapperSemantics::V6 => "v6",
            MapperSemantics::V7 => "v7",
            MapperSemantics::V8 => "v8",
            MapperSemantics::V9 => "v9",
            MapperSemantics::V10 => "v10",
        };
        if let Some((prefix, _)) = versions.mapper_version.rsplit_once('-') {
            versions.mapper_version = format!("{prefix}-{suffix}");
        }
        versions
    }

    fn decode(&self, frame: &NativeAuditFrame) -> Result<ProviderEvent, NativeAuditError> {
        // Decoding is lossless; selecting the mapper semantics belongs to map.
        // Running the latest classifier here would reject old, intentionally
        // ignored shapes before a historical mapper could interpret them.
        crate::runtime::DefaultNativeAuditMapper::new(self.versions()).decode(frame)
    }

    fn map(
        &self,
        event: &ProviderEvent,
        manifest: &NativeAuditManifest,
    ) -> Result<Vec<AgentEvent>, NativeAuditError> {
        let typed = if self.provider == DirectProvider::ClaudeCode {
            match self.semantics {
                MapperSemantics::V6 => classify_payload_v6(self.provider, event)?,
                MapperSemantics::V7 | MapperSemantics::V8 | MapperSemantics::V9 => {
                    classify_payload(self.provider, event)?
                }
                MapperSemantics::V5 => classify_payload_v5(self.provider, event)?,
                MapperSemantics::V3 | MapperSemantics::V4 => {
                    classify_payload_v4(self.provider, event)?
                }
                _ => classify_payload_legacy(self.provider, event)?,
            }
        } else if matches!(self.semantics, MapperSemantics::V9 | MapperSemantics::V10) {
            classify_payload(self.provider, event)?
        } else {
            classify_payload_legacy(self.provider, event)?
        };
        let mut decoded = DecodedProviderEvent {
            raw: event.clone(),
            typed,
        };
        match self.semantics {
            MapperSemantics::V1 => map_typed_event_v1(self.provider, &decoded, manifest),
            MapperSemantics::V2 => {
                Ok(project_typed_event(self.provider, &decoded, manifest)?.durable_events)
            }
            MapperSemantics::V3
            | MapperSemantics::V4
            | MapperSemantics::V5
            | MapperSemantics::V6
            | MapperSemantics::V7
            | MapperSemantics::V8
            | MapperSemantics::V9
            | MapperSemantics::V10 => {
                let mut scope = self.scope.lock().expect("replay scope lock");
                if event.sequence == 1 {
                    *scope = Default::default();
                }
                if self.provider == DirectProvider::Codex {
                    if matches!(
                        self.semantics,
                        MapperSemantics::V5
                            | MapperSemantics::V6
                            | MapperSemantics::V7
                            | MapperSemantics::V8
                            | MapperSemantics::V9
                            | MapperSemantics::V10
                    ) {
                        scope.apply(&mut decoded);
                    } else {
                        scope.apply_legacy(&mut decoded);
                    }
                }
                if self.provider == DirectProvider::ClaudeCode
                    && self.semantics == MapperSemantics::V9
                {
                    let mut claude = self
                        .claude_speech_scope
                        .lock()
                        .expect("Claude replay scope lock");
                    if event.sequence == 1 {
                        *claude = Default::default();
                    }
                    claude.apply(&mut decoded);
                }
                let mut projected =
                    project_typed_event(self.provider, &decoded, manifest)?.durable_events;
                if self.provider != DirectProvider::Codex
                    || matches!(
                        self.semantics,
                        MapperSemantics::V4
                            | MapperSemantics::V5
                            | MapperSemantics::V6
                            | MapperSemantics::V7
                            | MapperSemantics::V8
                            | MapperSemantics::V9
                            | MapperSemantics::V10
                    )
                {
                    // Non-Codex v3 and Codex v4 frames can expand into several semantic
                    // events. Native references retain raw ordering; canonical
                    // replay must use its own dense cursor, just as DB append does.
                    // Do not alter the already published Codex/v1/v2 semantics.
                    let mut sequence = self.replay_sequence.lock().expect("replay sequence lock");
                    if event.sequence == 1 {
                        *sequence = 0;
                    }
                    for event in &mut projected {
                        *sequence += 1;
                        event.sequence = *sequence;
                    }
                }
                Ok(projected)
            }
        }
    }
}

fn fixture_manifest(provider: DirectProvider) -> NativeAuditManifest {
    // Only used to invoke the existing lossless frame decoder.  The returned
    // ProviderEvent's native reference is replaced with the real manifest by
    // AuditBundle::replay.
    let now = Utc::now();
    NativeAuditManifest {
        audit_schema_version: crate::runtime::NATIVE_AUDIT_SCHEMA_VERSION,
        session_id: Uuid::nil(),
        agent_run_id: Uuid::nil(),
        turn_id: Uuid::nil(),
        run_attempt_id: Uuid::nil(),
        run_attempt_number: 1,
        provider_id: provider.id().to_string(),
        runtime_profile_id: "fixture".to_string(),
        workspace_path: String::new(),
        runtime_version: provider.versions().runtime.map(str::to_owned),
        protocol_version: provider.versions().protocol.map(str::to_owned),
        adapter_version: provider.versions().adapter.to_string(),
        mapper_version: provider.versions().mapper.to_string(),
        frame_count: 0,
        first_sequence: None,
        last_sequence: None,
        final_checksum: None,
        integrity_status: crate::runtime::NativeAuditIntegrityStatus::Open,
        created_at: now,
        closed_at: None,
        manifest_relative_path: String::new(),
        frames_relative_path: String::new(),
        raw_content_trusted: true,
    }
}

/// Extract displayable text from provider-native values. Claude's stream-json
/// assistant events put the actual text under `message.content[]`, while
/// other providers commonly emit a string directly. Keeping this extraction
/// here prevents each consumer from having to understand provider envelopes.
fn text_from_value(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(values) => {
            let parts = values
                .iter()
                .filter_map(text_from_value)
                .collect::<Vec<_>>();
            (!parts.is_empty()).then(|| parts.join(""))
        }
        Value::Object(map)
            if matches!(
                map.get("type").and_then(Value::as_str),
                Some("tool_use" | "tool_result")
            ) =>
        {
            None
        }
        Value::Object(map) => ["text", "content", "message", "delta", "output", "result"]
            .iter()
            .find_map(|key| map.get(*key).and_then(text_from_value)),
        Value::Null | Value::Bool(_) | Value::Number(_) => None,
    }
}

fn text_or_number_from_value(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn error_marker(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(true)) => true,
        Some(Value::String(text)) => !text.trim().is_empty(),
        Some(Value::Number(_)) => true,
        Some(Value::Object(map)) => !map.is_empty(),
        Some(Value::Array(values)) => !values.is_empty(),
        _ => false,
    }
}

fn is_provider_error(object: Option<&serde_json::Map<String, Value>>, event_type: &str) -> bool {
    let Some(object) = object else {
        return false;
    };
    object
        .get("is_api_error_message")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || object
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        || object.contains_key("api_error_status")
        || error_marker(object.get("error"))
        || object
            .get("subtype")
            .and_then(Value::as_str)
            .is_some_and(|subtype| {
                let subtype = subtype.to_ascii_lowercase();
                subtype.contains("error") || subtype.contains("fail")
            })
        || (event_type == "result"
            && object
                .get("result")
                .and_then(Value::as_str)
                .is_some_and(|result| result.starts_with("API Error:")))
}

fn provider_error(
    provider: DirectProvider,
    object: Option<&serde_json::Map<String, Value>>,
    params: Option<&serde_json::Map<String, Value>>,
) -> AgentRuntimeError {
    let text = |map: Option<&serde_json::Map<String, Value>>| {
        map.and_then(|map| {
            ["result", "message", "reason", "output", "error"]
                .iter()
                .find_map(|key| map.get(*key).and_then(text_from_value))
        })
    };
    let message = text(object)
        .or_else(|| text(params))
        .or_else(|| {
            object
                .and_then(|map| map.get("api_error_status"))
                .map(|status| format!("provider API error (status {status})"))
        })
        .unwrap_or_else(|| "provider error".to_string());
    AgentRuntimeError::new(AgentRuntimeErrorKind::Unknown, message)
        .with_provider(Some(provider.id()))
}

fn claude_api_retry_message(object: &serde_json::Map<String, Value>) -> String {
    let message = ["message", "error", "reason", "detail", "details", "cause"]
        .iter()
        .find_map(|key| object.get(*key).and_then(text_from_value));
    let attempt = [
        "attempt",
        "attemptNumber",
        "attempt_number",
        "retryAttempt",
        "retry_attempt",
        "retryCount",
        "retry_count",
    ]
    .iter()
    .find_map(|key| object.get(*key))
    .and_then(text_or_number_from_value);
    let max_retries = ["max_retries", "maxRetries", "max_attempts", "maxAttempts"]
        .iter()
        .find_map(|key| object.get(*key))
        .and_then(text_or_number_from_value);
    let delay_ms = ["retry_delay_ms", "retryDelayMs", "delay_ms", "delayMs"]
        .iter()
        .find_map(|key| object.get(*key))
        .and_then(Value::as_u64);

    let mut details = Vec::new();
    if let Some(attempt) = attempt {
        details.push(match max_retries {
            Some(max_retries) => format!("attempt {attempt}/{max_retries}"),
            None => format!("attempt {attempt}"),
        });
    }
    if let Some(delay_ms) = delay_ms {
        details.push(if delay_ms >= 1_000 && delay_ms % 1_000 == 0 {
            format!("next in {}s", delay_ms / 1_000)
        } else {
            format!("next in {delay_ms}ms")
        });
    }

    let mut content = "Claude Code is retrying a temporary API failure".to_string();
    if let Some(message) = message.filter(|message| !message.trim().is_empty()) {
        content.push_str(": ");
        content.push_str(&message);
    }
    if !details.is_empty() {
        content.push_str(" (");
        content.push_str(&details.join(", "));
        content.push(')');
    }
    content
}

// New Claude streams distinguish terminal results from recoverable error messages.
// Historical v3/v4/v5 audit bundles retain their original classifiers below.
// Claude 2.1.308 can label a failed local compact as success/is_error=false.
// A local command result is never evidence of compaction or instruction delivery.
fn classify_payload(
    provider: DirectProvider,
    event: &ProviderEvent,
) -> Result<TypedProviderEvent, NativeAuditError> {
    if provider == DirectProvider::Codex
        && let Some(typed) = classify_codex_error(event)
    {
        return Ok(typed);
    }
    if provider == DirectProvider::ClaudeCode
        && let Some(raw) = &event.payload_json
        && raw["type"] == "result"
        && raw["local_command"] == "compact"
        && let Some(message) = raw["result"].as_str()
        && message.starts_with("Error during compaction:")
    {
        return Ok(TypedProviderEvent::TurnResult {
            status: AgentRunStatus::Failed,
            output: None,
            error: Some(AgentRuntimeError::new(
                AgentRuntimeErrorKind::ProtocolFailed,
                message,
            )),
        });
    }
    // Preserve command lifecycle reporting. No result, including success,
    // creates an instruction receipt or a compaction-delivery observation.
    classify_payload_v6(provider, event)
}

fn classify_payload_v6(
    provider: DirectProvider,
    event: &ProviderEvent,
) -> Result<TypedProviderEvent, NativeAuditError> {
    let typed = classify_payload_v5(provider, event)?;
    if provider == DirectProvider::ClaudeCode
        && matches!(
            typed,
            TypedProviderEvent::TurnResult {
                status: AgentRunStatus::Succeeded,
                ..
            }
        )
        && let Some(result) = event
            .payload_json
            .as_ref()
            .and_then(|payload| payload.get("result"))
        && !result.is_null()
        && !result.is_string()
    {
        // Official TS SDK: result: string; Python SDK: result: str | None.
        // Missing/null remains optional; structured_output is a separate field.
        return Ok(TypedProviderEvent::TurnResult {
            status: AgentRunStatus::Failed,
            output: None,
            error: Some(
                AgentRuntimeError::new(
                    AgentRuntimeErrorKind::ProtocolFailed,
                    "Claude success result.result must be a string, null or absent",
                )
                .with_provider(Some(provider.id())),
            ),
        });
    }
    Ok(typed)
}

/// Closed vocabulary shared by persistence and the public diagnostic projection.
/// Never return an unknown provider value, message, URL or additionalDetails.
pub fn safe_codex_error_code(value: &str) -> Option<&'static str> {
    match value {
        "responseStreamDisconnected" => Some("responseStreamDisconnected"),
        "responseStreamConnectionFailed" => Some("responseStreamConnectionFailed"),
        "responseTooManyFailedAttempts" => Some("responseTooManyFailedAttempts"),
        "contextWindowExceeded" => Some("contextWindowExceeded"),
        "usageLimitExceeded" => Some("usageLimitExceeded"),
        "httpConnectionFailed" => Some("httpConnectionFailed"),
        "internalServerError" => Some("internalServerError"),
        "serverOverloaded" => Some("serverOverloaded"),
        "badRequest" => Some("badRequest"),
        _ => None,
    }
}

fn classify_codex_error(event: &ProviderEvent) -> Option<TypedProviderEvent> {
    let raw = event.payload_json.as_ref()?;
    let params = raw.get("params")?;
    let method = raw.get("method")?.as_str()?;
    let (native, will_retry) = match method {
        "error" => (
            params.get("error")?,
            params.get("willRetry").and_then(Value::as_bool),
        ),
        "turn/completed" if params.pointer("/turn/status")?.as_str()? == "failed" => (
            params.pointer("/turn/error").unwrap_or(&Value::Null),
            Some(false),
        ),
        _ => return None,
    };
    let info = native.get("codexErrorInfo");
    let code = info
        .and_then(|info| {
            info.as_str().or_else(|| {
                let object = info.as_object()?;
                (object.len() == 1).then(|| object.keys().next().unwrap().as_str())
            })
        })
        .and_then(safe_codex_error_code);
    let message = code.map_or_else(
        || "provider error".to_owned(),
        |code| format!("Codex {code}"),
    );
    if will_retry == Some(true) {
        // Recoverable provider retries are progress, not terminal errors. The
        // provider owns retry policy; a later turn/completed owns the outcome.
        return Some(TypedProviderEvent::Message {
            provider_message_id: Some(format!("codex-retry:{}", event.sequence)),
            role: AgentRuntimeMessageRole::System,
            content: format!("{message}; retrying"),
            final_output: false,
        });
    }
    let mut error = AgentRuntimeError::new(
        match code {
            Some(
                "responseStreamDisconnected"
                | "responseStreamConnectionFailed"
                | "responseTooManyFailedAttempts"
                | "httpConnectionFailed",
            ) => AgentRuntimeErrorKind::ProtocolFailed,
            _ => AgentRuntimeErrorKind::Unknown,
        },
        message,
    )
    .with_provider(Some("codex"));
    error.provider_code = code.map(str::to_owned);
    error.will_retry = will_retry;
    // Native terminal control remains owned by the existing process host.
    Some(TypedProviderEvent::Error(error))
}

fn classify_payload_v5(
    provider: DirectProvider,
    event: &ProviderEvent,
) -> Result<TypedProviderEvent, NativeAuditError> {
    if provider != DirectProvider::ClaudeCode {
        return classify_payload_v4(provider, event);
    }
    let mut sanitized = event.clone();
    if let Some(object) = sanitized
        .payload_json
        .as_mut()
        .and_then(Value::as_object_mut)
    {
        // CLI 2.1.308 includes this nullable field even on successful results.
        if object.get("api_error_status") == Some(&Value::Null) {
            object.remove("api_error_status");
        }
        if object.get("type").and_then(Value::as_str) == Some("result") {
            let failed = is_provider_error(Some(object), "result")
                || object.get("subtype").and_then(Value::as_str) != Some("success");
            let error = failed.then(|| {
                let mut error = provider_error(provider, Some(object), None);
                if error.message == "provider error"
                    && let Some(errors) = object.get("errors").and_then(Value::as_array)
                {
                    let messages: Vec<_> = errors.iter().filter_map(Value::as_str).collect();
                    if !messages.is_empty() {
                        error.message = messages.join("\n");
                    }
                }
                error
            });
            return Ok(TypedProviderEvent::TurnResult {
                status: if failed {
                    AgentRunStatus::Failed
                } else {
                    AgentRunStatus::Succeeded
                },
                output: (!failed)
                    .then(|| {
                        object
                            .get("result")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .flatten(),
                error,
            });
        }
    }
    classify_payload_v4(provider, &sanitized)
}

fn classify_payload_v4(
    provider: DirectProvider,
    event: &ProviderEvent,
) -> Result<TypedProviderEvent, NativeAuditError> {
    // Codex has a richer dedicated classifier (Live/Goal/root-child scopes).
    // Do not reintroduce upstream's generic delta-to-message fallback.
    if provider == DirectProvider::Codex {
        return classify_payload_legacy(provider, event);
    }
    let Some(object) = event.payload_json.as_ref().and_then(Value::as_object) else {
        return classify_payload_legacy(provider, event);
    };
    let kind = object
        .get("type")
        .or_else(|| object.get("method"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let params = object.get("params").and_then(Value::as_object);
    if provider == DirectProvider::ClaudeCode && kind == "system" {
        match object.get("subtype").and_then(Value::as_str) {
            Some("api_retry") => {
                return Ok(TypedProviderEvent::Message {
                    provider_message_id: Some("claude-api-retry".into()),
                    role: AgentRuntimeMessageRole::System,
                    content: claude_api_retry_message(object),
                    final_output: false,
                });
            }
            Some("init") => {
                return object
                    .get("session_id")
                    .and_then(Value::as_str)
                    .map(|id| TypedProviderEvent::SessionObserved(id.into()))
                    .ok_or(NativeAuditError::MalformedFrame(event.sequence));
            }
            _ => {}
        }
    }
    if matches!(
        kind.as_str(),
        "assistant" | "result" | "completed" | "done" | "success"
    ) && is_provider_error(Some(object), &kind)
    {
        return Ok(TypedProviderEvent::Error(provider_error(
            provider,
            Some(object),
            params,
        )));
    }
    let mut typed = classify_payload_legacy(provider, event)?;
    match &mut typed {
        TypedProviderEvent::Message {
            content,
            provider_message_id,
            ..
        } => {
            *content = ["text", "content", "message", "delta", "output"]
                .iter()
                .find_map(|key| object.get(*key).and_then(text_from_value))
                .unwrap_or_default();
            *provider_message_id = object
                .get("message")
                .and_then(|message| message.get("id"))
                .and_then(Value::as_str)
                .or_else(|| {
                    ["message_id", "messageId", "item_id", "itemId"]
                        .iter()
                        .find_map(|key| object.get(*key).and_then(Value::as_str))
                })
                .map(str::to_owned);
        }
        TypedProviderEvent::ToolCall { id, status, .. }
            if matches!(
                kind.as_str(),
                "tool_result" | "tool_end" | "function_result"
            ) =>
        {
            if id.is_none() {
                *id = object
                    .get("tool_use_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            if object.get("is_error").and_then(Value::as_bool) == Some(true)
                || error_marker(object.get("error"))
            {
                *status = AgentRuntimeToolStatus::Failed;
            }
        }
        TypedProviderEvent::Error(error) => {
            error.message = provider_error(provider, Some(object), params).message
        }
        _ => {}
    }
    Ok(typed)
}

fn classify_payload_legacy(
    provider: DirectProvider,
    event: &ProviderEvent,
) -> Result<TypedProviderEvent, NativeAuditError> {
    let Some(payload) = event.payload_json.as_ref() else {
        let text = String::from_utf8_lossy(&event.payload).trim().to_string();
        if text.is_empty() {
            return Ok(TypedProviderEvent::Unknown {
                event_type: "empty".to_string(),
                payload: Value::Null,
            });
        }
        return Ok(TypedProviderEvent::Message {
            provider_message_id: None,
            role: AgentRuntimeMessageRole::Assistant,
            content: text,
            final_output: false,
        });
    };

    if provider == DirectProvider::Codex
        && payload.get("id").is_some()
        && let Some(message) = payload.pointer("/error/message").and_then(Value::as_str)
    {
        return Ok(TypedProviderEvent::Error(
            AgentRuntimeError::new(AgentRuntimeErrorKind::Unknown, message)
                .with_provider(Some(provider.id())),
        ));
    }

    if provider == DirectProvider::Codex
        && let Some(message) = payload
            .pointer("/LaunchError/error")
            .and_then(Value::as_str)
    {
        return Ok(TypedProviderEvent::Error(
            AgentRuntimeError::new(
                AgentRuntimeErrorKind::Unknown,
                message
                    .split("\n\nCodex launch context:")
                    .next()
                    .unwrap_or(message),
            )
            .with_provider(Some(provider.id())),
        ));
    }

    if provider == DirectProvider::Codex
        && let Some(classified) = classify_codex_payload(payload, event.sequence)
    {
        return classified;
    }

    let object = payload.as_object();
    let event_type = object
        .and_then(|map| map.get("type").or_else(|| map.get("method")))
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_ascii_lowercase();
    let value = |keys: &[&str]| -> Option<&Value> {
        object.and_then(|map| keys.iter().find_map(|key| map.get(*key)))
    };
    let text = || {
        value(&["text", "content", "message", "delta", "output"])
            .and_then(Value::as_str)
            .map(str::to_owned)
    };

    match event_type.as_str() {
        "init" | "initialize" | "session" | "session_started" | "thread_started"
        | "session_observed" => value(&["session_id", "sessionId", "thread_id", "threadId"])
            .and_then(Value::as_str)
            .map(|id| TypedProviderEvent::SessionObserved(id.to_string()))
            .ok_or(NativeAuditError::MalformedFrame(event.sequence)),
        "thinking" | "reasoning" | "thought" => {
            Ok(TypedProviderEvent::Thinking(text().unwrap_or_default()))
        }
        "assistant" | "message" | "text" | "content" | "delta" | "assistant_message"
        | "text_delta" => Ok(TypedProviderEvent::Message {
            provider_message_id: None,
            role: AgentRuntimeMessageRole::Assistant,
            content: text().unwrap_or_default(),
            final_output: value(&["final", "is_final", "done"])
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }),
        "user" | "user_message" => Ok(TypedProviderEvent::Message {
            provider_message_id: None,
            role: AgentRuntimeMessageRole::User,
            content: text().unwrap_or_default(),
            final_output: false,
        }),
        "tool_call" | "tool_use" | "function_call" | "tool_start" => {
            Ok(TypedProviderEvent::ToolCall {
                id: value(&["id", "call_id", "tool_call_id"])
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                name: value(&["name", "tool_name", "tool"])
                    .and_then(Value::as_str)
                    .unwrap_or("unknown_tool")
                    .to_string(),
                status: if value(&["approval_required", "requires_approval"])
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    AgentRuntimeToolStatus::WaitingApproval
                } else {
                    AgentRuntimeToolStatus::Running
                },
                arguments: value(&["arguments", "input", "args"]).cloned(),
                result: None,
            })
        }
        "tool_result" | "tool_end" | "function_result" => Ok(TypedProviderEvent::ToolCall {
            id: value(&["id", "call_id", "tool_call_id"])
                .and_then(Value::as_str)
                .map(str::to_owned),
            name: value(&["name", "tool_name", "tool"])
                .and_then(Value::as_str)
                .unwrap_or("unknown_tool")
                .to_string(),
            status: if value(&["error", "failed"])
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                AgentRuntimeToolStatus::Failed
            } else {
                AgentRuntimeToolStatus::Succeeded
            },
            arguments: None,
            result: value(&["result", "output", "content"]).cloned(),
        }),
        "approval_requested" | "permission_request" | "tool_approval" => {
            Ok(TypedProviderEvent::ApprovalRequested {
                id: value(&["approval_id", "id", "request_id"])
                    .and_then(Value::as_str)
                    .unwrap_or("unknown-approval")
                    .to_string(),
                tool_call_id: value(&["tool_call_id", "call_id"])
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                tool_name: value(&["tool_name", "name", "tool"])
                    .and_then(Value::as_str)
                    .unwrap_or("unknown_tool")
                    .to_string(),
            })
        }
        "approval_resolved" | "permission_response" | "tool_approval_response" => {
            Ok(TypedProviderEvent::ApprovalResolved {
                id: value(&["approval_id", "id", "request_id"])
                    .and_then(Value::as_str)
                    .unwrap_or("unknown-approval")
                    .to_string(),
                approved: value(&["approved", "allow"])
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                reason: value(&["reason", "message"])
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            })
        }
        "input_requested" | "input_request" | "question" | "ask_user" => {
            Ok(TypedProviderEvent::InputRequested {
                id: value(&["input_id", "id", "request_id"])
                    .and_then(Value::as_str)
                    .unwrap_or("unknown-input")
                    .to_string(),
                prompt: value(&["prompt", "question", "message"])
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            })
        }
        "input_resolved" | "question_answered" | "answer" => {
            Ok(TypedProviderEvent::InputResolved {
                id: value(&["input_id", "id", "request_id"])
                    .and_then(Value::as_str)
                    .unwrap_or("unknown-input")
                    .to_string(),
                answered: value(&["answered", "ok"])
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
            })
        }
        "usage" | "token_usage" | "tokens" => Ok(TypedProviderEvent::TokenUsage {
            input_tokens: value(&["input_tokens", "prompt_tokens"])
                .and_then(Value::as_u64)
                .unwrap_or(0),
            output_tokens: value(&["output_tokens", "completion_tokens"])
                .and_then(Value::as_u64)
                .unwrap_or(0),
            cached_input_tokens: value(&["cached_input_tokens", "cache_read_tokens"])
                .and_then(Value::as_u64),
            context_tokens: None,
            model_context_window: None,
        }),
        "result" | "completed" | "done" | "success" => {
            Ok(TypedProviderEvent::Lifecycle(AgentRunStatus::Succeeded))
        }
        "cancelled" | "canceled" | "abort" => {
            Ok(TypedProviderEvent::Lifecycle(AgentRunStatus::Cancelled))
        }
        "error" | "failure" | "failed" | "protocol_error" => Ok(TypedProviderEvent::Error(
            AgentRuntimeError::new(
                if event_type.contains("protocol") {
                    AgentRuntimeErrorKind::ProtocolFailed
                } else {
                    AgentRuntimeErrorKind::Unknown
                },
                value(&["message", "error", "reason"])
                    .and_then(Value::as_str)
                    .unwrap_or("provider error"),
            )
            .with_provider(Some(provider.id())),
        )),
        "eof" | "exit" | "terminal" => Err(NativeAuditError::MalformedFrame(event.sequence)),
        _ => Ok(TypedProviderEvent::Unknown {
            event_type,
            payload: payload.clone(),
        }),
    }
}

/// Decode the event shapes emitted by both Codex app-server and
/// `codex exec --json`. The generic mapper only looks at top-level fields, but
/// Codex puts item identity and content under `params`/`item`.
fn classify_codex_payload(
    payload: &Value,
    sequence: u64,
) -> Option<Result<TypedProviderEvent, NativeAuditError>> {
    let event_type = payload
        .get("method")
        .or_else(|| payload.get("type"))
        .and_then(Value::as_str)?
        .to_ascii_lowercase();

    let params = payload.get("params").unwrap_or(payload);
    match event_type.as_str() {
        "lucky-vibe/approval/status" => Some(
            params
                .get("pending")
                .and_then(Value::as_u64)
                .map(|pending| {
                    TypedProviderEvent::Lifecycle(if pending > 0 {
                        AgentRunStatus::AwaitingApproval
                    } else {
                        AgentRunStatus::Running
                    })
                })
                .ok_or(NativeAuditError::MalformedFrame(sequence)),
        ),
        "thread/goal/updated" | "thread.goal.updated" => {
            let goal = params.get("goal")?;
            let status = match goal.get("status").and_then(Value::as_str)? {
                "active" => crate::runtime::AgentGoalStatus::Active,
                "paused" => crate::runtime::AgentGoalStatus::Paused,
                "blocked" => crate::runtime::AgentGoalStatus::Blocked,
                "usageLimited" | "usage_limited" => crate::runtime::AgentGoalStatus::UsageLimited,
                "budgetLimited" | "budget_limited" => {
                    crate::runtime::AgentGoalStatus::BudgetLimited
                }
                "complete" => crate::runtime::AgentGoalStatus::Complete,
                _ => return Some(Err(NativeAuditError::MalformedFrame(sequence))),
            };
            let objective = goal.get("objective").and_then(Value::as_str);
            Some(match objective {
                Some(objective) => Ok(TypedProviderEvent::GoalUpdated(
                    crate::runtime::AgentGoalState {
                        objective: objective.to_string(),
                        status,
                        token_budget: goal
                            .get("tokenBudget")
                            .or_else(|| goal.get("token_budget"))
                            .and_then(Value::as_i64),
                        tokens_used: goal
                            .get("tokensUsed")
                            .or_else(|| goal.get("tokens_used"))
                            .and_then(Value::as_i64)
                            .unwrap_or(0),
                        time_used_seconds: goal
                            .get("timeUsedSeconds")
                            .or_else(|| goal.get("time_used_seconds"))
                            .and_then(Value::as_i64)
                            .unwrap_or(0),
                    },
                )),
                None => Err(NativeAuditError::MalformedFrame(sequence)),
            })
        }
        "thread/goal/cleared" | "thread.goal.cleared" => Some(Ok(TypedProviderEvent::GoalCleared)),
        "thread/started" | "thread.started" => {
            let session_id = params
                .pointer("/thread/id")
                .or_else(|| params.get("threadId"))
                .or_else(|| params.get("thread_id"))
                .and_then(Value::as_str);
            Some(
                session_id
                    .map(|id| TypedProviderEvent::SessionObserved(id.to_string()))
                    .ok_or(NativeAuditError::MalformedFrame(sequence)),
            )
        }
        "item/agentmessage/delta" | "item.agent_message.delta" => {
            let message_id = params
                .get("itemId")
                .or_else(|| params.get("item_id"))
                .and_then(Value::as_str);
            let delta = params.get("delta").and_then(Value::as_str);
            Some(match (message_id, delta) {
                (Some(message_id), Some(delta)) => Ok(TypedProviderEvent::MessageDelta {
                    provider_message_id: message_id.to_string(),
                    role: AgentRuntimeMessageRole::Assistant,
                    delta: delta.to_string(),
                }),
                _ => Err(NativeAuditError::MalformedFrame(sequence)),
            })
        }
        // Summary deltas are live-only. The completed reasoning item is
        // authoritative; v6 keeps the item and summary-part identity for UI replacement.
        "item/reasoning/summarytextdelta" | "item.reasoning.summary_text_delta" => {
            let item_id = params
                .get("itemId")
                .or_else(|| params.get("item_id"))
                .and_then(Value::as_str);
            let delta = params.get("delta").and_then(Value::as_str);
            Some(match (item_id, delta) {
                (Some(item_id), Some(delta)) => Ok(TypedProviderEvent::ThinkingDelta {
                    provider_item_id: item_id.to_string(),
                    delta: delta.to_string(),
                }),
                _ => Err(NativeAuditError::MalformedFrame(sequence)),
            })
        }
        "item/commandexecution/outputdelta" | "item.command_execution.output_delta" => {
            let item_id = params
                .get("itemId")
                .or_else(|| params.get("item_id"))
                .and_then(Value::as_str);
            let delta = params.get("delta").and_then(Value::as_str);
            Some(match (item_id, delta) {
                (Some(item_id), Some(delta)) => Ok(TypedProviderEvent::ToolOutputDelta {
                    provider_item_id: item_id.to_string(),
                    delta: delta.to_string(),
                }),
                _ => Err(NativeAuditError::MalformedFrame(sequence)),
            })
        }
        "thread/tokenusage/updated" | "thread.token_usage.updated" => {
            let snapshot = params
                .get("tokenUsage")
                .or_else(|| params.get("token_usage"))?;
            let usage = snapshot.get("total")?;
            let (Some(input_tokens), Some(output_tokens)) = (
                codex_optional_u64(usage, &["inputTokens", "input_tokens"]),
                codex_optional_u64(usage, &["outputTokens", "output_tokens"]),
            ) else {
                return Some(Ok(TypedProviderEvent::AuditOnly { event_type }));
            };
            Some(Ok(TypedProviderEvent::TokenUsage {
                input_tokens,
                output_tokens,
                cached_input_tokens: codex_optional_u64(
                    usage,
                    &["cachedInputTokens", "cached_input_tokens"],
                ),
                context_tokens: snapshot
                    .get("last")
                    .and_then(|last| codex_optional_u64(last, &["totalTokens", "total_tokens"])),
                model_context_window: codex_optional_u64(
                    snapshot,
                    &["modelContextWindow", "model_context_window"],
                )
                .filter(|window| *window > 0),
            }))
        }
        "item/started" | "item.started" => {
            let item = params.get("item")?;
            classify_codex_item(item, false, sequence)
        }
        "item/completed" | "item.completed" => {
            let item = params.get("item")?;
            classify_codex_item(item, true, sequence)
        }
        _ => None,
    }
}

fn classify_codex_item(
    item: &Value,
    completed: bool,
    sequence: u64,
) -> Option<Result<TypedProviderEvent, NativeAuditError>> {
    let item_type = item.get("type").and_then(Value::as_str)?;
    let normalized_type = item_type.replace('_', "").to_ascii_lowercase();

    match normalized_type.as_str() {
        // User input and hook prompts are already represented elsewhere in the
        // canonical conversation and must not be echoed as assistant output.
        "usermessage" | "hookprompt" => Some(Ok(TypedProviderEvent::AuditOnly {
            event_type: format!("item/{item_type}"),
        })),
        "agentmessage" => {
            if !completed {
                return Some(Ok(TypedProviderEvent::AuditOnly {
                    event_type: "item/started/agentMessage".to_string(),
                }));
            }
            let message_id = item.get("id").and_then(Value::as_str);
            let text = item
                .get("text")
                .or_else(|| item.get("message"))
                .or_else(|| item.get("content"))
                .and_then(Value::as_str);
            let final_output = item
                .get("phase")
                .and_then(Value::as_str)
                .is_none_or(|phase| phase != "commentary");
            Some(match (message_id, text) {
                (Some(message_id), Some(text)) => Ok(TypedProviderEvent::Message {
                    provider_message_id: Some(message_id.to_string()),
                    role: AgentRuntimeMessageRole::Assistant,
                    content: text.to_string(),
                    final_output,
                }),
                _ => Err(NativeAuditError::MalformedFrame(sequence)),
            })
        }
        "reasoning" => {
            if !completed {
                return Some(Ok(TypedProviderEvent::AuditOnly {
                    event_type: "item/started/reasoning".to_string(),
                }));
            }
            let summary = item
                .get("summary")
                .and_then(Value::as_array)
                .map(|parts| {
                    parts
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|part| !part.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n\n")
                })
                .unwrap_or_default();
            if summary.is_empty() {
                Some(Ok(TypedProviderEvent::AuditOnly {
                    event_type: "item/completed/reasoning-empty".to_string(),
                }))
            } else {
                Some(Ok(TypedProviderEvent::Thinking(summary)))
            }
        }
        "plan" => {
            if !completed {
                return Some(Ok(TypedProviderEvent::AuditOnly {
                    event_type: "item/started/plan".to_string(),
                }));
            }
            Some(
                item.get("text")
                    .and_then(Value::as_str)
                    .map(|text| TypedProviderEvent::Thinking(text.to_string()))
                    .ok_or(NativeAuditError::MalformedFrame(sequence)),
            )
        }
        _ => Some(codex_tool_event(
            item,
            item_type,
            normalized_type.as_str(),
            completed,
            sequence,
        )),
    }
}

fn codex_tool_event(
    item: &Value,
    item_type: &str,
    normalized_type: &str,
    completed: bool,
    sequence: u64,
) -> Result<TypedProviderEvent, NativeAuditError> {
    let id = item
        .get("id")
        .and_then(Value::as_str)
        .ok_or(NativeAuditError::MalformedFrame(sequence))?;
    let name = match normalized_type {
        "commandexecution" => "Shell".to_string(),
        "filechange" => "File changes".to_string(),
        "mcptoolcall" => {
            let server = item.get("server").and_then(Value::as_str);
            let tool = item.get("tool").and_then(Value::as_str);
            match (server, tool) {
                (Some(server), Some(tool)) => format!("{server}/{tool}"),
                (_, Some(tool)) => tool.to_string(),
                _ => "MCP tool".to_string(),
            }
        }
        "dynamictoolcall" => item
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or("Dynamic tool")
            .to_string(),
        "collabagenttoolcall" => "Collaboration".to_string(),
        "subagentactivity" => "Sub-agent activity".to_string(),
        "websearch" => "Web search".to_string(),
        "imageview" => "View image".to_string(),
        "sleep" => "Wait".to_string(),
        "imagegeneration" => "Generate image".to_string(),
        "enteredreviewmode" => "Enter review mode".to_string(),
        "exitedreviewmode" => "Exit review mode".to_string(),
        "contextcompaction" => "Context compaction".to_string(),
        _ => format!("Codex {item_type}"),
    };

    let status = codex_tool_status(item.get("status"), completed);
    let arguments = codex_tool_arguments(item, normalized_type);
    let result = completed.then(|| codex_tool_result(item, normalized_type));

    Ok(TypedProviderEvent::ToolCall {
        id: Some(id.to_string()),
        name,
        status,
        arguments,
        result,
    })
}

fn codex_tool_status(status: Option<&Value>, completed: bool) -> AgentRuntimeToolStatus {
    let status = status
        .and_then(Value::as_str)
        .unwrap_or(if completed { "completed" } else { "running" })
        .replace(['_', '-'], "")
        .to_ascii_lowercase();
    match status.as_str() {
        "completed" | "success" | "succeeded" => AgentRuntimeToolStatus::Succeeded,
        "failed" | "error" => AgentRuntimeToolStatus::Failed,
        "declined" | "denied" | "cancelled" | "canceled" => AgentRuntimeToolStatus::Denied,
        "timedout" => AgentRuntimeToolStatus::TimedOut,
        "waitingapproval" | "pendingapproval" => AgentRuntimeToolStatus::WaitingApproval,
        "approved" => AgentRuntimeToolStatus::Approved,
        "created" | "pending" => AgentRuntimeToolStatus::Created,
        _ => AgentRuntimeToolStatus::Running,
    }
}

fn codex_tool_arguments(item: &Value, normalized_type: &str) -> Option<Value> {
    let fields: &[&str] = match normalized_type {
        "commandexecution" => &["command", "cwd", "source", "commandActions"],
        "filechange" => &["changes"],
        "mcptoolcall" => &["server", "tool", "arguments", "appContext", "pluginId"],
        "dynamictoolcall" => &["namespace", "tool", "arguments"],
        "collabagenttoolcall" => &[
            "tool",
            "senderThreadId",
            "receiverThreadIds",
            "prompt",
            "model",
            "reasoningEffort",
        ],
        "subagentactivity" => &["kind", "agentThreadId", "agentPath"],
        "websearch" => &["query", "action"],
        "imageview" => &["path"],
        "sleep" => &["durationMs"],
        "imagegeneration" => &["prompt", "quality", "size"],
        "enteredreviewmode" | "exitedreviewmode" => &["review"],
        "contextcompaction" => &[],
        _ => return Some(item.clone()),
    };
    Some(codex_object_fields(item, fields))
}

fn codex_tool_result(item: &Value, normalized_type: &str) -> Value {
    let fields: &[&str] = match normalized_type {
        "commandexecution" => &["aggregatedOutput", "exitCode", "durationMs"],
        "filechange" => &["status"],
        "mcptoolcall" => &["result", "error", "durationMs"],
        "dynamictoolcall" => &["contentItems", "success", "durationMs"],
        "collabagenttoolcall" => &["status", "receiverThreadIds", "agentsStates"],
        "subagentactivity" => &["kind"],
        "websearch" => &["results"],
        "imageview" | "sleep" | "enteredreviewmode" | "exitedreviewmode" | "contextcompaction" => {
            &[]
        }
        "imagegeneration" => &["result", "output", "path"],
        _ => return item.clone(),
    };
    codex_object_fields(item, fields)
}

fn codex_object_fields(value: &Value, fields: &[&str]) -> Value {
    let mut selected = serde_json::Map::new();
    for field in fields {
        if let Some(value) = value.get(*field) {
            selected.insert((*field).to_string(), value.clone());
        }
    }
    Value::Object(selected)
}

fn codex_optional_u64(value: &Value, fields: &[&str]) -> Option<u64> {
    fields
        .iter()
        .find_map(|field| value.get(*field))
        .and_then(Value::as_u64)
}

fn map_typed_event_v1(
    provider: DirectProvider,
    event: &DecodedProviderEvent,
    manifest: &NativeAuditManifest,
) -> Result<Vec<AgentEvent>, NativeAuditError> {
    let payload = match &event.typed {
        TypedProviderEvent::MessageDelta {
            provider_message_id,
            role,
            delta,
        } => AgentEventPayload::Message {
            message: crate::runtime::CanonicalMessage {
                message_id: canonical_provider_message_id(
                    manifest.run_attempt_id,
                    provider_message_id,
                ),
                role: *role,
                content: delta.clone(),
            },
            final_output: false,
        },
        TypedProviderEvent::TokenUsage {
            input_tokens,
            output_tokens,
            cached_input_tokens,
            ..
        } => AgentEventPayload::TokenUsage {
            input_tokens: *input_tokens,
            output_tokens: *output_tokens,
            cached_input_tokens: *cached_input_tokens,
            context_tokens: None,
            model_context_window: None,
        },
        TypedProviderEvent::GoalUpdated(goal) => {
            AgentEventPayload::GoalUpdated { goal: goal.clone() }
        }
        TypedProviderEvent::GoalCleared => AgentEventPayload::GoalCleared,
        TypedProviderEvent::ThinkingDelta { .. }
        | TypedProviderEvent::ToolOutputDelta { .. }
        | TypedProviderEvent::AuditOnly { .. }
        | TypedProviderEvent::Unknown { .. } => {
            let raw_payload: Value = serde_json::from_slice(&event.raw.payload)
                .map_err(|_| NativeAuditError::MalformedFrame(event.raw.sequence))?;
            let provider_event = raw_payload
                .get("method")
                .or_else(|| raw_payload.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_ascii_lowercase();
            AgentEventPayload::ProviderExtension {
                provider_namespace: provider.id().to_string(),
                provider_event,
                payload: raw_payload,
            }
        }
        _ => return Ok(project_typed_event(provider, event, manifest)?.durable_events),
    };
    Ok(vec![AgentEventEnvelope {
        schema_version: AGENT_EVENT_SCHEMA_VERSION,
        payload_version: AGENT_EVENT_PAYLOAD_VERSION,
        event_id: event_id(manifest.run_attempt_id, event.raw.sequence),
        session_id: manifest.session_id,
        agent_run_id: manifest.agent_run_id,
        turn_id: manifest.turn_id,
        run_attempt_id: manifest.run_attempt_id,
        run_attempt_number: manifest.run_attempt_number,
        sequence: event.raw.sequence,
        correlation_id: event.raw.correlation_id,
        orchestration_run_id: None,
        orchestration_node_execution_id: None,
        timestamp: event.raw.timestamp,
        native_refs: vec![event.raw.native_ref.clone()],
        payload,
    }])
}

// Only native Codex thread totals have verified cumulative/inclusion semantics.
// Generic usage frames intentionally remain unknown for Workspace accounting.
fn codex_cumulative_usage(
    provider: DirectProvider,
    event: &DecodedProviderEvent,
) -> Option<crate::runtime::CumulativeTokenUsage> {
    if provider != DirectProvider::Codex {
        return None;
    }
    let raw = event.raw.payload_json.as_ref()?;
    let method = raw.get("method")?.as_str()?.to_ascii_lowercase();
    if !matches!(
        method.as_str(),
        "thread/tokenusage/updated" | "thread.token_usage.updated"
    ) {
        return None;
    }
    let params = raw.get("params")?;
    let thread = params
        .get("threadId")
        .or_else(|| params.get("thread_id"))?
        .as_str()?;
    if thread.is_empty() {
        return None;
    }
    let total = params
        .get("tokenUsage")
        .or_else(|| params.get("token_usage"))?
        .get("total")?;
    let total_tokens = codex_optional_u64(total, &["totalTokens", "total_tokens"])?;
    let TypedProviderEvent::TokenUsage {
        input_tokens,
        output_tokens,
        cached_input_tokens,
        ..
    } = &event.typed
    else {
        return None;
    };
    let reasoning_tokens =
        codex_optional_u64(total, &["reasoningOutputTokens", "reasoning_output_tokens"]);
    // Codex can also emit synthetic context-full counts. They are not usage
    // evidence when the provider total and its input/output breakdown disagree.
    if input_tokens.checked_add(*output_tokens) != Some(total_tokens)
        || cached_input_tokens.is_some_and(|v| v > *input_tokens)
        || reasoning_tokens.is_some_and(|v| v > *output_tokens)
    {
        return None;
    }
    Some(crate::runtime::CumulativeTokenUsage {
        provider_id: "codex".into(),
        provider_session_id: thread.into(),
        total_tokens,
        reasoning_tokens,
    })
}

fn project_typed_event(
    provider: DirectProvider,
    event: &DecodedProviderEvent,
    manifest: &NativeAuditManifest,
) -> Result<ProviderEventProjection, NativeAuditError> {
    if let TypedProviderEvent::ClaudeCommentaryConfirmed(blocks) = &event.typed {
        let durable_events = blocks.iter().map(|(sequence, index)| AgentEventEnvelope {
            schema_version: AGENT_EVENT_SCHEMA_VERSION,
            payload_version: AGENT_EVENT_PAYLOAD_VERSION,
            event_id: canonical_provider_message_id(manifest.run_attempt_id, &format!("claude-commentary-confirmed:{sequence}:{index}")),
            session_id: manifest.session_id, agent_run_id: manifest.agent_run_id, turn_id: manifest.turn_id,
            run_attempt_id: manifest.run_attempt_id, run_attempt_number: manifest.run_attempt_number,
            sequence: event.raw.sequence, correlation_id: event.raw.correlation_id,
            orchestration_run_id: None, orchestration_node_execution_id: None,
            timestamp: event.raw.timestamp, native_refs: vec![event.raw.native_ref.clone()],
            payload: AgentEventPayload::ProviderExtension {
                provider_namespace: "claude_code".into(), provider_event: "agent_message_metadata".into(),
                payload: serde_json::json!({"message_id":canonical_provider_message_id(manifest.run_attempt_id, &format!("claude-text-block:{sequence}:{index}")),"kind":"commentary_confirmed"}),
            },
        }).collect();
        return Ok(ProviderEventProjection {
            durable_events,
            live_events: vec![],
        });
    }
    // Facts emitted at the adapter's write/ACK boundary, not launch-time intent.
    // Keep historical replay semantics unchanged.
    if [
        "codex-mapper-v8",
        "codex-mapper-v9",
        "codex-mapper-v10",
        "claude-code-mapper-v7",
        "claude-code-mapper-v8",
        "claude-code-mapper-v9",
    ]
    .contains(&manifest.mapper_version.as_str())
        && let Some(value) = event
            .raw
            .payload_json
            .as_ref()
            .and_then(|raw| raw.get("lvk_instruction_delivery"))
        && let Ok(delivery) = serde_json::from_value::<
            crate::instruction_delivery::InstructionDelivery,
        >(value.clone())
    {
        return Ok(ProviderEventProjection {
            durable_events: vec![AgentEventEnvelope {
                schema_version: AGENT_EVENT_SCHEMA_VERSION,
                payload_version: AGENT_EVENT_PAYLOAD_VERSION,
                event_id: event_id(manifest.run_attempt_id, event.raw.sequence),
                session_id: manifest.session_id,
                agent_run_id: manifest.agent_run_id,
                turn_id: manifest.turn_id,
                run_attempt_id: manifest.run_attempt_id,
                run_attempt_number: manifest.run_attempt_number,
                sequence: event.raw.sequence,
                correlation_id: event.raw.correlation_id,
                orchestration_run_id: None,
                orchestration_node_execution_id: None,
                timestamp: event.raw.timestamp,
                native_refs: vec![event.raw.native_ref.clone()],
                payload: AgentEventPayload::ProviderExtension {
                    provider_namespace: "lvk".into(),
                    provider_event: "instruction_delivery".into(),
                    payload: serde_json::to_value(delivery).expect("delivery serializes"),
                },
            }],
            live_events: Vec::new(),
        });
    }
    if let TypedProviderEvent::TurnResult {
        status,
        output,
        error,
    } = &event.typed
    {
        let mut payloads = Vec::new();
        if let Some(output) = output {
            payloads.push(TypedProviderEvent::Message {
                provider_message_id: Some(format!("claude-result:{}", event.raw.sequence)),
                role: AgentRuntimeMessageRole::Assistant,
                content: output.clone(),
                final_output: true,
            });
        }
        if let Some(error) = error {
            payloads.push(TypedProviderEvent::Error(error.clone()));
        }
        payloads.push(TypedProviderEvent::Lifecycle(*status));
        let mut durable_events = Vec::new();
        for (index, typed) in payloads.into_iter().enumerate() {
            let mut decoded = event.clone();
            decoded.typed = typed;
            decoded.raw.payload_json = None;
            let mut projected = project_typed_event(provider, &decoded, manifest)?;
            for projected in &mut projected.durable_events {
                projected.event_id = canonical_provider_message_id(
                    manifest.run_attempt_id,
                    &format!("claude-result:{}:{index}", event.raw.sequence),
                );
            }
            durable_events.extend(projected.durable_events);
        }
        return Ok(ProviderEventProjection {
            durable_events,
            live_events: Vec::new(),
        });
    }

    if let TypedProviderEvent::AgentActivities(activities) = &event.typed {
        let mut durable_events = Vec::new();
        for (index, activity) in activities.iter().enumerate() {
            let mut observation = event.clone();
            observation.typed = TypedProviderEvent::AgentActivity(activity.clone());
            let mut projected = project_typed_event(provider, &observation, manifest)?;
            for projected in &mut projected.durable_events {
                projected.event_id = canonical_provider_message_id(
                    manifest.run_attempt_id,
                    &format!("agent-activity:{}:{index}", event.raw.sequence),
                );
            }
            durable_events.extend(projected.durable_events);
        }
        return Ok(ProviderEventProjection {
            durable_events,
            live_events: Vec::new(),
        });
    }

    // Delivery was introduced independently of message phase. Only explicit
    // async delivery is an async inbox question; phase alone cannot supply it.
    if provider == DirectProvider::ClaudeCode
        && matches!(
            manifest.mapper_version.as_str(),
            "claude-code-mapper-v8" | "claude-code-mapper-v9"
        )
        && let Some(raw) = &event.raw.payload_json
        && raw["method"] == "lucky-vibe/approval/status"
    {
        let pending = raw
            .pointer("/params/pending")
            .and_then(Value::as_u64)
            .ok_or(NativeAuditError::MalformedFrame(event.raw.sequence))?;
        let mut status = event.clone();
        status.raw.payload_json = None;
        status.typed = TypedProviderEvent::Lifecycle(if pending > 0 {
            AgentRunStatus::AwaitingApproval
        } else {
            AgentRunStatus::Running
        });
        return project_typed_event(provider, &status, manifest);
    }

    if provider == DirectProvider::Codex
        && (manifest.mapper_version.ends_with("-v8")
            || (manifest.mapper_version.ends_with("-v9")
                || manifest.mapper_version.ends_with("-v10")))
        && let Some(raw) = &event.raw.payload_json
    {
        if matches!(
            raw["method"].as_str(),
            Some("lucky-vibe/question/status" | "lucky-vibe/approval/status")
        ) {
            let pending = raw
                .pointer("/params/pending")
                .and_then(Value::as_u64)
                .ok_or(NativeAuditError::MalformedFrame(event.raw.sequence))?;
            let question_status = raw["method"] == "lucky-vibe/question/status";
            let tools = if question_status {
                raw.pointer("/params/toolPending")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
            } else {
                pending
            };
            let questions = if question_status {
                pending
            } else {
                raw.pointer("/params/questionPending")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
            };
            let mut status = event.clone();
            status.raw.payload_json = None;
            status.typed = TypedProviderEvent::Lifecycle(if tools > 0 {
                AgentRunStatus::AwaitingApproval
            } else if questions > 0 {
                AgentRunStatus::AwaitingInput
            } else {
                AgentRunStatus::Running
            });
            return project_typed_event(provider, &status, manifest);
        }
        if let TypedProviderEvent::Message {
            provider_message_id: Some(id),
            role: AgentRuntimeMessageRole::Assistant,
            ..
        } = &event.typed
            && raw["method"] == "item/completed"
            && let Some(item) = raw.pointer("/params/item")
            && item["type"] == "agentMessage"
        {
            let mut text_event = event.clone();
            text_event.raw.payload_json = None;
            if let TypedProviderEvent::Message { final_output, .. } = &mut text_event.typed {
                // null/absent delivery carries no special delivery semantics.
                // Explicit unknown delivery is preserved without assuming finality.
                *final_output = item["phase"] == "final_answer"
                    && item.get("delivery").is_none_or(Value::is_null);
            }
            let mut projection = project_typed_event(provider, &text_event, manifest)?;
            if item.get("delivery").is_some()
                || item.get("questions").is_some()
                || (manifest.mapper_version.ends_with("-v10") && item["phase"] == "commentary")
            {
                let questions: Vec<Value> = item["questions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|q| {
                        let title = q["title"].as_str()?.trim();
                        if title.is_empty() {
                            return None;
                        }
                        let options: Vec<&str> = q["options"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .collect();
                        Some(serde_json::json!({"title":title,"options":options}))
                    })
                    .collect();
                let is_async = item["delivery"] == "async" && !questions.is_empty();
                let mut metadata = raw["params"].clone();
                if let Some(item) = metadata.get_mut("item").and_then(Value::as_object_mut) {
                    item.remove("text");
                    item.remove("message");
                    item.remove("content");
                }
                let mut extension = projection.durable_events[0].clone();
                extension.event_id = canonical_provider_message_id(
                    manifest.run_attempt_id,
                    &format!("message-metadata:{id}"),
                );
                extension.payload = AgentEventPayload::ProviderExtension {
                    provider_namespace: "codex".into(),
                    provider_event: if is_async {
                        "async_questions"
                    } else {
                        "agent_message_metadata"
                    }
                    .into(),
                    payload: serde_json::json!({"schema_version":1,
                            "message_id": canonical_provider_message_id(manifest.run_attempt_id, id),
                            "questions":questions, "native":metadata}),
                };
                projection.durable_events.push(extension);
            }
            return Ok(projection);
        }
    }

    // Codex 0.154 emits asynchronous questions on completed agent messages,
    // not as blocking server requests. Keep the text and persist an optional
    // extension for clients which support the question inbox. Older audit
    // versions must replay exactly as before.
    if provider == DirectProvider::Codex
        && (manifest.mapper_version.ends_with("-v4")
            || manifest.mapper_version.ends_with("-v5")
            || manifest.mapper_version.ends_with("-v6")
            || manifest.mapper_version.ends_with("-v7")
            || manifest.mapper_version.ends_with("-v8"))
        && let TypedProviderEvent::Message {
            provider_message_id: Some(message_id),
            role: AgentRuntimeMessageRole::Assistant,
            ..
        } = &event.typed
        && let Some(questions) = event
            .raw
            .payload_json
            .as_ref()
            .and_then(|value| value.pointer("/params/item/questions"))
            .and_then(Value::as_array)
        && !questions.is_empty()
    {
        let questions: Vec<Value> = questions
            .iter()
            .filter_map(|question| {
                let title = question.get("title")?.as_str()?.trim();
                if title.is_empty() {
                    return None;
                }
                let options: Vec<&str> = question
                    .get("options")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                Some(serde_json::json!({"title": title, "options": options}))
            })
            .collect();
        let mut text_event = event.clone();
        text_event.raw.payload_json = None;
        let mut projected = project_typed_event(provider, &text_event, manifest)?;
        if !questions.is_empty() {
            let mut question_event = projected.durable_events[0].clone();
            let canonical_id = canonical_provider_message_id(manifest.run_attempt_id, message_id);
            question_event.event_id = canonical_provider_message_id(
                manifest.run_attempt_id,
                &format!("async-questions:{message_id}"),
            );
            question_event.payload = AgentEventPayload::ProviderExtension {
                provider_namespace: "codex".into(),
                provider_event: "async_questions".into(),
                payload: serde_json::json!({"schema_version": 1, "message_id": canonical_id, "questions": questions}),
            };
            projected.durable_events.push(question_event);
        }
        return Ok(projected);
    }

    // Claude emits mixed text/tool content in a single envelope. Expand only
    // completed semantic blocks at the adapter boundary, with distinct stable
    // event IDs and the same native reference. Preserve historical v1/v2 replay.
    let claude_block_snapshots = ["-v4", "-v5", "-v6", "-v7", "-v8", "-v9"]
        .iter()
        .any(|suffix| manifest.mapper_version.ends_with(suffix));
    if provider == DirectProvider::ClaudeCode
        && (manifest.mapper_version.ends_with("-v3") || claude_block_snapshots)
        && matches!(event.typed, TypedProviderEvent::Message { .. })
        && let Some(blocks) = event
            .raw
            .payload_json
            .as_ref()
            .and_then(|value| value.pointer("/message/content"))
            .and_then(Value::as_array)
    {
        // Tool use in the native message, or its explicit tool-use stop reason,
        // establishes that these assistant text blocks are not the final result.
        // Without either fact, Claude may repeat the text as its final result.
        let root_assistant = manifest.mapper_version == "claude-code-mapper-v9"
            && event
                .raw
                .payload_json
                .as_ref()
                .and_then(|raw| raw.get("parent_tool_use_id"))
                .is_none_or(Value::is_null)
            && matches!(
                &event.typed,
                TypedProviderEvent::Message {
                    role: AgentRuntimeMessageRole::Assistant,
                    ..
                }
            );
        let explicit_intermediate = root_assistant
            && event
                .raw
                .payload_json
                .as_ref()
                .and_then(|raw| raw.pointer("/message/stop_reason"))
                .is_none_or(|reason| reason.is_null() || reason.as_str() == Some("tool_use"))
            && (blocks
                .iter()
                .any(|block| block.get("type").and_then(Value::as_str) == Some("tool_use"))
                || event
                    .raw
                    .payload_json
                    .as_ref()
                    .and_then(|raw| raw.pointer("/message/stop_reason"))
                    .and_then(Value::as_str)
                    == Some("tool_use"));
        let tools: Vec<_> = blocks
            .iter()
            .enumerate()
            .filter_map(|(index, block)| {
                let kind = block.get("type").and_then(Value::as_str)?;
                if kind == "text" && claude_block_snapshots {
                    return block
                        .get("text")
                        .and_then(Value::as_str)
                        .filter(|content| !content.is_empty())
                        .map(|content| {
                            (
                                index,
                                TypedProviderEvent::Message {
                                    provider_message_id: Some(format!(
                                        "claude-text-block:{}:{index}",
                                        event.raw.sequence
                                    )),
                                    role: AgentRuntimeMessageRole::Assistant,
                                    content: content.into(),
                                    final_output: false,
                                },
                            )
                        });
                }
                if kind == "thinking" && claude_block_snapshots {
                    return block
                        .get("thinking")
                        .and_then(Value::as_str)
                        .filter(|content| !content.trim().is_empty())
                        .map(|content| (index, TypedProviderEvent::Thinking(content.into())));
                }
                if !matches!(kind, "tool_use" | "tool_result") {
                    return None;
                }
                Some((
                    index,
                    TypedProviderEvent::ToolCall {
                        id: block
                            .get(if kind == "tool_use" {
                                "id"
                            } else {
                                "tool_use_id"
                            })
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        name: block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown_tool")
                            .into(),
                        status: if kind == "tool_use" {
                            AgentRuntimeToolStatus::Running
                        } else if block.get("is_error").and_then(Value::as_bool) == Some(true) {
                            AgentRuntimeToolStatus::Failed
                        } else {
                            AgentRuntimeToolStatus::Succeeded
                        },
                        arguments: (kind == "tool_use")
                            .then(|| block.get("input").cloned())
                            .flatten(),
                        result: (kind == "tool_result")
                            .then(|| block.get("content").cloned())
                            .flatten(),
                    },
                ))
            })
            .collect();
        if !tools.is_empty() {
            let mut text_event = event.clone();
            text_event.raw.payload_json = None; // prevent re-expanding this envelope
            let mut projected = if claude_block_snapshots {
                ProviderEventProjection {
                    durable_events: Vec::new(),
                    live_events: Vec::new(),
                }
            } else {
                project_typed_event(provider, &text_event, manifest)?
            };
            projected.durable_events.retain(|event| {
                !matches!(&event.payload,
                AgentEventPayload::Message { message, .. } if message.content.is_empty())
            });
            for (index, typed) in tools {
                let mut raw = event.raw.clone();
                raw.payload_json = None; // text blocks must not expand the parent envelope again
                let decoded = DecodedProviderEvent { raw, typed };
                let mut tool = project_typed_event(provider, &decoded, manifest)?;
                for event in &mut tool.durable_events {
                    event.event_id = canonical_provider_message_id(
                        manifest.run_attempt_id,
                        &format!("claude-content-block:{}:{index}", decoded.raw.sequence),
                    );
                    if claude_block_snapshots
                        && let AgentEventPayload::Thinking { content } = &event.payload
                    {
                        event.payload = AgentEventPayload::ProviderExtension {
                            provider_namespace: provider.id().into(),
                            provider_event: "thinking".into(),
                            payload: serde_json::json!({"content": content}),
                        };
                    }
                }
                if root_assistant {
                    let metadata: Vec<_> = tool.durable_events.iter().filter_map(|event| {
                        let AgentEventPayload::Message { message, final_output: false } = &event.payload else { return None; };
                        let mut metadata = event.clone();
                        metadata.event_id = canonical_provider_message_id(
                            manifest.run_attempt_id,
                            &format!("claude-commentary-metadata:{}:{index}", decoded.raw.sequence),
                        );
                        metadata.payload = AgentEventPayload::ProviderExtension {
                            provider_namespace: provider.id().into(),
                            provider_event: "agent_message_metadata".into(),
                            payload: serde_json::json!({"message_id": message.message_id, "kind": if explicit_intermediate { "commentary" } else { "commentary_candidate" }}),
                        };
                        Some(metadata)
                    }).collect();
                    tool.durable_events.extend(metadata);
                }
                projected.durable_events.extend(tool.durable_events);
            }
            return Ok(projected);
        }
    }
    let live_payload = match &event.typed {
        TypedProviderEvent::MessageDelta {
            provider_message_id,
            role,
            delta,
        } => Some(AgentLiveEventPayload::MessageDelta {
            message_id: canonical_provider_message_id(manifest.run_attempt_id, provider_message_id),
            provider_item_id: provider_message_id.clone(),
            role: *role,
            delta: delta.clone(),
        }),
        TypedProviderEvent::ThinkingDelta {
            provider_item_id,
            delta,
        } => Some(AgentLiveEventPayload::ThinkingDelta {
            provider_item_id: provider_item_id.clone(),
            delta: delta.clone(),
            summary_index: if provider == DirectProvider::Codex
                && (manifest.mapper_version.ends_with("-v6")
                    || (manifest.mapper_version.ends_with("-v7")
                        || (manifest.mapper_version.ends_with("-v8")
                            || (manifest.mapper_version.ends_with("-v9")
                                || manifest.mapper_version.ends_with("-v10")))))
            {
                event
                    .raw
                    .payload_json
                    .as_ref()
                    .and_then(|raw| raw.get("params"))
                    .and_then(|params| {
                        params
                            .get("summaryIndex")
                            .or_else(|| params.get("summary_index"))
                    })
                    .and_then(Value::as_u64)
                    .and_then(|index| u32::try_from(index).ok())
            } else {
                None
            },
        }),
        TypedProviderEvent::ToolOutputDelta {
            provider_item_id,
            delta,
        } => Some(AgentLiveEventPayload::ToolOutputDelta {
            provider_item_id: provider_item_id.clone(),
            delta: delta.clone(),
        }),
        TypedProviderEvent::TokenUsage {
            input_tokens,
            output_tokens,
            cached_input_tokens,
            context_tokens,
            model_context_window,
        } => Some(AgentLiveEventPayload::TokenUsageSnapshot {
            cumulative_usage: codex_cumulative_usage(provider, event),
            input_tokens: *input_tokens,
            output_tokens: *output_tokens,
            cached_input_tokens: *cached_input_tokens,
            context_tokens: *context_tokens,
            model_context_window: *model_context_window,
        }),
        _ => None,
    };
    if let Some(payload) = live_payload {
        return Ok(ProviderEventProjection {
            durable_events: Vec::new(),
            live_events: vec![AgentLiveEvent {
                schema_version: AGENT_LIVE_EVENT_SCHEMA_VERSION,
                event_id: event_id(manifest.run_attempt_id, event.raw.sequence),
                session_id: manifest.session_id,
                agent_run_id: manifest.agent_run_id,
                turn_id: manifest.turn_id,
                run_attempt_id: manifest.run_attempt_id,
                run_attempt_number: manifest.run_attempt_number,
                native_sequence: event.raw.sequence,
                timestamp: event.raw.timestamp,
                payload,
            }],
        });
    }

    // A turn plan is a structured snapshot, not a reasoning summary or plan-mode text.
    // Keep old audit replay unchanged and preserve only fields actually supplied.
    let plan_update = if provider == DirectProvider::Codex
        && (manifest.mapper_version.ends_with("-v7")
            || (manifest.mapper_version.ends_with("-v8")
                || (manifest.mapper_version.ends_with("-v9")
                    || manifest.mapper_version.ends_with("-v10"))))
        && matches!(&event.typed, TypedProviderEvent::Unknown { .. })
    {
        event.raw.payload_json.as_ref().and_then(|raw| {
            let method = raw.get("method")?.as_str()?;
            if method != "turn/plan/updated" {
                return None;
            }
            let params = raw.get("params")?;
            let plan = params.get("plan")?.as_array()?;
            if !plan.iter().all(|step| {
                step.get("step").is_some_and(Value::is_string)
                    && step.get("status").is_some_and(Value::is_string)
            }) {
                return None;
            }
            Some(AgentEventPayload::ProviderExtension {
                provider_namespace: "codex".into(),
                provider_event: "plan_update".into(),
                payload: serde_json::json!({
                    "steps": plan,
                    "explanation": params.get("explanation"),
                    "provider_turn_id": params.get("turnId"),
                }),
            })
        })
    } else {
        None
    };

    if let Some(payload) = plan_update {
        return Ok(ProviderEventProjection {
            durable_events: vec![AgentEventEnvelope {
                schema_version: AGENT_EVENT_SCHEMA_VERSION,
                payload_version: AGENT_EVENT_PAYLOAD_VERSION,
                event_id: event_id(manifest.run_attempt_id, event.raw.sequence),
                session_id: manifest.session_id,
                agent_run_id: manifest.agent_run_id,
                turn_id: manifest.turn_id,
                run_attempt_id: manifest.run_attempt_id,
                run_attempt_number: manifest.run_attempt_number,
                sequence: event.raw.sequence,
                correlation_id: event.raw.correlation_id,
                orchestration_run_id: None,
                orchestration_node_execution_id: None,
                timestamp: event.raw.timestamp,
                native_refs: vec![event.raw.native_ref.clone()],
                payload,
            }],
            live_events: Vec::new(),
        });
    }

    // Known audit-only notifications and unknown optional notifications remain
    // available losslessly in Native Audit, but have no durable consumer.
    if matches!(
        &event.typed,
        TypedProviderEvent::AuditOnly { .. } | TypedProviderEvent::Unknown { .. }
    ) {
        return Ok(ProviderEventProjection {
            durable_events: Vec::new(),
            live_events: Vec::new(),
        });
    }

    let mut payload = match &event.typed {
        TypedProviderEvent::AgentActivity(activity) => AgentEventPayload::AgentActivity {
            activity: activity.clone(),
        },
        TypedProviderEvent::Lifecycle(status) => {
            AgentEventPayload::LifecycleChanged { status: *status }
        }
        TypedProviderEvent::SessionObserved(session_id) => AgentEventPayload::SessionObserved {
            provider_session: ProviderSessionReference {
                schema_version: crate::runtime::PROVIDER_SESSION_REFERENCE_SCHEMA_VERSION,
                provider_id: provider.id().to_string(),
                runtime_profile_id: manifest.runtime_profile_id.clone(),
                provider_session_id: session_id.clone(),
                observed_at: event.raw.timestamp,
                metadata: Some(serde_json::json!({ "source": "native_frame" })),
            },
        },
        TypedProviderEvent::Message {
            provider_message_id,
            role,
            content,
            final_output,
        } => AgentEventPayload::Message {
            message: crate::runtime::CanonicalMessage {
                message_id: provider_message_id
                    .as_deref()
                    .map(|message_id| {
                        canonical_provider_message_id(manifest.run_attempt_id, message_id)
                    })
                    .unwrap_or_else(|| event_id(manifest.run_attempt_id, event.raw.sequence)),
                role: *role,
                content: content.clone(),
            },
            final_output: *final_output,
        },
        TypedProviderEvent::Thinking(content) => AgentEventPayload::Thinking {
            content: content.clone(),
        },
        TypedProviderEvent::ToolCall {
            id,
            name,
            status,
            arguments,
            result,
        } => AgentEventPayload::ToolCall {
            tool_call_id: id.clone(),
            tool_name: name.clone(),
            status: if provider == DirectProvider::Codex
                && (manifest.mapper_version.ends_with("-v6")
                    || (manifest.mapper_version.ends_with("-v7")
                        || (manifest.mapper_version.ends_with("-v8")
                            || (manifest.mapper_version.ends_with("-v9")
                                || manifest.mapper_version.ends_with("-v10")))))
            {
                let item = event
                    .raw
                    .payload_json
                    .as_ref()
                    .and_then(|raw| raw.pointer("/params/item"));
                match item
                    .and_then(|item| item.get("status"))
                    .and_then(Value::as_str)
                    .map(|value| value.replace(['_', '-'], "").to_ascii_lowercase())
                    .as_deref()
                {
                    Some("cancelled" | "canceled") => AgentRuntimeToolStatus::Cancelled,
                    // Unknown terminal states must not look like an ongoing operation.
                    Some(value)
                        if matches!(status, AgentRuntimeToolStatus::Running)
                            && !matches!(value, "inprogress" | "running") =>
                    {
                        AgentRuntimeToolStatus::Unknown
                    }
                    _ if *status == AgentRuntimeToolStatus::Succeeded
                        && item
                            .and_then(|item| item.get("exitCode"))
                            .and_then(Value::as_i64)
                            .is_some_and(|code| code != 0) =>
                    {
                        AgentRuntimeToolStatus::Failed
                    }
                    _ => *status,
                }
            } else {
                *status
            },
            arguments: arguments.clone(),
            result: result.clone(),
        },
        TypedProviderEvent::ApprovalRequested {
            id,
            tool_call_id,
            tool_name,
        } => AgentEventPayload::ApprovalRequested {
            approval_id: id.clone(),
            tool_call_id: tool_call_id.clone(),
            tool_name: tool_name.clone(),
        },
        TypedProviderEvent::ApprovalResolved {
            id,
            approved,
            reason,
        } => AgentEventPayload::ApprovalResolved {
            approval_id: id.clone(),
            approved: *approved,
            reason: reason.clone(),
        },
        TypedProviderEvent::InputRequested { id, prompt } => AgentEventPayload::InputRequested {
            input_id: id.clone(),
            prompt: prompt.clone(),
            provider_metadata: if manifest.mapper_version.ends_with("-v8")
                || (manifest.mapper_version.ends_with("-v9")
                    || manifest.mapper_version.ends_with("-v10"))
            {
                event
                    .raw
                    .payload_json
                    .as_ref()
                    .and_then(|raw| raw.get("provider_metadata"))
                    .cloned()
            } else {
                None
            },
        },
        TypedProviderEvent::InputResolved { id, answered } => AgentEventPayload::InputResolved {
            input_id: id.clone(),
            answered: *answered,
        },
        TypedProviderEvent::Error(error) => AgentEventPayload::Error {
            error: error.clone(),
        },
        TypedProviderEvent::GoalUpdated(goal) => {
            AgentEventPayload::GoalUpdated { goal: goal.clone() }
        }
        TypedProviderEvent::GoalCleared => AgentEventPayload::GoalCleared,
        TypedProviderEvent::TurnResult { .. }
        | TypedProviderEvent::AgentActivities(_)
        | TypedProviderEvent::MessageDelta { .. }
        | TypedProviderEvent::ThinkingDelta { .. }
        | TypedProviderEvent::ToolOutputDelta { .. }
        | TypedProviderEvent::TokenUsage { .. }
        | TypedProviderEvent::AuditOnly { .. }
        | TypedProviderEvent::ClaudeCommentaryConfirmed(_)
        | TypedProviderEvent::Unknown { .. } => unreachable!("handled above"),
    };
    if provider == DirectProvider::Codex
        && (manifest.mapper_version.ends_with("-v6")
            || (manifest.mapper_version.ends_with("-v7")
                || (manifest.mapper_version.ends_with("-v8")
                    || (manifest.mapper_version.ends_with("-v9")
                        || manifest.mapper_version.ends_with("-v10")))))
        && let AgentEventPayload::Thinking { content } = &payload
        && let Some(item) = event
            .raw
            .payload_json
            .as_ref()
            .and_then(|raw| raw.pointer("/params/item"))
        && let Some(kind @ ("plan" | "reasoning")) = item.get("type").and_then(Value::as_str)
    {
        // Preserve the published text's meaning and identity; never project private content.
        payload = AgentEventPayload::ProviderExtension {
            provider_namespace: provider.id().into(),
            provider_event: if kind == "plan" {
                "plan"
            } else {
                "reasoning_summary"
            }
            .into(),
            payload: serde_json::json!({
                "content": content,
                "provider_item_id": item.get("id").and_then(Value::as_str),
            }),
        };
    }
    Ok(ProviderEventProjection {
        durable_events: vec![AgentEventEnvelope {
            schema_version: AGENT_EVENT_SCHEMA_VERSION,
            payload_version: AGENT_EVENT_PAYLOAD_VERSION,
            event_id: event_id(manifest.run_attempt_id, event.raw.sequence),
            session_id: manifest.session_id,
            agent_run_id: manifest.agent_run_id,
            turn_id: manifest.turn_id,
            run_attempt_id: manifest.run_attempt_id,
            run_attempt_number: manifest.run_attempt_number,
            sequence: event.raw.sequence,
            correlation_id: event.raw.correlation_id,
            orchestration_run_id: None,
            orchestration_node_execution_id: None,
            timestamp: event.raw.timestamp,
            native_refs: vec![event.raw.native_ref.clone()],
            payload,
        }],
        live_events: Vec::new(),
    })
}

fn event_id(run_attempt_id: Uuid, sequence: u64) -> Uuid {
    let mut hasher = Sha256::new();
    hasher.update(run_attempt_id.as_bytes());
    hasher.update(sequence.to_be_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&hasher.finalize()[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

fn canonical_provider_message_id(run_attempt_id: Uuid, provider_message_id: &str) -> Uuid {
    let mut hasher = Sha256::new();
    hasher.update(run_attempt_id.as_bytes());
    hasher.update(b"provider-message:");
    hasher.update(provider_message_id.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&hasher.finalize()[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

/// Serialize one NDJSON request without appending a second frame or accepting
/// an embedded SDK.  Callers write the returned bytes directly to `omp` stdin.
pub fn encode_stdio_rpc(request: &Value) -> Result<Vec<u8>, serde_json::Error> {
    let mut bytes = serde_json::to_vec(request)?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// Provider-neutral Change Manifest and read-only Wiki guidance. Codex receives this through
/// persistent developer instructions; other providers receive a self-contained
/// prompt suffix. Do not change slash-command parsing or Codex Goal objectives.
pub fn prompt_with_repository_memory(
    provider: DirectProvider,
    prompt: &str,
    env: &crate::env::ExecutionEnv,
) -> String {
    let prompt = if env.get("LVK_SAVED_ISSUE_INPUT").is_some_and(|v| v == "1") {
        saved_issue_description_for_prompt(prompt)
    } else {
        prompt.to_owned()
    };
    if provider != DirectProvider::Codex
        && !prompt.trim_start().starts_with('/')
        && let Some(instructions) = env.repository_memory_instructions()
    {
        return format!("{prompt}\n\n{instructions}");
    }
    prompt
}

// Saved descriptions stay untouched and visible in the ordinary editor. Only
// byte-exact LVK-generated shared blocks are omitted at the send boundary.
// Only the five lvk-marker revisions are targeted; older evk text is ordinary body.
// This helper is called only for saved Issue composition, never arbitrary Review input;
// edited/unknown text and malformed/nested envelopes are deliberately preserved.
pub fn saved_issue_description_for_prompt(prompt: &str) -> String {
    strip_generated_card_blocks(prompt, |block| {
        const KNOWN: &[&str] = &[
            "a20b2808f4db66ff0c6c3053f48930e947128720f1d9f84d884df7dfa95aac2d",
            "f0aee89219c67982543cf24118b434edd2b48365df54bba4bf97f3a6e88d876a",
            "2c433583fd88f1d36e1b7a9814dea0f8859929a63363190657e9e97645e75db5",
            "8aa6c2e1b252f5e5beb304dbd5bf21b00800edefa141501afa4943648cc7e4f5",
            "1781b9a8df2338cf73779dade9d7f048879335b159f6375b93b7b5ce22bd587e",
        ];
        KNOWN.contains(&format!("{:x}", Sha256::digest(block.as_bytes())).as_str())
    })
}

fn strip_generated_card_blocks(prompt: &str, known: impl Fn(&str) -> bool) -> String {
    // Any fence-like line makes the saved text ambiguous, including valid
    // Markdown fences indented by 1–3 spaces. Preserve the whole input.
    if prompt.lines().any(|line| {
        let line = line.trim_start();
        line.starts_with("```") || line.starts_with("~~~")
    }) {
        return prompt.to_owned();
    }
    let cards = regex::Regex::new(
        r"(?m)^<!-- lvk:card-context:start -->\r?\n[\s\S]*?^<!-- lvk:card-context:end -->[ \t]*\r?$",
    )
    .unwrap();
    let shared = regex::Regex::new(r"(?m)^<!-- lvk:shared-directories:start -->\r?\n[\s\S]*?^<!-- lvk:shared-directories:end -->[ \t]*\r?$").unwrap();
    cards
        .replace_all(prompt, |card: &regex::Captures<'_>| {
            let text = &card[0];
            if text.matches("<!-- lvk:card-context:").count() != 2
                || text
                    .matches("<!-- lvk:shared-directories:start -->")
                    .count()
                    != text.matches("<!-- lvk:shared-directories:end -->").count()
                || shared.find_iter(text).count()
                    != text
                        .matches("<!-- lvk:shared-directories:start -->")
                        .count()
            {
                return text.to_owned();
            }
            let cleaned = shared.replace_all(text, |block: &regex::Captures<'_>| {
                let normalized = block[0].replace("\r\n", "\n");
                if known(normalized.trim_end_matches('\r')) {
                    String::new()
                } else {
                    block[0].to_owned()
                }
            });
            if cleaned == text {
                return text.to_owned();
            }
            let body = cleaned
                .strip_prefix("<!-- lvk:card-context:start -->")
                .unwrap()
                .trim_end()
                .strip_suffix("<!-- lvk:card-context:end -->")
                .unwrap();
            if body.trim().is_empty() {
                String::new()
            } else {
                cleaned.into_owned()
            }
        })
        .into_owned()
}

/// Resolve workflow mode before admitting a Run. The provider's permission
/// configuration is independent of this classification.
pub fn resolve_execution_mode(executor_config: &ExecutorConfig) -> crate::profile::ExecutionMode {
    executor_config
        .execution_mode
        .or_else(|| {
            match ExecutorConfigs::get_cached().get_coding_agent(&executor_config.profile_id()) {
                Some(CodingAgent::Codex(mut agent)) => {
                    agent.apply_direct_overrides(executor_config);
                    Some(agent.effective_execution_mode())
                }
                _ => None,
            }
        })
        .unwrap_or_default()
}

/// Validate the objective text the Codex adapter will send.
pub fn validate_goal_prompt(
    config: &ExecutorConfig,
    prompt: &str,
    supplied: Option<&str>,
) -> Result<(), ExecutorError> {
    use crate::{goal, profile::ExecutionMode};

    if config.executor != crate::executors::BaseCodingAgent::Codex {
        return Ok(());
    }
    if let Some(command) = super::codex::slash_commands::CodexSlashCommand::parse(prompt) {
        if command.activates_goal() && resolve_execution_mode(config) != ExecutionMode::Goal {
            return Err(ExecutorError::InvalidInput(
                "Select GOAL mode to start or resume a Goal.".into(),
            ));
        }
        return command.validate_goal_objective();
    }
    if config
        .execution_mode
        .is_some_and(|mode| mode != ExecutionMode::Goal)
    {
        return Ok(());
    }
    let objective = match ExecutorConfigs::get_cached().get_coding_agent(&config.profile_id()) {
        Some(CodingAgent::Codex(mut agent)) => {
            agent.apply_direct_overrides(config);
            if agent.effective_execution_mode() != ExecutionMode::Goal {
                return Ok(());
            }
            agent.prepare_execution_prompt(prompt)
        }
        _ if config.execution_mode == Some(ExecutionMode::Goal) => {
            goal::compose_prompt(prompt, None, config.goal_max_concurrent_agents)
        }
        _ => return Ok(()),
    };
    goal::validate_objective(
        "Codex",
        goal::CODEX_OBJECTIVE_MAX_CHARS,
        &objective,
        supplied,
    )
}

/// Control-only calls must never sweep pre-existing dirty source into a commit.
/// Keep provider slash parsing here, not in the repository-memory service.
pub fn memory_source_completion_allowed(
    provider: DirectProvider,
    intent: DirectIntent,
    executor_config: &ExecutorConfig,
    prompt: &str,
) -> bool {
    if intent == DirectIntent::Review
        || matches!(
            resolve_execution_mode(executor_config),
            crate::profile::ExecutionMode::Review | crate::profile::ExecutionMode::Plan
        )
    {
        return false;
    }
    if provider == DirectProvider::Codex {
        use super::codex::slash_commands::{CodexGoalCommand, CodexSlashCommand};
        return matches!(
            CodexSlashCommand::parse(prompt),
            None | Some(CodexSlashCommand::Init)
                | Some(CodexSlashCommand::Goal(
                    CodexGoalCommand::Set { .. } | CodexGoalCommand::Resume
                ))
        );
    }
    !prompt.trim_start().starts_with('/')
}

#[cfg(test)]
mod tests {
    #[test]
    fn saved_card_body_keeps_custom_text_and_only_omits_exact_generated_blocks() {
        let shared = "<!-- lvk:shared-directories:start -->\nknown generated fixture\n<!-- lvk:shared-directories:end -->";
        let wrap = |body: &str| {
            format!("Task\n<!-- lvk:card-context:start -->\n{body}\n<!-- lvk:card-context:end -->")
        };
        let strip = |text: &str| strip_generated_card_blocks(text, |block| block == shared);
        assert_eq!(strip(&wrap(shared)).trim(), "Task");
        for spaces in ["", " ", "  ", "   "] {
            for mark in ["```", "~~~"] {
                for text in [
                    wrap(&format!("{spaces}{mark}md\n{shared}\n{spaces}{mark}")),
                    format!("{spaces}{mark}md\n{}\n{spaces}{mark}", wrap(shared)),
                ] {
                    assert_eq!(strip(&text), text);
                }
            }
        }
        let custom = "Custom requirement\n<!-- vk:pipeline:start -->\nUnknown saved stage\n<!-- vk:pipeline:end -->";
        assert!(strip(&wrap(&format!("{shared}\n{custom}"))).contains(custom));
        let indented = "    preserve user indentation  ";
        assert!(strip(&wrap(&format!("{shared}\n{indented}"))).contains(indented));
        let crlf = format!("{}\nSuffix", wrap(shared)).replace('\n', "\r\n");
        assert!(!strip(&crlf).contains("known generated fixture"));
        for text in [
            wrap(&shared.replace("known", "edited")),
            format!("```md\n{}\n```", wrap(shared)),
            format!("~~~md\n{}\n~~~", wrap(shared)),
            wrap(custom),
            wrap(shared).replace("<!-- lvk:card-context:end -->", ""),
            wrap(&format!("<!-- lvk:card-context:start -->\n{shared}")),
            wrap(&format!("<!-- lvk:shared-directories:start -->\n{shared}")),
        ] {
            assert_eq!(strip(&text), text);
        }
        assert_eq!(strip(&wrap(&shared.replace('\n', "\r\n"))).trim(), "Task");
        for provider in [DirectProvider::Codex, DirectProvider::ClaudeCode] {
            let env =
                crate::env::ExecutionEnv::new(crate::env::RepoContext::new("/tmp".into(), vec![]));
            assert!(prompt_with_repository_memory(provider, &wrap(custom), &env).contains(custom));
        }
    }

    #[test]
    fn codex_turn_plan_preserves_steps_and_scope_without_rewriting_v6() {
        let provider = DirectProvider::Codex;
        let manifest = fixture_manifest(provider);
        let mut scope = ProviderStreamScope::new(provider);
        let mut root = provider
            .decode_native_frame(&frame_at(
                provider,
                1,
                json!({"result":{"thread":{"id":"root"}}}),
            ))
            .unwrap();
        scope.apply(&mut root);
        let mut plan = provider.decode_native_frame(&frame_at(provider, 2, json!({
            "method":"turn/plan/updated",
            "params":{"threadId":"root", "turnId":"turn", "explanation":null,
                "plan":[{"step":"日本語の項目", "status":"inProgress"},{"step":"Future status", "status":"unknownFuture"}]}
        }))).unwrap();
        scope.apply(&mut plan);
        let projected = provider.project_provider_event(&plan, &manifest).unwrap();
        assert!(matches!(&projected.durable_events[0].payload,
            AgentEventPayload::ProviderExtension {provider_event, payload, ..}
            if provider_event == "plan_update" && payload["steps"][0]["step"] == "日本語の項目"
            && payload["steps"][0]["status"] == "inProgress"
            && payload["steps"][1]["status"] == "unknownFuture" && payload["explanation"].is_null()));
        let mut old = manifest.clone();
        old.mapper_version = provider.v6_mapper().versions().mapper_version;
        assert!(
            provider
                .project_provider_event(&plan, &old)
                .unwrap()
                .durable_events
                .is_empty()
        );
        let mut child = provider.decode_native_frame(&frame_at(provider, 3, json!({
            "method":"turn/plan/updated", "params":{"threadId":"child","turnId":"turn","plan":[]}
        }))).unwrap();
        scope.apply(&mut child);
        assert!(
            provider
                .project_provider_event(&child, &manifest)
                .unwrap()
                .durable_events
                .is_empty()
        );
        let mut empty = plan.clone();
        empty.raw.payload_json.as_mut().unwrap()["params"]["plan"] = json!([]);
        let projected = provider.project_provider_event(&empty, &manifest).unwrap();
        assert!(
            matches!(&projected.durable_events[0].payload, AgentEventPayload::ProviderExtension {payload,..} if payload["steps"] == json!([]))
        );
        empty.raw.payload_json.as_mut().unwrap()["params"]["plan"] =
            json!([{"step":"missing status"}]);
        assert!(
            provider
                .project_provider_event(&empty, &manifest)
                .unwrap()
                .durable_events
                .is_empty()
        );
    }

    #[test]
    fn shared_storage_guidance_reaches_non_codex_prompts_without_saved_card_context() {
        let mut env = crate::env::ExecutionEnv::new(crate::env::RepoContext::default());
        env.insert("LVK_PROJECT_SHARED", "1");
        env.insert("LVK_SHARED_RESOURCE_ROOTS", r#"["/shared/project/cache"]"#);
        for prompt in ["Initial task", "Continue the task"] {
            let actual = prompt_with_repository_memory(DirectProvider::ClaudeCode, prompt, &env);
            assert!(actual.starts_with(prompt));
            assert!(actual.contains(".lvk/shared/cache/"));
            assert!(actual.contains("survives Workspace deletion"));
            assert!(actual.contains("persistent for user-retained data"));
        }
        assert_eq!(
            prompt_with_repository_memory(DirectProvider::ClaudeCode, "/compact", &env),
            "/compact"
        );
        assert_eq!(
            prompt_with_repository_memory(DirectProvider::Codex, "task", &env),
            "task"
        );
        env.insert(
            "LVK_REPOSITORY_MEMORY_INSTRUCTIONS",
            "CURRENT Manifest identity",
        );
        let actual = prompt_with_repository_memory(DirectProvider::ClaudeCode, "task", &env);
        assert!(actual.contains("CURRENT Manifest identity"));
        assert!(actual.contains(".lvk/shared/cache/"));
        assert_eq!(
            actual
                .matches(crate::env::OPENWIKI_READ_ONLY_GUIDANCE)
                .count(),
            1
        );
        let mut maintenance = env.clone();
        maintenance.insert("LVK_OPENWIKI_MAINTENANCE", "1");
        let actual =
            prompt_with_repository_memory(DirectProvider::ClaudeCode, "maintain", &maintenance);
        assert!(!actual.contains(crate::env::OPENWIKI_READ_ONLY_GUIDANCE));
        assert!(actual.contains("CURRENT Manifest identity"));
        env.insert("LVK_OPENWIKI_REVIEWER", "1");
        assert!(
            !prompt_with_repository_memory(DirectProvider::ClaudeCode, "review", &env)
                .contains(".lvk/shared/cache/")
        );
    }

    #[test]
    fn repository_memory_does_not_commit_on_compaction_review_or_control_commands() {
        for prompt in [
            "/compact",
            "/compact keep design",
            "/status",
            "/goal",
            "/goal pause",
            "/review",
        ] {
            assert!(
                !memory_source_completion_allowed(
                    DirectProvider::Codex,
                    DirectIntent::FollowUp,
                    &ExecutorConfig::new(crate::executors::BaseCodingAgent::Codex),
                    prompt
                ),
                "{prompt}"
            );
        }
        for prompt in [
            "implement feature",
            "/goal implement feature",
            "/goal resume",
            "/init",
        ] {
            assert!(
                memory_source_completion_allowed(
                    DirectProvider::Codex,
                    DirectIntent::FollowUp,
                    &ExecutorConfig::new(crate::executors::BaseCodingAgent::Codex),
                    prompt
                ),
                "{prompt}"
            );
        }
        assert!(!memory_source_completion_allowed(
            DirectProvider::Codex,
            DirectIntent::Review,
            &ExecutorConfig::new(crate::executors::BaseCodingAgent::Codex),
            "review code"
        ));
    }

    #[test]
    fn source_completion_is_allowed_in_code_and_goal_only() {
        use crate::profile::ExecutionMode;
        for intent in [DirectIntent::Initial, DirectIntent::FollowUp] {
            for (mode, expected) in [
                (ExecutionMode::Code, true),
                (ExecutionMode::Review, false),
                (ExecutionMode::Plan, false),
                (ExecutionMode::Goal, true),
            ] {
                assert_eq!(
                    memory_source_completion_allowed(
                        DirectProvider::Codex,
                        intent,
                        &ExecutorConfig {
                            execution_mode: Some(mode),
                            ..ExecutorConfig::new(crate::executors::BaseCodingAgent::Codex)
                        },
                        "Investigate failure"
                    ),
                    expected,
                    "{intent:?} in {mode:?}"
                );
            }
        }
    }

    #[test]
    fn codex_native_and_launch_errors_preserve_actionable_reason() {
        let provider = DirectProvider::Codex;
        for payload in [
            serde_json::json!({"id":4,"error":{"code":-32600,"message":"goal objective must be at most 4000 characters"}}),
            serde_json::json!({"LaunchError":{"error":"goal objective must be at most 4000 characters\n\nCodex launch context:\nprivate paths"}}),
        ] {
            let event = provider
                .decode_native_frame(&frame(provider, payload))
                .unwrap();
            let projected = provider
                .map_provider_event(&event, &fixture_manifest(provider))
                .unwrap();
            assert!(
                matches!(&projected[0].payload, crate::runtime::AgentEventPayload::Error { error } if error.message == "goal objective must be at most 4000 characters")
            );
        }
    }
    use chrono::DateTime;
    use serde_json::json;

    use super::*;
    use crate::{
        approvals::NoopExecutorApprovalService,
        env::RepoContext,
        executors::BaseCodingAgent,
        runtime::{NativeAuditChannel, PROVIDER_SESSION_REFERENCE_SCHEMA_VERSION},
    };

    #[test]
    fn codex_nested_errors_are_safe_and_v8_replay_is_unchanged() {
        let provider = DirectProvider::Codex;
        for info in [
            json!({"responseStreamDisconnected":{"httpStatusCode":401,"details":"secret-fixture"}}),
            json!("responseStreamDisconnected"),
            json!("secret-fixture"),
            json!({"secret-fixture":{}}),
            json!({"responseStreamDisconnected":{},"secret-fixture":{}}),
            Value::Null,
        ] {
            let raw = frame(
                provider,
                json!({"method":"error","params":{"error":{"message":"secret-fixture","additionalDetails":"secret-fixture","codexErrorInfo":info},"willRetry":false}}),
            );
            let decoded = provider.decode_native_frame(&raw).unwrap();
            let projected = provider
                .map_provider_event(&decoded, &fixture_manifest(provider))
                .unwrap();
            assert!(
                !serde_json::to_string(&projected)
                    .unwrap()
                    .contains("secret-fixture")
            );
            let TypedProviderEvent::Error(error) = decoded.typed else {
                panic!("error missing")
            };
            assert_eq!(error.will_retry, Some(false));
            let known = info == json!("responseStreamDisconnected")
                || info.get("responseStreamDisconnected").is_some()
                    && info.as_object().unwrap().len() == 1;
            assert_eq!(
                error.provider_code.as_deref(),
                known.then_some("responseStreamDisconnected")
            );
            assert_eq!(
                error.message,
                if known {
                    "Codex responseStreamDisconnected"
                } else {
                    "provider error"
                }
            );
            let mapper = provider.v8_mapper();
            let mut manifest = fixture_manifest(provider);
            manifest.mapper_version = mapper.versions().mapper_version;
            let old = mapper.map(&decoded.raw, &manifest).unwrap();
            assert!(
                matches!(&old[0].payload,AgentEventPayload::Error{error} if error.message=="provider error" && error.provider_code.is_none() && error.will_retry.is_none())
            );
        }
        // Old stored errors still deserialize without the added optional metadata.
        let old: AgentRuntimeError =
            serde_json::from_value(json!({"kind":"unknown","message":"legacy"})).unwrap();
        assert!(old.provider_code.is_none() && old.will_retry.is_none());
    }

    #[test]
    fn codex_retry_progress_can_recover_and_only_failed_turn_terminates() {
        use crate::runtime::{
            ProjectionStatus, RUN_STATE_REDUCER_VERSION, RUN_STATE_SCHEMA_VERSION, RunState,
            reduce_agent_event,
        };
        let provider = DirectProvider::Codex;
        for failed in [false, true] {
            let manifest = fixture_manifest(provider);
            let mapper = provider.mapper();
            let mut state = RunState {
                state_schema_version: RUN_STATE_SCHEMA_VERSION,
                reducer_version: RUN_STATE_REDUCER_VERSION,
                session_id: manifest.session_id,
                agent_run_id: manifest.agent_run_id,
                turn_id: manifest.turn_id,
                status: AgentRunStatus::Running,
                projection_status: ProjectionStatus::Current,
                last_run_attempt_id: None,
                last_run_attempt_number: 0,
                last_event_sequence: 0,
                last_event_id: None,
                provider_session: None,
                terminal_output: None,
                last_error: None,
                goal: None,
                unknown_event_count: 0,
                updated_at: manifest.created_at,
            };
            let mut frames = vec![
                json!({"result":{"thread":{"id":"root"}}}),
                json!({"method":"error","params":{"threadId":"root","error":{"message":"secret-fixture","codexErrorInfo":{"responseStreamDisconnected":{}}},"willRetry":true}}),
                json!({"method":"error","params":{"threadId":"root","error":{"message":"secret-fixture","codexErrorInfo":"unknown-secret-fixture"},"willRetry":true}}),
                json!({"method":"turn/completed","params":{"threadId":"child","turn":{"id":"child-turn","status":"failed","error":{"codexErrorInfo":"responseStreamDisconnected"}}}}),
            ];
            if !failed {
                frames.push(json!({"method":"item/completed","params":{"threadId":"root","turnId":"turn","item":{"type":"agentMessage","id":"report","phase":"final_answer","text":"recovered report"}}}));
            }
            frames.push(json!({"method":"turn/completed","params":{"threadId":"root","turn":{"id":"turn","status":if failed {"failed"} else {"completed"},"error":if failed {json!({"message":"secret-fixture","codexErrorInfo":{"responseStreamDisconnected":{}}})} else {Value::Null}}}}));
            let frame_count = frames.len();
            for (index, payload) in frames.into_iter().enumerate() {
                let raw = mapper
                    .decode(&frame_at(provider, index as u64 + 1, payload))
                    .unwrap();
                let events = mapper.map(&raw, &manifest).unwrap();
                assert!(
                    !serde_json::to_string(&events)
                        .unwrap()
                        .contains("secret-fixture")
                );
                for event in events {
                    reduce_agent_event(&mut state, &event).unwrap();
                }
                // Recoverable retries and child failures do not terminate the
                // parent. Terminal lifecycle stays with the existing host.
                assert_eq!(state.status, AgentRunStatus::Running);
                if index + 1 < frame_count || !failed {
                    assert!(state.last_error.is_none());
                }
            }
            let status = if failed {
                AgentRunStatus::Failed
            } else {
                AgentRunStatus::Succeeded
            };
            let mut host = provider
                .decode_native_frame(&frame_at(
                    provider,
                    frame_count as u64 + 1,
                    json!({"type":"completed"}),
                ))
                .unwrap();
            host.typed = TypedProviderEvent::Lifecycle(status);
            for mut event in provider.map_provider_event(&host, &manifest).unwrap() {
                event.sequence = state.last_event_sequence + 1;
                reduce_agent_event(&mut state, &event).unwrap();
            }
            assert_eq!(state.status, status);
            if failed {
                let error = state.last_error.unwrap();
                assert_eq!(
                    error.provider_code.as_deref(),
                    Some("responseStreamDisconnected")
                );
                assert_eq!(error.will_retry, Some(false));
            } else {
                assert!(state.last_error.is_none());
                assert_eq!(
                    state.terminal_output.as_ref().unwrap().content,
                    "recovered report"
                );
            }
            assert_eq!(state.projection_status, ProjectionStatus::Current);
        }
    }

    fn frame(provider: DirectProvider, payload: Value) -> NativeAuditFrame {
        frame_at(provider, 1, payload)
    }

    fn frame_at(provider: DirectProvider, sequence: u64, payload: Value) -> NativeAuditFrame {
        NativeAuditFrame::from_bytes(
            sequence,
            DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
            crate::runtime::NativeAuditDirection::Output,
            NativeAuditChannel::Stdout,
            "application/json",
            Uuid::from_u128(10),
            serde_json::to_string(&payload).unwrap().as_bytes(),
        )
        .with_metadata(Some(serde_json::json!({ "provider": provider.id() })))
    }

    fn launch_env() -> ExecutionEnv {
        ExecutionEnv::new(RepoContext::new(".".into(), Vec::new()))
    }

    fn provider_session(
        provider: DirectProvider,
        config: &ExecutorConfig,
    ) -> ProviderSessionReference {
        ProviderSessionReference {
            schema_version: PROVIDER_SESSION_REFERENCE_SCHEMA_VERSION,
            provider_id: provider.id().to_string(),
            runtime_profile_id: config.profile_id().cache_key(),
            provider_session_id: "native-session".to_string(),
            observed_at: Utc::now(),
            metadata: None,
        }
    }

    fn validate_launch(
        provider: DirectProvider,
        config: &ExecutorConfig,
        intent: DirectIntent,
        session: Option<&ProviderSessionReference>,
        reset_to_message_id: Option<&str>,
    ) -> Result<(), ExecutorError> {
        let env = launch_env();
        validate_direct_launch(&DirectProviderLaunchRequest {
            provider,
            executor_config: config,
            intent,
            prompt: "prompt",
            provider_session: session,
            reset_to_message_id,
            selected_skills: &[],
            approvals: Arc::new(NoopExecutorApprovalService),
            current_dir: Path::new("."),
            env: &env,
        })
    }

    #[test]
    fn both_versions_use_local_executables() {
        let versions = DirectProvider::ALL.map(DirectProvider::versions);

        assert_eq!(
            versions.map(|version| version.executable),
            ["codex", "claude"]
        );
        assert!(versions.iter().all(|version| version.runtime.is_none()));
        assert_eq!(versions[0].protocol, Some("rust-v0.144.1"));
        assert!(
            versions
                .windows(2)
                .all(|pair| pair[0].adapter != pair[1].adapter)
        );
    }

    #[test]
    fn instruction_delivery_projects_only_actual_adapter_facts() {
        for provider in [DirectProvider::Codex, DirectProvider::ClaudeCode] {
            let delivery = crate::instruction_delivery::InstructionDelivery::new(
                "native.route",
                "developer",
                "current_values",
                Some("native-1"),
                "RUN=2 draft_path=2.json".into(),
            );
            let raw = frame(
                provider,
                serde_json::json!({"type":"lvk_instruction_delivery", "lvk_instruction_delivery":delivery}),
            );
            let decoded = provider.decode_native_frame(&raw).unwrap();
            let manifest = fixture_manifest(provider);
            let projected = provider
                .project_provider_event(&decoded, &manifest)
                .unwrap();
            assert_eq!(projected.durable_events.len(), 1);
            assert!(
                matches!(&projected.durable_events[0].payload, AgentEventPayload::ProviderExtension {provider_namespace, provider_event, payload} if provider_namespace=="lvk" && provider_event=="instruction_delivery" && payload["status"]=="attempted")
            );
            if provider == DirectProvider::ClaudeCode {
                let mut v7 = manifest.clone();
                v7.mapper_version = provider.v7_mapper().versions().mapper_version;
                let replay = provider.v7_mapper().map(&decoded.raw, &v7).unwrap();
                assert!(
                    matches!(&replay[0].payload, AgentEventPayload::ProviderExtension { provider_event, .. } if provider_event == "instruction_delivery")
                );
            }
            let mut old = manifest;
            old.mapper_version = provider.v6_mapper().versions().mapper_version;
            assert!(
                provider
                    .v6_mapper()
                    .map(&decoded.raw, &old)
                    .unwrap()
                    .is_empty()
            );
        }
    }

    #[test]
    fn failed_compact_instruction_delivery_cannot_be_certified_by_success_subtype() {
        let provider = DirectProvider::ClaudeCode;
        let raw = frame(
            provider,
            serde_json::json!({"type":"result", "subtype":"success", "is_error":false, "local_command":"compact", "result":"Error during compaction: Failed to authenticate: fixture"}),
        );
        let decoded = provider.decode_native_frame(&raw).unwrap();
        assert!(matches!(
            decoded.typed,
            TypedProviderEvent::TurnResult {
                status: AgentRunStatus::Failed,
                ..
            }
        ));
        let manifest = fixture_manifest(provider);
        let projected = provider
            .project_provider_event(&decoded, &manifest)
            .unwrap();
        assert!(matches!(
            projected.durable_events.last().unwrap().payload,
            AgentEventPayload::LifecycleChanged {
                status: AgentRunStatus::Failed
            }
        ));
        let mut v7 = manifest.clone();
        v7.mapper_version = provider.v7_mapper().versions().mapper_version;
        let replay = provider.v7_mapper().map(&decoded.raw, &v7).unwrap();
        assert!(matches!(
            replay.last().unwrap().payload,
            AgentEventPayload::LifecycleChanged {
                status: AgentRunStatus::Failed
            }
        ));
        let mut old = manifest;
        old.mapper_version = provider.v6_mapper().versions().mapper_version;
        let historical = provider.v6_mapper().map(&decoded.raw, &old).unwrap();
        assert!(matches!(
            historical.last().unwrap().payload,
            AgentEventPayload::LifecycleChanged {
                status: AgentRunStatus::Succeeded
            }
        ));
    }

    #[test]
    fn both_profile_identities_map_to_their_direct_provider() {
        let mappings = [
            (BaseCodingAgent::Codex, DirectProvider::Codex),
            (BaseCodingAgent::ClaudeCode, DirectProvider::ClaudeCode),
        ];

        for (agent, provider) in mappings {
            assert_eq!(DirectProvider::from_base_agent(agent), Some(provider));
            let config = ExecutorConfig::new(agent);
            assert!(validate_launch(provider, &config, DirectIntent::Initial, None, None).is_ok());
        }
    }

    #[test]
    fn profile_provider_mismatch_is_rejected_before_spawn() {
        let error = validate_launch(
            DirectProvider::ClaudeCode,
            &ExecutorConfig::new(BaseCodingAgent::Codex),
            DirectIntent::Initial,
            None,
            None,
        )
        .expect_err("mismatched profile must not launch");

        assert!(matches!(error, ExecutorError::UnknownExecutorType(_)));
    }

    #[test]
    fn follow_up_requires_a_matching_non_empty_provider_session() {
        let config = ExecutorConfig::new(BaseCodingAgent::Codex);
        let error = validate_launch(
            DirectProvider::Codex,
            &config,
            DirectIntent::FollowUp,
            None,
            None,
        )
        .expect_err("follow-up without a session must not launch");
        assert!(matches!(error, ExecutorError::FollowUpNotSupported(_)));

        let mut session = provider_session(DirectProvider::Codex, &config);
        session.runtime_profile_id = "CODEX:OTHER".to_string();
        let error = validate_launch(
            DirectProvider::Codex,
            &config,
            DirectIntent::FollowUp,
            Some(&session),
            None,
        )
        .expect_err("session from another profile must not launch");
        assert!(matches!(error, ExecutorError::FollowUpNotSupported(_)));
    }

    #[test]
    fn follow_up_accepts_explicit_default_identity_without_changing_other_bindings() {
        let config = ExecutorConfig::new(BaseCodingAgent::Codex);
        let mut session = provider_session(DirectProvider::Codex, &config);
        session.runtime_profile_id = "CODEX:DEFAULT".to_string();
        assert!(
            validate_launch(
                DirectProvider::Codex,
                &config,
                DirectIntent::FollowUp,
                Some(&session),
                None,
            )
            .is_ok()
        );
        for profile in ["CODEX:PLAN", "CODEX:default", "CLAUDE_CODE:DEFAULT"] {
            session.runtime_profile_id = profile.to_string();
            assert!(
                validate_launch(
                    DirectProvider::Codex,
                    &config,
                    DirectIntent::FollowUp,
                    Some(&session),
                    None,
                )
                .is_err()
            );
        }
    }

    #[test]
    fn native_session_ids_reject_ambiguous_whitespace() {
        assert!(validate_native_session_id(DirectProvider::ClaudeCode, " session ").is_err());
        assert!(validate_native_session_id(DirectProvider::Codex, "thread-1").is_ok());
    }

    #[test]
    fn initial_launch_rejects_an_attached_provider_session() {
        let config = ExecutorConfig::new(BaseCodingAgent::ClaudeCode);
        let session = provider_session(DirectProvider::ClaudeCode, &config);

        let error = validate_launch(
            DirectProvider::ClaudeCode,
            &config,
            DirectIntent::Initial,
            Some(&session),
            None,
        )
        .expect_err("initial launch must not accidentally resume");

        assert!(matches!(error, ExecutorError::FollowUpNotSupported(_)));
    }

    #[test]
    fn reset_is_only_allowed_for_claude_follow_up_or_resume() {
        let provider = DirectProvider::Codex;
        let config = ExecutorConfig::new(BaseCodingAgent::Codex);
        let session = provider_session(provider, &config);
        let error = validate_launch(
            provider,
            &config,
            DirectIntent::FollowUp,
            Some(&session),
            Some("message-id"),
        )
        .expect_err("unsupported reset must not silently downgrade");
        assert!(matches!(
            error,
            ExecutorError::ResetToMessageNotSupported(_)
        ));

        let config = ExecutorConfig::new(BaseCodingAgent::ClaudeCode);
        let session = provider_session(DirectProvider::ClaudeCode, &config);
        assert!(
            validate_launch(
                DirectProvider::ClaudeCode,
                &config,
                DirectIntent::Resume,
                Some(&session),
                Some("message-id"),
            )
            .is_ok()
        );
    }

    #[test]
    fn claude_nested_assistant_content_is_projected() {
        let event = DirectProvider::ClaudeCode
            .decode_native_frame(&frame(
                DirectProvider::ClaudeCode,
                serde_json::json!({
                    "type": "assistant",
                    "message": {
                        "id": "msg-1",
                        "role": "assistant",
                        "content": [{"type": "text", "text": "hello from Claude"}]
                    },
                    "session_id": "session-1"
                }),
            ))
            .unwrap();
        assert!(matches!(
            event.typed,
            TypedProviderEvent::Message {
                role: AgentRuntimeMessageRole::Assistant,
                ref content,
                provider_message_id: Some(ref id),
                ..
            } if content == "hello from Claude" && id == "msg-1"
        ));
    }

    #[test]
    fn claude_api_error_events_are_not_success() {
        let assistant_error = DirectProvider::ClaudeCode
            .decode_native_frame(&frame(
                DirectProvider::ClaudeCode,
                serde_json::json!({
                    "type": "assistant",
                    "message": {
                        "id": "msg-error",
                        "role": "assistant",
                        "content": [{
                            "type": "text",
                            "text": "API Error: 503 No available channel"
                        }]
                    },
                    "is_api_error_message": true,
                    "error": "server_error"
                }),
            ))
            .unwrap();
        let TypedProviderEvent::Error(error) = assistant_error.typed else {
            panic!("Claude assistant API errors must map to an error event");
        };
        assert_eq!(error.provider.as_deref(), Some("claude_code"));
        assert!(error.message.contains("API Error: 503"));

        let result_error = DirectProvider::ClaudeCode
            .decode_native_frame(&frame(
                DirectProvider::ClaudeCode,
                serde_json::json!({
                    "type": "result",
                    "subtype": "success",
                    "is_error": true,
                    "api_error_status": 503,
                    "result": "API Error: 503 No available channel"
                }),
            ))
            .unwrap();
        let TypedProviderEvent::TurnResult {
            status: AgentRunStatus::Failed,
            error: Some(error),
            ..
        } = result_error.typed
        else {
            panic!("Claude result API errors must map to an error event");
        };
        assert!(error.message.contains("API Error: 503"));

        let success = DirectProvider::ClaudeCode
            .decode_native_frame(&frame(
                DirectProvider::ClaudeCode,
                serde_json::json!({
                    "type": "result",
                    "subtype": "success",
                    "is_error": false,
                    "result": "completed"
                }),
            ))
            .unwrap();
        assert_eq!(
            success.typed,
            TypedProviderEvent::TurnResult {
                status: AgentRunStatus::Succeeded,
                output: Some("completed".into()),
                error: None
            }
        );
    }

    #[test]
    fn claude_result_schema_preserves_optional_text_and_rejects_other_types_only_in_v6() {
        let provider = DirectProvider::ClaudeCode;
        for result in [
            None,
            Some(Value::Null),
            Some(serde_json::json!("")),
            Some(serde_json::json!("answer")),
            Some(serde_json::json!({"text":"answer"})),
            Some(serde_json::json!(["answer"])),
            Some(serde_json::json!(true)),
            Some(serde_json::json!(1)),
        ] {
            let mut payload = serde_json::json!({"type":"result", "subtype":"success", "is_error":false,
                "api_error_status":null, "structured_output":{"text":"separate structured output"}});
            if let Some(result) = &result {
                payload["result"] = result.clone();
            }
            let raw = frame(provider, payload);
            let decoded = provider.decode_native_frame(&raw).unwrap();
            let invalid = result
                .as_ref()
                .is_some_and(|value| !value.is_null() && !value.is_string());
            let TypedProviderEvent::TurnResult {
                status,
                output,
                error,
            } = &decoded.typed
            else {
                panic!("expected result");
            };
            assert_eq!(
                *status,
                if invalid {
                    AgentRunStatus::Failed
                } else {
                    AgentRunStatus::Succeeded
                }
            );
            assert_eq!(output.as_deref(), result.as_ref().and_then(Value::as_str));
            assert_eq!(error.is_some(), invalid);
            if let Some(error) = error {
                assert_eq!(error.kind, AgentRuntimeErrorKind::ProtocolFailed);
                assert!(error.message.contains("must be a string, null or absent"));
            }
            let projected = provider
                .project_provider_event(&decoded, &fixture_manifest(provider))
                .unwrap();
            assert!(matches!(projected.durable_events.last().unwrap().payload,
                AgentEventPayload::LifecycleChanged { status: actual } if actual == *status));
            let final_outputs: Vec<_> = projected
                .durable_events
                .iter()
                .filter_map(|event| match &event.payload {
                    AgentEventPayload::Message {
                        message,
                        final_output: true,
                    } => Some(message.content.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(
                final_outputs,
                output.as_deref().into_iter().collect::<Vec<_>>()
            );
            let current = provider.mapper();
            assert_eq!(
                current
                    .map(&current.decode(&raw).unwrap(), &fixture_manifest(provider))
                    .unwrap()
                    .into_iter()
                    .map(|event| (event.event_id, event.payload))
                    .collect::<Vec<_>>(),
                projected
                    .durable_events
                    .iter()
                    .map(|event| (event.event_id, event.payload.clone()))
                    .collect::<Vec<_>>()
            );
            let old = provider.v5_mapper();
            let mut manifest = fixture_manifest(provider);
            manifest.mapper_version = old.versions().mapper_version;
            let replay = old.map(&old.decode(&raw).unwrap(), &manifest).unwrap();
            assert!(matches!(
                replay.last().unwrap().payload,
                AgentEventPayload::LifecycleChanged {
                    status: AgentRunStatus::Succeeded
                }
            ));
        }
    }

    #[test]
    fn claude_failure_result_keeps_provider_failure_without_requiring_text() {
        let provider = DirectProvider::ClaudeCode;
        let decoded = provider
            .decode_native_frame(&frame(
                provider,
                serde_json::json!({
                    "type":"result", "subtype":"error_during_execution", "is_error":true,
                    "errors":["original provider failure"]
                }),
            ))
            .unwrap();
        assert!(matches!(decoded.typed, TypedProviderEvent::TurnResult {
            status: AgentRunStatus::Failed, output: None, error: Some(ref error)
        } if error.message == "original provider failure"));
    }

    #[test]
    fn claude_nullable_success_and_failure_project_terminal_and_preserve_v4_replay() {
        let provider = DirectProvider::ClaudeCode;
        for failed in [false, true] {
            let raw = frame(
                provider,
                serde_json::json!({
                    "type":"result", "subtype": if failed {"error_during_execution"} else {"success"},
                    "is_error":failed, "api_error_status":null, "result": if failed {"failed"} else {"final response"}
                }),
            );
            let decoded = provider.decode_native_frame(&raw).unwrap();
            let manifest = fixture_manifest(provider);
            let projection = provider
                .project_provider_event(&decoded, &manifest)
                .unwrap();
            assert!(
                matches!(projection.durable_events.last().unwrap().payload, AgentEventPayload::LifecycleChanged { status } if status == if failed {AgentRunStatus::Failed} else {AgentRunStatus::Succeeded})
            );
            assert_eq!(projection.durable_events.len(), 2);
            assert_ne!(
                projection.durable_events[0].event_id,
                projection.durable_events[1].event_id
            );
            if !failed {
                assert!(
                    matches!(&projection.durable_events[0].payload, AgentEventPayload::Message { message, final_output:true } if message.content == "final response")
                );
            }
            let old = provider.v4_mapper();
            let mut old_manifest = manifest.clone();
            old_manifest.mapper_version = old.versions().mapper_version;
            let old_events = old.map(&old.decode(&raw).unwrap(), &old_manifest).unwrap();
            assert!(matches!(
                old_events[0].payload,
                AgentEventPayload::Error { .. }
            ));
            assert!(
                old_events
                    .iter()
                    .all(|e| !matches!(e.payload, AgentEventPayload::LifecycleChanged { .. }))
            );
        }
    }

    #[test]
    fn claude_api_retry_is_a_visible_non_terminal_status() {
        let event = DirectProvider::ClaudeCode
            .decode_native_frame(&frame(
                DirectProvider::ClaudeCode,
                serde_json::json!({
                    "type": "system",
                    "subtype": "api_retry",
                    "attempt": 3,
                    "max_retries": 10,
                    "retry_delay_ms": 4000,
                    "error": "server_error"
                }),
            ))
            .unwrap();

        assert!(matches!(
            event.typed,
            TypedProviderEvent::Message {
                role: AgentRuntimeMessageRole::System,
                ref content,
                final_output: false,
                provider_message_id: Some(ref message_id),
            } if content == "Claude Code is retrying a temporary API failure: server_error (attempt 3/10, next in 4s)"
                && message_id == "claude-api-retry"
        ));
    }

    #[test]
    fn unknown_and_terminal_frames_fail_closed() {
        let unknown = DirectProvider::ClaudeCode
            .decode_native_frame(&frame(
                DirectProvider::ClaudeCode,
                serde_json::json!({"type":"future_event"}),
            ))
            .unwrap();
        assert!(matches!(unknown.typed, TypedProviderEvent::Unknown { .. }));
        assert_eq!(unknown.typed.class(), ProviderEventClass::AuditOnly);
        assert!(
            DirectProvider::ClaudeCode
                .decode_native_frame(&frame(
                    DirectProvider::ClaudeCode,
                    serde_json::json!({"type":"eof"})
                ))
                .is_err()
        );
        assert!(matches!(
            DirectProvider::Codex.classify_native_frame(&frame(
                DirectProvider::Codex,
                serde_json::json!({
                    "method": "item/agentMessage/delta",
                    "params": {"itemId": "message-without-delta"}
                }),
            )),
            ProviderFrameClassification::UnsupportedRequired { .. }
        ));
    }

    #[test]
    fn maps_codex_app_server_stream_to_one_final_assistant_message() {
        let provider = DirectProvider::Codex;
        let manifest = fixture_manifest(provider);
        let delta = provider
            .decode_native_frame(&frame_at(
                provider,
                1,
                serde_json::json!({
                    "method": "item/agentMessage/delta",
                    "params": {
                        "threadId": "thread-1",
                        "turnId": "turn-1",
                        "itemId": "message-1",
                        "delta": "Done"
                    },
                    "emittedAtMs": 1_787_827_905_271_i64
                }),
            ))
            .unwrap();
        let completed = provider
            .decode_native_frame(&frame_at(
                provider,
                2,
                serde_json::json!({
                    "method": "item/completed",
                    "params": {
                        "threadId": "thread-1",
                        "turnId": "turn-1",
                        "item": {
                            "type": "agentMessage",
                            "id": "message-1",
                            "text": "Done",
                            "phase": "final_answer",
                            "delivery": null
                        }
                    },
                    "emittedAtMs": 1_787_827_905_271_i64
                }),
            ))
            .unwrap();

        let delta = provider.project_provider_event(&delta, &manifest).unwrap();
        let completed = provider
            .project_provider_event(&completed, &manifest)
            .unwrap();
        assert!(delta.durable_events.is_empty());
        let AgentLiveEventPayload::MessageDelta {
            message_id: delta_message_id,
            delta: delta_content,
            ..
        } = &delta.live_events[0].payload
        else {
            panic!("Codex agent message delta must be live-only");
        };
        let AgentEventPayload::Message {
            message: completed_message,
            final_output: completed_final,
        } = &completed.durable_events[0].payload
        else {
            panic!("completed Codex agent message must be durable");
        };

        assert_eq!(*delta_message_id, completed_message.message_id);
        assert_eq!(delta_content, "Done");
        assert_eq!(completed_message.content, "Done");
        assert!(*completed_final);
    }

    #[test]
    fn thousand_codex_deltas_produce_live_updates_but_no_canonical_events() {
        let provider = DirectProvider::Codex;
        let manifest = fixture_manifest(provider);
        let mut durable_count = 0;
        let mut live_count = 0;
        for sequence in 1..=1_000 {
            let decoded = provider
                .decode_native_frame(&frame_at(
                    provider,
                    sequence,
                    serde_json::json!({
                        "method": "item/agentMessage/delta",
                        "params": {"itemId": "message-1", "delta": "x"}
                    }),
                ))
                .unwrap();
            let projection = provider
                .project_provider_event(&decoded, &manifest)
                .unwrap();
            durable_count += projection.durable_events.len();
            live_count += projection.live_events.len();
        }
        assert_eq!(durable_count, 0);
        assert_eq!(live_count, 1_000);
    }

    #[test]
    fn codex_reasoning_and_command_output_deltas_are_live_only() {
        let provider = DirectProvider::Codex;
        let manifest = fixture_manifest(provider);
        for (payload, expected_item_id) in [
            (
                serde_json::json!({
                    "method": "item/reasoning/summaryTextDelta",
                    "params": {"itemId": "reasoning-1", "delta": "summary", "summaryIndex": 2}
                }),
                "reasoning-1",
            ),
            (
                serde_json::json!({
                    "method": "item/commandExecution/outputDelta",
                    "params": {"itemId": "command-1", "delta": "stdout"}
                }),
                "command-1",
            ),
        ] {
            let decoded = provider
                .decode_native_frame(&frame(provider, payload))
                .unwrap();
            assert_eq!(decoded.typed.class(), ProviderEventClass::LiveOnly);
            let projection = provider
                .project_provider_event(&decoded, &manifest)
                .unwrap();
            if expected_item_id == "reasoning-1" {
                assert!(matches!(
                    projection.live_events[0].payload,
                    AgentLiveEventPayload::ThinkingDelta {
                        summary_index: Some(2),
                        ..
                    }
                ));
                let mut old_manifest = manifest.clone();
                old_manifest.mapper_version = provider.v5_mapper().versions().mapper_version;
                let old = provider
                    .project_provider_event(&decoded, &old_manifest)
                    .unwrap();
                assert!(matches!(
                    old.live_events[0].payload,
                    AgentLiveEventPayload::ThinkingDelta {
                        summary_index: None,
                        ..
                    }
                ));
            }
            assert!(projection.durable_events.is_empty());
            assert!(matches!(
                projection.live_events.as_slice(),
                [AgentLiveEvent {
                    payload: AgentLiveEventPayload::ThinkingDelta { provider_item_id, .. }
                        | AgentLiveEventPayload::ToolOutputDelta { provider_item_id, .. },
                    ..
                }] if provider_item_id == expected_item_id
            ));
        }
    }

    #[test]
    fn native_audit_keeps_thousand_deltas_while_v2_replay_compacts_history() {
        let provider = DirectProvider::Codex;
        let root = tempfile::tempdir().unwrap();
        let ids = [
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        ];
        let versions = provider.versions();
        let mut writer = crate::runtime::NativeAuditWriter::create_in(
            root.path(),
            crate::runtime::NativeAuditMetadata {
                session_id: ids[0],
                agent_run_id: ids[1],
                turn_id: ids[2],
                run_attempt_id: ids[3],
                run_attempt_number: 1,
                provider_id: provider.id().to_string(),
                runtime_profile_id: "default".to_string(),
                workspace_path: root.path().display().to_string(),
                runtime_version: versions.runtime.map(str::to_owned),
                protocol_version: versions.protocol.map(str::to_owned),
                adapter_version: versions.adapter.to_string(),
                mapper_version: provider.semantic_mapper().versions().mapper_version,
                created_at: Utc::now(),
            },
        )
        .unwrap();
        for _ in 0..1_000 {
            let payload = serde_json::json!({
                "method": "item/agentMessage/delta",
                "params": {"itemId": "message-1", "delta": "x"}
            });
            writer
                .append_native_output(
                    NativeAuditChannel::Stdout,
                    "application/json",
                    ids[0],
                    serde_json::to_string(&payload).unwrap().as_bytes(),
                )
                .unwrap();
        }
        let completed = serde_json::json!({
            "method": "item/completed",
            "params": {
                "item": {
                    "type": "agentMessage",
                    "id": "message-1",
                    "text": "complete"
                }
            }
        });
        writer
            .append_native_output(
                NativeAuditChannel::Stdout,
                "application/json",
                ids[0],
                serde_json::to_string(&completed).unwrap().as_bytes(),
            )
            .unwrap();
        let manifest = writer.close().unwrap();
        assert_eq!(manifest.last_sequence, Some(1_001));
        assert!(manifest.final_checksum.is_some());

        let directory = root
            .path()
            .join(&manifest.manifest_relative_path)
            .parent()
            .unwrap()
            .to_path_buf();
        let bundle = crate::runtime::AuditBundle::read(&directory).unwrap();
        let replay = bundle.replay(&provider.semantic_mapper()).unwrap();
        assert_eq!(replay.provider_events.len(), 1_001);
        assert_eq!(replay.agent_events.len(), 1);
        assert!(matches!(
            &replay.agent_events[0].payload,
            AgentEventPayload::Message {
                message,
                final_output: true,
            } if message.content == "complete"
        ));
    }

    #[test]
    fn intentional_and_unknown_notifications_do_not_fall_back_to_extensions() {
        let provider = DirectProvider::Codex;
        let manifest = fixture_manifest(provider);
        for payload in [
            serde_json::json!({
                "method": "item/started",
                "params": {"item": {"type": "agentMessage", "id": "message-1"}}
            }),
            serde_json::json!({"method": "future/optionalNotification", "params": {}}),
        ] {
            let decoded = provider
                .decode_native_frame(&frame(provider, payload))
                .unwrap();
            let projection = provider
                .project_provider_event(&decoded, &manifest)
                .unwrap();
            assert!(projection.durable_events.is_empty());
            assert!(projection.live_events.is_empty());
        }
    }

    #[test]
    fn maps_codex_published_reasoning_summary_without_private_content() {
        let event = DirectProvider::Codex
            .decode_native_frame(&frame(
                DirectProvider::Codex,
                serde_json::json!({
                    "method": "item/completed",
                    "params": {
                        "item": {
                            "type": "reasoning",
                            "id": "reasoning-1",
                            "summary": ["Inspecting the project", "Checking the tests"],
                            "content": ["provider-private reasoning must not be projected"]
                        }
                    }
                }),
            ))
            .unwrap();

        assert!(matches!(
            event.typed,
            TypedProviderEvent::Thinking(ref content)
                if content == "Inspecting the project\n\nChecking the tests"
                    && !content.contains("provider-private")
        ));
        let projected = DirectProvider::Codex
            .project_provider_event(&event, &fixture_manifest(DirectProvider::Codex))
            .unwrap();
        assert!(matches!(&projected.durable_events[0].payload,
            AgentEventPayload::ProviderExtension { provider_event, payload, .. }
            if provider_event == "reasoning_summary" && payload["content"] == "Inspecting the project\n\nChecking the tests"
                && payload["provider_item_id"] == "reasoning-1"));
        let mut old_manifest = fixture_manifest(DirectProvider::Codex);
        old_manifest.mapper_version = DirectProvider::Codex.v5_mapper().versions().mapper_version;
        assert!(matches!(
            DirectProvider::Codex
                .project_provider_event(&event, &old_manifest)
                .unwrap()
                .durable_events[0]
                .payload,
            AgentEventPayload::Thinking { .. }
        ));
    }

    #[test]
    fn claude_stream_stop_reason_classifies_only_the_matching_root_message_and_replays() {
        use serde_json::json;
        let provider = DirectProvider::ClaudeCode;
        let manifest = fixture_manifest(provider);
        let frames = [
            json!({"type":"stream_event","event":{"type":"message_start","message":{"id":"m1","role":"assistant"}}}),
            json!({"type":"stream_event","parent_tool_use_id":"child","event":{"type":"message_delta","delta":{"stop_reason":"tool_use"}}}),
            json!({"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"tool_use"}}}),
            json!({"type":"stream_event","event":{"type":"message_stop"}}),
            json!({"type":"assistant","message":{"id":"m1","stop_reason":null,"content":[{"type":"text","text":"Checking"}]}}),
            json!({"type":"assistant","message":{"id":"m2","content":[{"type":"text","text":"Possible final"}]}}),
        ];
        let mut scope = ProviderStreamScope::new(provider);
        let mapper = provider.mapper();
        let mut live_payloads = Vec::new();
        let mut replay_payloads = Vec::new();
        for (index, value) in frames.into_iter().enumerate() {
            let native = frame_at(provider, (index + 1) as u64, value);
            let mut decoded = provider.decode_native_frame(&native).unwrap();
            scope.apply(&mut decoded);
            live_payloads.extend(
                provider
                    .project_provider_event(&decoded, &manifest)
                    .unwrap()
                    .durable_events
                    .into_iter()
                    .map(|event| event.payload),
            );
            let raw = mapper.decode(&native).unwrap();
            replay_payloads.extend(
                mapper
                    .map(&raw, &manifest)
                    .unwrap()
                    .into_iter()
                    .map(|event| event.payload),
            );
        }
        assert_eq!(live_payloads, replay_payloads);
        let metadata: Vec<_> = live_payloads
            .iter()
            .filter_map(|payload| match payload {
                AgentEventPayload::ProviderExtension {
                    provider_event,
                    payload,
                    ..
                } if provider_event == "agent_message_metadata" => Some(payload),
                _ => None,
            })
            .collect();
        assert_eq!(metadata.len(), 2);
        assert_eq!(metadata[0]["kind"], "commentary");
        assert_eq!(metadata[1]["kind"], "commentary_candidate");
        assert_ne!(metadata[0]["message_id"], serde_json::Value::Null);

        let mut root = ProviderStreamScope::new(provider);
        for (index, value) in [
            json!({"type":"stream_event","event":{"type":"message_start","message":{"id":"root","role":"assistant"}}}),
            json!({"type":"stream_event","parent_tool_use_id":"child","event":{"type":"message_delta","delta":{"stop_reason":"tool_use"}}}),
            json!({"type":"stream_event","event":{"type":"message_stop"}}),
            json!({"type":"assistant","message":{"id":"root","stop_reason":null,"content":[{"type":"text","text":"Final"}]}}),
            json!({"type":"assistant","parent_tool_use_id":"child","message":{"id":"child","content":[{"type":"text","text":"Child text"},{"type":"tool_use","id":"t","name":"Read"}]}}),
        ].into_iter().enumerate() {
            let mut decoded = provider.decode_native_frame(&frame_at(provider, (index+1) as u64, value)).unwrap();
            root.apply(&mut decoded);
            let projected = provider.project_provider_event(&decoded, &manifest).unwrap();
            assert!(projected.durable_events.iter().all(|event| !matches!(&event.payload, AgentEventPayload::ProviderExtension {provider_event, payload, ..} if provider_event == "agent_message_metadata" && (index == 4 || payload["kind"] != "commentary_candidate"))));
        }
    }

    #[test]
    fn claude_stream_confirms_completed_text_only_after_matching_tool_use_stop() {
        use serde_json::json;
        let provider = DirectProvider::ClaudeCode;
        let manifest = fixture_manifest(provider);
        let frames = [
            json!({"type":"stream_event","event":{"type":"message_start","message":{"id":"m1","role":"assistant"}}}),
            json!({"type":"assistant","message":{"id":"m1","stop_reason":null,"content":[{"type":"text","text":"Checking"}]}}),
            json!({"type":"assistant","message":{"id":"m1","stop_reason":null,"content":[{"type":"text","text":"Still checking"}]}}),
            json!({"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":"t","name":"Read"}]}}),
            json!({"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"tool_use"}}}),
            json!({"type":"stream_event","event":{"type":"message_stop"}}),
        ];
        let mut scope = ProviderStreamScope::new(provider);
        let mapper = provider.mapper();
        let mut live = Vec::new();
        let mut replay = Vec::new();
        for (index, value) in frames.into_iter().enumerate() {
            let frame = frame_at(provider, (index + 1) as u64, value);
            let mut decoded = provider.decode_native_frame(&frame).unwrap();
            scope.apply(&mut decoded);
            live.extend(
                provider
                    .project_provider_event(&decoded, &manifest)
                    .unwrap()
                    .durable_events
                    .into_iter()
                    .map(|event| event.payload),
            );
            let raw = mapper.decode(&frame).unwrap();
            replay.extend(
                mapper
                    .map(&raw, &manifest)
                    .unwrap()
                    .into_iter()
                    .map(|event| event.payload),
            );
        }
        assert_eq!(live, replay);
        let message_id = live
            .iter()
            .rev()
            .find_map(|event| match event {
                AgentEventPayload::Message { message, .. } => Some(message.message_id),
                _ => None,
            })
            .expect("missing text");
        assert!(live.iter().any(|event| matches!(event, AgentEventPayload::ProviderExtension { provider_event, payload, .. } if provider_event == "agent_message_metadata" && payload["kind"] == "commentary_confirmed" && payload["message_id"] == json!(message_id))));
    }

    #[test]
    fn claude_explicit_final_never_receives_delayed_commentary_confirmation() {
        use serde_json::json;
        let provider = DirectProvider::ClaudeCode;
        let mut scope = ProviderStreamScope::new(provider);
        let frames = [
            json!({"type":"stream_event","event":{"type":"message_start","message":{"id":"m1","role":"assistant"}}}),
            json!({"type":"assistant","message":{"id":"m1","stop_reason":"end_turn","content":[{"type":"text","text":"Final"}]}}),
            json!({"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"tool_use"}}}),
            json!({"type":"assistant","message":{"id":"m2","stop_reason":"end_turn","content":[{"type":"text","text":"Final"},{"type":"tool_use","id":"t","name":"Read"}]}}),
        ];
        for (index, value) in frames.into_iter().enumerate() {
            let mut decoded = provider
                .decode_native_frame(&frame_at(provider, (index + 1) as u64, value))
                .unwrap();
            scope.apply(&mut decoded);
            assert!(!matches!(
                decoded.typed,
                TypedProviderEvent::ClaudeCommentaryConfirmed(_)
            ));
            let projected = provider
                .project_provider_event(&decoded, &fixture_manifest(provider))
                .unwrap();
            assert!(projected.durable_events.iter().all(|event| !matches!(&event.payload, AgentEventPayload::ProviderExtension { provider_event, payload, .. } if provider_event == "agent_message_metadata" && payload["kind"] != "commentary_candidate")));
        }
    }

    #[test]
    fn claude_completed_blocks_preserve_text_thinking_and_tool_order_without_signatures() {
        let provider = DirectProvider::ClaudeCode;
        let decoded = provider.decode_native_frame(&frame(provider, serde_json::json!({
            "type": "assistant", "message": {"id": "m1", "content": [
                {"type": "text", "text": "Before\n"},
                {"type": "thinking", "thinking": "  Published thought\n", "signature": "not-displayable"},
                {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "pwd"}},
                {"type": "text", "text": "After\n"}
            ]}
        }))).unwrap();
        let projected = provider
            .project_provider_event(&decoded, &fixture_manifest(provider))
            .unwrap();
        assert_eq!(projected.durable_events.len(), 6);
        assert!(
            matches!(&projected.durable_events[0].payload, AgentEventPayload::Message {message, ..} if message.content == "Before\n")
        );
        assert!(
            matches!(&projected.durable_events[1].payload, AgentEventPayload::ProviderExtension {provider_event, payload, ..} if provider_event == "agent_message_metadata" && payload["kind"] == "commentary")
        );
        assert!(
            matches!(&projected.durable_events[2].payload, AgentEventPayload::ProviderExtension {provider_event, payload, ..} if provider_event == "thinking" && payload["content"] == "  Published thought\n")
        );
        assert!(
            matches!(&projected.durable_events[3].payload, AgentEventPayload::ToolCall {tool_name, ..} if tool_name == "Bash")
        );
        assert!(
            matches!(&projected.durable_events[4].payload, AgentEventPayload::Message {message, ..} if message.content == "After\n")
        );
        assert!(
            matches!(&projected.durable_events[5].payload, AgentEventPayload::ProviderExtension {provider_event, ..} if provider_event == "agent_message_metadata")
        );
        let mut v8_manifest = fixture_manifest(provider);
        v8_manifest.mapper_version = provider.v8_mapper().versions().mapper_version;
        assert_eq!(
            provider
                .project_provider_event(&decoded, &v8_manifest)
                .unwrap()
                .durable_events
                .len(),
            4
        );
        let standalone = provider.decode_native_frame(&frame(provider, serde_json::json!({"type":"assistant","message":{"content":[{"type":"text","text":"Possible final"}]}}))).unwrap();
        assert_eq!(
            provider
                .project_provider_event(&standalone, &fixture_manifest(provider))
                .unwrap()
                .durable_events
                .len(),
            2
        );
        let stopped_for_tool = provider.decode_native_frame(&frame(provider, serde_json::json!({"type":"assistant","message":{"stop_reason":"tool_use","content":[{"type":"text","text":"Checking"}]}}))).unwrap();
        let stopped_projected = provider
            .project_provider_event(&stopped_for_tool, &fixture_manifest(provider))
            .unwrap();
        assert!(
            matches!(&stopped_projected.durable_events[1].payload, AgentEventPayload::ProviderExtension {provider_event, ..} if provider_event == "agent_message_metadata")
        );
        let user_text = provider.decode_native_frame(&frame(provider, serde_json::json!({"type":"user","message":{"role":"user","content":[{"type":"text","text":"Private user text"},{"type":"tool_use","id":"t","name":"Read"}]}}))).unwrap();
        let user_projected = provider
            .project_provider_event(&user_text, &fixture_manifest(provider))
            .unwrap();
        assert!(user_projected.durable_events.iter().all(|event| !matches!(&event.payload, AgentEventPayload::ProviderExtension {provider_event, ..} if provider_event == "agent_message_metadata")));
        assert!(
            !serde_json::to_string(&projected.durable_events)
                .unwrap()
                .contains("not-displayable")
        );
        let old_mapper = provider.v3_mapper();
        let mut old_manifest = fixture_manifest(provider);
        old_manifest.mapper_version = old_mapper.versions().mapper_version;
        let old = old_mapper.map(&decoded.raw, &old_manifest).unwrap();
        assert_eq!(old.len(), 2);
        assert!(
            matches!(&old[0].payload, AgentEventPayload::Message {message, ..} if message.content == "Before\nAfter\n")
        );
    }

    #[test]
    fn maps_codex_command_lifecycle_with_output() {
        let provider = DirectProvider::Codex;
        let started = provider
            .decode_native_frame(&frame_at(
                provider,
                1,
                serde_json::json!({
                    "method": "item/started",
                    "params": {
                        "item": {
                            "type": "commandExecution",
                            "id": "command-1",
                            "command": "pwd",
                            "cwd": "/workspace",
                            "status": "inProgress",
                            "commandActions": []
                        }
                    }
                }),
            ))
            .unwrap();
        let completed = provider
            .decode_native_frame(&frame_at(
                provider,
                2,
                serde_json::json!({
                    "method": "item/completed",
                    "params": {
                        "item": {
                            "type": "commandExecution",
                            "id": "command-1",
                            "command": "pwd",
                            "cwd": "/workspace",
                            "status": "completed",
                            "commandActions": [],
                            "aggregatedOutput": "/workspace\n",
                            "exitCode": 0,
                            "durationMs": 12
                        }
                    }
                }),
            ))
            .unwrap();

        assert!(matches!(
            started.typed,
            TypedProviderEvent::ToolCall {
                id: Some(ref id),
                ref name,
                status: AgentRuntimeToolStatus::Running,
                ref arguments,
                result: None,
            } if id == "command-1"
                && name == "Shell"
                && arguments.as_ref().and_then(|value| value.get("command")) == Some(&json!("pwd"))
        ));
        assert!(matches!(
            completed.typed,
            TypedProviderEvent::ToolCall {
                id: Some(ref id),
                status: AgentRuntimeToolStatus::Succeeded,
                ref result,
                ..
            } if id == "command-1"
                && result.as_ref().and_then(|value| value.get("aggregatedOutput"))
                    == Some(&json!("/workspace\n"))
                && result.as_ref().and_then(|value| value.get("exitCode")) == Some(&json!(0))
        ));
    }

    #[test]
    fn codex_observed_usage_fixture_separates_context_from_cumulative_tokens() {
        // Numeric provider data captured from this task's own native audit;
        // thread/turn identifiers replaced, no prompts or output retained.
        let payload: Value =
            serde_json::from_str(include_str!("codex/usage-observation.fixture.json")).unwrap();
        let provider = DirectProvider::Codex;
        let event = provider
            .decode_native_frame(&frame_at(provider, 1, payload))
            .unwrap();
        assert!(matches!(
            event.typed,
            TypedProviderEvent::TokenUsage {
                input_tokens: 6_325_757,
                output_tokens: 22_118,
                cached_input_tokens: Some(6_207_872),
                context_tokens: Some(134_953),
                model_context_window: Some(258_400),
            }
        ));
    }

    #[test]
    fn codex_context_missing_or_invalid_never_uses_cumulative_usage() {
        let provider = DirectProvider::Codex;
        for (last, window) in [
            (Value::Null, json!(100)),
            (json!({"totalTokens": -1}), json!(100)),
            (json!({"totalTokens": 7}), json!(0)),
            (json!({"totalTokens": 7}), Value::Null),
        ] {
            let event = provider
                .decode_native_frame(&frame_at(
                    provider,
                    1,
                    json!({
                        "method":"thread/tokenUsage/updated",
                        "params":{"threadId":"root", "tokenUsage":{
                            "total":{"inputTokens":1000,"outputTokens":200},
                            "last":last,"modelContextWindow":window
                        }}
                    }),
                ))
                .unwrap();
            let TypedProviderEvent::TokenUsage {
                context_tokens,
                model_context_window,
                ..
            } = event.typed
            else {
                panic!()
            };
            assert!(context_tokens.is_none() || model_context_window.is_none());
            assert_ne!(context_tokens, Some(1200));
        }
        // Persisted pre-change snapshots still decode with honest unknown context.
        let old: AgentLiveEventPayload = serde_json::from_value(json!({
            "type":"token_usage_snapshot","data":{"input_tokens":12,"output_tokens":5}
        }))
        .unwrap();
        assert!(matches!(
            old,
            AgentLiveEventPayload::TokenUsageSnapshot {
                context_tokens: None,
                model_context_window: None,
                ..
            }
        ));
    }

    #[test]
    fn codex_collaboration_replay_has_distinct_child_ids_and_preserves_old_mapper() {
        let provider = DirectProvider::Codex;
        let mut scope = ProviderStreamScope::new(provider);
        let mut root = provider
            .decode_native_frame(&frame_at(
                provider,
                1,
                json!({"result":{"thread":{"id":"root"}}}),
            ))
            .unwrap();
        scope.apply(&mut root);
        let mut children = provider.decode_native_frame(&frame_at(provider, 2, json!({
            "method":"item/completed", "params":{"threadId":"root", "item":{
                "type":"collabAgentToolCall", "id":"spawn", "tool":"wait", "status":"completed",
                "senderThreadId":"root", "receiverThreadIds":["a","b"],
                "agentsStates":{"a":{"status":"completed"},"b":{"status":"errored"}}
            }}
        }))).unwrap();
        let raw = children.raw.clone();
        scope.apply(&mut children);
        let manifest = fixture_manifest(provider);
        let projected = provider
            .project_provider_event(&children, &manifest)
            .unwrap();
        assert_eq!(projected.durable_events.len(), 2);
        assert_ne!(
            projected.durable_events[0].event_id,
            projected.durable_events[1].event_id
        );
        let mapper = provider.mapper();
        mapper.map(&root.raw, &manifest).unwrap();
        let replayed = mapper.map(&raw, &manifest).unwrap();
        assert_eq!(
            replayed
                .iter()
                .map(|event| event.event_id)
                .collect::<Vec<_>>(),
            projected
                .durable_events
                .iter()
                .map(|event| event.event_id)
                .collect::<Vec<_>>()
        );
        assert_eq!(replayed[1].sequence, replayed[0].sequence + 1);
        let old_mapper = provider.v4_mapper();
        let mut old_manifest = manifest.clone();
        old_manifest.mapper_version = old_mapper.versions().mapper_version;
        old_mapper.map(&root.raw, &old_manifest).unwrap();
        let old = old_mapper.map(&raw, &old_manifest).unwrap();
        assert!(matches!(
            old.as_slice(),
            [AgentEventEnvelope {
                payload: AgentEventPayload::ToolCall { .. },
                ..
            }]
        ));
    }

    #[test]
    fn maps_codex_web_search_results_and_total_token_usage() {
        let provider = DirectProvider::Codex;
        let search = provider
            .decode_native_frame(&frame_at(
                provider,
                1,
                serde_json::json!({
                    "method": "item/completed",
                    "params": {
                        "item": {
                            "type": "webSearch",
                            "id": "search-1",
                            "query": "Codex app-server",
                            "action": {"type": "search"},
                            "results": [{"title": "Docs", "url": "https://example.com"}]
                        }
                    }
                }),
            ))
            .unwrap();
        let usage = provider
            .decode_native_frame(&frame_at(
                provider,
                2,
                serde_json::json!({
                    "method": "thread/tokenUsage/updated",
                    "params": {
                        "tokenUsage": {
                            "total": {
                                "totalTokens": 42,
                                "inputTokens": 30,
                                "cachedInputTokens": 10,
                                "outputTokens": 12,
                                "reasoningOutputTokens": 4
                            },
                            "modelContextWindow": 100,
                            "last": {
                                "totalTokens": 7,
                                "inputTokens": 30,
                                "cachedInputTokens": 10,
                                "outputTokens": 12,
                                "reasoningOutputTokens": 4
                            }
                        }
                    }
                }),
            ))
            .unwrap();

        assert!(matches!(
            search.typed,
            TypedProviderEvent::ToolCall {
                id: Some(ref id),
                ref name,
                status: AgentRuntimeToolStatus::Succeeded,
                ref arguments,
                ref result,
            } if id == "search-1"
                && name == "Web search"
                && arguments.as_ref().and_then(|value| value.get("query"))
                    == Some(&json!("Codex app-server"))
                && result.as_ref().and_then(|value| value.get("results"))
                    .and_then(Value::as_array).is_some_and(|results| results.len() == 1)
        ));
        assert!(matches!(
            usage.typed,
            TypedProviderEvent::TokenUsage {
                input_tokens: 30,
                output_tokens: 12,
                cached_input_tokens: Some(10),
                context_tokens: Some(7),
                model_context_window: Some(100),
            }
        ));
        assert_eq!(usage.typed.class(), ProviderEventClass::SnapshotOnly);
        let projected = provider
            .project_provider_event(&usage, &fixture_manifest(provider))
            .unwrap();
        assert!(projected.durable_events.is_empty());
        assert!(matches!(
            projected.live_events.as_slice(),
            [AgentLiveEvent {
                payload: AgentLiveEventPayload::TokenUsageSnapshot {
                    cumulative_usage: None,
                    input_tokens: 30,
                    output_tokens: 12,
                    cached_input_tokens: Some(10),
                    context_tokens: Some(7),
                    model_context_window: Some(100),
                },
                ..
            }]
        ));
    }

    #[test]
    fn workspace_tokens_retain_codex_thread_total_and_reasoning_inclusion() {
        let provider = DirectProvider::Codex;
        let decoded = provider
            .decode_native_frame(&frame_at(
                provider,
                1,
                json!({
                    "method": "thread/tokenUsage/updated",
                    "params": {"threadId": "resume-thread", "tokenUsage": {
                        "total": {"totalTokens": 42, "inputTokens": 30, "cachedInputTokens": 10,
                            "outputTokens": 12, "reasoningOutputTokens": 4},
                        "last": {"totalTokens": 7}, "modelContextWindow": 100
                    }}
                }),
            ))
            .unwrap();
        let result = provider
            .project_provider_event(&decoded, &fixture_manifest(provider))
            .unwrap();
        let AgentLiveEventPayload::TokenUsageSnapshot {
            cumulative_usage: Some(usage),
            ..
        } = &result.live_events[0].payload
        else {
            panic!("missing verified scope")
        };
        assert_eq!(usage.provider_session_id, "resume-thread");
        assert_eq!(usage.total_tokens, 42); // not 42 + cached 10 + reasoning 4
        assert_eq!(usage.reasoning_tokens, Some(4));
        let mut invalid = decoded.clone();
        invalid.raw.payload_json.as_mut().unwrap()["params"]["tokenUsage"]["total"]["totalTokens"] =
            json!(100_000);
        assert!(codex_cumulative_usage(provider, &invalid).is_none());
        let generic = provider
            .decode_native_frame(&frame_at(
                provider,
                2,
                json!({"type":"usage", "input_tokens":30,"output_tokens":12}),
            ))
            .unwrap();
        assert!(codex_cumulative_usage(provider, &generic).is_none());
    }

    #[test]
    fn maps_official_codex_jsonl_final_message_and_thread_id() {
        let provider = DirectProvider::Codex;
        let thread = provider
            .decode_native_frame(&frame_at(
                provider,
                1,
                serde_json::json!({
                    "type": "thread.started",
                    "thread_id": "thread-jsonl"
                }),
            ))
            .unwrap();
        assert!(matches!(
            thread.typed,
            TypedProviderEvent::SessionObserved(ref id) if id == "thread-jsonl"
        ));

        let message = provider
            .decode_native_frame(&frame_at(
                provider,
                2,
                serde_json::json!({
                    "type": "item.completed",
                    "item": {
                        "id": "item-3",
                        "type": "agent_message",
                        "text": "Repository summarized."
                    }
                }),
            ))
            .unwrap();
        assert!(matches!(
            message.typed,
            TypedProviderEvent::Message {
                provider_message_id: Some(ref id),
                role: AgentRuntimeMessageRole::Assistant,
                ref content,
                final_output: true,
            } if id == "item-3" && content == "Repository summarized."
        ));
    }

    #[test]
    fn maps_codex_goal_progress_to_canonical_state() {
        let provider = DirectProvider::Codex;
        let manifest = fixture_manifest(provider);
        let decoded = provider
            .decode_native_frame(&frame_at(
                provider,
                1,
                serde_json::json!({
                    "method": "thread/goal/updated",
                    "params": {
                        "threadId": "thread-1",
                        "goal": {
                            "objective": "Ship the feature",
                            "status": "active",
                            "tokenBudget": 50000,
                            "tokensUsed": 1200,
                            "timeUsedSeconds": 42
                        }
                    }
                }),
            ))
            .unwrap();
        let projected = project_typed_event(provider, &decoded, &manifest).unwrap();

        assert!(matches!(
            projected.durable_events.as_slice(),
            [AgentEvent {
                payload: AgentEventPayload::GoalUpdated { goal },
                ..
            }] if goal.objective == "Ship the feature"
                && goal.status == crate::runtime::AgentGoalStatus::Active
                && goal.token_budget == Some(50_000)
                && goal.tokens_used == 1_200
                && goal.time_used_seconds == 42
        ));
        assert!(projected.live_events.is_empty());
    }

    #[test]
    fn codex_pending_approval_count_projects_the_ui_lifecycle() {
        for (pending, status) in [
            (2, AgentRunStatus::AwaitingApproval),
            (1, AgentRunStatus::AwaitingApproval),
            (0, AgentRunStatus::Running),
        ] {
            let provider = DirectProvider::Codex;
            let decoded = provider
                .decode_native_frame(&frame(
                    provider,
                    serde_json::json!({
                        "method": "lucky-vibe/approval/status", "params": { "pending": pending }
                    }),
                ))
                .unwrap();
            let events = provider
                .map_provider_event(&decoded, &fixture_manifest(provider))
                .unwrap();
            assert!(
                matches!(events[0].payload, AgentEventPayload::LifecycleChanged { status: actual } if actual == status)
            );
        }
    }

    #[test]
    fn claude_pending_approvals_project_only_in_connected_mapper_version() {
        let provider = DirectProvider::ClaudeCode;
        for (pending, expected) in [
            (2, AgentRunStatus::AwaitingApproval),
            (1, AgentRunStatus::AwaitingApproval),
            (0, AgentRunStatus::Running),
        ] {
            let decoded = provider
                .decode_native_frame(&frame(
                    provider,
                    serde_json::json!({
                        "method":"lucky-vibe/approval/status", "params":{"pending":pending}
                    }),
                ))
                .unwrap();
            let manifest = fixture_manifest(provider);
            let events = provider.map_provider_event(&decoded, &manifest).unwrap();
            assert!(
                matches!(events[0].payload, AgentEventPayload::LifecycleChanged { status } if status == expected)
            );
            let mut old = manifest.clone();
            old.mapper_version = provider.v7_mapper().versions().mapper_version;
            let events = provider.v7_mapper().map(&decoded.raw, &old).unwrap();
            assert!(
                !events.iter().any(|event| matches!(
                    event.payload,
                    AgentEventPayload::LifecycleChanged { .. }
                ))
            );
        }
    }

    #[test]
    fn maps_approval_and_waiting_input_to_canonical_events() {
        let manifest = NativeAuditManifest {
            audit_schema_version: crate::runtime::NATIVE_AUDIT_SCHEMA_VERSION,
            session_id: Uuid::from_u128(1),
            agent_run_id: Uuid::from_u128(2),
            turn_id: Uuid::from_u128(3),
            run_attempt_id: Uuid::from_u128(4),
            run_attempt_number: 1,
            provider_id: "claude_code".to_string(),
            runtime_profile_id: "default".to_string(),
            workspace_path: ".".to_string(),
            runtime_version: None,
            protocol_version: Some("stream-json-v1".to_string()),
            adapter_version: "claude-code-adapter-v1".to_string(),
            mapper_version: "claude-code-mapper-v4".to_string(),
            frame_count: 1,
            first_sequence: Some(1),
            last_sequence: Some(1),
            final_checksum: None,
            integrity_status: crate::runtime::NativeAuditIntegrityStatus::Complete,
            created_at: Utc::now(),
            closed_at: None,
            manifest_relative_path: "manifest.json".to_string(),
            frames_relative_path: "frames.jsonl".to_string(),
            raw_content_trusted: true,
        };
        let event = DirectProvider::ClaudeCode
            .decode_native_frame(&frame(
                DirectProvider::ClaudeCode,
                serde_json::json!({"type":"approval_requested","approval_id":"a1","tool_name":"shell"}),
            ))
            .unwrap();
        let mapped = DirectProvider::ClaudeCode
            .map_provider_event(&event, &manifest)
            .unwrap();
        assert!(matches!(
            mapped[0].payload,
            AgentEventPayload::ApprovalRequested { .. }
        ));
    }

    #[test]
    fn controls_fail_closed_on_unknown_or_unsupported_capability() {
        let mut snapshot = DirectProvider::Codex.capabilities("CODEX");
        snapshot
            .capabilities
            .retain(|entry| entry.capability != crate::runtime::AgentCapability::Steering);
        let error = encode_control(
            DirectProvider::Codex,
            &snapshot,
            DirectControl::Steer {
                text: "stop".into(),
            },
        )
        .unwrap_err();
        assert!(matches!(
            error,
            DirectControlError::Capability(CapabilityGateError::Unresolved { .. })
        ));
        let snapshot = DirectProvider::ClaudeCode.capabilities("CLAUDE_CODE");
        let error = encode_control(
            DirectProvider::ClaudeCode,
            &snapshot,
            DirectControl::GoalClear,
        )
        .unwrap_err();
        assert!(matches!(
            error,
            DirectControlError::Capability(CapabilityGateError::Unsupported { .. })
        ));
    }

    #[test]
    fn all_provider_replays_use_the_same_decoder_mapper_reducer_path() {
        for provider in DirectProvider::ALL {
            let root = tempfile::tempdir().unwrap();
            let ids = [
                Uuid::new_v4(),
                Uuid::new_v4(),
                Uuid::new_v4(),
                Uuid::new_v4(),
            ];
            let versions = provider.versions();
            let mut writer = crate::runtime::NativeAuditWriter::create_in(
                root.path(),
                crate::runtime::NativeAuditMetadata {
                    session_id: ids[0],
                    agent_run_id: ids[1],
                    turn_id: ids[2],
                    run_attempt_id: ids[3],
                    run_attempt_number: 1,
                    provider_id: provider.id().to_string(),
                    runtime_profile_id: "default".to_string(),
                    workspace_path: root.path().display().to_string(),
                    runtime_version: versions.runtime.map(str::to_owned),
                    protocol_version: versions.protocol.map(str::to_owned),
                    adapter_version: versions.adapter.to_string(),
                    mapper_version: versions.mapper.to_string(),
                    created_at: Utc::now(),
                },
            )
            .unwrap();
            for payload in [
                serde_json::json!({"type":"session_started","session_id":"native-1"}),
                serde_json::json!({"type":"message","content":"done","final":true}),
                serde_json::json!({"type":"result", "subtype":"success", "is_error":false}),
            ] {
                writer
                    .append_native_output(
                        NativeAuditChannel::Stdout,
                        "application/json",
                        ids[0],
                        serde_json::to_string(&payload).unwrap().as_bytes(),
                    )
                    .unwrap();
            }
            let manifest = writer.close().unwrap();
            let directory = root
                .path()
                .join(&manifest.manifest_relative_path)
                .parent()
                .unwrap()
                .to_path_buf();
            let bundle = crate::runtime::AuditBundle::read(&directory).unwrap();
            let first = bundle.replay(&provider.mapper()).unwrap();
            let second = bundle.replay(&provider.mapper()).unwrap();
            assert_eq!(first.provider_events, second.provider_events);
            assert_eq!(first.agent_events, second.agent_events);
            assert_eq!(first.state, second.state);
            assert_eq!(first.state.status, AgentRunStatus::Succeeded);
            assert_eq!(first.state.last_event_sequence, 3);
        }
    }

    #[test]
    fn scoped_audit_replay_preserves_raw_frames_and_parent_answer() {
        let provider = DirectProvider::Codex;
        let root = tempfile::tempdir().unwrap();
        let versions = provider.versions();
        let mut writer = crate::runtime::NativeAuditWriter::create_in(
            root.path(),
            crate::runtime::NativeAuditMetadata {
                session_id: Uuid::new_v4(),
                agent_run_id: Uuid::new_v4(),
                turn_id: Uuid::new_v4(),
                run_attempt_id: Uuid::new_v4(),
                run_attempt_number: 1,
                provider_id: provider.id().into(),
                runtime_profile_id: "default".into(),
                workspace_path: root.path().display().to_string(),
                runtime_version: None,
                protocol_version: versions.protocol.map(str::to_owned),
                adapter_version: versions.adapter.into(),
                mapper_version: versions.mapper.into(),
                created_at: Utc::now(),
            },
        )
        .unwrap();
        let mut frames = vec![
            json!({"result":{"thread":{"id":"root"}}}),
            json!({"method":"item/completed","params":{"threadId":"root","item":{"type":"agentMessage","id":"parent","text":"parent answer","phase":"final_answer"}}}),
            json!({"method":"item/completed","params":{"threadId":"root","item":{"type":"subAgentActivity","id":"s","kind":"started","agentThreadId":"child","agentPath":"/root/research"}}}),
        ];
        for _ in 0..1000 {
            frames.push(json!({"method":"item/agentMessage/delta","params":{"threadId":"child","itemId":"c","delta":"a"}}));
        }
        frames.push(json!({"method":"item/completed","params":{"threadId":"child","item":{"type":"agentMessage","id":"c","text":"child answer"}}}));
        for value in &frames {
            writer
                .append_native_output(
                    NativeAuditChannel::Stdout,
                    "application/json",
                    Uuid::nil(),
                    &serde_json::to_vec(value).unwrap(),
                )
                .unwrap();
        }
        let manifest = writer.close().unwrap();
        let path = root.path().join(&manifest.manifest_relative_path);
        let bundle = crate::runtime::AuditBundle::read(path.parent().unwrap()).unwrap();
        let mapper = provider.mapper();
        let first = bundle.replay(&mapper).unwrap();
        assert_eq!(first.provider_events.len(), frames.len());
        for (raw, expected) in first.provider_events.iter().zip(frames) {
            assert_eq!(raw.payload_json.as_ref(), Some(&expected));
        }
        assert_eq!(first.agent_events.len(), 4);
        assert_eq!(
            first.state.terminal_output.as_ref().unwrap().content,
            "parent answer"
        );
        assert_eq!(
            bundle.replay(&mapper).unwrap().agent_events,
            first.agent_events
        );
    }

    #[test]
    fn checked_in_native_fixtures_replay_for_every_v1_provider() {
        for provider in DirectProvider::ALL {
            let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("fixtures/native-audit")
                .join(provider.id());
            let bundle = crate::runtime::AuditBundle::read(&directory).unwrap_or_else(|error| {
                panic!("failed to read {} fixture: {error}", provider.id())
            });
            let replay = bundle
                .replay_fixture(&provider.legacy_mapper())
                .unwrap_or_else(|error| {
                    panic!("failed to replay {} fixture: {error}", provider.id())
                });

            assert_eq!(bundle.manifest().provider_id, provider.id());
            assert_eq!(replay.provider_events.len(), 3);
            assert_eq!(replay.agent_events.len(), 3);
            assert_eq!(replay.state.status, AgentRunStatus::Succeeded);
            assert_eq!(replay.state.last_event_sequence, 3);
        }
    }

    #[test]
    fn codex_v8_delivery_is_lossless_and_v7_replay_is_unchanged() {
        let provider = DirectProvider::Codex;
        for delivery in [
            None,
            Some(Value::Null),
            Some(json!("async")),
            Some(json!("future")),
        ] {
            for phase in [
                None,
                Some("commentary"),
                Some("final_answer"),
                Some("future"),
            ] {
                let mut item = json!({"type":"agentMessage","id":"native-message","text":"Question text",
                    "questions":[{"id":"native-question","title":"Choice?","options":["A"],"future":42}]});
                if let Some(value) = &delivery {
                    item["delivery"] = value.clone();
                }
                if let Some(value) = phase {
                    item["phase"] = json!(value);
                }
                let frame = frame_at(
                    provider,
                    2,
                    json!({"method":"item/completed","params":{"threadId":"root","turnId":"native-turn","item":item}}),
                );
                let decoded = provider.decode_native_frame(&frame).unwrap();
                let manifest = fixture_manifest(provider);
                let current = provider
                    .project_provider_event(&decoded, &manifest)
                    .unwrap();
                let AgentEventPayload::Message { final_output, .. } =
                    current.durable_events[0].payload
                else {
                    panic!("message missing")
                };
                assert_eq!(
                    final_output,
                    phase == Some("final_answer") && delivery.as_ref().is_none_or(Value::is_null)
                );
                let AgentEventPayload::ProviderExtension {
                    provider_event,
                    payload,
                    ..
                } = &current.durable_events[1].payload
                else {
                    panic!("metadata missing")
                };
                assert_eq!(
                    provider_event == "async_questions",
                    delivery == Some(json!("async"))
                );
                assert_eq!(payload["native"]["item"]["id"], "native-message");
                assert_eq!(payload["native"]["turnId"], "native-turn");
                assert_eq!(payload["native"]["item"]["questions"], item["questions"]);
                assert_eq!(payload["native"]["item"].get("delivery"), delivery.as_ref());
                let mut old = manifest.clone();
                old.mapper_version = provider.v7_mapper().versions().mapper_version;
                let old_mapper = provider.v7_mapper();
                let root = provider
                    .decode_native_frame(&frame_at(
                        provider,
                        1,
                        json!({"result":{"thread":{"id":"root"}}}),
                    ))
                    .unwrap();
                old_mapper.map(&root.raw, &old).unwrap();
                let old_event = old_mapper.map(&decoded.raw, &old).unwrap();
                assert!(
                    matches!(old_event[0].payload, AgentEventPayload::Message { final_output, .. } if final_output == (phase != Some("commentary")))
                );
                assert!(
                    matches!(&old_event[1].payload, AgentEventPayload::ProviderExtension { provider_event, payload, .. } if provider_event == "async_questions" && payload.get("native").is_none())
                );
            }
        }
        let metadata = json!({"id":73,"method":"item/tool/requestUserInput","params":{"threadId":"root","turnId":"turn","itemId":"item","isBlocking":true,"questions":[{"id":"native-q","question":"Choice?"}]}});
        let decoded = provider.decode_native_frame(&frame_at(provider, 3, json!({"type":"input_requested","input_id":"host-waiter","prompt":"Choice?","provider_metadata":metadata}))).unwrap();
        let current = provider
            .project_provider_event(&decoded, &fixture_manifest(provider))
            .unwrap();
        assert!(
            matches!(&current.durable_events[0].payload, AgentEventPayload::InputRequested { input_id, provider_metadata:Some(value), .. } if input_id == "host-waiter" && value == &metadata)
        );
        for (count, expected) in [
            (1, AgentRunStatus::AwaitingInput),
            (0, AgentRunStatus::Running),
        ] {
            let event = provider
                .decode_native_frame(&frame_at(
                    provider,
                    4,
                    json!({"method":"lucky-vibe/question/status","params":{"pending":count}}),
                ))
                .unwrap();
            let result = provider
                .project_provider_event(&event, &fixture_manifest(provider))
                .unwrap();
            assert!(
                matches!(result.durable_events[0].payload, AgentEventPayload::LifecycleChanged { status } if status == expected)
            );
        }
    }

    #[test]
    fn codex_commentary_metadata_is_versioned() {
        let provider = DirectProvider::Codex;
        let frame = frame_at(
            provider,
            2,
            serde_json::json!({
                "method":"item/completed", "params":{"item":{
                    "type":"agentMessage", "id":"report", "text":"Working", "phase":"commentary"
                }}
            }),
        );
        let event = provider.decode_native_frame(&frame).unwrap();
        let mut manifest = fixture_manifest(provider);
        manifest.mapper_version = "codex-mapper-v9".into();
        assert_eq!(
            provider
                .project_provider_event(&event, &manifest)
                .unwrap()
                .durable_events
                .len(),
            1
        );
        manifest.mapper_version = "codex-mapper-v10".into();
        let projected = provider.project_provider_event(&event, &manifest).unwrap();
        assert_eq!(projected.durable_events.len(), 2);
        assert!(matches!(&projected.durable_events[1].payload,
            AgentEventPayload::ProviderExtension { provider_event, payload, .. }
                if provider_event == "agent_message_metadata" && payload["native"]["item"]["phase"] == "commentary"));
    }

    #[test]
    fn codex_async_questions_are_durable_nonblocking_and_preserve_v3_replay() {
        let provider = DirectProvider::Codex;
        let frame = frame_at(
            provider,
            2,
            serde_json::json!({
                "method": "item/completed", "params": {"threadId": "root", "item": {
                    "type": "agentMessage", "id": "question-message", "text": "I will continue checking.",
                    "phase": "commentary", "delivery":"async", "questions": [
                        {"title": "Which port?", "options": ["8443", "9443"]},
                        {"title": "Any constraints?", "options": null},
                        {"title": ""}
                    ]
                }}
            }),
        );
        let decoded = provider.decode_native_frame(&frame).unwrap();
        let manifest = fixture_manifest(provider);
        let projected = provider
            .project_provider_event(&decoded, &manifest)
            .unwrap();
        assert_eq!(projected.durable_events.len(), 2);
        assert!(projected.live_events.is_empty());
        assert!(matches!(&projected.durable_events[0].payload,
            AgentEventPayload::Message { message, final_output: false } if message.content == "I will continue checking."));
        let AgentEventPayload::ProviderExtension {
            provider_namespace,
            provider_event,
            payload,
        } = &projected.durable_events[1].payload
        else {
            panic!("missing questions")
        };
        assert_eq!(provider_namespace, "codex");
        assert_eq!(provider_event, "async_questions");
        assert_eq!(payload["schema_version"], 1);
        assert_eq!(payload["questions"].as_array().unwrap().len(), 2);
        assert_eq!(payload["questions"][1]["options"], serde_json::json!([]));
        assert_ne!(
            projected.durable_events[0].event_id,
            projected.durable_events[1].event_id
        );
        assert_eq!(
            projected.durable_events,
            provider
                .project_provider_event(&decoded, &manifest)
                .unwrap()
                .durable_events
        );
        let mut old = manifest.clone();
        old.mapper_version = provider.v3_mapper().versions().mapper_version;
        assert_eq!(
            provider
                .project_provider_event(&decoded, &old)
                .unwrap()
                .durable_events
                .len(),
            1
        );
        let mapper = provider.mapper();
        let started = frame_at(provider, 1, json!({"result":{"thread":{"id":"root"}}}));
        mapper
            .map(&mapper.decode(&started).unwrap(), &manifest)
            .unwrap();
        let raw = mapper.decode(&frame).unwrap();
        let replay = mapper.map(&raw, &manifest).unwrap();
        assert_eq!(replay.len(), 2);
        assert_eq!(replay[0].sequence, 2);
        assert_eq!(replay[1].sequence, 3);

        let mut child = decoded.raw.payload_json.clone().unwrap();
        child["params"]["threadId"] = json!("child");
        let child = frame_at(provider, 3, child);
        let replay = mapper
            .map(&mapper.decode(&child).unwrap(), &manifest)
            .unwrap();
        assert!(matches!(
            replay.as_slice(),
            [AgentEvent {
                payload: AgentEventPayload::AgentActivity { .. },
                ..
            }]
        ));
    }

    #[test]
    fn execution_states_preserve_cancellation_unknown_and_failure_without_changing_v5_replay() {
        let provider = DirectProvider::Codex;
        for (status, exit_code, expected) in [
            ("cancelled", None, AgentRuntimeToolStatus::Cancelled),
            ("canceled", None, AgentRuntimeToolStatus::Cancelled),
            ("CANCELLED", None, AgentRuntimeToolStatus::Cancelled),
            ("denied", None, AgentRuntimeToolStatus::Denied),
            ("newTerminalState", None, AgentRuntimeToolStatus::Unknown),
            ("in_progress", None, AgentRuntimeToolStatus::Running),
            ("completed", Some(1), AgentRuntimeToolStatus::Failed),
            ("completed", Some(0), AgentRuntimeToolStatus::Succeeded),
        ] {
            let decoded = provider
                .decode_native_frame(&frame(
                    provider,
                    serde_json::json!({
                        "method": "item/completed", "params": {"item": {
                            "type": "commandExecution", "id": "shell-1", "command": "example",
                            "status": status, "exitCode": exit_code
                        }}
                    }),
                ))
                .unwrap();
            let manifest = fixture_manifest(provider);
            let projected = provider
                .project_provider_event(&decoded, &manifest)
                .unwrap();
            assert!(matches!(&projected.durable_events[0].payload,
                AgentEventPayload::ToolCall {status, ..} if *status == expected));
            let old_mapper = provider.v5_mapper();
            let mut old_manifest = manifest.clone();
            old_manifest.mapper_version = old_mapper.versions().mapper_version;
            let old = provider
                .project_provider_event(&decoded, &old_manifest)
                .unwrap()
                .durable_events;
            let old_status = if matches!(
                status.to_ascii_lowercase().as_str(),
                "cancelled" | "canceled" | "denied"
            ) {
                AgentRuntimeToolStatus::Denied
            } else if status == "completed" {
                AgentRuntimeToolStatus::Succeeded
            } else {
                AgentRuntimeToolStatus::Running
            };
            assert!(matches!(&old[0].payload,
                AgentEventPayload::ToolCall {status, ..} if *status == old_status));
        }
    }

    #[test]
    fn mapper_versions_do_not_relabel_legacy_audit_bundles() {
        assert!(
            DirectProvider::Codex
                .v6_mapper()
                .versions()
                .mapper_version
                .ends_with("-v6")
        );
        for provider in DirectProvider::ALL {
            assert!(provider.mapper().versions().mapper_version.ends_with(
                if provider == DirectProvider::Codex {
                    "-v10"
                } else if provider == DirectProvider::ClaudeCode {
                    "-v9"
                } else {
                    "-v3"
                }
            ));
            assert!(
                provider
                    .v8_mapper()
                    .versions()
                    .mapper_version
                    .ends_with("-v8")
            );
            assert!(
                provider
                    .v4_mapper()
                    .versions()
                    .mapper_version
                    .ends_with("-v4")
            );
            assert!(
                provider
                    .v3_mapper()
                    .versions()
                    .mapper_version
                    .ends_with("-v3")
            );
            assert!(
                provider
                    .semantic_mapper()
                    .versions()
                    .mapper_version
                    .ends_with("-v2")
            );
            assert!(
                provider
                    .legacy_mapper()
                    .versions()
                    .mapper_version
                    .ends_with("-v1")
            );
        }
        let provider = DirectProvider::ClaudeCode;
        let legacy_only = frame(
            provider,
            serde_json::json!({"type":"system","subtype":"init"}),
        );
        assert!(provider.decode_native_frame(&legacy_only).is_err());
        let mapper = provider.semantic_mapper();
        let raw = mapper.decode(&legacy_only).unwrap();
        let mut manifest = fixture_manifest(provider);
        manifest.mapper_version = mapper.versions().mapper_version;
        assert!(mapper.map(&raw, &manifest).unwrap().is_empty());
    }

    #[test]
    fn non_codex_v3_replays_mixed_content_losslessly_without_rewriting_v2() {
        use serde_json::json;
        let provider = DirectProvider::ClaudeCode;
        let root = tempfile::tempdir().unwrap();
        let mut manifest = fixture_manifest(provider);
        manifest.mapper_version = provider.v3_mapper().versions().mapper_version;
        let mut writer = crate::runtime::NativeAuditWriter::create_in(
            root.path(),
            crate::runtime::NativeAuditMetadata {
                session_id: manifest.session_id,
                agent_run_id: manifest.agent_run_id,
                turn_id: manifest.turn_id,
                run_attempt_id: manifest.run_attempt_id,
                run_attempt_number: 1,
                provider_id: provider.id().into(),
                runtime_profile_id: "fixture".into(),
                workspace_path: root.path().display().to_string(),
                runtime_version: manifest.runtime_version.clone(),
                protocol_version: manifest.protocol_version.clone(),
                adapter_version: manifest.adapter_version.clone(),
                mapper_version: manifest.mapper_version.clone(),
                created_at: manifest.created_at,
            },
        )
        .unwrap();
        let frames = [
            json!({"type":"system","subtype":"init","session_id":"claude-fixture"}),
            json!({"type":"assistant","message":{"id":"msg-1","content":[
                {"type":"text","text":"hello "},
                {"type":"tool_use","id":"tool-1","name":"Read","input":{"path":"a"}},
                {"type":"text","text":"world"},
                {"type":"tool_use","id":"tool-2","name":"Read","input":{"path":"b"}}
            ]}}),
            json!({"type":"user","message":{"content":[
                {"type":"tool_result","tool_use_id":"tool-1","content":[{"type":"text","text":"file"}]},
                {"type":"tool_result","tool_use_id":"tool-2","is_error":true,"content":"not found"}
            ]}}),
            json!({"type":"system","subtype":"api_retry","attempt":1,"error":"overloaded","retry_delay_ms":500}),
            json!({"type":"result","is_error":false,"result":"success"}),
        ];
        for payload in &frames {
            writer
                .append_native_output(
                    NativeAuditChannel::Stdout,
                    "application/json",
                    Uuid::nil(),
                    &serde_json::to_vec(payload).unwrap(),
                )
                .unwrap();
        }
        let closed = writer.close().unwrap();
        let bundle = crate::runtime::AuditBundle::read(
            root.path()
                .join(&closed.manifest_relative_path)
                .parent()
                .unwrap(),
        )
        .unwrap();
        let mapper = provider.v3_mapper();
        let replay = bundle.replay(&mapper).unwrap();
        assert_eq!(replay.provider_events.len(), frames.len());
        assert!(
            replay
                .provider_events
                .iter()
                .zip(&frames)
                .all(|(event, raw)| event.payload_json.as_ref() == Some(raw))
        );
        assert_eq!(replay.agent_events.len(), 8);
        assert_eq!(replay.state.status, AgentRunStatus::Succeeded);
        assert_eq!(
            replay.state.projection_status,
            crate::runtime::ProjectionStatus::Current
        );
        assert!(
            replay.state.last_error.is_none(),
            "retry must not become a terminal error"
        );
        assert_eq!(
            replay
                .agent_events
                .iter()
                .map(|event| event.sequence)
                .collect::<Vec<_>>(),
            (1..=8).collect::<Vec<_>>()
        );
        assert_eq!(
            replay
                .agent_events
                .iter()
                .map(|event| event.event_id)
                .collect::<std::collections::HashSet<_>>()
                .len(),
            8
        );
        assert!(
            matches!(&replay.agent_events[1].payload, AgentEventPayload::Message { message, .. } if message.content == "hello world")
        );
        assert!(matches!(
            &replay.agent_events[4].payload,
            AgentEventPayload::ToolCall {
                status: AgentRuntimeToolStatus::Succeeded,
                ..
            }
        ));
        assert!(matches!(
            &replay.agent_events[5].payload,
            AgentEventPayload::ToolCall {
                status: AgentRuntimeToolStatus::Failed,
                ..
            }
        ));
        assert_eq!(
            bundle.replay(&mapper).unwrap().agent_events,
            replay.agent_events
        );

        let raw = &replay.provider_events[1];
        let mut old_manifest = manifest;
        old_manifest.mapper_version = provider.semantic_mapper().versions().mapper_version;
        let old = provider.semantic_mapper().map(raw, &old_manifest).unwrap();
        assert_eq!(old.len(), 1);
        assert_eq!(old[0].sequence, raw.sequence);
        assert!(
            matches!(&old[0].payload, AgentEventPayload::Message { message, .. } if message.content.is_empty())
        );
    }

    #[test]
    fn provider_native_nested_text_errors_and_tool_results_stay_at_adapter_boundary() {
        use serde_json::json;
        let provider = DirectProvider::ClaudeCode;
        let text = provider
            .decode_native_frame(&frame(
                provider,
                json!({"type":"assistant","content":[{"text":"first"},{"text":"second"}]}),
            ))
            .unwrap();
        assert!(
            matches!(text.typed, TypedProviderEvent::Message { content, .. } if content == "firstsecond")
        );
        let failed = provider.decode_native_frame(&frame(provider, json!({"type":"tool_result","tool_use_id":"tool-id","is_error":true,"content":[{"text":"details"}]}))).unwrap();
        assert!(
            matches!(failed.typed, TypedProviderEvent::ToolCall { id: Some(id), status: AgentRuntimeToolStatus::Failed, result: Some(Value::Array(_)), .. } if id == "tool-id")
        );
        let error = provider
            .decode_native_frame(&frame(
                provider,
                json!({"type":"protocol_error","error":{"message":"wire failed"}}),
            ))
            .unwrap();
        assert!(
            matches!(error.typed, TypedProviderEvent::Error(error) if error.kind == AgentRuntimeErrorKind::ProtocolFailed && error.message == "wire failed")
        );
    }
}
