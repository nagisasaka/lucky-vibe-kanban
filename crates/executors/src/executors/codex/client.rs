use std::{
    collections::{HashMap, VecDeque},
    io,
    path::PathBuf,
    sync::{
        Arc, Mutex as StdMutex, OnceLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use codex_app_server_protocol::{
    ClientInfo, ClientNotification, ClientRequest, CommandExecutionApprovalDecision,
    CommandExecutionRequestApprovalResponse, ConfigBatchWriteParams, ConfigEdit, ConfigReadParams,
    ConfigReadResponse, ConfigWriteResponse, CurrentTimeReadResponse,
    DynamicToolCallOutputContentItem, DynamicToolCallResponse, FileChangeApprovalDecision,
    FileChangeRequestApprovalResponse, GetAccountParams, GetAccountRateLimitsResponse,
    GetAccountResponse, InitializeCapabilities, InitializeParams, InitializeResponse,
    ItemCompletedNotification, JSONRPCError, JSONRPCNotification, JSONRPCRequest, JSONRPCResponse,
    ListMcpServerStatusParams, ListMcpServerStatusResponse, McpServerStatusDetail, ModelListParams,
    ModelListResponse, RequestId, ReviewStartParams, ReviewStartResponse, ReviewTarget,
    ServerRequest, SkillsListParams, SkillsListResponse, ThreadCompactStartParams,
    ThreadCompactStartResponse, ThreadGoalClearParams, ThreadGoalClearResponse,
    ThreadGoalGetParams, ThreadGoalGetResponse, ThreadGoalSetParams, ThreadGoalSetResponse,
    ThreadGoalStatus, ThreadInjectItemsParams, ThreadInjectItemsResponse, ThreadItem,
    ThreadReadParams, ThreadReadResponse, ThreadResumeParams, ThreadSettingsUpdateParams,
    ThreadSettingsUpdateResponse, ThreadStartParams, ThreadStartResponse,
    ToolRequestUserInputAnswer, ToolRequestUserInputQuestion, ToolRequestUserInputResponse,
    TurnInterruptParams, TurnStartParams, TurnStartResponse, TurnStatus, TurnSteerParams,
    TurnSteerResponse, UserInput,
};
use codex_protocol::{
    config_types::{CollaborationMode, ModeKind, Settings},
    openai_models::ReasoningEffort as ProtocolReasoningEffort,
};
use futures::TryFutureExt;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{self, Value};
use tokio::{
    io::{AsyncWrite, AsyncWriteExt, BufWriter},
    sync::Mutex,
};
use tokio_util::sync::CancellationToken;
use workspace_utils::approvals::{ApprovalStatus, QuestionAnswer, QuestionStatus};

use super::{
    goal_lifecycle::GoalLifecycle,
    jsonrpc::{JsonRpcCallbacks, JsonRpcControlFlow, JsonRpcPeer},
};
use crate::{
    approvals::{ExecutorApprovalError, ExecutorApprovalService},
    executors::{
        ExecutorControl, ExecutorError, ExecutorExitResult, codex::normalize_logs::Approval,
        provider_adapter::DirectControl,
    },
    profile::ExecutionMode,
};

mod mcp_approval;
pub(super) mod openwiki;

struct PendingQuestion {
    questions: Vec<ToolRequestUserInputQuestion>,
    cancel: CancellationToken,
    blocking: bool,
}

struct PendingPlan {
    item_id: String,
}

// Resume is a control operation, not a history importer. Decode only the
// required control fields; new display-only history variants must not prevent
// resuming a valid provider thread. The complete response remains in Audit.
#[derive(Debug, Deserialize)]
pub struct ResumedThread {
    pub thread: ResumedThreadIdentity,
    pub model: String,
    #[serde(rename = "reasoningEffort")]
    pub reasoning_effort: Option<ProtocolReasoningEffort>,
}

#[derive(Debug, Deserialize)]
pub struct ResumedThreadIdentity {
    pub id: String,
    #[serde(default)]
    pub path: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct CompletedTurnNotification {
    turn: CompletedTurn,
}

#[derive(Debug, Deserialize)]
struct CompletedTurn {
    id: String,
    status: TurnStatus,
    #[serde(default)]
    error: Option<Value>,
}

pub struct AppServerClient {
    additional_user_input: StdMutex<Option<String>>,
    resume_instructions: OnceLock<crate::instruction_delivery::ResumeInstructions>,
    rpc: OnceLock<JsonRpcPeer>,
    log_writer: LogWriter,
    approvals: Option<Arc<dyn ExecutorApprovalService>>,
    thread_id: Mutex<Option<String>>,
    turn_id: Arc<Mutex<Option<String>>>,
    pending_feedback: Mutex<VecDeque<String>>,
    pending_tool_approvals: Mutex<usize>,
    pending_questions: Mutex<HashMap<String, PendingQuestion>>,
    question_request_ids: StdMutex<std::collections::HashSet<String>>,
    child_completion: StdMutex<HashMap<String, (Option<String>, bool)>>,
    mcp_approvals: StdMutex<mcp_approval::State>,
    auto_approve: bool,
    plan_mode: AtomicBool,
    execution_mode: ExecutionMode,
    goal_token_budget: Option<i64>,
    goal_lifecycle: StdMutex<GoalLifecycle>,
    self_ref: Weak<AppServerClient>,
    resolved_model: OnceLock<String>,
    reasoning_effort: StdMutex<Option<ProtocolReasoningEffort>>,
    pending_plan: Mutex<Option<PendingPlan>>,
    cancel: CancellationToken,
}

impl std::fmt::Debug for AppServerClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AppServerClient")
            .finish_non_exhaustive()
    }
}

impl AppServerClient {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        log_writer: LogWriter,
        approvals: Option<Arc<dyn ExecutorApprovalService>>,
        auto_approve: bool,
        plan_mode: bool,
        execution_mode: ExecutionMode,
        goal_token_budget: Option<i64>,
        reasoning_effort: Option<ProtocolReasoningEffort>,
        cancel: CancellationToken,
    ) -> Arc<Self> {
        Arc::new_cyclic(|weak| Self {
            additional_user_input: StdMutex::new(None),
            resume_instructions: OnceLock::new(),
            rpc: OnceLock::new(),
            log_writer,
            approvals,
            auto_approve,
            plan_mode: AtomicBool::new(plan_mode),
            execution_mode: match execution_mode {
                ExecutionMode::PlanWithGoal => ExecutionMode::Plan,
                mode => mode,
            },
            goal_token_budget,
            goal_lifecycle: StdMutex::new(GoalLifecycle::default()),
            self_ref: weak.clone(),
            resolved_model: OnceLock::new(),
            reasoning_effort: StdMutex::new(reasoning_effort),
            pending_plan: Mutex::new(None),
            thread_id: Mutex::new(None),
            turn_id: Arc::new(Mutex::new(None)),
            pending_feedback: Mutex::new(VecDeque::new()),
            pending_tool_approvals: Mutex::new(0),
            pending_questions: Mutex::new(HashMap::new()),
            question_request_ids: StdMutex::new(Default::default()),
            child_completion: StdMutex::new(HashMap::new()),
            mcp_approvals: StdMutex::new(Default::default()),
            cancel,
        })
    }

    pub fn connect(&self, peer: JsonRpcPeer) {
        let _ = self.rpc.set(peer);
    }

    pub fn set_resume_instructions(
        &self,
        instructions: crate::instruction_delivery::ResumeInstructions,
    ) {
        let _ = self.resume_instructions.set(instructions);
    }

    pub fn set_additional_user_input(&self, content: Option<String>) {
        *self.additional_user_input.lock().unwrap() = content.filter(|text| !text.is_empty());
    }

    pub fn set_resolved_model(&self, model: String) {
        let _ = self.resolved_model.set(model);
    }

    fn adopt_thread_settings(&self, model: String, effort: Option<ProtocolReasoningEffort>) {
        // The app-server resolves user/project config, profiles and explicit
        // overrides. Keep its result, including an intentional default (None),
        // before constructing any collaboration mode or continuation. Our
        // initially absent override must not clear an inherited xhigh/max/etc.
        self.set_resolved_model(model);
        self.set_reasoning_effort(effort);
    }

    fn rpc(&self) -> &JsonRpcPeer {
        self.rpc.get().expect("Codex RPC peer not attached")
    }

    pub fn log_writer(&self) -> &LogWriter {
        &self.log_writer
    }

    pub fn execution_mode(&self) -> ExecutionMode {
        self.execution_mode
    }

    fn observes_goal_lifecycle(&self) -> bool {
        self.execution_mode == ExecutionMode::Goal
    }

    fn observe_goal_updated(&self, thread: &str, status: &str) -> Option<ExecutorExitResult> {
        if !self.observes_goal_lifecycle() {
            return None;
        }

        self.goal_lifecycle
            .lock()
            .unwrap()
            .observe(thread, status)
            .then_some(ExecutorExitResult::Success)
    }

    fn goal_keeps_run_alive(&self) -> bool {
        let state = self.goal_lifecycle.lock().unwrap();
        // A resumed thread may produce a turn before our Goal activation is
        // acknowledged. That turn cannot certify success of this launch.
        (self.execution_mode == ExecutionMode::Goal && state.is_observing()) || state.keep_alive()
    }

    pub async fn initialize(&self) -> Result<(), ExecutorError> {
        self.initialize_inner(true).await
    }

    pub(super) async fn initialize_passive(&self) -> Result<(), ExecutorError> {
        self.initialize_inner(false).await
    }

    async fn initialize_inner(&self, observe_version: bool) -> Result<(), ExecutorError> {
        let request = ClientRequest::Initialize {
            request_id: self.next_request_id(),
            params: InitializeParams {
                client_info: ClientInfo {
                    name: "vibe-codex-executor".to_string(),
                    title: None,
                    version: env!("CARGO_PKG_VERSION").to_string(),
                },
                capabilities: Some(InitializeCapabilities {
                    experimental_api: true,
                    ..Default::default()
                }),
            },
        };

        let response = self
            .send_request::<InitializeResponse>(request, "initialize")
            .await?;
        // `app-server` is a JSON-RPC integration boundary. The CLI version
        // reported in the initialize response is useful audit information,
        // but it is not a compatibility gate. Runtime compatibility is
        // established by the handshake and the methods/capabilities we use.
        if observe_version {
            observe_codex_version(&response.user_agent);
        }
        self.send_message(&ClientNotification::Initialized).await
    }

    pub async fn thread_start(
        &self,
        params: ThreadStartParams,
    ) -> Result<ThreadStartResponse, ExecutorError> {
        let mut delivery: Vec<_> = params
            .developer_instructions
            .as_ref()
            .map(|content| {
                crate::instruction_delivery::InstructionDelivery::new(
                    "thread/start.developerInstructions",
                    "developer",
                    "initial",
                    None,
                    content.clone(),
                )
            })
            .into_iter()
            .chain(params.base_instructions.as_ref().map(|content| {
                crate::instruction_delivery::InstructionDelivery::new(
                    "thread/start.baseInstructions",
                    "native_base_config",
                    "initial",
                    None,
                    content.clone(),
                )
            }))
            .collect();
        for delivery in &delivery {
            delivery.log(&self.log_writer).await?;
        }
        let request = ClientRequest::ThreadStart {
            request_id: self.next_request_id(),
            params,
        };
        let response: ThreadStartResponse = match self.send_request(request, "thread/start").await {
            Ok(response) => response,
            Err(error) => {
                for delivery in &mut delivery {
                    delivery.status = "unconfirmed".into();
                    delivery.log(&self.log_writer).await?;
                }
                return Err(error);
            }
        };
        for delivery in &mut delivery {
            delivery.status = "accepted".into();
            delivery.native_session_id = Some(response.thread.id.clone());
            delivery.log(&self.log_writer).await?;
        }
        if !delivery.is_empty()
            && let Some(context) = self.resume_instructions.get()
        {
            let _ = context.acknowledge(&response.thread.id);
        }
        self.adopt_thread_settings(response.model.clone(), response.reasoning_effort.clone());
        Ok(response)
    }

    pub async fn thread_resume(
        &self,
        params: ThreadResumeParams,
    ) -> Result<ResumedThread, ExecutorError> {
        // A Vibe follow-up continues the same native Codex conversation.
        // `thread/fork` would create another CLI-visible thread on every turn.
        let requested_thread_id = params.thread_id.clone();
        let developer_instructions = params.developer_instructions.clone();
        let context = self.resume_instructions.get();
        let reduce = context.is_some_and(|context| {
            context.allow_reduction && context.matches(&requested_thread_id)
        });
        // Invalidate before any uncertain write. Missing receipt means full fallback.
        if let Some(context) = context {
            context.invalidate(&requested_thread_id)?;
        }
        let mut settings_delivery: Vec<_> = developer_instructions
            .as_ref()
            .map(|content| {
                crate::instruction_delivery::InstructionDelivery::new(
                    "thread/resume.developerInstructions",
                    "developer",
                    "resume_settings",
                    Some(&requested_thread_id),
                    content.clone(),
                )
            })
            .into_iter()
            .chain(params.base_instructions.as_ref().map(|content| {
                crate::instruction_delivery::InstructionDelivery::new(
                    "thread/resume.baseInstructions",
                    "native_base_config",
                    "resume_settings",
                    Some(&requested_thread_id),
                    content.clone(),
                )
            }))
            .collect();
        for delivery in &settings_delivery {
            delivery.log(&self.log_writer).await?;
        }
        *self.thread_id.lock().await = Some(requested_thread_id.clone());
        let request = ClientRequest::ThreadResume {
            request_id: self.next_request_id(),
            params,
        };
        let response: ResumedThread = match self.send_request(request, "thread/resume").await {
            Ok(response) => response,
            Err(error) => {
                for delivery in &mut settings_delivery {
                    delivery.status = "unconfirmed".into();
                    delivery.log(&self.log_writer).await?;
                }
                return Err(error);
            }
        };
        ensure_resumed_thread_id(&requested_thread_id, &response.thread.id)?;
        for delivery in &mut settings_delivery {
            delivery.status = "accepted".into();
            delivery.log(&self.log_writer).await?;
        }
        self.adopt_thread_settings(response.model.clone(), response.reasoning_effort.clone());
        // Explicitly refresh current instructions before any continuation turn.
        // Native resume configuration alone is not evidence of model visibility.
        let injection = if reduce {
            context.map(|context| context.current.clone())
        } else {
            developer_instructions
        };
        if let Some(instructions) = injection.filter(|text| !text.trim().is_empty()) {
            let mut delivery = crate::instruction_delivery::InstructionDelivery::new(
                "thread/inject_items",
                "developer",
                if reduce {
                    "current_values"
                } else {
                    "full_fallback"
                },
                Some(&requested_thread_id),
                instructions.clone(),
            );
            delivery.log(&self.log_writer).await?;
            let request = ClientRequest::ThreadInjectItems {
                request_id: self.next_request_id(),
                params: ThreadInjectItemsParams {
                    thread_id: requested_thread_id,
                    items: vec![serde_json::json!({
                        "type":"message", "role":"developer",
                        "content":[{"type":"input_text","text":instructions}]
                    })],
                },
            };
            let result: Result<ThreadInjectItemsResponse, _> =
                self.send_request(request, "thread/inject_items").await;
            delivery.status = if result.is_ok() {
                "accepted"
            } else {
                "unconfirmed"
            }
            .into();
            delivery.log(&self.log_writer).await?;
            result?;
            if let Some(context) = context {
                let _ = context.acknowledge(&response.thread.id);
            }
        }
        Ok(response)
    }

    pub async fn turn_start_with_mode(
        &self,
        thread_id: String,
        input: Vec<UserInput>,
        collaboration_mode: Option<CollaborationMode>,
    ) -> Result<TurnStartResponse, ExecutorError> {
        let mut additions = self
            .additional_user_input
            .lock()
            .unwrap()
            .take()
            .unwrap_or_default();
        for item in &input {
            if matches!(item, UserInput::Skill { .. }) {
                additions.push_str(&format!("\n{}", serde_json::to_string(item)?));
            }
        }
        let mut delivery = (!additions.is_empty()).then(|| {
            crate::instruction_delivery::InstructionDelivery::new(
                "turn/start.input",
                "user",
                "profile_append_or_skill_reference",
                Some(&thread_id),
                additions,
            )
        });
        if let Some(delivery) = &delivery {
            delivery.log(&self.log_writer).await?;
        }
        let effort = self.current_reasoning_effort();
        let request = ClientRequest::TurnStart {
            request_id: self.next_request_id(),
            params: build_turn_start_params(thread_id, input, collaboration_mode, effort),
        };
        let result: Result<TurnStartResponse, _> = self.send_request(request, "turn/start").await;
        if let Some(delivery) = &mut delivery {
            delivery.status = if result.is_ok() {
                "accepted"
            } else {
                "unconfirmed"
            }
            .into();
            delivery.log(&self.log_writer).await?;
        }
        let response = result?;
        *self.turn_id.lock().await = Some(response.turn.id.clone());
        Ok(response)
    }

    pub async fn send_direct_control(
        &self,
        control: DirectControl,
    ) -> Result<Vec<u8>, ExecutorError> {
        match control {
            DirectControl::Cancel => {
                let thread_id = self.thread_id.lock().await.clone().ok_or_else(|| {
                    ExecutorError::Io(io::Error::other("Codex has no active thread"))
                })?;
                let turn_id = self.turn_id.lock().await.clone().ok_or_else(|| {
                    ExecutorError::Io(io::Error::other("Codex has no active turn"))
                })?;
                let request = ClientRequest::TurnInterrupt {
                    request_id: self.next_request_id(),
                    params: TurnInterruptParams { thread_id, turn_id },
                };
                // Cancellation is authoritative at the host boundary.  The
                // interrupt frame only needs to be written successfully. The
                // process host allows a bounded cleanup grace before killing
                // the process; an app-server acknowledgement is not required.
                self.rpc().send_with_raw(&request).await
            }
            DirectControl::Steer { text } => {
                let thread_id = self.thread_id.lock().await.clone().ok_or_else(|| {
                    ExecutorError::Io(io::Error::other("Codex has no active thread"))
                })?;
                let expected_turn_id = self.turn_id.lock().await.clone();
                let Some(expected_turn_id) = expected_turn_id else {
                    if !self.goal_lifecycle.lock().unwrap().is_blocked(&thread_id) {
                        return Err(ExecutorError::Io(io::Error::other(
                            "Codex has no active turn",
                        )));
                    }
                    // A blocked managed Goal keeps this host and Run alive after
                    // its turn has ended. Start a turn in that same thread; do
                    // not create a follow-up Run or silently reactivate other Goals.
                    let request = ClientRequest::TurnStart {
                        request_id: self.next_request_id(),
                        params: build_turn_start_params(
                            thread_id,
                            vec![UserInput::Text {
                                text,
                                text_elements: vec![],
                            }],
                            None,
                            self.current_reasoning_effort(),
                        ),
                    };
                    let (response, raw) = self
                        .rpc()
                        .request_with_raw::<TurnStartResponse, _>(
                            request_id(&request),
                            &request,
                            "turn/start",
                            self.cancel.clone(),
                        )
                        .await?;
                    *self.turn_id.lock().await = Some(response.turn.id);
                    return Ok(raw);
                };
                let request = ClientRequest::TurnSteer {
                    request_id: self.next_request_id(),
                    params: TurnSteerParams {
                        thread_id,
                        client_user_message_id: None,
                        input: vec![UserInput::Text {
                            text,
                            text_elements: vec![],
                        }],
                        responsesapi_client_metadata: None,
                        additional_context: None,
                        expected_turn_id,
                    },
                };
                let (_, raw) = self
                    .rpc()
                    .request_with_raw::<TurnSteerResponse, _>(
                        request_id(&request),
                        &request,
                        "turn/steer",
                        self.cancel.clone(),
                    )
                    .await?;
                Ok(raw)
            }
            DirectControl::UpdatePlanGoalDraft { .. } => Err(ExecutorError::Io(io::Error::new(
                io::ErrorKind::Unsupported,
                "Plan with Goal has been retired. Use Plan or create a Goal explicitly.",
            ))),
            DirectControl::GoalUpdate {
                objective,
                status,
                token_budget,
            } => {
                let thread_id = self.thread_id.lock().await.clone().ok_or_else(|| {
                    ExecutorError::Io(io::Error::other("Codex has no active thread"))
                })?;
                let status = status.map(|status| match status {
                    crate::runtime::AgentGoalStatus::Active => ThreadGoalStatus::Active,
                    crate::runtime::AgentGoalStatus::Paused => ThreadGoalStatus::Paused,
                    crate::runtime::AgentGoalStatus::Blocked => ThreadGoalStatus::Blocked,
                    crate::runtime::AgentGoalStatus::UsageLimited => ThreadGoalStatus::UsageLimited,
                    crate::runtime::AgentGoalStatus::BudgetLimited => {
                        ThreadGoalStatus::BudgetLimited
                    }
                    crate::runtime::AgentGoalStatus::Complete => ThreadGoalStatus::Complete,
                });
                let request = ClientRequest::ThreadGoalSet {
                    request_id: self.next_request_id(),
                    params: ThreadGoalSetParams {
                        thread_id,
                        objective,
                        status,
                        token_budget,
                    },
                };
                let (_, raw) = self
                    .rpc()
                    .request_with_raw::<ThreadGoalSetResponse, _>(
                        request_id(&request),
                        &request,
                        "thread/goal/set",
                        self.cancel.clone(),
                    )
                    .await?;
                Ok(raw)
            }
            DirectControl::GoalClear => {
                let thread_id = self.thread_id.lock().await.clone().ok_or_else(|| {
                    ExecutorError::Io(io::Error::other("Codex has no active thread"))
                })?;
                let request = ClientRequest::ThreadGoalClear {
                    request_id: self.next_request_id(),
                    params: ThreadGoalClearParams { thread_id },
                };
                let (_, raw) = self
                    .rpc()
                    .request_with_raw::<ThreadGoalClearResponse, _>(
                        request_id(&request),
                        &request,
                        "thread/goal/clear",
                        self.cancel.clone(),
                    )
                    .await?;
                Ok(raw)
            }
            DirectControl::Approve {
                request_id,
                approved,
                reason,
            } => {
                self.approvals
                    .as_ref()
                    .ok_or(ExecutorApprovalError::ServiceUnavailable)?
                    .resolve_tool_approval(&request_id, approved, reason.clone())
                    .await?;
                Ok(super::command_adapter::encode_control(
                    DirectControl::Approve {
                        request_id,
                        approved,
                        reason,
                    },
                )?)
            }
            DirectControl::Input { request_id, text } => {
                let pending = self.pending_questions.lock().await;
                let question = pending
                    .get(&request_id)
                    .filter(|q| !q.cancel.is_cancelled())
                    .ok_or_else(|| {
                        ExecutorApprovalError::request_failed(
                            "question is stale or belongs to another attempt",
                        )
                    })?;
                let answers = parse_question_answers(&text, &question.questions)?;
                self.approvals
                    .as_ref()
                    .ok_or(ExecutorApprovalError::ServiceUnavailable)?
                    .resolve_question_answer(&request_id, answers)
                    .await?;
                Ok(super::command_adapter::encode_control(
                    DirectControl::Input { request_id, text },
                )?)
            }
        }
    }

    fn collaboration_mode_with_reasoning(
        &self,
        mode: ModeKind,
        reasoning_effort: Option<ProtocolReasoningEffort>,
    ) -> Result<CollaborationMode, ExecutorError> {
        let model = self.resolved_model.get().cloned().ok_or_else(|| {
            tracing::error!(
                "collaboration_mode_with_reasoning called before resolved_model was set"
            );
            ExecutorError::Io(io::Error::other(
                "resolved model not available for collaboration mode",
            ))
        })?;
        Ok(CollaborationMode {
            mode,
            settings: Settings {
                model,
                reasoning_effort,
                developer_instructions: None,
            },
        })
    }

    fn collaboration_mode(&self, mode: ModeKind) -> Result<CollaborationMode, ExecutorError> {
        self.collaboration_mode_with_reasoning(mode, self.current_reasoning_effort())
    }

    pub fn initial_collaboration_mode(&self) -> Result<CollaborationMode, ExecutorError> {
        if self.plan_mode.load(Ordering::SeqCst) {
            self.collaboration_mode(ModeKind::Plan)
        } else {
            self.collaboration_mode(ModeKind::Default)
        }
    }

    fn current_reasoning_effort(&self) -> Option<ProtocolReasoningEffort> {
        match self.reasoning_effort.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => {
                tracing::error!("Codex reasoning effort state was poisoned");
                poisoned.into_inner().clone()
            }
        }
    }

    fn set_reasoning_effort(&self, effort: Option<ProtocolReasoningEffort>) {
        match self.reasoning_effort.lock() {
            Ok(mut guard) => {
                *guard = effort;
            }
            Err(poisoned) => {
                tracing::error!("Codex reasoning effort state was poisoned");
                *poisoned.into_inner() = effort;
            }
        }
    }

    pub async fn get_account(&self) -> Result<GetAccountResponse, ExecutorError> {
        let request = ClientRequest::GetAccount {
            request_id: self.next_request_id(),
            params: GetAccountParams {
                refresh_token: false,
            },
        };
        self.send_request(request, "account/read").await
    }

    pub async fn start_review(
        &self,
        thread_id: String,
        target: ReviewTarget,
    ) -> Result<ReviewStartResponse, ExecutorError> {
        let request = ClientRequest::ReviewStart {
            request_id: self.next_request_id(),
            params: ReviewStartParams {
                thread_id,
                target,
                delivery: None,
            },
        };
        self.send_request(request, "reviewStart").await
    }

    pub async fn list_mcp_server_status(
        &self,
        cursor: Option<String>,
    ) -> Result<ListMcpServerStatusResponse, ExecutorError> {
        let thread_id = self.thread_id.lock().await.clone();
        let request = ClientRequest::McpServerStatusList {
            request_id: self.next_request_id(),
            params: ListMcpServerStatusParams {
                cursor,
                limit: None,
                detail: Some(McpServerStatusDetail::ToolsAndAuthOnly),
                thread_id,
            },
        };
        self.send_request(request, "mcpServerStatus/list").await
    }

    /// This endpoint is process-local and non-persistent. Configure each isolated
    /// execution/discovery process before starting or resuming its thread.
    pub async fn set_skill_extra_roots(&self, roots: Vec<PathBuf>) -> Result<(), ExecutorError> {
        if roots.is_empty() {
            return Ok(());
        }
        let id = self.next_request_id();
        let request = serde_json::json!({"id": id, "method":"skills/extraRoots/set", "params":{"extraRoots":roots}});
        let _: serde_json::Value = self
            .rpc()
            .request(id, &request, "skills/extraRoots/set", self.cancel.clone())
            .await?;
        Ok(())
    }

    pub async fn skills_list(&self, cwd: PathBuf) -> Result<SkillsListResponse, ExecutorError> {
        let request = ClientRequest::SkillsList {
            request_id: self.next_request_id(),
            params: SkillsListParams {
                cwds: vec![cwd],
                force_reload: false,
            },
        };
        self.send_request(request, "skills/list").await
    }

    pub async fn model_list(&self) -> Result<ModelListResponse, ExecutorError> {
        let request = ClientRequest::ModelList {
            request_id: self.next_request_id(),
            params: ModelListParams::default(),
        };
        self.send_request(request, "model/list").await
    }

    pub async fn thread_compact_start(
        &self,
        thread_id: String,
    ) -> Result<ThreadCompactStartResponse, ExecutorError> {
        let request = ClientRequest::ThreadCompactStart {
            request_id: self.next_request_id(),
            params: ThreadCompactStartParams { thread_id },
        };
        self.send_request(request, "thread/compact/start").await
    }

    pub async fn thread_read(
        &self,
        thread_id: String,
    ) -> Result<ThreadReadResponse, ExecutorError> {
        let request = ClientRequest::ThreadRead {
            request_id: self.next_request_id(),
            params: ThreadReadParams {
                thread_id,
                include_turns: false,
            },
        };
        self.send_request(request, "thread/read").await
    }

    pub async fn thread_goal_set(
        &self,
        params: ThreadGoalSetParams,
    ) -> Result<ThreadGoalSetResponse, ExecutorError> {
        if let Some(objective) = params.objective.as_deref() {
            super::validate_goal_objective(objective)?;
        }
        let request = ClientRequest::ThreadGoalSet {
            request_id: self.next_request_id(),
            params,
        };
        self.send_request(request, "thread/goal/set").await
    }

    pub async fn start_goal(
        &self,
        thread_id: String,
        objective: String,
    ) -> Result<ThreadGoalSetResponse, ExecutorError> {
        self.activate_goal(ThreadGoalSetParams {
            thread_id,
            objective: Some(objective),
            status: Some(ThreadGoalStatus::Active),
            token_budget: Some(self.goal_token_budget),
        })
        .await
    }

    pub async fn thread_goal_get(
        &self,
        thread_id: String,
    ) -> Result<ThreadGoalGetResponse, ExecutorError> {
        let request = ClientRequest::ThreadGoalGet {
            request_id: self.next_request_id(),
            params: ThreadGoalGetParams { thread_id },
        };
        self.send_request(request, "thread/goal/get").await
    }

    pub async fn resume_goal(
        &self,
        thread_id: String,
    ) -> Result<ThreadGoalSetResponse, ExecutorError> {
        // The UI holds a historical snapshot; the provider owns the current goal.
        let current = self.thread_goal_get(thread_id.clone()).await?;
        let params = goal_resume_params(thread_id, current.goal.as_ref().map(|goal| &goal.status))?;
        self.activate_goal(params).await
    }

    async fn activate_goal(
        &self,
        params: ThreadGoalSetParams,
    ) -> Result<ThreadGoalSetResponse, ExecutorError> {
        if let Some(objective) = params.objective.as_deref() {
            super::validate_goal_objective(objective)?;
        }
        let id = self.next_request_id();
        self.goal_lifecycle
            .lock()
            .unwrap()
            .begin(id.clone(), params.thread_id.clone());
        let result = self
            .send_request(
                ClientRequest::ThreadGoalSet {
                    request_id: id.clone(),
                    params,
                },
                "thread/goal/set",
            )
            .await;
        if result.is_err() {
            self.goal_lifecycle.lock().unwrap().fail(&id);
        }
        result
    }

    pub async fn thread_goal_clear(
        &self,
        thread_id: String,
    ) -> Result<ThreadGoalClearResponse, ExecutorError> {
        let request = ClientRequest::ThreadGoalClear {
            request_id: self.next_request_id(),
            params: ThreadGoalClearParams { thread_id },
        };
        self.send_request(request, "thread/goal/clear").await
    }

    pub async fn thread_settings_update(
        &self,
        params: ThreadSettingsUpdateParams,
    ) -> Result<ThreadSettingsUpdateResponse, ExecutorError> {
        let reasoning_update = reasoning_update_from_thread_settings(&params);
        let request = ClientRequest::ThreadSettingsUpdate {
            request_id: self.next_request_id(),
            params,
        };
        let response = self.send_request(request, "thread/settings/update").await?;
        if let ReasoningEffortUpdate::Set(effort) = reasoning_update {
            self.set_reasoning_effort(effort);
        }
        Ok(response)
    }

    pub fn build_reasoning_thread_settings_update_params(
        &self,
        thread_id: String,
        effort: Option<ProtocolReasoningEffort>,
    ) -> Result<ThreadSettingsUpdateParams, ExecutorError> {
        let mode = if self.plan_mode.load(Ordering::SeqCst) {
            ModeKind::Plan
        } else {
            ModeKind::Default
        };
        let collaboration_mode = self.collaboration_mode_with_reasoning(mode, effort.clone())?;
        Ok(build_thread_settings_update_params(
            thread_id,
            effort,
            Some(collaboration_mode),
        ))
    }

    pub async fn config_batch_write(
        &self,
        edits: Vec<ConfigEdit>,
    ) -> Result<ConfigWriteResponse, ExecutorError> {
        let request = ClientRequest::ConfigBatchWrite {
            request_id: self.next_request_id(),
            params: ConfigBatchWriteParams {
                edits,
                file_path: None,
                expected_version: None,
                reload_user_config: false,
            },
        };
        self.send_request(request, "config/batchWrite").await
    }

    pub async fn config_read(
        &self,
        cwd: Option<String>,
    ) -> Result<ConfigReadResponse, ExecutorError> {
        let request = ClientRequest::ConfigRead {
            request_id: self.next_request_id(),
            params: ConfigReadParams {
                include_layers: false,
                cwd,
            },
        };
        self.send_request(request, "config/read").await
    }

    pub async fn get_account_rate_limits(
        &self,
    ) -> Result<GetAccountRateLimitsResponse, ExecutorError> {
        let request = ClientRequest::GetAccountRateLimits {
            request_id: self.next_request_id(),
            params: None,
        };
        self.send_request(request, "account/rateLimits/read").await
    }

    /// Minimal compatibility bridge for newer account RPCs. Typed response
    /// projections live in account_read; ordinary executor RPCs remain pinned.
    pub(super) async fn account_read_rpc<R>(
        &self,
        method: &'static str,
        params: Value,
    ) -> Result<R, ExecutorError>
    where
        R: DeserializeOwned + std::fmt::Debug,
    {
        let id = self.next_request_id();
        let request = JSONRPCRequest {
            id: id.clone(),
            trace: None,
            method: method.into(),
            params: Some(params),
        };
        self.rpc()
            .request_with_raw_timeout(
                id,
                &request,
                method,
                self.cancel.clone(),
                Duration::from_secs(5),
            )
            .await
            .map(|(response, _)| response)
    }

    async fn handle_server_request(
        &self,
        peer: &JsonRpcPeer,
        request: ServerRequest,
        original_request: Value,
    ) -> Result<(), ExecutorError> {
        match request {
            ServerRequest::FileChangeRequestApproval { request_id, params } => {
                let call_id = params.item_id.clone();
                let status = self
                    .request_tool_approval("edit", "codex.apply_patch", &call_id)
                    .await
                    .inspect_err(|err| {
                        if !matches!(
                            err,
                            ExecutorError::ExecutorApprovalError(ExecutorApprovalError::Cancelled)
                        ) {
                            tracing::error!(
                                "Codex file_change approval failed for item_id={}: {err}",
                                call_id
                            );
                        }
                    })?;
                self.log_writer
                    .log_raw(
                        &Approval::approval_response(
                            call_id,
                            "codex.apply_patch".to_string(),
                            status.clone(),
                        )
                        .raw(),
                    )
                    .await?;
                let (decision, feedback) = self.file_change_decision(&status);
                let response = FileChangeRequestApprovalResponse { decision };
                self.send_tool_approval_response(peer, request_id, response)
                    .await?;
                if let Some(message) = feedback {
                    tracing::debug!("queueing file change denial feedback: {message}");
                    self.enqueue_feedback(message).await;
                }
                Ok(())
            }
            ServerRequest::CommandExecutionRequestApproval { request_id, params } => {
                let call_id = params.item_id.clone();
                let status = self
                    .request_tool_approval("bash", "codex.exec_command", &call_id)
                    .await
                    .inspect_err(|err| {
                        if !matches!(
                            err,
                            ExecutorError::ExecutorApprovalError(ExecutorApprovalError::Cancelled)
                        ) {
                            tracing::error!(
                                "Codex command_execution approval failed for item_id={}: {err}",
                                call_id
                            );
                        }
                    })?;
                self.log_writer
                    .log_raw(
                        &Approval::approval_response(
                            call_id,
                            "codex.exec_command".to_string(),
                            status.clone(),
                        )
                        .raw(),
                    )
                    .await?;
                let (decision, feedback) = self.command_execution_decision(&status);
                let response = CommandExecutionRequestApprovalResponse { decision };
                self.send_tool_approval_response(peer, request_id, response)
                    .await?;
                if let Some(message) = feedback {
                    tracing::debug!("queueing exec denial feedback: {message}");
                    self.enqueue_feedback(message).await;
                }
                Ok(())
            }
            ServerRequest::ToolRequestUserInput { request_id, params } => {
                let call_id = params.item_id.clone();
                let status = self
                    .request_question_answer(
                        &params.questions,
                        original_request,
                        params.auto_resolution_ms.map(Duration::from_millis),
                    )
                    .await
                    .inspect_err(|err| {
                        if !matches!(
                            err,
                            ExecutorError::ExecutorApprovalError(ExecutorApprovalError::Cancelled)
                        ) {
                            tracing::error!(
                                "Codex question approval failed for call_id={}: {err}",
                                call_id
                            );
                        }
                    });
                let status = match status {
                    Ok(status) => status,
                    Err(ExecutorError::ExecutorApprovalError(ExecutorApprovalError::Cancelled)) => {
                        QuestionStatus::TimedOut
                    }
                    Err(error) => return Err(error),
                };
                self.log_writer
                    .log_raw(&Approval::question_response(call_id.clone(), status.clone()).raw())
                    .await?;
                let response = match &status {
                    QuestionStatus::Answered { answers } => {
                        let answers_map: HashMap<String, Vec<String>> = answers
                            .iter()
                            .map(|qa| (qa.question.clone(), qa.answer.clone()))
                            .collect();
                        answers_to_codex_format(&params.questions, &answers_map)
                    }
                    _ => ToolRequestUserInputResponse {
                        answers: HashMap::new(),
                    },
                };
                send_server_response(peer, request_id, response).await?;
                Ok(())
            }
            ServerRequest::CurrentTimeRead { request_id, .. } => {
                send_server_response(
                    peer,
                    request_id,
                    CurrentTimeReadResponse {
                        current_time_at: chrono::Utc::now().timestamp(),
                    },
                )
                .await
            }
            ServerRequest::McpServerElicitationRequest { request_id, params } => {
                self.handle_mcp_approval(peer, request_id, params).await
            }
            ServerRequest::DynamicToolCall { request_id, params } => {
                tracing::warn!(
                    "received unsupported dynamic tool call: tool={} call_id={}",
                    params.tool,
                    params.call_id
                );
                let response = DynamicToolCallResponse {
                    content_items: vec![DynamicToolCallOutputContentItem::InputText {
                        text: format!(
                            "Dynamic tool '{}' is not supported by this client.",
                            params.tool
                        ),
                    }],
                    success: false,
                };
                send_server_response(peer, request_id, response).await?;
                Ok(())
            }
            ServerRequest::ChatgptAuthTokensRefresh { .. }
            | ServerRequest::AttestationGenerate { .. }
            | ServerRequest::PermissionsRequestApproval { .. } => {
                tracing::warn!("received unsupported Codex server request");
                reject_server_request(peer, request.id().clone()).await
            }
            ServerRequest::ApplyPatchApproval { .. }
            | ServerRequest::ExecCommandApproval { .. } => {
                tracing::error!(
                    "received deprecated v1 server request (session may have been started with legacy API): {:?}",
                    request
                );
                Err(ExecutorApprovalError::RequestFailed(
                    "deprecated v1 server request".to_string(),
                )
                .into())
            }
        }
    }

    async fn send_tool_approval_response<T: Serialize>(
        &self,
        peer: &JsonRpcPeer,
        request_id: RequestId,
        response: T,
    ) -> Result<(), ExecutorError> {
        let payload = JSONRPCResponse {
            id: request_id,
            result: serde_json::to_value(response)?,
        };
        // Retain the original native ID and exact decision next to the request.
        self.log_writer
            .log_raw(
                &serde_json::json!({
                    "type": "approval_protocol_response", "response": payload,
                })
                .to_string(),
            )
            .await?;
        peer.send(&payload).await
    }

    async fn request_tool_approval(
        &self,
        tool_name: &str,
        display_tool_name: &str,
        tool_call_id: &str,
    ) -> Result<ApprovalStatus, ExecutorError> {
        if self.auto_approve {
            return Ok(ApprovalStatus::Approved);
        }
        let approval_service = self
            .approvals
            .as_ref()
            .ok_or(ExecutorApprovalError::ServiceUnavailable)?;

        let approval_id = approval_service
            .create_tool_approval(tool_name)
            .or_else(|err| async {
                self.handle_approval_error(display_tool_name, tool_call_id)
                    .await;
                Err(err)
            })
            .await?;

        let _ = self
            .log_writer
            .log_raw(
                &Approval::approval_requested(
                    tool_call_id.to_string(),
                    display_tool_name.to_string(),
                    approval_id.clone(),
                )
                .raw(),
            )
            .await;

        {
            let mut pending = self.pending_tool_approvals.lock().await;
            *pending += 1;
            self.log_writer
                .log_raw(
                    &serde_json::json!({
                        "type": "approval_requested", "approval_id": approval_id,
                        "tool_call_id": tool_call_id, "tool_name": display_tool_name,
                    })
                    .to_string(),
                )
                .await?;

            self.log_tool_approval_count(*pending).await?;
        }

        let result = approval_service
            .wait_tool_approval(&approval_id, self.cancel.clone())
            .or_else(|err| async {
                self.handle_approval_error(display_tool_name, tool_call_id)
                    .await;
                Err(err)
            })
            .await
            .map_err(ExecutorError::from);
        let (approved, reason) = match &result {
            Ok(ApprovalStatus::Approved) => (true, None),
            Ok(ApprovalStatus::Denied { reason }) => (false, reason.clone()),
            Ok(_) => (false, Some("Approval timed out".to_string())),
            Err(error) => (false, Some(error.to_string())),
        };
        {
            let mut pending = self.pending_tool_approvals.lock().await;
            *pending -= 1;
            self.log_writer
                .log_raw(
                    &serde_json::json!({
                        "type": "approval_resolved", "approval_id": approval_id,
                        "approved": approved, "reason": reason,
                    })
                    .to_string(),
                )
                .await?;
            self.log_tool_approval_count(*pending).await?;
        }
        result
    }

    async fn log_tool_approval_count(&self, pending: usize) -> Result<(), ExecutorError> {
        let question_guard = self.pending_questions.lock().await;
        let questions = question_guard
            .values()
            .filter(|q| q.blocking && !q.cancel.is_cancelled())
            .count();
        self.log_writer
            .log_raw(
                &serde_json::json!({
                    "method": "lucky-vibe/approval/status", "params": { "pending": pending, "questionPending":questions },
                })
                .to_string(),
            )
            .await
    }

    async fn handle_approval_error(&self, display_tool_name: &str, tool_call_id: &str) {
        let _ = self
            .log_writer
            .log_raw(
                &Approval::approval_response(
                    tool_call_id.to_string(),
                    display_tool_name.to_string(),
                    ApprovalStatus::TimedOut,
                )
                .raw(),
            )
            .await;
    }

    async fn request_question_answer(
        &self,
        questions: &[ToolRequestUserInputQuestion],
        original_request: Value,
        timeout: Option<Duration>,
    ) -> Result<QuestionStatus, ExecutorError> {
        // Serialize registration against turn completion. A late request must
        // never survive the turn which owns its original native request ID.
        let turn = self.turn_id.lock().await;
        if self.thread_id.lock().await.as_deref()
            != original_request
                .pointer("/params/threadId")
                .and_then(Value::as_str)
            || turn.as_deref()
                != original_request
                    .pointer("/params/turnId")
                    .and_then(Value::as_str)
            || turn.is_none()
        {
            // Reply only to this stale native request. It cannot create a UI
            // question or terminate the newer active turn.
            return Ok(QuestionStatus::TimedOut);
        }
        if questions.is_empty() {
            return Err(
                ExecutorApprovalError::request_failed("empty native question request").into(),
            );
        }
        // Missing isBlocking retains the legacy server-request contract. Only
        // explicit false suppresses the waiting lifecycle; never infer a mode.
        let blocking = match original_request.pointer("/params/isBlocking") {
            None => true,
            Some(Value::Bool(blocking)) => *blocking,
            Some(_) => {
                return Err(ExecutorApprovalError::request_failed(
                    "invalid native isBlocking field",
                )
                .into());
            }
        };
        let service = self
            .approvals
            .as_ref()
            .ok_or(ExecutorApprovalError::ServiceUnavailable)?;
        let id = service
            .create_question_approval_with_timeout("question", questions.len(), timeout)
            .await?;
        let cancel = self.cancel.child_token();
        self.pending_questions.lock().await.insert(
            id.clone(),
            PendingQuestion {
                questions: questions.to_vec(),
                cancel: cancel.clone(),
                blocking,
            },
        );
        drop(turn);
        let prompt = questions
            .iter()
            .map(|q| q.question.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let result = async {
            self.log_writer
                .log_raw(
                    &serde_json::json!({
                        "type":"input_requested", "input_id":id, "prompt":prompt,
                        "provider_metadata":original_request,
                    })
                    .to_string(),
                )
                .await?;
            self.log_question_count().await?;
            service
                .wait_question_answer(&id, cancel.clone())
                .await
                .map_err(ExecutorError::from)
        }
        .await;
        self.pending_questions.lock().await.remove(&id);
        // Even log/transport failure must release the host-owned waiter.
        if result.is_err() {
            cancel.cancel();
            let _ = service.wait_question_answer(&id, cancel).await;
        }
        self.log_writer
            .log_raw(
                &serde_json::json!({
                    "type":"input_resolved", "input_id":id,
                    "answered":matches!(&result, Ok(QuestionStatus::Answered { .. })),
                })
                .to_string(),
            )
            .await?;
        self.log_question_count().await?;
        result
    }

    async fn log_question_count(&self) -> Result<(), ExecutorError> {
        // Both status publishers take tool -> question locks and keep them
        // through emission, so a concurrent completion cannot publish a stale
        // Running after another blocking request has registered.
        let tools = self.pending_tool_approvals.lock().await;
        let questions = self.pending_questions.lock().await;
        let pending = questions
            .values()
            .filter(|q| q.blocking && !q.cancel.is_cancelled())
            .count();
        self.log_writer
            .log_raw(
                &serde_json::json!({
                    "method":"lucky-vibe/question/status", "params":{"pending":pending,"toolPending":*tools},
                })
                .to_string(),
            )
            .await
    }

    async fn handle_plan_completed(&self, plan: PendingPlan) -> Result<bool, ExecutorError> {
        let approval_service = self
            .approvals
            .as_ref()
            .ok_or(ExecutorApprovalError::ServiceUnavailable)?;

        let approval_id = approval_service
            .create_tool_approval("plan")
            .or_else(|err| async {
                self.handle_approval_error("codex.plan", &plan.item_id)
                    .await;
                Err(err)
            })
            .await?;

        let _ = self
            .log_writer
            .log_raw(
                &Approval::approval_requested(
                    plan.item_id.clone(),
                    "codex.plan".to_string(),
                    approval_id.clone(),
                )
                .raw(),
            )
            .await;

        let status = approval_service
            .wait_tool_approval(&approval_id, self.cancel.clone())
            .or_else(|err| async {
                self.handle_approval_error("codex.plan", &plan.item_id)
                    .await;
                Err(err)
            })
            .await
            .map_err(ExecutorError::from)?;

        self.log_writer
            .log_raw(
                &Approval::approval_response(
                    plan.item_id,
                    "codex.plan".to_string(),
                    status.clone(),
                )
                .raw(),
            )
            .await?;

        let Some(thread_id) = self.thread_id.lock().await.clone() else {
            return Ok(true);
        };

        match status {
            ApprovalStatus::Approved => {
                self.plan_mode.store(false, Ordering::SeqCst);
                self.spawn_turn_start(
                    thread_id,
                    "Implement the plan.".to_string(),
                    Some(self.collaboration_mode(ModeKind::Default)?),
                );
                Ok(false)
            }
            ApprovalStatus::Denied { reason } => {
                let feedback = reason
                    .as_ref()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                if let Some(feedback_text) = feedback {
                    self.spawn_turn_start(
                        thread_id,
                        format!("User feedback on the plan: {feedback_text}"),
                        Some(self.collaboration_mode(ModeKind::Plan)?),
                    );
                    Ok(false)
                } else {
                    Ok(true)
                }
            }
            ApprovalStatus::TimedOut | ApprovalStatus::Pending => Ok(true),
        }
    }

    pub async fn register_session(&self, thread_id: &str) -> Result<(), ExecutorError> {
        {
            let mut guard = self.thread_id.lock().await;
            guard.replace(thread_id.to_string());
        }
        self.flush_pending_feedback().await;
        Ok(())
    }

    async fn send_message<M>(&self, message: &M) -> Result<(), ExecutorError>
    where
        M: Serialize + Sync,
    {
        self.rpc().send(message).await
    }

    async fn send_request<R>(&self, request: ClientRequest, label: &str) -> Result<R, ExecutorError>
    where
        R: DeserializeOwned + std::fmt::Debug,
    {
        let request_id = request_id(&request);
        let startup_config = match &request {
            ClientRequest::ThreadStart { params, .. } => params.config.as_ref(),
            ClientRequest::ThreadResume { params, .. } => params.config.as_ref(),
            _ => None,
        };
        let timeout = if startup_config.is_some_and(|config| {
            config.get("mcp_servers.openwiki.required") == Some(&Value::Bool(true))
                && config.get("mcp_servers.openwiki.enabled") == Some(&Value::Bool(true))
        }) {
            openwiki::STARTUP_RPC_TIMEOUT
        } else {
            Duration::from_secs(30)
        };
        self.rpc()
            .request_with_raw_timeout(request_id, &request, label, self.cancel.clone(), timeout)
            .await
            .map(|(response, _)| response)
    }

    fn next_request_id(&self) -> RequestId {
        self.rpc().next_request_id()
    }

    fn command_execution_decision(
        &self,
        status: &ApprovalStatus,
    ) -> (CommandExecutionApprovalDecision, Option<String>) {
        if self.auto_approve {
            return (CommandExecutionApprovalDecision::AcceptForSession, None);
        }

        match status {
            ApprovalStatus::Approved => (CommandExecutionApprovalDecision::Accept, None),
            ApprovalStatus::Denied { reason } => {
                let feedback = reason
                    .as_ref()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                if feedback.is_some() {
                    (CommandExecutionApprovalDecision::Cancel, feedback)
                } else {
                    (CommandExecutionApprovalDecision::Decline, None)
                }
            }
            ApprovalStatus::TimedOut => (CommandExecutionApprovalDecision::Decline, None),
            ApprovalStatus::Pending => (CommandExecutionApprovalDecision::Decline, None),
        }
    }

    fn file_change_decision(
        &self,
        status: &ApprovalStatus,
    ) -> (FileChangeApprovalDecision, Option<String>) {
        if self.auto_approve {
            return (FileChangeApprovalDecision::AcceptForSession, None);
        }

        match status {
            ApprovalStatus::Approved => (FileChangeApprovalDecision::Accept, None),
            ApprovalStatus::Denied { reason } => {
                let feedback = reason
                    .as_ref()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                if feedback.is_some() {
                    (FileChangeApprovalDecision::Cancel, feedback)
                } else {
                    (FileChangeApprovalDecision::Decline, None)
                }
            }
            ApprovalStatus::TimedOut => (FileChangeApprovalDecision::Decline, None),
            ApprovalStatus::Pending => (FileChangeApprovalDecision::Decline, None),
        }
    }

    async fn enqueue_feedback(&self, message: String) {
        if message.trim().is_empty() {
            return;
        }
        let mut guard = self.pending_feedback.lock().await;
        guard.push_back(message);
    }

    /// Sends pending feedback messages as new turns.
    /// Returns `true` if any messages were sent.
    async fn flush_pending_feedback(&self) -> bool {
        let messages: Vec<String> = {
            let mut guard = self.pending_feedback.lock().await;
            guard.drain(..).collect()
        };

        if messages.is_empty() {
            return false;
        }

        let Some(thread_id) = self.thread_id.lock().await.clone() else {
            tracing::warn!(
                "pending Codex feedback but thread id unavailable; dropping {} messages",
                messages.len()
            );
            return false;
        };

        let mut sent = false;
        for message in messages {
            let trimmed = message.trim();
            if trimmed.is_empty() {
                continue;
            }
            self.spawn_user_message(thread_id.clone(), format!("User feedback: {trimmed}"));
            sent = true;
        }
        sent
    }

    fn spawn_turn_start(
        &self,
        thread_id: String,
        message: String,
        collaboration_mode: Option<CollaborationMode>,
    ) {
        let peer = self.rpc().clone();
        let cancel = self.cancel.clone();
        let turn_id = self.turn_id.clone();
        let effort = self.current_reasoning_effort();
        let request = ClientRequest::TurnStart {
            request_id: peer.next_request_id(),
            params: build_turn_start_params(
                thread_id,
                vec![UserInput::Text {
                    text: message,
                    text_elements: vec![],
                }],
                collaboration_mode,
                effort,
            ),
        };
        tokio::spawn(async move {
            match peer
                .request::<TurnStartResponse, _>(
                    request_id(&request),
                    &request,
                    "turn/start",
                    cancel,
                )
                .await
            {
                Ok(response) => {
                    *turn_id.lock().await = Some(response.turn.id);
                }
                Err(err) => tracing::error!("failed to send user message: {err}"),
            }
        });
    }

    fn spawn_user_message(&self, thread_id: String, message: String) {
        self.spawn_turn_start(thread_id, message, None);
    }
}

pub(crate) fn build_turn_start_params(
    thread_id: String,
    input: Vec<UserInput>,
    collaboration_mode: Option<CollaborationMode>,
    effort: Option<ProtocolReasoningEffort>,
) -> TurnStartParams {
    TurnStartParams {
        thread_id,
        input,
        effort,
        collaboration_mode,
        ..Default::default()
    }
}

fn goal_resume_params(
    thread_id: String,
    status: Option<&ThreadGoalStatus>,
) -> Result<ThreadGoalSetParams, ExecutorError> {
    match status {
        None => {
            return Err(ExecutorError::Io(std::io::Error::other(
                "No saved Goal exists in this Codex session. Create a new Goal explicitly.",
            )));
        }
        Some(ThreadGoalStatus::Complete) => {
            return Err(ExecutorError::Io(std::io::Error::other(
                "This Codex Goal is already complete. Create a new Goal explicitly.",
            )));
        }
        _ => {}
    }
    Ok(ThreadGoalSetParams {
        thread_id,
        objective: None,
        status: Some(ThreadGoalStatus::Active),
        // Omitted, not Some(None): keep the provider's budget and accounting.
        token_budget: None,
    })
}

fn build_thread_settings_update_params(
    thread_id: String,
    effort: Option<ProtocolReasoningEffort>,
    collaboration_mode: Option<CollaborationMode>,
) -> ThreadSettingsUpdateParams {
    ThreadSettingsUpdateParams {
        thread_id,
        effort,
        collaboration_mode,
        ..Default::default()
    }
}

enum ReasoningEffortUpdate {
    Unchanged,
    Set(Option<ProtocolReasoningEffort>),
}

fn reasoning_update_from_thread_settings(
    params: &ThreadSettingsUpdateParams,
) -> ReasoningEffortUpdate {
    if let Some(collaboration_mode) = &params.collaboration_mode {
        return ReasoningEffortUpdate::Set(collaboration_mode.settings.reasoning_effort.clone());
    }
    if let Some(effort) = &params.effort {
        return ReasoningEffortUpdate::Set(Some(effort.clone()));
    }
    ReasoningEffortUpdate::Unchanged
}

fn turn_completion_control_flow(status: &TurnStatus, keep_alive: bool) -> JsonRpcControlFlow {
    if keep_alive && matches!(status, TurnStatus::Completed | TurnStatus::Interrupted) {
        return JsonRpcControlFlow::Continue;
    }

    match status {
        TurnStatus::Completed => JsonRpcControlFlow::Exit(ExecutorExitResult::Success),
        TurnStatus::Interrupted | TurnStatus::Failed | TurnStatus::InProgress => {
            JsonRpcControlFlow::Exit(ExecutorExitResult::Failure)
        }
    }
}

fn clear_completed_turn(active_turn_id: &mut Option<String>, completed_turn_id: &str) {
    if active_turn_id.as_deref() == Some(completed_turn_id) {
        *active_turn_id = None;
    }
}

fn parse_turn_completed_params(
    params: Option<&Value>,
) -> Result<CompletedTurnNotification, ExecutorError> {
    let params = params.ok_or_else(|| {
        ExecutorError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            "turn/completed notification missing params",
        ))
    })?;
    serde_json::from_value(params.clone()).map_err(ExecutorError::from)
}

#[async_trait]
impl ExecutorControl for AppServerClient {
    async fn send(&self, control: DirectControl) -> Result<Vec<u8>, ExecutorError> {
        self.send_direct_control(control).await
    }
}

#[async_trait]
impl JsonRpcCallbacks for AppServerClient {
    async fn on_request(
        &self,
        peer: &JsonRpcPeer,
        raw: &str,
        request: JSONRPCRequest,
    ) -> Result<(), ExecutorError> {
        self.log_writer.log_raw(raw).await?;
        match ServerRequest::try_from(request.clone()) {
            Ok(server_request) => {
                if let ServerRequest::ToolRequestUserInput { request_id, params } = &server_request
                {
                    let key = serde_json::json!([params.thread_id, params.turn_id, request_id])
                        .to_string();
                    if !self.question_request_ids.lock().unwrap().insert(key) {
                        return Ok(());
                    }
                }
                let client = self.self_ref.upgrade().expect("live client");
                let peer = peer.clone();
                let original_request = serde_json::from_str(raw)?;
                tokio::spawn(async move {
                    if let Err(error) = client
                        .handle_server_request(&peer, server_request, original_request)
                        .await
                    {
                        if matches!(
                            error,
                            ExecutorError::ExecutorApprovalError(ExecutorApprovalError::Cancelled)
                        ) {
                            return;
                        }
                        let _ = client
                            .log_writer
                            .log_raw(&format!("Codex server request failed: {error}"))
                            .await;
                        peer.request_exit(ExecutorExitResult::Failure);
                    }
                });
                Ok(())
            }
            Err(_err) => {
                if request.method == "mcpServer/elicitation/request" {
                    // Invalid schema/unknown mode cannot reach a permission UI.
                    return self.cancel_invalid_mcp(peer, request.id).await;
                }
                tracing::warn!(method = %request.method, "Unsupported or malformed Codex server request");
                reject_server_request(peer, request.id).await
            }
        }
    }

    async fn on_response(
        &self,
        _peer: &JsonRpcPeer,
        raw: &str,
        response: &JSONRPCResponse,
    ) -> Result<(), ExecutorError> {
        self.log_writer.log_raw(raw).await?;
        if let Some(thread) = response
            .result
            .pointer("/thread/id")
            .and_then(Value::as_str)
        {
            let mut target = self.thread_id.lock().await;
            if target.is_none() {
                *target = Some(thread.to_owned());
            }
        }
        // Fence activation in wire order, before the RPC future is resolved.
        let mut state = self.goal_lifecycle.lock().unwrap();
        if state.awaiting(&response.id) {
            let goal: ThreadGoalSetResponse = serde_json::from_value(response.result.clone())?;
            let status = if goal.goal.status == ThreadGoalStatus::Active {
                "active"
            } else {
                "invalid"
            };
            state
                .acknowledge(&response.id, &goal.goal.thread_id, status)
                .map_err(|message| ExecutorError::Io(io::Error::other(message)))?;
        }
        Ok(())
    }

    async fn on_error(
        &self,
        _peer: &JsonRpcPeer,
        raw: &str,
        error: &JSONRPCError,
    ) -> Result<(), ExecutorError> {
        self.log_writer.log_raw(raw).await?;
        let mut state = self.goal_lifecycle.lock().unwrap();
        if state.awaiting(&error.id) {
            state.fail(&error.id);
            return Err(ExecutorError::Io(io::Error::other(format!(
                "Goal activation failed: {}",
                error.error.message
            ))));
        }
        Ok(())
    }

    async fn on_notification(
        &self,
        _peer: &JsonRpcPeer,
        raw: &str,
        notification: JSONRPCNotification,
    ) -> Result<JsonRpcControlFlow, ExecutorError> {
        self.process_notification(raw, notification).await
    }

    async fn on_non_json(&self, raw: &str) -> Result<(), ExecutorError> {
        self.log_writer.log_raw(raw).await?;
        Ok(())
    }
}

impl AppServerClient {
    async fn process_notification(
        &self,
        raw: &str,
        notification: JSONRPCNotification,
    ) -> Result<JsonRpcControlFlow, ExecutorError> {
        if matches!(
            notification.method.as_str(),
            "item/started" | "item/completed"
        ) && notification.params.as_ref().is_some_and(|params| {
            params.pointer("/item/type").and_then(Value::as_str) == Some("contextCompaction")
        }) && let Some(context) = self.resume_instructions.get()
            && let Some(thread) = self.thread_id.lock().await.as_ref()
            && notification
                .params
                .as_ref()
                .and_then(|p| p.get("threadId"))
                .and_then(Value::as_str)
                == Some(thread.as_str())
        {
            // Native compaction (not a generic success) invalidates continuation
            // receipts. Duplicate notifications are harmless. No untrusted hook
            // or post-hoc mid-turn injection is activated.
            if let Some(id) = notification
                .params
                .as_ref()
                .and_then(|params| params.pointer("/item/id"))
                .and_then(Value::as_str)
            {
                context.observe_compaction(thread, id)?;
            } else {
                context.invalidate(thread)?;
            }
        }
        self.observe_child_completion(&notification).await;
        self.observe_mcp_approval_item(&notification).await;
        let flow = self.process_notification_inner(raw, notification).await?;
        match flow {
            JsonRpcControlFlow::Exit(ExecutorExitResult::Success) => {
                Ok(JsonRpcControlFlow::Exit(self.checked_success().await?))
            }
            other => Ok(other),
        }
    }

    // Parent completion is not proof that its fanout finished. Keep this guard
    // independent of display projection: an unknown child must never authorize
    // successful Run completion (and therefore automatic integration).
    async fn checked_success(&self) -> Result<ExecutorExitResult, ExecutorError> {
        let unfinished = self
            .child_completion
            .lock()
            .unwrap()
            .values()
            .any(|(_, done)| !done);
        if unfinished {
            self.log_writer.log_raw("Codex parent completed while a sub-agent was still running or its completion was unknown; refusing successful Run completion.").await?;
            Ok(ExecutorExitResult::Failure)
        } else {
            Ok(ExecutorExitResult::Success)
        }
    }

    async fn observe_child_completion(&self, notification: &JSONRPCNotification) {
        let root = self.thread_id.lock().await.clone();
        let Some(root) = root else { return };
        let Some(params) = notification.params.as_ref() else {
            return;
        };
        let thread = params.get("threadId").and_then(Value::as_str);
        let method = notification.method.as_str();
        let mut children = self.child_completion.lock().unwrap();
        let settled = |status: &str| {
            matches!(
                status,
                "completed" | "failed" | "errored" | "interrupted" | "shutdown"
            )
        };
        if matches!(method, "turn/started" | "turn/completed")
            && let Some(thread) = thread.filter(|id| *id != root)
        {
            let turn = params.pointer("/turn/id").and_then(Value::as_str);
            let child = children.entry(thread.to_owned()).or_default();
            if method == "turn/started" {
                *child = (turn.map(str::to_owned), false);
            } else if child.0.is_none() || child.0.as_deref() == turn {
                child.1 = params
                    .pointer("/turn/status")
                    .and_then(Value::as_str)
                    .is_some_and(settled);
            }
        }
        if !matches!(method, "item/started" | "item/completed") {
            return;
        }
        let Some(item) = params.get("item") else {
            return;
        };
        match item.get("type").and_then(Value::as_str) {
            Some("subAgentActivity") => {
                if item
                    .get("agentThreadId")
                    .and_then(Value::as_str)
                    .is_none_or(str::is_empty)
                {
                    // A child was observed but cannot be tracked to completion.
                    // Keep the Run from reporting success on incomplete evidence.
                    children.insert(String::new(), (None, false));
                    tracing::warn!(
                        method,
                        "Codex child activity is missing its thread identity"
                    );
                }
                if let Some(id) = item
                    .get("agentThreadId")
                    .and_then(Value::as_str)
                    .filter(|id| *id != root)
                {
                    // An interaction (e.g. sending feedback) is not evidence of
                    // a terminal state. Only explicit lifecycle evidence counts.
                    match item.get("kind").and_then(Value::as_str) {
                        Some("started" | "interacted") => {
                            // Interacted also covers followup_task; the event
                            // does not distinguish it from a queued message.
                            children.entry(id.to_owned()).or_default().1 = false;
                        }
                        _ => {
                            children.entry(id.to_owned()).or_default();
                        }
                    }
                }
            }
            Some("collabAgentToolCall") => {
                if let Some(ids) = item.get("receiverThreadIds").and_then(Value::as_array) {
                    for id in ids
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|id| *id != root)
                    {
                        let child = children.entry(id.to_owned()).or_default();
                        // Waiting only observes children: a grouped wait may
                        // report states for just a subset of its receivers.
                        // Other tools (including unknown ones) may reactivate a
                        // child and must not reuse its previous terminal proof.
                        if item.get("tool").and_then(Value::as_str) != Some("wait") {
                            child.1 = false;
                        }
                    }
                }
                if let Some(states) = item.get("agentsStates").and_then(Value::as_object) {
                    for (id, state) in states {
                        if id != &root {
                            children.entry(id.clone()).or_default().1 = state
                                .get("status")
                                .and_then(Value::as_str)
                                .is_some_and(settled);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    async fn process_notification_inner(
        &self,
        raw: &str,
        notification: JSONRPCNotification,
    ) -> Result<JsonRpcControlFlow, ExecutorError> {
        self.log_writer.log_raw(raw).await?;

        let method = notification.method.as_str();
        let notification_thread = notification
            .params
            .as_ref()
            .and_then(|params| params.get("threadId"))
            .and_then(Value::as_str);
        let invalid_goal = match method {
            "thread/goal/updated" => notification.params.as_ref().is_none_or(|p| {
                serde_json::from_value::<codex_app_server_protocol::ThreadGoalUpdatedNotification>(
                    p.clone(),
                )
                .is_err()
            }),
            "thread/goal/cleared" => notification.params.as_ref().is_none_or(|p| {
                serde_json::from_value::<codex_app_server_protocol::ThreadGoalClearedNotification>(
                    p.clone(),
                )
                .is_err()
            }),
            _ => false,
        };
        if invalid_goal {
            tracing::warn!(method, "Malformed or unknown Codex Goal notification");
        }
        if method == "turn/completed" && notification_thread.is_none() {
            tracing::warn!(method, "Codex completion is missing its thread identity");
            return Err(ExecutorError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                "turn/completed missing threadId",
            )));
        }
        if method.starts_with("thread/goal/")
            || method.starts_with("turn/")
            || method.starts_with("item/")
        {
            let target = self.thread_id.lock().await;
            if notification_thread.is_none() || notification_thread != target.as_deref() {
                return Ok(JsonRpcControlFlow::Continue);
            }
        }

        // Detect completed plan items in the notification stream
        if self.plan_mode.load(Ordering::SeqCst)
            && method == "item/completed"
            && let Some(ref params) = notification.params
            && let Ok(completed) =
                serde_json::from_value::<ItemCompletedNotification>(params.clone())
            && let ThreadItem::Plan { id, .. } = completed.item
        {
            *self.pending_plan.lock().await = Some(PendingPlan { item_id: id });
        }

        if method == "turn/started"
            && let Some(turn_id) = notification
                .params
                .as_ref()
                .and_then(|params| params.pointer("/turn/id"))
                .and_then(Value::as_str)
        {
            *self.turn_id.lock().await = Some(turn_id.to_string());
        }

        if method == "thread/goal/updated"
            && let Some(status) = notification
                .params
                .as_ref()
                .and_then(|params| params.pointer("/goal/status"))
                .and_then(Value::as_str)
            && let Some(result) = self.observe_goal_updated(notification_thread.unwrap(), status)
        {
            // Goal persistence completes before the calling tool and final answer.
            // Dropping the process here would leave that turn interrupted in Codex.
            return Ok(if self.turn_id.lock().await.is_some() {
                JsonRpcControlFlow::Continue
            } else {
                JsonRpcControlFlow::Exit(result)
            });
        }

        if method == "thread/goal/cleared"
            && let Some(result) = self.observe_goal_updated(notification_thread.unwrap(), "cleared")
        {
            return Ok(if self.turn_id.lock().await.is_some() {
                JsonRpcControlFlow::Continue
            } else {
                JsonRpcControlFlow::Exit(result)
            });
        }

        // V2 turn completion detection
        if method == "turn/completed" {
            let completed = parse_turn_completed_params(notification.params.as_ref())?;
            {
                let mut turn_id = self.turn_id.lock().await;
                // Replayed/duplicate completions cannot finish an approval or
                // activation transition when no current turn is registered.
                if turn_id.as_deref() != Some(completed.turn.id.as_str()) {
                    return Ok(JsonRpcControlFlow::Continue);
                }
                clear_completed_turn(&mut turn_id, &completed.turn.id);
                for question in self.pending_questions.lock().await.values() {
                    question.cancel.cancel();
                }
            }

            match completed.turn.status {
                TurnStatus::Failed => {
                    tracing::error!(
                        turn_id = %completed.turn.id,
                        error = ?completed.turn.error,
                        "Codex turn failed"
                    );
                    return Ok(turn_completion_control_flow(&TurnStatus::Failed, false));
                }
                TurnStatus::InProgress => {
                    tracing::warn!(
                        turn_id = %completed.turn.id,
                        "Codex sent turn/completed with an in-progress turn"
                    );
                    return Ok(turn_completion_control_flow(&TurnStatus::InProgress, false));
                }
                TurnStatus::Interrupted => {
                    tracing::debug!("Codex turn interrupted; flushing feedback queue");
                    let keep_alive =
                        self.flush_pending_feedback().await || self.goal_keeps_run_alive();
                    return Ok(turn_completion_control_flow(
                        &TurnStatus::Interrupted,
                        keep_alive,
                    ));
                }
                TurnStatus::Completed => {}
            }

            // Handle plan approval on turn completion
            let pending = if self.plan_mode.load(Ordering::SeqCst) {
                self.pending_plan.lock().await.take()
            } else {
                None
            };
            if let Some(plan) = pending {
                let client = self.self_ref.upgrade().expect("live client");
                tokio::spawn(async move {
                    match client.handle_plan_completed(plan).await {
                        Ok(false) => {}
                        Ok(true) => {
                            let result = client
                                .checked_success()
                                .await
                                .unwrap_or(ExecutorExitResult::Failure);
                            client.rpc().request_exit(result);
                        }
                        Err(error) => {
                            let _ = client
                                .log_writer
                                .log_raw(&format!("Plan transition failed: {error}"))
                                .await;
                            client.rpc().request_exit(ExecutorExitResult::Failure);
                        }
                    }
                });
                return Ok(JsonRpcControlFlow::Continue);
            }

            if self.goal_keeps_run_alive() {
                return Ok(JsonRpcControlFlow::Continue);
            }

            return Ok(turn_completion_control_flow(&TurnStatus::Completed, false));
        }

        Ok(JsonRpcControlFlow::Continue)
    }
}

async fn reject_server_request(
    peer: &JsonRpcPeer,
    id: codex_app_server_protocol::RequestId,
) -> Result<(), ExecutorError> {
    peer.send(&serde_json::json!({
        "id": id,
        "error": {"code": -32601, "message": "Unsupported or malformed server request"}
    }))
    .await
}

async fn send_server_response<T>(
    peer: &JsonRpcPeer,
    request_id: RequestId,
    response: T,
) -> Result<(), ExecutorError>
where
    T: Serialize,
{
    let payload = JSONRPCResponse {
        id: request_id,
        result: serde_json::to_value(response)
            .map_err(|err| ExecutorError::Io(io::Error::other(err.to_string())))?,
    };

    peer.send(&payload).await
}

/// Convert our `HashMap<question_text, Vec<answer_labels>>` answer format to
/// Validate native structured input before a UI/MCP command is reserved.
/// Legacy generic inputs retain their existing free-text contract.
pub fn validate_question_answer_content(
    metadata: &Value,
    content: &str,
) -> Result<(), ExecutorError> {
    if metadata["method"] != "item/tool/requestUserInput" {
        return Ok(());
    }
    let questions: Vec<ToolRequestUserInputQuestion> =
        serde_json::from_value(metadata["params"]["questions"].clone())?;
    parse_question_answers(content, &questions).map(|_| ())
}

/// UI sends structured answers; MCP may send plain text for a single question.
/// Validate before consuming the waiter, so malformed input cannot answer it.
fn parse_question_answers(
    text: &str,
    questions: &[ToolRequestUserInputQuestion],
) -> Result<Vec<QuestionAnswer>, ExecutorError> {
    #[derive(Deserialize)]
    struct Answers {
        answers: Vec<QuestionAnswer>,
    }
    let structured = serde_json::from_str::<Value>(text)
        .ok()
        .is_some_and(|v| v.as_object().is_some_and(|v| v.contains_key("answers")));
    let mut answers = if structured {
        serde_json::from_str::<Answers>(text)
            .map_err(|_| {
                ExecutorApprovalError::request_failed("invalid structured question answers")
            })?
            .answers
    } else if questions.len() == 1 {
        vec![QuestionAnswer {
            question: questions[0].id.clone(),
            answer: vec![text.to_owned()],
        }]
    } else {
        return Err(ExecutorApprovalError::request_failed(
            "multiple questions require structured answers",
        )
        .into());
    };
    if questions.is_empty() {
        return Err(ExecutorApprovalError::request_failed("empty native question request").into());
    }
    let mut seen = std::collections::HashSet::new();
    for answer in &mut answers {
        let question = questions
            .iter()
            .find(|q| q.id == answer.question)
            .or_else(|| questions.iter().find(|q| q.question == answer.question))
            .ok_or_else(|| ExecutorApprovalError::request_failed("unknown question"))?;
        if !seen.insert(question.id.clone())
            || answer.answer.is_empty()
            || answer.answer.iter().any(|s| s.trim().is_empty())
        {
            return Err(ExecutorApprovalError::request_failed(
                "duplicate or empty question answer",
            )
            .into());
        }
        answer.question = question.id.clone();
    }
    if seen.len() != questions.len() {
        return Err(
            ExecutorApprovalError::request_failed("answer every question in the request").into(),
        );
    }
    Ok(answers)
}

/// Codex's `HashMap<question_id, ToolRequestUserInputAnswer>` format.
fn answers_to_codex_format(
    questions: &[ToolRequestUserInputQuestion],
    answers: &HashMap<String, Vec<String>>,
) -> ToolRequestUserInputResponse {
    let codex_answers = questions
        .iter()
        .filter_map(|q| {
            answers
                .get(&q.id)
                .or_else(|| answers.get(&q.question))
                .map(|answer_vec| {
                    (
                        q.id.clone(),
                        ToolRequestUserInputAnswer {
                            answers: answer_vec.clone(),
                        },
                    )
                })
        })
        .collect();

    ToolRequestUserInputResponse {
        answers: codex_answers,
    }
}

fn request_id(request: &ClientRequest) -> RequestId {
    match request {
        ClientRequest::Initialize { request_id, .. }
        | ClientRequest::ThreadStart { request_id, .. }
        | ClientRequest::ThreadResume { request_id, .. }
        | ClientRequest::ThreadInjectItems { request_id, .. }
        | ClientRequest::ThreadFork { request_id, .. }
        | ClientRequest::TurnStart { request_id, .. }
        | ClientRequest::TurnSteer { request_id, .. }
        | ClientRequest::GetAccount { request_id, .. }
        | ClientRequest::ReviewStart { request_id, .. }
        | ClientRequest::McpServerStatusList { request_id, .. }
        | ClientRequest::SkillsList { request_id, .. }
        | ClientRequest::ModelList { request_id, .. }
        | ClientRequest::ThreadCompactStart { request_id, .. }
        | ClientRequest::ThreadRead { request_id, .. }
        | ClientRequest::ThreadGoalSet { request_id, .. }
        | ClientRequest::ThreadGoalGet { request_id, .. }
        | ClientRequest::ThreadGoalClear { request_id, .. }
        | ClientRequest::ThreadSettingsUpdate { request_id, .. }
        | ClientRequest::ConfigRead { request_id, .. }
        | ClientRequest::ConfigBatchWrite { request_id, .. }
        | ClientRequest::GetAccountRateLimits { request_id, .. } => request_id.clone(),
        _ => unreachable!("request_id called for unsupported request variant"),
    }
}

fn ensure_resumed_thread_id(requested: &str, actual: &str) -> Result<(), ExecutorError> {
    if requested == actual {
        return Ok(());
    }

    Err(ExecutorError::Io(io::Error::other(format!(
        "Codex thread/resume returned a different thread id: requested {requested}, got {actual}"
    ))))
}

#[derive(Clone)]
pub struct LogWriter {
    writer: Arc<Mutex<BufWriter<Box<dyn AsyncWrite + Send + Unpin>>>>,
}

impl LogWriter {
    pub fn new(writer: impl AsyncWrite + Send + Unpin + 'static) -> Self {
        Self {
            writer: Arc::new(Mutex::new(BufWriter::new(Box::new(writer)))),
        }
    }

    pub async fn log_raw(&self, raw: &str) -> Result<(), ExecutorError> {
        let mut guard = self.writer.lock().await;
        guard
            .write_all(raw.as_bytes())
            .await
            .map_err(ExecutorError::Io)?;
        guard.write_all(b"\n").await.map_err(ExecutorError::Io)?;
        guard.flush().await.map_err(ExecutorError::Io)?;
        Ok(())
    }
}

/// Record the runtime version without turning it into a hard compatibility
/// requirement. The protocol crate used to compile this adapter is a build
/// dependency; it must not force users to install that exact CLI release.
fn observe_codex_version(user_agent: &str) {
    match extract_semver(user_agent) {
        Some(version) => tracing::debug!(codex_version = %version, "connected to Codex app-server"),
        None => tracing::debug!(
            user_agent = %user_agent,
            "connected to Codex app-server without a parsed version"
        ),
    }
}

/// Extracts the first `x.y.z`-shaped token from a user-agent string such as
/// `codex/0.144.1 (Windows 10; x86_64) vibe-codex-executor`.
fn extract_semver(input: &str) -> Option<String> {
    input
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .filter(|token| !token.is_empty())
        .find(|token| {
            token.matches('.').count() >= 2
                && token.chars().next().is_some_and(|c| c.is_ascii_digit())
                && token.chars().last().is_some_and(|c| c.is_ascii_digit())
        })
        .map(str::to_string)
}

#[cfg(test)]
mod reasoning_tests;

#[cfg(test)]
mod version_check_tests {
    use serde_json::Value;

    use super::{
        CompletedTurnNotification, DirectControl, ItemCompletedNotification, JSONRPCNotification,
        ResumedThread, ThreadGoalSetResponse, ThreadStartResponse,
    };
    // Run the test executable itself as a deterministic stdio provider. No Codex
    // account, model calls, shell, Python, or timing-based sleeps are required.
    #[test]
    fn native_question_ids_precede_text_and_malformed_answers_do_not_consume_input() {
        let questions =
            serde_json::from_value::<Vec<super::ToolRequestUserInputQuestion>>(serde_json::json!([
                {"id":"q1","header":"One","question":"q2","options":null},
                {"id":"q2","header":"Two","question":"Same?","options":null}
            ]))
            .unwrap();
        let valid = serde_json::json!({"answers":[{"question":"q1","answer":["A"]},{"question":"q2","answer":["B"]}]}).to_string();
        let parsed = super::parse_question_answers(&valid, &questions).unwrap();
        assert_eq!(parsed[0].question, "q1");
        assert_eq!(parsed[1].question, "q2");
        assert_eq!(parsed[1].answer, vec!["B"]);
        for invalid in [
            serde_json::json!({"answers":[{"question":"q1","answer":["A"]}]}),
            serde_json::json!({"answers":[{"question":"q1","answer":["A"]},{"question":"q1","answer":["B"]}]}),
            serde_json::json!({"answers":[{"question":"foreign","answer":["A"]},{"question":"q2","answer":["B"]}]}),
            serde_json::json!({"answers":[{"question":"q1","answer":[]},{"question":"q2","answer":["B"]}]}),
        ] {
            assert!(super::parse_question_answers(&invalid.to_string(), &questions).is_err());
        }
    }

    #[tokio::test]
    async fn stale_native_question_does_not_create_waiters_or_disturb_a_new_turn() {
        use super::QuestionStatus;
        let client = AppServerClient::new(
            LogWriter::new(tokio::io::sink()),
            None,
            false,
            false,
            ExecutionMode::Code,
            None,
            None,
            CancellationToken::new(),
        );
        client.register_session("root").await.unwrap();
        for active in [None, Some("new-turn".to_string())] {
            *client.turn_id.lock().await = active.clone();
            let request =
                serde_json::json!({"id":73,"params":{"threadId":"root","turnId":"old-turn"}});
            assert!(matches!(
                client
                    .request_question_answer(&[], request, None)
                    .await
                    .unwrap(),
                QuestionStatus::TimedOut
            ));
            assert!(client.pending_questions.lock().await.is_empty());
            assert_eq!(*client.turn_id.lock().await, active);
        }
    }

    #[test]
    fn supported_cli_responses_remain_compatible_with_wire_types() {
        for captured in [
            include_str!("../../../fixtures/codex-app-server-0.163.0.json"),
            include_str!("../../../fixtures/codex-app-server-0.172.0.json"),
        ] {
            let fixture: Value = serde_json::from_str(captured).unwrap();
            let start: ThreadStartResponse =
                serde_json::from_value(fixture["start"].clone()).unwrap();
            let resume: ResumedThread = serde_json::from_value(fixture["resume"].clone()).unwrap();
            assert_eq!(start.thread.id, resume.thread.id);
            let _: ThreadGoalSetResponse = serde_json::from_value(fixture["goal"].clone()).unwrap();
            for event in fixture["notifications"].as_array().unwrap() {
                let notification: JSONRPCNotification =
                    serde_json::from_value(event.clone()).unwrap();
                match notification.method.as_str() {
                    "item/completed" => {
                        let _: ItemCompletedNotification =
                            serde_json::from_value(notification.params.unwrap()).unwrap();
                    }
                    "thread/tokenUsage/updated" => {
                        let _: codex_app_server_protocol::ThreadTokenUsageUpdatedNotification =
                            serde_json::from_value(notification.params.unwrap()).unwrap();
                    }
                    "thread/goal/updated" => {
                        let _: codex_app_server_protocol::ThreadGoalUpdatedNotification =
                            serde_json::from_value(notification.params.unwrap()).unwrap();
                    }
                    "thread/goal/cleared" => {
                        let _: codex_app_server_protocol::ThreadGoalClearedNotification =
                            serde_json::from_value(notification.params.unwrap()).unwrap();
                    }
                    "turn/completed" => {
                        let completed: CompletedTurnNotification =
                            serde_json::from_value(notification.params.unwrap()).unwrap();
                        assert_eq!(completed.turn.status, TurnStatus::Completed);
                    }
                    _ => {} // Unknown/additive notifications remain auditable.
                }
            }
        }
    }

    #[test]
    #[ignore = "subprocess fixture, invoked by initialize boundary test"]
    fn merged_initialize_stdio_fixture() {
        use std::io::{BufRead, Write};
        let mut input = std::io::stdin().lock().lines();
        let request: Value = serde_json::from_str(&input.next().unwrap().unwrap()).unwrap();
        assert_eq!(request["method"], "initialize");
        println!(
            "{}",
            serde_json::json!({"id":request["id"],"result":{"userAgent":"fixture/0.163.0","codexHome":"/unused-fixture","platformFamily":"unix","platformOs":"linux"}})
        );
        std::io::stdout().flush().unwrap();
        let initialized: Value = serde_json::from_str(&input.next().unwrap().unwrap()).unwrap();
        assert_eq!(initialized["method"], "initialized");
        // No thread/read/start/resume or model RPC is valid on this connection.
        assert!(input.next().is_none(), "unexpected additional RPC");
    }

    #[tokio::test]
    async fn merged_initialize_keeps_normal_version_evidence_out_of_passive_reads() {
        use std::{sync::Arc, time::Duration};

        use super::super::jsonrpc::{ExitSignalSender, JsonRpcCallbacks, JsonRpcPeer};
        for passive in [false, true] {
            let cancel = CancellationToken::new();
            let client = AppServerClient::new(
                LogWriter::new(tokio::io::sink()),
                None,
                false,
                false,
                ExecutionMode::Code,
                None,
                None,
                cancel.clone(),
            );
            let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact","executors::codex::client::version_check_tests::merged_initialize_stdio_fixture","--ignored","--nocapture"])
                .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).kill_on_drop(true).spawn().unwrap();
            let callbacks: Arc<dyn JsonRpcCallbacks> = if passive {
                Arc::new(super::super::account_read::PassiveCallbacks)
            } else {
                client.clone()
            };
            let (exit_tx, _) = tokio::sync::oneshot::channel();
            client.connect(JsonRpcPeer::spawn(
                child.stdin.take().unwrap(),
                child.stdout.take().unwrap(),
                callbacks,
                ExitSignalSender::new(exit_tx),
                cancel.clone(),
            ));
            tokio::time::timeout(Duration::from_secs(5), async {
                if passive {
                    client.initialize_passive().await
                } else {
                    client.initialize().await
                }
            })
            .await
            .unwrap()
            .unwrap();
            assert!(client.thread_id.lock().await.is_none());
            assert_eq!(*client.pending_tool_approvals.lock().await, 0);
            cancel.cancel();
            child.kill().await.unwrap();
            child.wait().await.unwrap();
        }
    }

    #[tokio::test]
    async fn retired_plan_goal_draft_control_returns_actionable_error() {
        let client = AppServerClient::new(
            LogWriter::new(tokio::io::sink()),
            None,
            false,
            true,
            ExecutionMode::PlanWithGoal,
            None,
            None,
            CancellationToken::new(),
        );
        assert_eq!(client.execution_mode(), ExecutionMode::Plan);
        assert!(!client.observes_goal_lifecycle());
        let error = client
            .send_direct_control(DirectControl::UpdatePlanGoalDraft {
                objective: "old client".into(),
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("retired"));
    }

    #[test]
    #[ignore = "subprocess fixture, invoked by transport tests"]
    fn goal_stdio_fixture() {
        use std::io::{BufRead, Write};
        let case = std::env::var("LVK_GOAL_FIXTURE").expect("fixture case");
        let emit = |value: serde_json::Value| {
            println!("{value}");
            std::io::stdout().flush().unwrap();
        };
        let goal = |status: &str| {
            json!({"threadId":"thread-1", "objective":"existing objective", "status":status,
            "tokenBudget":1000,"tokensUsed":100,"timeUsedSeconds":12,"createdAt":1,"updatedAt":2})
        };
        let event = |method: &str, params: serde_json::Value| {
            emit(json!({"method":method,"params":params}))
        };
        for line in std::io::stdin().lock().lines() {
            let request: serde_json::Value = serde_json::from_str(&line.unwrap()).unwrap();
            match request["method"].as_str().unwrap() {
                "fixture/go" if case == "plan" => {
                    event(
                        "turn/started",
                        json!({"threadId":"thread-1","turn":{"id":"plan-turn"}}),
                    );
                    event(
                        "item/completed",
                        json!({"threadId":"thread-1","turnId":"plan-turn","completedAtMs":1,"item":{"type":"plan","id":"plan-item","text":"approved objective"}}),
                    );
                    event(
                        "turn/completed",
                        json!({"threadId":"thread-1","turn":{"id":"plan-turn","items":[],"status":"completed","error":null}}),
                    );
                }
                "fixture/go" => {}
                "turn/start" if case == "plan" => {
                    assert_eq!(request["params"]["collaborationMode"]["mode"], "default");
                    emit(
                        json!({"id":request["id"],"result":{"turn":{"id":"implementation","items":[],"status":"inProgress","error":null}}}),
                    );
                    event(
                        "turn/started",
                        json!({"threadId":"thread-1","turn":{"id":"implementation"}}),
                    );
                    event(
                        "turn/completed",
                        json!({"threadId":"thread-1","turn":{"id":"implementation","status":"completed"}}),
                    );
                }
                "thread/goal/get" => {
                    emit(
                        json!({"id":request["id"],"result":{"goal": if case == "missing" { serde_json::Value::Null } else { goal("paused") }}}),
                    );
                }
                "thread/goal/set" => {
                    // Snapshot from resume delivered after activation was sent.
                    event("thread/goal/cleared", json!({"threadId":"thread-1"}));
                    event(
                        "thread/goal/updated",
                        json!({"threadId":"thread-1","goal":goal("complete")}),
                    );
                    if case == "reject" {
                        emit(
                            json!({"id":request["id"],"error":{"code":-32602,"message":"activation rejected"}}),
                        );
                        continue;
                    }
                    if case == "resume" {
                        assert!(request["params"]["objective"].is_null());
                        assert!(request["params"].get("tokenBudget").is_none());
                    }
                    if case == "cancel" {
                        continue;
                    }
                    emit(json!({"id":request["id"],"result":{"goal":goal("active")}}));
                    if case == "eof" {
                        return;
                    }
                    // Child-thread notifications must not terminate the parent.
                    event("thread/goal/cleared", json!({"threadId":"child"}));
                    event(
                        "turn/started",
                        json!({"threadId":"thread-1","turn":{"id":"goal-turn"}}),
                    );
                    event(
                        "thread/goal/updated",
                        json!({"threadId":"thread-1","goal":goal("complete")}),
                    );
                    event(
                        "item/completed",
                        json!({"threadId":"thread-1","item":{"type":"agentMessage","text":"FINAL ANSWER AFTER GOAL COMPLETE"}}),
                    );
                    event(
                        "turn/completed",
                        json!({"threadId":"thread-1","turn":{"id":"goal-turn","items":[],"status":if case == "turn-failed" {"failed"} else {"completed"},"error":null}}),
                    );
                }
                other => panic!("unexpected method: {other}"),
            }
        }
    }

    #[derive(Clone)]
    struct Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl tokio::io::AsyncWrite for Capture {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            data: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            self.0.lock().unwrap().extend_from_slice(data);
            std::task::Poll::Ready(Ok(data.len()))
        }
        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn goal_stdio_lifecycle_orders_activation_plan_resume_failure_and_final_answer() {
        use super::super::jsonrpc::{ExitSignalSender, JsonRpcPeer};
        for case in [
            "start",
            "resume",
            "plan",
            "reject",
            "missing",
            "eof",
            "turn-failed",
            "cancel",
        ] {
            let captured = Capture(Default::default());
            let cancel = CancellationToken::new();
            let client = AppServerClient::new(
                LogWriter::new(captured.clone()),
                Some(std::sync::Arc::new(
                    crate::approvals::NoopExecutorApprovalService,
                )),
                false,
                case == "plan",
                if case == "plan" {
                    ExecutionMode::PlanWithGoal
                } else {
                    ExecutionMode::Goal
                },
                None,
                None,
                cancel.clone(),
            );
            client.register_session("thread-1").await.unwrap();
            client.resolved_model.set("gpt-test".into()).unwrap();
            let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "executors::codex::client::version_check_tests::goal_stdio_fixture",
                    "--ignored",
                    "--nocapture",
                ])
                .env("LVK_GOAL_FIXTURE", case)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let (exit_tx, exit_rx) = tokio::sync::oneshot::channel();
            let peer = JsonRpcPeer::spawn(
                child.stdin.take().unwrap(),
                child.stdout.take().unwrap(),
                client.clone(),
                ExitSignalSender::new(exit_tx),
                cancel.clone(),
            );
            client.connect(peer.clone());
            let exercise = async {
                peer.send(&json!({"method":"fixture/go"})).await.unwrap();
                if case != "plan" {
                    if case == "cancel" {
                        cancel.cancel();
                    }
                    let result = if case == "resume" || case == "missing" {
                        client.resume_goal("thread-1".into()).await
                    } else {
                        client
                            .start_goal("thread-1".into(), "new objective".into())
                            .await
                    };
                    if ["reject", "missing", "cancel"].contains(&case) {
                        assert!(result.is_err(), "{case}");
                        peer.request_exit(ExecutorExitResult::Failure);
                    } else {
                        assert!(result.is_ok(), "{case}: {result:?}");
                    }
                }
                let exit = exit_rx.await.unwrap();
                assert_eq!(
                    matches!(exit, ExecutorExitResult::Success),
                    ["start", "resume", "plan"].contains(&case),
                    "{case}"
                );
                if case == "plan" {
                    // Approval switches to Code. Changing reasoning afterwards must
                    // not silently re-enter Plan during implementation.
                    let update = client
                        .build_reasoning_thread_settings_update_params(
                            "thread-1".into(),
                            Some(ProtocolReasoningEffort::High),
                        )
                        .unwrap();
                    assert_eq!(update.collaboration_mode.unwrap().mode, ModeKind::Default);
                }
                if ["start", "resume", "turn-failed"].contains(&case) {
                    assert!(
                        String::from_utf8_lossy(&captured.0.lock().unwrap())
                            .contains("FINAL ANSWER AFTER GOAL COMPLETE"),
                        "{case}: {}",
                        String::from_utf8_lossy(&captured.0.lock().unwrap())
                    );
                }
            };
            tokio::time::timeout(std::time::Duration::from_secs(5), exercise)
                .await
                .unwrap_or_else(|_| panic!("fixture stalled: {case}"));
            cancel.cancel();
            child.kill().await.ok();
            child.wait().await.ok();
        }
    }

    fn goal_client() -> std::sync::Arc<AppServerClient> {
        let client = AppServerClient::new(
            LogWriter::new(tokio::io::sink()),
            None,
            false,
            false,
            ExecutionMode::Goal,
            None,
            None,
            CancellationToken::new(),
        );
        *client.thread_id.try_lock().unwrap() = Some("thread-1".into());
        arm_goal(&client);
        client
    }

    const RESUME_FIXTURE_INSTRUCTIONS: &str = concat!(
        "LVK Change Manifest (CURRENT host identity JSON): ",
        "{\"run_id\":\"current-run\",\"draft_path\":\"drafts/current-run.json\"}\n",
        "Keep fixed repository safety and draft rules."
    );

    #[test]
    #[ignore = "stdio fixture launched by resumed_host_context_is_visible_before_any_new_turn"]
    fn resumed_host_context_stdio_fixture() {
        use std::io::{BufRead, Write};
        let mut lines = std::io::stdin().lock().lines();
        let initialize: serde_json::Value =
            serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(initialize["method"], "initialize");
        println!(
            "{}",
            json!({"id":initialize["id"],"result":{"userAgent":"fixture/0.172.0","codexHome":"/unused-fixture","platformFamily":"unix","platformOs":"linux"}})
        );
        std::io::stdout().flush().unwrap();
        let initialized: serde_json::Value =
            serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(initialized["method"], "initialized");
        let resume: serde_json::Value =
            serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(resume["method"], "thread/resume");
        assert_eq!(
            resume["params"]["developerInstructions"],
            RESUME_FIXTURE_INSTRUCTIONS
        );
        println!(
            "{}",
            json!({"id":resume["id"],"result":{"thread":{"id":"resumed","path":null},"model":"fixture","reasoningEffort":"high"}})
        );
        std::io::stdout().flush().unwrap();
        let injection: serde_json::Value =
            serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(injection["method"], "thread/inject_items");
        assert_eq!(injection["params"]["threadId"], "resumed");
        let item = &injection["params"]["items"][0];
        assert_eq!(item["role"], "developer");
        assert!(
            item["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("drafts/current-run.json")
        );
        assert_eq!(
            item["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Keep fixed repository safety"),
            std::env::var_os("LVK_TEST_REDUCED_INJECTION").is_none()
        );
        let _: codex_protocol::models::ResponseItem = serde_json::from_value(item.clone()).unwrap();
        let response = if std::env::var_os("LVK_TEST_REJECT_INJECTION").is_some() {
            json!({"id":injection["id"],"error":{"code":-32601,"message":"unsupported fixture injection"}})
        } else {
            json!({"id":injection["id"],"result":{}})
        };
        println!("{response}");
        std::io::stdout().flush().unwrap();
    }

    #[tokio::test]
    async fn resumed_host_context_is_visible_before_any_new_turn() {
        use super::super::jsonrpc::{ExitSignalSender, JsonRpcPeer};
        for (mode, reject, reduced, changed) in [
            (ExecutionMode::Code, false, false, false),
            (ExecutionMode::Review, false, false, false),
            (ExecutionMode::Goal, false, false, false),
            (ExecutionMode::Code, true, false, false),
            (ExecutionMode::Code, false, true, false),
            (ExecutionMode::Code, true, true, false),
            (ExecutionMode::Code, false, false, true),
        ] {
            let cancel = CancellationToken::new();
            let captured = Capture(Default::default());
            let client = AppServerClient::new(
                LogWriter::new(captured.clone()),
                None,
                false,
                false,
                mode,
                None,
                None,
                cancel.clone(),
            );
            let directory = tempfile::tempdir().unwrap();
            if reduced || changed {
                let context = crate::instruction_delivery::ResumeInstructions::new(
                    directory.path(),
                    "contract-1",
                    "RUN=current-run draft_path=drafts/current-run.json".into(),
                );
                context.acknowledge("resumed").unwrap();
                let context = if changed {
                    crate::instruction_delivery::ResumeInstructions::new(
                        directory.path(),
                        "contract-2",
                        context.current.clone(),
                    )
                } else {
                    context
                };
                client.set_resume_instructions(context);
            }
            let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
            if reduced {
                command.env("LVK_TEST_REDUCED_INJECTION", "1");
            }
            command.args(["--exact", "executors::codex::client::version_check_tests::resumed_host_context_stdio_fixture", "--ignored", "--nocapture"])
                .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::inherit()).kill_on_drop(true);
            if reject {
                command.env("LVK_TEST_REJECT_INJECTION", "1");
            }
            let mut child = command.spawn().unwrap();
            let (exit_tx, _exit_rx) = tokio::sync::oneshot::channel();
            client.connect(JsonRpcPeer::spawn(
                child.stdin.take().unwrap(),
                child.stdout.take().unwrap(),
                client.clone(),
                ExitSignalSender::new(exit_tx),
                cancel.clone(),
            ));
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                client.initialize().await.unwrap();
                let result = client
                    .thread_resume(codex_app_server_protocol::ThreadResumeParams {
                        thread_id: "resumed".into(),
                        developer_instructions: Some(RESUME_FIXTURE_INSTRUCTIONS.into()),
                        ..Default::default()
                    })
                    .await;
                assert_eq!(result.is_err(), reject);
                if let Some(context) = client.resume_instructions.get() {
                    assert_eq!(context.matches("resumed"), !reject);
                }
                let log = String::from_utf8_lossy(&captured.0.lock().unwrap()).into_owned();
                assert!(log.contains(if reject { "unconfirmed" } else { "accepted" }));
                assert!(child.wait().await.unwrap().success());
            })
            .await
            .expect("resume must acknowledge visible context before continuation");
            cancel.cancel();
        }
    }

    #[tokio::test]
    async fn compaction_instruction_receipt_invalidation_is_scoped_and_idempotent() {
        let client = goal_client();
        let directory = tempfile::tempdir().unwrap();
        let context = crate::instruction_delivery::ResumeInstructions::new(
            directory.path(),
            "fixed",
            "RUN=2".into(),
        );
        context.acknowledge("thread-1").unwrap();
        client.set_resume_instructions(context.clone());
        let child = json!({"method":"item/completed","params":{"threadId":"child","turnId":"t","item":{"type":"contextCompaction","id":"compact-1"}}});
        client
            .process_notification(&child.to_string(), serde_json::from_value(child).unwrap())
            .await
            .unwrap();
        assert!(context.matches("thread-1"));
        for method in ["item/started", "item/completed", "item/completed"] {
            notify(
                &client,
                method,
                json!({"turnId":"t","item":{"type":"contextCompaction","id":"compact-1"}}),
            )
            .await;
            assert!(!context.matches("thread-1"));
        }
        // A failed/aborted compact never restores a success receipt. The next
        // normal continuation must use the full fallback, not a second callback.
        assert!(!context.matches("thread-1"));
        context.acknowledge("thread-1").unwrap();
        notify(
            &client,
            "item/completed",
            json!({"turnId":"t","item":{"type":"contextCompaction","id":"compact-1"}}),
        )
        .await;
        assert!(
            context.matches("thread-1"),
            "a delayed duplicate must not cause another full resend"
        );
        notify(
            &client,
            "item/started",
            json!({"turnId":"t2","item":{"type":"contextCompaction","id":"compact-2"}}),
        )
        .await;
        assert!(!context.matches("thread-1"));
    }

    fn arm_goal(client: &AppServerClient) {
        let mut state = client.goal_lifecycle.lock().unwrap();
        let id = codex_app_server_protocol::RequestId::Integer(99);
        state.begin(id.clone(), "thread-1".into());
        state.acknowledge(&id, "thread-1", "active").unwrap();
    }

    async fn notify(
        client: &AppServerClient,
        method: &str,
        mut params: serde_json::Value,
    ) -> JsonRpcControlFlow {
        params["threadId"] = json!("thread-1");
        if method == "turn/completed" {
            params["turn"]["items"] = json!([]);
            params["turn"]["error"] = serde_json::Value::Null;
        }
        let raw = json!({"method": method, "params": params}).to_string();
        client
            .process_notification(&raw, serde_json::from_str(&raw).unwrap())
            .await
            .unwrap()
    }

    #[test]
    #[ignore = "subprocess fixture for blocked_goal_answer_starts_turn_in_same_thread"]
    fn blocked_goal_answer_stdio_fixture() {
        use std::io::{BufRead, Write};
        let line = std::io::stdin().lock().lines().next().unwrap().unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["method"], "turn/start");
        assert_eq!(request["params"]["threadId"], "thread-1");
        assert_eq!(
            request["params"]["input"][0]["text"],
            "Question: Colour?\nAnswer: Blue"
        );
        println!(
            "{}",
            json!({"id":request["id"],"result":{"turn":{"id":"answer-turn","items":[],"status":"inProgress","error":null}}})
        );
        std::io::stdout().flush().unwrap();
    }

    #[tokio::test]
    async fn blocked_goal_answer_starts_turn_in_same_thread() {
        use super::super::jsonrpc::{ExitSignalSender, JsonRpcPeer};
        let client = goal_client();
        notify(
            &client,
            "thread/goal/updated",
            json!({"goal":{"status":"blocked"}}),
        )
        .await;
        assert!(client.turn_id.lock().await.is_none());
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "executors::codex::client::version_check_tests::blocked_goal_answer_stdio_fixture",
                "--ignored",
                "--nocapture",
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (exit_tx, _) = tokio::sync::oneshot::channel();
        client.connect(JsonRpcPeer::spawn(
            child.stdin.take().unwrap(),
            child.stdout.take().unwrap(),
            client.clone(),
            ExitSignalSender::new(exit_tx),
            client.cancel.clone(),
        ));
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.send_direct_control(DirectControl::Steer {
                text: "Question: Colour?\nAnswer: Blue".into(),
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(client.turn_id.lock().await.as_deref(), Some("answer-turn"));
        assert!(client.goal_lifecycle.lock().unwrap().keep_alive());
        assert!(child.wait().await.unwrap().success());
    }

    #[tokio::test]
    async fn goal_completion_drains_tool_and_final_answer_before_exit() {
        let client = goal_client();
        notify(
            &client,
            "thread/goal/updated",
            json!({"goal":{"status":"active"}}),
        )
        .await;
        notify(&client, "turn/started", json!({"turn":{"id":"turn-1"}})).await;
        assert!(matches!(
            notify(
                &client,
                "thread/goal/updated",
                json!({"goal":{"status":"complete"}})
            )
            .await,
            JsonRpcControlFlow::Continue
        ));
        for method in [
            "item/completed",
            "item/agentMessage/delta",
            "item/completed",
        ] {
            assert!(matches!(
                notify(&client, method, json!({})).await,
                JsonRpcControlFlow::Continue
            ));
        }
        assert!(matches!(
            notify(
                &client,
                "turn/completed",
                json!({"turn":{"id":"old-turn","status":"completed"}})
            )
            .await,
            JsonRpcControlFlow::Continue
        ));
        assert!(matches!(
            notify(
                &client,
                "turn/completed",
                json!({"turn":{"id":"turn-1","status":"completed"}})
            )
            .await,
            JsonRpcControlFlow::Exit(ExecutorExitResult::Success)
        ));
    }

    #[tokio::test]
    async fn code_parent_completion_with_pending_child_exits_failure() {
        let client = AppServerClient::new(
            LogWriter::new(tokio::io::sink()),
            None,
            false,
            false,
            ExecutionMode::Code,
            None,
            None,
            CancellationToken::new(),
        );
        *client.thread_id.lock().await = Some("thread-1".into());
        notify(
            &client,
            "turn/started",
            json!({"turn":{"id":"parent-turn"}}),
        )
        .await;
        notify(
            &client,
            "item/completed",
            json!({"item":{"type":"subAgentActivity","kind":"started","agentThreadId":"child"}}),
        )
        .await;
        assert!(matches!(
            notify(
                &client,
                "turn/completed",
                json!({"turn":{"id":"parent-turn","status":"completed"}})
            )
            .await,
            JsonRpcControlFlow::Exit(ExecutorExitResult::Failure)
        ));
    }

    #[tokio::test]
    async fn parent_success_requires_observed_child_settlement() {
        for status in [
            None,
            Some("running"),
            Some("futureStatus"),
            Some("completed"),
            Some("failed"),
        ] {
            let client = goal_client();
            notify(
                &client,
                "turn/started",
                json!({"turn":{"id":"parent-turn"}}),
            )
            .await;
            notify(&client, "item/completed", json!({"item":{"type":"subAgentActivity","kind":"started","agentThreadId":"child"}})).await;
            if let Some(status) = status {
                let raw = json!({"method":"turn/completed","params":{"threadId":"child","turn":{"id":"child-turn","status":status}}}).to_string();
                assert!(matches!(
                    client
                        .process_notification(&raw, serde_json::from_str(&raw).unwrap())
                        .await
                        .unwrap(),
                    JsonRpcControlFlow::Continue
                ));
            }
            notify(
                &client,
                "thread/goal/updated",
                json!({"goal":{"status":"complete"}}),
            )
            .await;
            let result = notify(
                &client,
                "turn/completed",
                json!({"turn":{"id":"parent-turn","status":"completed"}}),
            )
            .await;
            if matches!(status, Some("completed" | "failed")) {
                assert!(matches!(
                    result,
                    JsonRpcControlFlow::Exit(ExecutorExitResult::Success)
                ));
            } else {
                assert!(matches!(
                    result,
                    JsonRpcControlFlow::Exit(ExecutorExitResult::Failure)
                ));
            }
        }
    }

    #[tokio::test]
    async fn stale_child_completion_cannot_finish_a_new_child_turn() {
        let client = goal_client();
        for (method, turn, status) in [
            ("turn/started", "new", "inProgress"),
            ("turn/completed", "old", "completed"),
        ] {
            let raw = json!({"method":method,"params":{"threadId":"child","turn":{"id":turn,"status":status}}}).to_string();
            client
                .process_notification(&raw, serde_json::from_str(&raw).unwrap())
                .await
                .unwrap();
        }
        assert!(matches!(
            client.checked_success().await.unwrap(),
            ExecutorExitResult::Failure
        ));
    }

    #[tokio::test]
    async fn interrupt_activity_is_not_completion_and_late_activity_preserves_settlement() {
        let client = goal_client();
        for kind in ["started", "interrupted"] {
            notify(
                &client,
                "item/completed",
                json!({"item":{"type":"subAgentActivity","kind":kind,"agentThreadId":"child"}}),
            )
            .await;
            assert!(matches!(
                client.checked_success().await.unwrap(),
                ExecutorExitResult::Failure
            ));
        }
        let raw = json!({"method":"turn/completed","params":{"threadId":"child","turn":{"id":"child-turn","status":"interrupted"}}}).to_string();
        client
            .process_notification(&raw, serde_json::from_str(&raw).unwrap())
            .await
            .unwrap();
        notify(&client, "item/completed", json!({"item":{"type":"subAgentActivity","kind":"interrupted","agentThreadId":"child"}})).await;
        assert!(matches!(
            client.checked_success().await.unwrap(),
            ExecutorExitResult::Success
        ));
        notify(
            &client,
            "item/completed",
            json!({"item":{"type":"subAgentActivity","kind":"interacted","agentThreadId":"child"}}),
        )
        .await;
        assert!(matches!(
            client.checked_success().await.unwrap(),
            ExecutorExitResult::Failure
        ));
        client.child_completion.lock().unwrap().clear();
        // Native interactions with the parent must not make it its own child.
        notify(
            &client,
            "item/completed",
            json!({"item":{"type":"subAgentActivity","kind":"started","agentThreadId":"thread-1"}}),
        )
        .await;
        assert!(matches!(
            client.checked_success().await.unwrap(),
            ExecutorExitResult::Success
        ));
    }

    #[tokio::test]
    async fn collab_tool_completion_does_not_imply_child_completion() {
        let client = goal_client();
        for (status, success) in [
            ("running", false),
            ("completed", true),
            ("pendingInit", false),
            ("shutdown", true),
            ("notFound", false),
        ] {
            notify(&client, "item/completed", json!({"item":{"type":"collabAgentToolCall","status":"completed","receiverThreadIds":["child"],"agentsStates":{"child":{"status":status}}}})).await;
            assert_eq!(
                matches!(
                    client.checked_success().await.unwrap(),
                    ExecutorExitResult::Success
                ),
                success
            );
        }
    }

    #[tokio::test]
    async fn grouped_wait_preserves_settled_receivers_until_explicit_state_changes() {
        // Both collaboration-state and multiplexed child-turn evidence must
        // survive observation-only items, including partial wait results.
        for turn_evidence in [false, true] {
            let client = goal_client();
            notify(
                &client,
                "turn/started",
                json!({"turn":{"id":"parent-turn"}}),
            )
            .await;
            if turn_evidence {
                let raw = json!({"method":"turn/completed","params":{"threadId":"a","turn":{"id":"a-turn","status":"completed"}}}).to_string();
                client
                    .process_notification(&raw, serde_json::from_str(&raw).unwrap())
                    .await
                    .unwrap();
            } else {
                notify(&client, "item/completed", json!({"item":{"type":"collabAgentToolCall","tool":"wait","receiverThreadIds":["a"],"agentsStates":{"a":{"status":"completed"}}}})).await;
            }
            notify(&client, "item/started", json!({"item":{"type":"collabAgentToolCall","tool":"wait","status":"inProgress","receiverThreadIds":["a","b"],"agentsStates":{}}})).await;
            assert!(client.child_completion.lock().unwrap()["a"].1);
            assert!(matches!(
                client.checked_success().await.unwrap(),
                ExecutorExitResult::Failure
            ));
            notify(&client, "item/completed", json!({"item":{"type":"collabAgentToolCall","tool":"wait","status":"completed","receiverThreadIds":["a","b"],"agentsStates":{"b":{"status":"completed"}}}})).await;
            assert!(matches!(
                client.checked_success().await.unwrap(),
                ExecutorExitResult::Success
            ));
            // Explicit nonterminal or unrecognized state overrides old proof,
            // even on a wait. An empty/malformed state is not terminal evidence.
            for state in [
                json!({"status":"running"}),
                json!({"status":"notFound"}),
                json!({"status":"futureStatus"}),
                json!({}),
            ] {
                notify(&client, "item/completed", json!({"item":{"type":"collabAgentToolCall","tool":"wait","receiverThreadIds":["a"],"agentsStates":{"a":state}}})).await;
                assert!(matches!(
                    client.checked_success().await.unwrap(),
                    ExecutorExitResult::Failure
                ));
                notify(&client, "item/completed", json!({"item":{"type":"collabAgentToolCall","tool":"wait","agentsStates":{"a":{"status":"completed"}}}})).await;
            }
            notify(
                &client,
                "thread/goal/updated",
                json!({"goal":{"status":"complete"}}),
            )
            .await;
            assert!(matches!(
                notify(
                    &client,
                    "turn/completed",
                    json!({"turn":{"id":"parent-turn","status":"completed"}})
                )
                .await,
                JsonRpcControlFlow::Exit(ExecutorExitResult::Success)
            ));
        }
    }

    #[tokio::test]
    async fn v2_mailbox_wait_neither_settles_nor_reactivates_children() {
        let client = goal_client();
        notify(
            &client,
            "item/completed",
            json!({"item":{"type":"subAgentActivity","kind":"started","agentThreadId":"child"}}),
        )
        .await;
        for settled in [false, true] {
            if settled {
                let raw = json!({"method":"turn/completed","params":{"threadId":"child","turn":{"id":"child-turn","status":"completed"}}}).to_string();
                client
                    .process_notification(&raw, serde_json::from_str(&raw).unwrap())
                    .await
                    .unwrap();
            }
            // Native multi_agents_v2 wait observes mailbox activity, with no
            // receiver IDs or lifecycle states on either notification.
            for method in ["item/started", "item/completed"] {
                notify(&client, method, json!({"item":{"type":"collabAgentToolCall","tool":"wait","receiverThreadIds":[],"agentsStates":{}}})).await;
                assert_eq!(
                    matches!(
                        client.checked_success().await.unwrap(),
                        ExecutorExitResult::Success
                    ),
                    settled
                );
            }
        }
    }

    #[tokio::test]
    async fn collab_reactivation_without_state_invalidates_previous_completion() {
        for tool in ["resumeAgent", "sendInput", "spawnAgent", "futureTool"] {
            for method in ["item/started", "item/completed"] {
                let client = goal_client();
                notify(&client, "item/completed", json!({"item":{"type":"collabAgentToolCall","tool":"wait","receiverThreadIds":["child"],"agentsStates":{"child":{"status":"completed"}}}})).await;
                assert!(matches!(
                    client.checked_success().await.unwrap(),
                    ExecutorExitResult::Success
                ));
                notify(&client, method, json!({"item":{"type":"collabAgentToolCall","tool":tool,"receiverThreadIds":["child"],"agentsStates":{}}})).await;
                assert!(matches!(
                    client.checked_success().await.unwrap(),
                    ExecutorExitResult::Failure
                ));
                notify(&client, "item/completed", json!({"item":{"type":"collabAgentToolCall","tool":"wait","receiverThreadIds":["child"],"agentsStates":{}}})).await;
                assert!(matches!(
                    client.checked_success().await.unwrap(),
                    ExecutorExitResult::Failure
                ));
                notify(&client, "item/completed", json!({"item":{"type":"collabAgentToolCall","tool":"wait","agentsStates":{"child":{"status":"completed"}}}})).await;
                assert!(matches!(
                    client.checked_success().await.unwrap(),
                    ExecutorExitResult::Success
                ));
            }
        }
    }

    #[tokio::test]
    async fn idle_goal_completion_exits_without_waiting_for_a_nonexistent_turn() {
        let client = goal_client();
        notify(
            &client,
            "thread/goal/updated",
            json!({"goal":{"status":"active"}}),
        )
        .await;
        notify(&client, "turn/started", json!({"turn":{"id":"turn-1"}})).await;
        assert!(matches!(
            notify(
                &client,
                "turn/completed",
                json!({"turn":{"id":"turn-1","status":"completed"}})
            )
            .await,
            JsonRpcControlFlow::Continue
        ));
        assert!(matches!(
            notify(
                &client,
                "thread/goal/updated",
                json!({"goal":{"status":"complete"}})
            )
            .await,
            JsonRpcControlFlow::Exit(ExecutorExitResult::Success)
        ));
    }

    #[tokio::test]
    async fn goal_complete_does_not_hide_turn_failure_or_interruption() {
        for status in ["failed", "interrupted"] {
            let client = goal_client();
            notify(
                &client,
                "thread/goal/updated",
                json!({"goal":{"status":"active"}}),
            )
            .await;
            notify(&client, "turn/started", json!({"turn":{"id":"turn-1"}})).await;
            notify(
                &client,
                "thread/goal/updated",
                json!({"goal":{"status":"complete"}}),
            )
            .await;
            assert!(matches!(
                notify(
                    &client,
                    "turn/completed",
                    json!({"turn":{"id":"turn-1","status":status}})
                )
                .await,
                JsonRpcControlFlow::Exit(ExecutorExitResult::Failure)
            ));
        }
    }

    #[tokio::test]
    async fn clearing_goal_also_drains_an_active_turn_but_exits_when_idle() {
        for active_turn in [false, true] {
            let client = goal_client();
            notify(
                &client,
                "thread/goal/updated",
                json!({"goal":{"status":"active"}}),
            )
            .await;
            if active_turn {
                notify(&client, "turn/started", json!({"turn":{"id":"turn-1"}})).await;
            }
            let result = notify(&client, "thread/goal/cleared", json!({})).await;
            if active_turn {
                assert!(matches!(result, JsonRpcControlFlow::Continue));
                assert!(matches!(
                    notify(
                        &client,
                        "turn/completed",
                        json!({"turn":{"id":"turn-1","status":"completed"}})
                    )
                    .await,
                    JsonRpcControlFlow::Exit(ExecutorExitResult::Success)
                ));
            } else {
                assert!(matches!(
                    result,
                    JsonRpcControlFlow::Exit(ExecutorExitResult::Success)
                ));
            }
        }
    }

    #[test]
    fn resume_goal_preserves_objective_budget_and_accounting() {
        use codex_app_server_protocol::ThreadGoalStatus;
        for status in [
            ThreadGoalStatus::Active,
            ThreadGoalStatus::Paused,
            ThreadGoalStatus::Blocked,
            ThreadGoalStatus::UsageLimited,
            ThreadGoalStatus::BudgetLimited,
        ] {
            let params =
                super::goal_resume_params("existing-thread".into(), Some(&status)).unwrap();
            assert_eq!(params.thread_id, "existing-thread");
            assert!(params.objective.is_none());
            assert!(params.token_budget.is_none());
            assert!(matches!(params.status, Some(ThreadGoalStatus::Active)));
        }
    }

    #[test]
    fn resume_goal_rejects_missing_and_complete_provider_goal() {
        assert!(super::goal_resume_params("thread".into(), None).is_err());
        assert!(
            super::goal_resume_params(
                "thread".into(),
                Some(&codex_app_server_protocol::ThreadGoalStatus::Complete)
            )
            .is_err()
        );
    }

    use codex_protocol::{
        config_types::{CollaborationMode, ModeKind, Settings},
        openai_models::ReasoningEffort as ProtocolReasoningEffort,
    };
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    use super::{
        AppServerClient, ExecutorExitResult, JsonRpcControlFlow, LogWriter, ReasoningEffortUpdate,
        TurnStatus, build_thread_settings_update_params, build_turn_start_params,
        clear_completed_turn, ensure_resumed_thread_id, extract_semver,
        parse_turn_completed_params, reasoning_update_from_thread_settings,
        turn_completion_control_flow,
    };
    use crate::profile::ExecutionMode;

    #[tokio::test]
    async fn malformed_child_and_completion_cannot_report_success() {
        let client = goal_client();
        *client.thread_id.lock().await = Some("thread-1".into());
        let child = json!({"method":"item/started","params":{"threadId":"thread-1","item":{"type":"subAgentActivity","kind":"started"}}});
        client
            .observe_child_completion(&serde_json::from_value(child).unwrap())
            .await;
        assert!(matches!(
            client.checked_success().await.unwrap(),
            ExecutorExitResult::Failure
        ));
        let completion =
            json!({"method":"turn/completed","params":{"turn":{"id":"t","status":"completed"}}});
        assert!(
            client
                .process_notification_inner(
                    &completion.to_string(),
                    serde_json::from_value(completion).unwrap()
                )
                .await
                .is_err()
        );
        assert!(
            parse_turn_completed_params(Some(&json!({"turn":{"id":"t","status":"future"}})))
                .is_err()
        );
    }

    #[test]
    fn turn_completion_statuses_fail_closed() {
        assert!(matches!(
            turn_completion_control_flow(&TurnStatus::Completed, false),
            JsonRpcControlFlow::Exit(ExecutorExitResult::Success)
        ));
        assert!(matches!(
            turn_completion_control_flow(&TurnStatus::Failed, false),
            JsonRpcControlFlow::Exit(ExecutorExitResult::Failure)
        ));
        assert!(matches!(
            turn_completion_control_flow(&TurnStatus::Interrupted, false),
            JsonRpcControlFlow::Exit(ExecutorExitResult::Failure)
        ));
        assert!(matches!(
            turn_completion_control_flow(&TurnStatus::InProgress, false),
            JsonRpcControlFlow::Exit(ExecutorExitResult::Failure)
        ));
        assert!(matches!(
            turn_completion_control_flow(&TurnStatus::Interrupted, true),
            JsonRpcControlFlow::Continue
        ));
        assert!(matches!(
            turn_completion_control_flow(&TurnStatus::Completed, true),
            JsonRpcControlFlow::Continue
        ));
    }

    #[test]
    fn code_review_and_plan_ignore_goal_state_replayed_during_thread_resume() {
        for mode in [
            ExecutionMode::Code,
            ExecutionMode::Review,
            ExecutionMode::Plan,
        ] {
            let client = AppServerClient::new(
                LogWriter::new(tokio::io::sink()),
                None,
                false,
                mode == ExecutionMode::Plan,
                mode,
                None,
                None,
                CancellationToken::new(),
            );

            assert!(client.observe_goal_updated("thread-1", "active").is_none());
            assert!(!client.goal_keeps_run_alive());
            assert!(client.observe_goal_updated("thread-1", "cleared").is_none());
        }
    }

    #[tokio::test]
    async fn review_reports_and_exits_without_plan_goal_or_commit_continuation() {
        let client = AppServerClient::new(
            LogWriter::new(tokio::io::sink()),
            None,
            false,
            false,
            ExecutionMode::Review,
            None,
            None,
            CancellationToken::new(),
        );
        client.set_resolved_model("test-model".into());
        assert_eq!(
            client.initial_collaboration_mode().unwrap().mode,
            ModeKind::Default
        );
        *client.thread_id.lock().await = Some("thread-1".into());
        *client.turn_id.lock().await = Some("turn-1".into());
        // A plan item emitted as review content must not enter the approval transition.
        let params = json!({"threadId":"thread-1", "turnId":"turn-1", "item":{"type":"plan","id":"plan-1","text":"Findings"}});
        let notification = json!({"method":"item/completed", "params":params});
        let raw = notification.to_string();
        client
            .process_notification(&raw, serde_json::from_value(notification).unwrap())
            .await
            .unwrap();
        assert!(client.pending_plan.lock().await.is_none());
        assert!(client.observe_goal_updated("thread-1", "active").is_none());
        assert!(!client.goal_keeps_run_alive());
        let notification = json!({"method":"turn/completed", "params":{"threadId":"thread-1", "turn":{"id":"turn-1","status":"completed","items":[],"error":null}}});
        let raw = notification.to_string();
        let result = client
            .process_notification(&raw, serde_json::from_value(notification).unwrap())
            .await
            .unwrap();
        assert!(matches!(
            result,
            JsonRpcControlFlow::Exit(ExecutorExitResult::Success)
        ));
    }

    #[test]
    fn goal_clear_only_finishes_a_goal_that_was_started_by_this_run() {
        let client = AppServerClient::new(
            LogWriter::new(tokio::io::sink()),
            None,
            false,
            false,
            ExecutionMode::Goal,
            None,
            None,
            CancellationToken::new(),
        );

        assert!(client.observe_goal_updated("thread-1", "cleared").is_none());
        assert!(client.observe_goal_updated("thread-1", "active").is_none());
        assert!(client.goal_keeps_run_alive());
        arm_goal(&client);
        assert!(client.goal_keeps_run_alive());
        assert!(matches!(
            client.observe_goal_updated("thread-1", "cleared"),
            Some(ExecutorExitResult::Success)
        ));
        assert!(!client.goal_keeps_run_alive());

        assert!(client.observe_goal_updated("thread-1", "active").is_none());
        assert!(matches!(
            client.observe_goal_updated("thread-1", "complete"),
            Some(ExecutorExitResult::Success)
        ));
    }

    #[test]
    fn completed_turn_only_clears_the_matching_active_turn() {
        let mut active = Some("turn-1".to_string());
        clear_completed_turn(&mut active, "turn-2");
        assert_eq!(active.as_deref(), Some("turn-1"));

        clear_completed_turn(&mut active, "turn-1");
        assert_eq!(active, None);
    }

    #[test]
    fn turn_completed_params_must_be_present_and_valid() {
        let params = json!({
            "threadId": "thread-1",
            "turn": {
                "id": "turn-1",
                "items": [],
                "status": "completed",
                "error": null,
                "startedAt": null,
                "completedAt": null,
                "durationMs": null
            }
        });

        let completed = parse_turn_completed_params(Some(&params)).expect("valid completion");
        assert_eq!(completed.turn.status, TurnStatus::Completed);
        assert!(parse_turn_completed_params(None).is_err());

        let malformed = json!({ "turn": { "status": "completed" } });
        assert!(parse_turn_completed_params(Some(&malformed)).is_err());
    }

    #[test]
    fn control_responses_ignore_new_history_variants_but_validate_identity_and_status() {
        let history =
            json!([{"type":"subAgentActivity","kind":"completed"}, {"type":"futureItem"}]);
        let resumed: super::ResumedThread = serde_json::from_value(json!({
            "thread":{"id":"thread-1","turns":[{"items":history.clone()}]}, "model":"model"
        }))
        .unwrap();
        assert_eq!(resumed.thread.id, "thread-1");
        assert!(
            serde_json::from_value::<super::ResumedThread>(json!({"thread":{},"model":"model"}))
                .is_err()
        );
        assert!(
            parse_turn_completed_params(Some(
                &json!({"turn":{"id":"t","status":"completed","items":history}})
            ))
            .is_ok()
        );
        assert!(
            parse_turn_completed_params(Some(&json!({"turn":{"id":"t","status":"futureStatus"}})))
                .is_err()
        );
    }

    #[test]
    fn extracts_version_from_user_agent() {
        assert_eq!(
            extract_semver("codex/0.144.1 (Windows 10; x86_64) vibe-codex-executor"),
            Some("0.144.1".to_string())
        );
        assert_eq!(
            extract_semver("codex/1.2.3-alpha.1"),
            Some("1.2.3".to_string())
        );
        assert_eq!(extract_semver("no version here"), None);
    }

    #[test]
    fn runtime_version_is_observation_only() {
        // Newer and older local CLIs are not rejected here. The app-server
        // handshake and subsequent JSON-RPC calls are the compatibility
        // boundary; this parser is only for diagnostics/audit metadata.
        assert_eq!(extract_semver("codex/0.147.0"), Some("0.147.0".to_string()));
        assert_eq!(extract_semver("codex/0.144.1"), Some("0.144.1".to_string()));
        assert_eq!(extract_semver("unknown"), None);
    }

    #[test]
    fn resumed_thread_must_keep_the_requested_id() {
        assert!(ensure_resumed_thread_id("thread-1", "thread-1").is_ok());

        let error = ensure_resumed_thread_id("thread-1", "thread-2")
            .expect_err("a resume response must not silently become a fork");
        assert!(
            error
                .to_string()
                .contains("requested thread-1, got thread-2")
        );
    }

    // Regression: request_id() must handle every ClientRequest variant the
    // client actually sends, or send_request panics at runtime. model_list()
    // sends ModelList, which was missing from the match.
    #[test]
    fn request_id_handles_model_list() {
        use codex_app_server_protocol::{ClientRequest, ModelListParams, RequestId};

        let req = ClientRequest::ModelList {
            request_id: RequestId::Integer(7),
            params: ModelListParams::default(),
        };
        assert_eq!(super::request_id(&req), RequestId::Integer(7));
    }

    #[test]
    fn request_id_handles_turn_steer() {
        use codex_app_server_protocol::{ClientRequest, RequestId, TurnSteerParams, UserInput};

        let request = ClientRequest::TurnSteer {
            request_id: RequestId::Integer(42),
            params: TurnSteerParams {
                thread_id: "thread-test".into(),
                expected_turn_id: "turn-test".into(),
                client_user_message_id: None,
                input: vec![UserInput::Text {
                    text: "answer".into(),
                    text_elements: vec![],
                }],
                responsesapi_client_metadata: None,
                additional_context: None,
            },
        };
        assert_eq!(super::request_id(&request), RequestId::Integer(42));
    }

    #[test]
    fn request_id_handles_goal_and_settings_requests() {
        use codex_app_server_protocol::{
            ClientRequest, RequestId, ThreadGoalClearParams, ThreadGoalGetParams,
            ThreadGoalSetParams, ThreadSettingsUpdateParams,
        };

        let goal_set = ClientRequest::ThreadGoalSet {
            request_id: RequestId::Integer(8),
            params: ThreadGoalSetParams {
                thread_id: "thread_123".to_string(),
                objective: Some("ship slash commands".to_string()),
                status: None,
                token_budget: None,
            },
        };
        assert_eq!(super::request_id(&goal_set), RequestId::Integer(8));

        let goal_get = ClientRequest::ThreadGoalGet {
            request_id: RequestId::Integer(9),
            params: ThreadGoalGetParams {
                thread_id: "thread_123".to_string(),
            },
        };
        assert_eq!(super::request_id(&goal_get), RequestId::Integer(9));

        let goal_clear = ClientRequest::ThreadGoalClear {
            request_id: RequestId::Integer(10),
            params: ThreadGoalClearParams {
                thread_id: "thread_123".to_string(),
            },
        };
        assert_eq!(super::request_id(&goal_clear), RequestId::Integer(10));

        let settings_update = ClientRequest::ThreadSettingsUpdate {
            request_id: RequestId::Integer(11),
            params: ThreadSettingsUpdateParams {
                thread_id: "thread_123".to_string(),
                ..Default::default()
            },
        };
        assert_eq!(super::request_id(&settings_update), RequestId::Integer(11));
    }

    #[test]
    fn initial_collaboration_mode_includes_configured_reasoning_effort() {
        let client = AppServerClient::new(
            LogWriter::new(tokio::io::sink()),
            None,
            false,
            false,
            ExecutionMode::Code,
            None,
            Some(ProtocolReasoningEffort::XHigh),
            CancellationToken::new(),
        );
        client.set_resolved_model("gpt-test".to_string());

        let collaboration_mode = client
            .initial_collaboration_mode()
            .expect("resolved model should build collaboration mode");

        assert_eq!(collaboration_mode.mode, ModeKind::Default);
        assert_eq!(collaboration_mode.settings.model, "gpt-test");
        assert_eq!(
            collaboration_mode.settings.reasoning_effort,
            Some(ProtocolReasoningEffort::XHigh)
        );
    }

    #[test]
    fn turn_start_params_include_explicit_xhigh_effort() {
        let collaboration_mode = CollaborationMode {
            mode: ModeKind::Default,
            settings: Settings {
                model: "gpt-test".to_string(),
                reasoning_effort: Some(ProtocolReasoningEffort::XHigh),
                developer_instructions: None,
            },
        };

        let params = build_turn_start_params(
            "thread_123".to_string(),
            vec![],
            Some(collaboration_mode.clone()),
            Some(ProtocolReasoningEffort::XHigh),
        );

        assert_eq!(params.effort, Some(ProtocolReasoningEffort::XHigh));
        assert_eq!(
            params
                .collaboration_mode
                .as_ref()
                .and_then(|mode| mode.settings.reasoning_effort.clone()),
            Some(ProtocolReasoningEffort::XHigh)
        );
    }

    #[test]
    fn turn_start_params_omit_effort_when_no_override_exists() {
        let params = build_turn_start_params("thread_123".to_string(), vec![], None, None);

        assert_eq!(params.effort, None);
        assert_eq!(params.collaboration_mode, None);
    }

    #[test]
    fn thread_settings_update_params_include_explicit_xhigh_effort() {
        let params = build_thread_settings_update_params(
            "thread_123".to_string(),
            Some(ProtocolReasoningEffort::XHigh),
            None,
        );

        assert_eq!(params.thread_id, "thread_123");
        assert_eq!(params.effort, Some(ProtocolReasoningEffort::XHigh));
        assert_eq!(params.collaboration_mode, None);
    }

    #[test]
    fn live_reasoning_settings_update_sets_effort_in_collaboration_mode() {
        let client = AppServerClient::new(
            LogWriter::new(tokio::io::sink()),
            None,
            false,
            false,
            ExecutionMode::Code,
            None,
            Some(ProtocolReasoningEffort::High),
            CancellationToken::new(),
        );
        client.set_resolved_model("gpt-test".to_string());

        let params = client
            .build_reasoning_thread_settings_update_params(
                "thread_123".to_string(),
                Some(ProtocolReasoningEffort::XHigh),
            )
            .expect("resolved model should build settings update");

        assert_eq!(params.effort, Some(ProtocolReasoningEffort::XHigh));
        assert_eq!(
            params.collaboration_mode.as_ref().map(|mode| mode.mode),
            Some(ModeKind::Default)
        );
        assert_eq!(
            params
                .collaboration_mode
                .as_ref()
                .map(|mode| mode.settings.model.as_str()),
            Some("gpt-test")
        );
        assert_eq!(
            params
                .collaboration_mode
                .as_ref()
                .and_then(|mode| mode.settings.reasoning_effort.clone()),
            Some(ProtocolReasoningEffort::XHigh)
        );
    }

    #[test]
    fn live_reasoning_settings_update_can_clear_effort() {
        let client = AppServerClient::new(
            LogWriter::new(tokio::io::sink()),
            None,
            false,
            false,
            ExecutionMode::Code,
            None,
            Some(ProtocolReasoningEffort::XHigh),
            CancellationToken::new(),
        );
        client.set_resolved_model("gpt-test".to_string());

        let params = client
            .build_reasoning_thread_settings_update_params("thread_123".to_string(), None)
            .expect("resolved model should build settings update");

        assert_eq!(params.effort, None);
        assert_eq!(
            params.collaboration_mode.as_ref().map(|mode| mode.mode),
            Some(ModeKind::Default)
        );
        assert_eq!(
            params
                .collaboration_mode
                .as_ref()
                .map(|mode| mode.settings.model.as_str()),
            Some("gpt-test")
        );
        assert_eq!(
            params
                .collaboration_mode
                .as_ref()
                .and_then(|mode| mode.settings.reasoning_effort.clone()),
            None
        );
        match reasoning_update_from_thread_settings(&params) {
            ReasoningEffortUpdate::Set(None) => {}
            _ => panic!("clear update should be tracked as an explicit reasoning clear"),
        }
    }

    #[test]
    fn thread_settings_update_params_omit_effort_when_no_override_exists() {
        let params = build_thread_settings_update_params("thread_123".to_string(), None, None);

        assert_eq!(params.effort, None);
        assert_eq!(params.collaboration_mode, None);
    }
}

#[cfg(all(test, unix))]
mod approval_regression_tests {
    use super::*;

    struct WaitingService {
        fail: bool,
        requested: tokio::sync::Notify,
        response: Mutex<Option<tokio::sync::oneshot::Sender<ApprovalStatus>>>,
        receiver: Mutex<Option<tokio::sync::oneshot::Receiver<ApprovalStatus>>>,
    }

    #[async_trait]
    impl ExecutorApprovalService for WaitingService {
        async fn create_tool_approval(&self, _: &str) -> Result<String, ExecutorApprovalError> {
            if self.fail {
                return Err(ExecutorApprovalError::request_failed(
                    "fixture service failure",
                ));
            }
            self.requested.notify_one();
            Ok("human-approval-id".into())
        }
        async fn wait_tool_approval(
            &self,
            _: &str,
            cancel: CancellationToken,
        ) -> Result<ApprovalStatus, ExecutorApprovalError> {
            let rx = self.receiver.lock().await.take().unwrap();
            tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(ExecutorApprovalError::Cancelled),
                result = rx => result.map_err(ExecutorApprovalError::request_failed),
            }
        }
        async fn resolve_tool_approval(
            &self,
            id: &str,
            approved: bool,
            reason: Option<String>,
        ) -> Result<(), ExecutorApprovalError> {
            if id != "human-approval-id" {
                return Err(ExecutorApprovalError::ServiceUnavailable);
            }
            self.response
                .lock()
                .await
                .take()
                .ok_or(ExecutorApprovalError::ServiceUnavailable)?
                .send(if approved {
                    ApprovalStatus::Approved
                } else {
                    ApprovalStatus::Denied { reason }
                })
                .map_err(|_| ExecutorApprovalError::ServiceUnavailable)
        }
        async fn create_question_approval(
            &self,
            _: &str,
            _: usize,
        ) -> Result<String, ExecutorApprovalError> {
            Err(ExecutorApprovalError::ServiceUnavailable)
        }
        async fn wait_question_answer(
            &self,
            _: &str,
            _: CancellationToken,
        ) -> Result<QuestionStatus, ExecutorApprovalError> {
            Err(ExecutorApprovalError::ServiceUnavailable)
        }
    }

    #[tokio::test]
    async fn unknown_and_malformed_approval_requests_receive_errors() {
        use super::super::jsonrpc::ExitSignalSender;
        for method in [
            "future/requestApproval",
            "item/commandExecution/requestApproval",
        ] {
            let script = r#"import json,sys
print(json.dumps({'id': 42, 'method': sys.argv[1], 'params': {}}), flush=True)
r=json.loads(sys.stdin.readline())
assert r['id'] == 42 and r['error']['code'] == -32601 and 'result' not in r, r
"#;
            let cancel = CancellationToken::new();
            let client = AppServerClient::new(
                LogWriter::new(tokio::io::sink()),
                None,
                false,
                false,
                ExecutionMode::Code,
                None,
                None,
                cancel.clone(),
            );
            let mut child = tokio::process::Command::new("python3")
                .args(["-c", script, method])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let (tx, _rx) = tokio::sync::oneshot::channel();
            let peer = JsonRpcPeer::spawn(
                child.stdin.take().unwrap(),
                child.stdout.take().unwrap(),
                client.clone(),
                ExitSignalSender::new(tx),
                cancel.clone(),
            );
            client.connect(peer);
            let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
                .await
                .unwrap()
                .unwrap();
            cancel.cancel();
            assert!(status.success(), "{method}");
        }
    }

    #[tokio::test]
    async fn command_file_protocol_preserves_original_ids_and_waits_for_human() {
        use super::super::jsonrpc::ExitSignalSender;
        for kind in ["command", "file"] {
            for action in [
                "accept",
                "reject",
                "feedback",
                "cancel",
                "missing",
                "broken",
                "full-access",
                "legacy-noop",
            ] {
                let trace = tempfile::tempdir().unwrap();
                let (tx, rx) = tokio::sync::oneshot::channel();
                let waiting = Arc::new(WaitingService {
                    fail: action == "broken",
                    requested: Default::default(),
                    response: Mutex::new(Some(tx)),
                    receiver: Mutex::new(Some(rx)),
                });
                let approvals: Option<Arc<dyn ExecutorApprovalService>> = match action {
                    "missing" | "full-access" => None,
                    "legacy-noop" => Some(Arc::new(crate::approvals::NoopExecutorApprovalService)),
                    _ => Some(waiting.clone()),
                };
                let cancel = CancellationToken::new();
                let client = AppServerClient::new(
                    LogWriter::new(tokio::io::sink()),
                    approvals,
                    action == "full-access",
                    false,
                    ExecutionMode::Code,
                    None,
                    None,
                    cancel.clone(),
                );
                let mut child = tokio::process::Command::new("python3")
                    .arg(concat!(
                        env!("CARGO_MANIFEST_DIR"),
                        "/../../tests/supervised/codex_fixture.py"
                    ))
                    .env("LVK_APPROVAL_FIXTURE_TRACE", trace.path())
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .kill_on_drop(true)
                    .spawn()
                    .unwrap();
                let trace_file = trace.path().join(format!("{}.jsonl", child.id().unwrap()));
                let (exit_tx, exit_rx) = tokio::sync::oneshot::channel();
                let peer = JsonRpcPeer::spawn(
                    child.stdin.take().unwrap(),
                    child.stdout.take().unwrap(),
                    client.clone(),
                    ExitSignalSender::new(exit_tx),
                    cancel.clone(),
                );
                client.connect(peer.clone());
                client.set_resolved_model("fixture-model".into());
                client
                    .register_session("01a14fd4-be9a-74e2-bb49-80f5de9932cf")
                    .await
                    .unwrap();
                let exercise = async {
                    peer.send(&serde_json::json!({"method":"fixture/go","scenario":kind}))
                        .await
                        .unwrap();
                    if !matches!(action, "missing" | "broken" | "full-access" | "legacy-noop") {
                        waiting.requested.notified().await;
                        tokio::time::sleep(Duration::from_millis(30)).await;
                        let before = std::fs::read_to_string(&trace_file).unwrap();
                        assert!(
                            !before.contains("\"decision\""),
                            "{kind}/{action}: replied before human"
                        );
                        if action == "cancel" {
                            cancel.cancel();
                        } else {
                            client
                                .send_direct_control(DirectControl::Approve {
                                    request_id: "human-approval-id".into(),
                                    approved: action == "accept",
                                    reason: (action == "feedback")
                                        .then(|| "Do not run this".into()),
                                })
                                .await
                                .unwrap();
                        }
                    }
                    let _ = exit_rx.await.unwrap();
                };
                let result = tokio::time::timeout(Duration::from_secs(5), exercise).await;
                cancel.cancel();
                child.kill().await.ok();
                child.wait().await.unwrap();
                result.unwrap_or_else(|_| panic!("fixture timed out: {kind}/{action}"));
                let records: Vec<Value> = std::fs::read_to_string(trace_file)
                    .unwrap()
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect();
                let responses: Vec<_> = records
                    .iter()
                    .filter(|v| {
                        v["direction"] == "client_to_provider"
                            && v["value"]["result"]["decision"].is_string()
                    })
                    .collect();
                if matches!(action, "missing" | "broken" | "cancel") {
                    assert!(responses.is_empty());
                } else {
                    assert_eq!(responses.len(), 1, "{kind}/{action}");
                    assert_eq!(
                        responses[0]["value"]["id"],
                        if kind == "command" {
                            serde_json::json!(701)
                        } else {
                            serde_json::json!("file-native-702")
                        }
                    );
                    assert_eq!(
                        responses[0]["value"]["result"]["decision"],
                        match action {
                            "accept" | "legacy-noop" => "accept",
                            "reject" => "decline",
                            "feedback" => "cancel",
                            "full-access" => "acceptForSession",
                            _ => unreachable!(),
                        }
                    );
                }
                eprintln!(
                    "protocol {kind}/{action}: {} native response(s), original ID preserved",
                    responses.len()
                );
            }
        }
    }

    // Reproduces the pre-fix host injection through the actual client request path.
    #[tokio::test]
    async fn legacy_noop_injection_accepts_command_and_file_without_a_human() {
        let client = AppServerClient::new(
            LogWriter::new(tokio::io::sink()),
            Some(Arc::new(crate::approvals::NoopExecutorApprovalService)),
            false,
            false,
            ExecutionMode::Code,
            None,
            None,
            CancellationToken::new(),
        );
        for (tool, display) in [
            ("bash", "codex.exec_command"),
            ("edit", "codex.apply_patch"),
        ] {
            let status = tokio::time::timeout(
                Duration::from_millis(200),
                client.request_tool_approval(tool, display, "original-item"),
            )
            .await
            .unwrap()
            .unwrap();
            assert!(matches!(status, ApprovalStatus::Approved));
            eprintln!(
                "BEFORE: {display}, auto_approve=false, Noop -> Approved without human response"
            );
        }
    }
}
