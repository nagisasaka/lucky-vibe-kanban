import { readPushTarget } from '@/shared/components/web-push/pushTarget';
import { errorDiagnostic } from '@/shared/lib/errorDiagnostic';
import { MagnifyingGlassIcon } from '@phosphor-icons/react';
import { useExecutorDiscovery } from '@/shared/hooks/useExecutorDiscovery';
import { getSessionRunStatusLabel } from '@vibe/ui/lib/sessionRuntimeLabels';
import { ExecutionApprovalDetails } from '@vibe/ui/components/ExecutionApprovalDetails';
import { UserContext } from '@/shared/hooks/useUserContext';
import { FollowUpQueue } from './FollowUpQueue';
import { useTranslation } from 'react-i18next';
import { AsyncAgentQuestions } from '@/features/agent-runtime/ui/AsyncAgentQuestions';
import { type AsyncAgentQuestion } from '@/features/agent-runtime/model/asyncAgentQuestions';
import {
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { agentRunsApi } from '@/shared/lib/agentRunApi';
import { useDropzone } from 'react-dropzone';
import {
  BaseAgentCapability,
  AgentGoalStatus,
  ExecutionMode,
  type Session,
  type BaseCodingAgent,
  type ExecutorConfig,
  type SelectedSkill,
  type ResumableAgentSession,
} from 'shared/types';
import { AgentIcon } from '@/shared/components/AgentIcon';
import { useHostId } from '@/shared/providers/HostIdProvider';
import type { StartNewSession } from '@/shared/hooks/workspaceSessionSelection';
import { workspaceSessionKeys } from '@/shared/hooks/workspaceSessionKeys';
import { useWorkspaceExecution } from '@/shared/hooks/useWorkspaceExecution';
import { useWorkspaceRepo } from '@/shared/hooks/useWorkspaceRepo';
import { useWorkspace } from '@/shared/hooks/useWorkspace';
import { useUserSystem } from '@/shared/hooks/useUserSystem';
import WYSIWYGEditor from '@/shared/components/WYSIWYGEditor';
import { useApprovalFeedbackOptional } from '../model/contexts/ApprovalFeedbackContext';
import { useMessageEditContext } from '../model/contexts/MessageEditContext';
import {
  useCanonicalAgentSession,
  useEntries,
  useTokenUsage,
} from '../model/contexts/EntriesContext';
import { useSessionExecutorConfig } from '@/shared/hooks/useSessionExecutorConfig';
import { useReviewOptional } from '@/shared/hooks/useReview';
import { useActions } from '@/shared/hooks/useActions';
import { useTodos } from '../model/hooks/useTodos';
import { useExecutorConfig } from '@/shared/hooks/useExecutorConfig';
import { useSessionMessageEditor } from '../model/hooks/useSessionMessageEditor';
import { useSessionQueueInteraction } from '../model/hooks/useSessionQueueInteraction';
import {
  chatMessageScope,
  deliveryFailure,
  usePendingChatMessages,
} from '../model/pendingChatMessages';
import {
  useSessionSend,
  type PrepareSessionMessage,
} from '../model/hooks/useSessionSend';
import { resumeGoalRequest } from '../model/resumeGoal';
import {
  isSessionDraftSubmissionCurrent,
  type SessionDraftSubmission,
} from '../model/sessionDraft';
import { useSessionAttachments } from '../model/hooks/useSessionAttachments';
import { useMessageEditRetry } from '../model/hooks/useMessageEditRetry';
import { useAgentProviderPolicy } from '@/shared/hooks/useAgentProviderPolicy';
import { useBranchStatus } from '@/shared/hooks/useBranchStatus';
import { useWorkspaceBranch } from '../model/hooks/useWorkspaceBranch';
import { useApprovalMutation } from '../model/hooks/useApprovalMutation';
import { useWorkspacePendingApproval } from '../model/hooks/useWorkspacePendingApproval';
import { useIsMobile } from '@/shared/hooks/useIsMobile';
import { ResolveConflictsDialog } from '@/shared/dialogs/tasks/ResolveConflictsDialog';
import { workspaceSummaryKeys } from '@/shared/hooks/workspaceSummaryKeys';
import { buildAgentPrompt } from '@/shared/lib/promptMessage';
import { formatDateShortWithTime } from '@/shared/lib/date';
import { toPrettyCase } from '@/shared/lib/string';
import {
  SessionChatBox,
  type ExecutionStatus,
  type SessionChatBoxEditorRenderProps,
} from '@vibe/ui/components/SessionChatBox';
import { ProjectContext } from '@/shared/hooks/useProjectContext';
import { ModelSelectorContainer } from '@/shared/components/ModelSelectorContainer';
import {
  AgentSessionResumeChip,
  AgentSessionResumePicker,
} from '@/shared/components/AgentSessionResumePicker';
import {
  useWorkspacePanelState,
  RIGHT_MAIN_PANEL_MODES,
} from '@/shared/stores/useUiPreferencesStore';
import { Actions } from '@/shared/actions';
import {
  isSpecialIcon,
  getActionTooltip,
  resolveLabel,
  isActionEnabled,
  isActionVisible,
  type ActionDefinition,
} from '@/shared/types/actions';
import { SettingsDialog } from '@/shared/dialogs/settings/SettingsDialog';
import { useActionVisibilityContext } from '@/shared/hooks/useActionVisibilityContext';
import { PrCommentsDialog } from '@/shared/dialogs/tasks/PrCommentsDialog';
import type { NormalizedComment } from '@vibe/ui/components/pr-comment-node';
import { useAppNavigation } from '@/shared/hooks/useAppNavigation';
import { sessionsApi } from '@/shared/lib/api';
import { RenameSessionDialog } from '@vibe/ui/components/RenameSessionDialog';
import type { TurnNavigationItem } from '@vibe/ui/components/TurnNavigationPopup';
import { deriveRuntimeActionPolicy } from '@/shared/lib/runtimeActionPolicy';
import { resolveWorkspaceWorkingDirectory } from '@/shared/lib/workspaceContext';
import { isChatBlockingScriptActive } from '@/shared/lib/executionProcessRuntime';
import {
  deriveCanonicalAgentRunActionPolicy,
  findNotifiedPendingControl,
} from '@/features/agent-runtime';
import { canonicalAgentControls } from '../model/canonicalAgentControls';
import { GoalProgressCard } from './GoalProgressCard';
import { useWorkspaceRecord } from '@/shared/hooks/useWorkspaceRecord';
import { ExecutionInspectionPanel } from './ExecutionInspectionPanel';

/** Compute execution status from boolean flags */
function computeExecutionStatus(params: {
  isInFeedbackMode: boolean;
  isInEditMode: boolean;
  isStopping: boolean;
  isQueueLoading: boolean;
  isSendingFollowUp: boolean;
  isQueued: boolean;
  isAgentRunActive: boolean;
}): ExecutionStatus {
  if (params.isInFeedbackMode) return 'feedback';
  if (params.isInEditMode) return 'edit';
  if (params.isStopping) return 'stopping';
  if (params.isQueueLoading) return 'queue-loading';
  if (params.isSendingFollowUp) return 'sending';
  if (params.isQueued) return 'queued';
  if (params.isAgentRunActive) return 'running';
  return 'idle';
}

/** Shared props across all modes */
interface SharedProps {
  /** Available sessions for this workspace */
  sessions: Session[];
  /** Number of files changed in current session */
  filesChanged: number;
  diffStatsStatus?: 'loading' | 'error' | 'degraded' | 'ready';
  /** Number of lines added */
  linesAdded: number;
  /** Number of lines removed */
  linesRemoved: number;
  /** Callback to scroll to previous user message */
  onScrollToPreviousMessage: () => void;
  /** Callback to scroll to bottom of conversation */
  onScrollToBottom: (behavior?: 'auto' | 'smooth') => void;
  /** Callback to scroll to a specific user message by patchKey */
  onScrollToUserMessage: (patchKey: string) => void;
  /** Returns the patchKey of the user message currently visible in the viewport */
  getActiveTurnPatchKey?: () => string | null;
  /** Disable the "view code" click handler (for VS Code extension) */
  disableViewCode: boolean;
  /** Replace diff stats with an "Open Workspace" button in header */
  showOpenWorkspaceButton: boolean;
  /** Default executor config supplied by an embedding workflow/node context. */
  preferredExecutorConfig?: ExecutorConfig | null;
  consultation?: {
    prepareMessage: PrepareSessionMessage;
    hasGraphTarget: boolean;
    draftScopeId: string;
    onStarted: (workspaceId: string, sessionId: string) => void;
  };
}

/** Props for existing session mode */
interface ExistingSessionProps extends SharedProps {
  mode: 'existing-session';
  /** The current session */
  session: Session;
  /** Called when a session is selected */
  onSelectSession: (sessionId: string) => void;
  /** Callback to start new session mode */
  onStartNewSession: (() => void) | undefined;
}

/** Props for new session mode */
interface NewSessionProps extends SharedProps {
  mode: 'new-session';
  /** Workspace ID for creating new sessions */
  workspaceId?: string;
  /** Called when a session is selected */
  onSelectSession: (sessionId: string) => void;
  onNewSessionDraft?: StartNewSession;
}

/** Props for placeholder mode (no workspace selected) */
interface PlaceholderProps extends SharedProps {
  mode: 'placeholder';
}

type SessionChatBoxContainerProps =
  | ExistingSessionProps
  | NewSessionProps
  | PlaceholderProps;

export function SessionChatBoxContainer(props: SessionChatBoxContainerProps) {
  const hostId = useHostId();
  const workspaceId =
    props.mode === 'existing-session'
      ? props.session.workspace_id
      : props.mode === 'new-session'
        ? props.workspaceId
        : undefined;
  const { data: workspace } = useWorkspaceRecord(workspaceId);
  // All entry points (Board, VS Code and main Workspace) share this gate.
  // Do not mount composer hooks/draft/queue effects until usage is known.
  if (workspaceId && workspace?.usage !== 'interactive') {
    if (!workspace || props.mode === 'placeholder') return null;
    return (
      <ExecutionInspectionPanel
        workspace={workspace}
        sessions={props.sessions}
        selectedSessionId={
          props.mode === 'existing-session' ? props.session.id : undefined
        }
        onSelectSession={props.onSelectSession}
      />
    );
  }
  return (
    <InteractiveSessionChatBox
      key={JSON.stringify([
        hostId,
        workspaceId,
        props.mode === 'existing-session' ? props.session.id : props.mode,
      ])}
      {...props}
    />
  );
}

function InteractiveSessionChatBox(props: SessionChatBoxContainerProps) {
  const { t } = useTranslation('common');
  const { t: tasksT } = useTranslation('tasks');
  const {
    mode,
    sessions,
    filesChanged,
    diffStatsStatus,
    linesAdded,
    linesRemoved,
    onScrollToPreviousMessage,
    onScrollToBottom,
    onScrollToUserMessage,
    getActiveTurnPatchKey,
    disableViewCode = false,
    showOpenWorkspaceButton,
    preferredExecutorConfig,
  } = props;

  // Extract mode-specific values
  const session = mode === 'existing-session' ? props.session : undefined;
  const workspaceId =
    mode === 'existing-session'
      ? props.session.workspace_id
      : mode === 'new-session'
        ? props.workspaceId
        : undefined;
  const isNewSessionMode = mode === 'new-session';
  const onSelectSession =
    mode === 'placeholder' ? undefined : props.onSelectSession;
  const onStartNewSession =
    mode === 'existing-session' ? props.onStartNewSession : undefined;
  const onNewSessionDraft =
    mode === 'new-session' ? props.onNewSessionDraft : undefined;

  const sessionId = session?.id;
  const userContext = useContext(UserContext);
  const linkedWorkspace = userContext?.workspaces.find(
    (w) => w.local_workspace_id === workspaceId
  );
  const approvalProjectId = linkedWorkspace?.project_id;
  const project = useContext(ProjectContext);
  const linkedIssueStatus =
    linkedWorkspace?.issue_id &&
    project?.projectId === linkedWorkspace.project_id
      ? project.getIssue(linkedWorkspace.issue_id)?.status_id
      : undefined;
  const consultation = props.consultation;
  const reviewOnly =
    Boolean(consultation) ||
    (!!linkedIssueStatus &&
      project?.getStatus(linkedIssueStatus)?.kind === 'todo');
  const queryClient = useQueryClient();
  const hostId = useHostId();

  const handleRenameSession = useCallback(
    (targetSessionId: string, currentName: string) => {
      void RenameSessionDialog.show({
        currentName,
        onRename: async (newName: string) => {
          await sessionsApi.update(targetSessionId, { name: newName });
          void queryClient.invalidateQueries({
            queryKey: workspaceSessionKeys.byWorkspace(workspaceId, hostId),
          });
        },
      });
    },
    [queryClient, hostId, workspaceId]
  );
  const appNavigation = useAppNavigation();

  const { executeAction } = useActions();
  const actionCtx = useActionVisibilityContext();
  const { rightMainPanelMode, setRightMainPanelMode } =
    useWorkspacePanelState(workspaceId);

  const handleViewCode = useCallback(() => {
    setRightMainPanelMode(
      rightMainPanelMode === RIGHT_MAIN_PANEL_MODES.CHANGES
        ? null
        : RIGHT_MAIN_PANEL_MODES.CHANGES
    );
  }, [rightMainPanelMode, setRightMainPanelMode]);

  const handleOpenWorkspace = useCallback(() => {
    if (!workspaceId) return;
    appNavigation.goToWorkspace(workspaceId);
  }, [appNavigation, workspaceId]);

  // Get entries early to extract pending approval for scratch key
  const { entries } = useEntries();
  const tokenUsageInfo = useTokenUsage();
  const { timeline: canonicalTimeline } = useCanonicalAgentSession();
  const { data: pendingAsyncQuestions } = useQuery({
    queryKey: ['agent-questions', sessionId],
    queryFn: () => agentRunsApi.pendingQuestions(sessionId!),
    enabled: !!sessionId,
    refetchInterval: 3000,
  });
  const asyncQuestions = pendingAsyncQuestions ?? [];
  const activeAgentRun = canonicalTimeline?.activeRun ?? null;
  const latestAgentRun = canonicalTimeline?.latestRun ?? null;
  const activeAgentRunState = activeAgentRun
    ? (activeAgentRun.timeline?.state ?? activeAgentRun.summary.state)
    : null;
  const activeGoal = activeAgentRunState?.goal ?? null;
  const activeAgentRunEvents = useMemo(
    () => activeAgentRun?.timeline?.events ?? [],
    [activeAgentRun]
  );
  const canonicalAgentActionPolicy = useMemo(
    () =>
      deriveCanonicalAgentRunActionPolicy(
        activeAgentRunState,
        activeAgentRunEvents
      ),
    [activeAgentRunEvents, activeAgentRunState]
  );
  const latestAgentRunState = latestAgentRun
    ? (latestAgentRun.timeline?.state ?? latestAgentRun.summary.state)
    : null;
  const notificationParams = new URLSearchParams(window.location.search);
  const notifiedRunId = notificationParams.get('agent_run_id');
  const notifiedTarget = readPushTarget(notificationParams.get('push_target'));
  const notifiedBatch =
    notifiedTarget?.kind === 'async'
      ? `${notifiedTarget.attemptId}:${notifiedTarget.referenceId}:`
      : null;
  const notifiedQuestionIds = notifiedBatch
    ? asyncQuestions
        .filter(
          (question) =>
            question.agent_run_id === notifiedRunId &&
            question.id.startsWith(notifiedBatch)
        )
        .map((question) => question.id)
    : [];
  const notifiedRun = canonicalTimeline?.runs.find(
    (run) => run.summary.agent_run_id === notifiedRunId
  );
  const displayedGoal = activeGoal ?? latestAgentRunState?.goal ?? null;
  const isAgentRunActive = Boolean(activeAgentRun);
  const isAgentRunCancelling = latestAgentRunState?.status === 'cancelling';

  // Extract user messages for turn navigation
  const userMessageTurns: TurnNavigationItem[] = useMemo(() => {
    let turnNumber = 0;
    return entries
      .filter(
        (entry) =>
          entry.type === 'NORMALIZED_ENTRY' &&
          entry.content.entry_type.type === 'user_message'
      )
      .map((entry) => {
        turnNumber++;
        return {
          patchKey: entry.patchKey,
          content:
            entry.type === 'NORMALIZED_ENTRY' ? entry.content.content : '',
          turnNumber,
        };
      });
  }, [entries]);

  // Execution state
  const {
    processes,
    stopExecution: stopStandaloneScripts,
    isStopping: isStandaloneScriptStopping,
  } = useWorkspaceExecution(workspaceId);
  const isStandaloneScriptActive = processes.some(isChatBlockingScriptActive);

  // Mobile layout — enables the enlarged approval footer + one-tap deny
  const isMobile = useIsMobile();

  // Pending approval for this workspace (shared with the mobile approval banner)
  const pendingApproval = useWorkspacePendingApproval();
  const notifiedState =
    notifiedRun?.timeline?.state ?? notifiedRun?.summary.state ?? null;
  const notifiedControl =
    notifiedRunId &&
    notifiedRun?.timeline &&
    notifiedTarget &&
    notifiedTarget.kind !== 'async'
      ? findNotifiedPendingControl(notifiedState, notifiedRun.timeline.events, {
          runId: notifiedRunId,
          attemptId: notifiedTarget.attemptId,
          kind: notifiedTarget.kind,
          referenceId: notifiedTarget.referenceId,
        })
      : null;
  const notifiedControlUsesComposer =
    notifiedControl?.kind === pendingApproval?.kind &&
    notifiedControl?.controlId === pendingApproval?.controlId &&
    pendingApproval?.agentRunId === notifiedRunId;
  const notifiedQuestionUnavailable =
    notifiedTarget?.kind === 'async'
      ? pendingAsyncQuestions !== undefined && notifiedQuestionIds.length === 0
      : notifiedTarget != null &&
        !!notifiedRun?.timeline &&
        notifiedState?.projection_status === 'current' &&
        notifiedControl === null;

  // Use approval_id as scratch key when pending approval exists to avoid
  // prefilling approval response with queued follow-up message
  const scratchId = useMemo(() => {
    if (pendingApproval) {
      return pendingApproval.controlId;
    }
    return isNewSessionMode
      ? (workspaceId ?? consultation?.draftScopeId)
      : sessionId;
  }, [
    pendingApproval,
    isNewSessionMode,
    workspaceId,
    sessionId,
    consultation?.draftScopeId,
  ]);

  // Get repos for file search
  const { repos } = useWorkspaceRepo(workspaceId);
  const workspaceQuery = useWorkspace(workspaceId);
  const repoIds = repos.map((r) => r.id);
  const resumeScopePath = useMemo(
    () =>
      resolveWorkspaceWorkingDirectory({
        containerRef: workspaceQuery.data?.container_ref,
        workingDir: session?.agent_working_dir,
        fallbackRepoName: repos.length === 1 ? repos[0].name : undefined,
      }),
    [repos, session?.agent_working_dir, workspaceQuery.data?.container_ref]
  );

  // Approval feedback context
  const feedbackContext = useApprovalFeedbackOptional();
  const isInFeedbackMode = !!feedbackContext?.activeApproval;

  // Message edit context
  const editContext = useMessageEditContext();
  const isInEditMode = editContext.isInEditMode;

  // Get todos from entries
  const { todos, inProgressTodo } = useTodos(entries);

  // Review comments context (optional - only available when ReviewProvider wraps this)
  const reviewContext = useReviewOptional();
  const reviewMarkdown = useMemo(
    () => reviewContext?.generateReviewMarkdown() ?? '',
    [reviewContext]
  );
  const hasReviewComments = (reviewContext?.comments.length ?? 0) > 0;

  // Approval mutation for approve/deny/answer actions
  const {
    approveAsync,
    denyAsync,
    answerAsync,
    isApproving,
    isDenying,
    isAnswering,
    denyError,
    answerError,
  } = useApprovalMutation();
  const { mutate: cancelAgentRun, isPending: isCancelAgentRunPending } =
    useMutation({
      mutationFn: (agentRunId: string) =>
        canonicalAgentControls.cancel(agentRunId, 'Cancelled by user.'),
      onError: (err) => {
        console.error('Failed to cancel AgentRun:', err);
      },
    });
  const goalControlMutation = useMutation({
    mutationFn: async (
      control:
        | {
            type: 'update';
            agentRunId: string;
            objective?: string;
            status?: AgentGoalStatus;
          }
        | { type: 'clear'; agentRunId: string }
        | { type: 'interrupt'; agentRunId: string }
    ) => {
      if (control.type === 'clear') {
        return canonicalAgentControls.clearGoal(control.agentRunId);
      }
      if (control.type === 'interrupt') {
        return canonicalAgentControls.interruptTurn(control.agentRunId);
      }
      return canonicalAgentControls.updateGoal(control.agentRunId, {
        objective: control.objective,
        status: control.status,
      });
    },
  });
  const steerMutation = useMutation({
    mutationFn: ({
      agentRunId,
      content,
    }: {
      agentRunId: string;
      content: string;
    }) => canonicalAgentControls.steer(agentRunId, content),
  });
  const isStopping =
    isCancelAgentRunPending ||
    isAgentRunCancelling ||
    isStandaloneScriptStopping;

  // Branch status for edit retry and conflict detection
  const { data: branchStatus } = useBranchStatus(workspaceId);

  // Derive conflict state from branch status
  const hasConflicts = useMemo(() => {
    return (
      branchStatus?.some((r) => (r.conflicted_files?.length ?? 0) > 0) ?? false
    );
  }, [branchStatus]);

  const conflictedFilesCount = useMemo(() => {
    return (
      branchStatus?.reduce(
        (sum, r) => sum + (r.conflicted_files?.length ?? 0),
        0
      ) ?? 0
    );
  }, [branchStatus]);

  // Get workspace branch for conflict resolution dialog
  const { branch: attemptBranch } = useWorkspaceBranch(workspaceId);

  // Find the first repo with conflicts (for the resolve dialog)
  const repoWithConflicts = useMemo(
    () =>
      branchStatus?.find(
        (r) => r.is_rebase_in_progress || (r.conflicted_files?.length ?? 0) > 0
      ),
    [branchStatus]
  );

  const handleResolveConflicts = useCallback(() => {
    if (!workspaceId || !repoWithConflicts) return;
    ResolveConflictsDialog.show({
      workspaceId,
      conflictOp: repoWithConflicts.conflict_op ?? 'rebase',
      sourceBranch: attemptBranch,
      targetBranch: repoWithConflicts.target_branch_name,
      conflictedFiles: repoWithConflicts.conflicted_files ?? [],
      repoName: repoWithConflicts.repo_name,
    });
  }, [workspaceId, repoWithConflicts, attemptBranch]);

  // User profiles, config preference, and latest executor from processes
  const { profiles, config, capabilities } = useUserSystem();

  const sessionConfig = useSessionExecutorConfig(
    isNewSessionMode ? undefined : sessionId
  );
  const isSessionConfigReady = isNewSessionMode || sessionConfig.isSuccess;
  // Restore only this Session's immutable launch settings. A fresh Session
  // starts with an explicit preference or the user's defaults, not a sibling.
  const latestConfig = useMemo(() => {
    if (isNewSessionMode || !sessionConfig.isSuccess) return null;
    if (sessionConfig.data) return sessionConfig.data;
    if (session?.executor)
      return { executor: session.executor as BaseCodingAgent };
    return null;
  }, [
    isNewSessionMode,
    sessionConfig.isSuccess,
    sessionConfig.data,
    session?.executor,
  ]);

  const resolvedInitialConfig = preferredExecutorConfig ?? latestConfig;
  const needsExecutorSelection =
    isNewSessionMode ||
    (!session?.executor && !resolvedInitialConfig?.executor);

  // Message editor state
  const {
    localMessage,
    setLocalMessage,
    scratchData,
    hasInitialValue,
    saveToScratch,
    clearDraft,
    cancelDebouncedSave,
    handleMessageChange,
    getDraftRevision,
  } = useSessionMessageEditor({ scratchId });

  // Guard restoration until the first authoritative list confirms it is empty.
  // Keystrokes and attachments record new-session intent as they happen.
  useEffect(() => {
    if (localMessage.trim()) onNewSessionDraft?.('restored-draft');
  }, [localMessage, onNewSessionDraft]);

  // Ref to access current message value for attachment handler
  const localMessageRef = useRef(localMessage);
  useEffect(() => {
    localMessageRef.current = localMessage;
  }, [localMessage]);

  // Attachment handling - insert markdown when attachments are uploaded
  const handleInsertMarkdown = useCallback(
    (markdown: string) => {
      const currentMessage = localMessageRef.current;
      const newMessage = currentMessage.trim()
        ? `${currentMessage}\n\n${markdown}`
        : markdown;
      if (newMessage.trim()) onNewSessionDraft?.();
      setLocalMessage(newMessage);
    },
    [onNewSessionDraft, setLocalMessage]
  );

  const {
    uploadFiles,
    uploadInProgress: attachmentUploadInProgress,
    isUploading: isUploadingAttachments,
    uploadFailed: attachmentUploadFailed,
    localAttachments,
    clearUploadedAttachments,
  } = useSessionAttachments(workspaceId, sessionId, handleInsertMarkdown);
  const scratchExecutorConfig =
    preferredExecutorConfig ?? scratchData?.executor_config ?? undefined;

  // Unified executor + variant + model selector options resolution
  const {
    executorConfig,
    effectiveExecutor,
    selectedVariant,
    executorOptions,
    variantOptions,
    presetOptions,
    setExecutor: setExecutor,
    setVariant: setSelectedVariant,
    setOverrides: setExecutorOverrides,
  } = useExecutorConfig({
    profiles,
    lastUsedConfig: latestConfig,
    scratchConfig: scratchExecutorConfig,
    configExecutorProfile: config?.executor_profile,
    hiddenAgents: config?.hidden_agents,
    onPersist: (cfg) => void saveToScratch(localMessageRef.current, cfg),
  });
  const discovery = useExecutorDiscovery(effectiveExecutor, {
    variant: selectedVariant,
    workspaceId,
    sessionId,
  });
  const providerPolicy = useAgentProviderPolicy(
    effectiveExecutor,
    selectedVariant,
    { workspaceId, sessionId }
  );
  const [stagedResumeSession, setStagedResumeSession] =
    useState<ResumableAgentSession | null>(null);

  const handleExecutorChange = useCallback(
    (executor: BaseCodingAgent) => {
      setStagedResumeSession(null);
      setExecutor(executor);
    },
    [setExecutor]
  );

  useEffect(() => {
    setStagedResumeSession(null);
  }, [workspaceId, sessionId, effectiveExecutor]);

  const supportsContextUsage =
    !!effectiveExecutor &&
    capabilities?.[effectiveExecutor]?.includes(
      BaseAgentCapability.CONTEXT_USAGE
    );

  const activeRunMode = activeAgentRun?.summary.execution_mode;
  const goalAppliesToSteering =
    activeRunMode === ExecutionMode.goal ||
    (activeRunMode == null && activeGoal !== null);
  const steerRunId =
    !consultation &&
    session?.executor === 'CODEX' &&
    activeAgentRun &&
    activeAgentRunState?.status === 'running' &&
    activeAgentRunState.projection_status === 'current' &&
    (!goalAppliesToSteering || activeGoal?.status === AgentGoalStatus.active)
      ? activeAgentRun.summary.agent_run_id
      : null;

  // Navigate to agent settings to customise variants
  const handleCustomise = () => {
    SettingsDialog.show({ initialSection: 'agents' });
  };

  const [selectedSkills, setSelectedSkills] = useState<SelectedSkill[]>([]);

  useEffect(() => {
    setSelectedSkills([]);
  }, [hostId, sessionId, workspaceId]);

  // Queue interaction
  const {
    isQueued,
    messages: queuedMessages,
    paused: queuePaused,
    pauseReason: queuePauseReason,
    editQueue,
    resumeQueue,
    queueError,
    isQueueLoading,
    queueMessage,
    cancelQueue,
    refreshQueueStatus,
  } = useSessionQueueInteraction({ sessionId });

  // Send actions
  const {
    send,
    isSending,
    error: sendError,
    clearError,
  } = useSessionSend({
    sessionId,
    workspaceId,
    isNewSessionMode,
    onSelectSession,
    executorConfig,
    prepareMessage: consultation?.prepareMessage,
  });
  const [consultationQueueError, setConsultationQueueError] =
    useState<string>();
  const consultationQueuePending = useRef(false);

  const handleAsyncAnswer = useCallback(
    async (
      question: AsyncAgentQuestion,
      answer: string,
      retryUnconfirmed: boolean
    ) => {
      if (!sessionId || !isSessionConfigReady || !executorConfig) {
        throw new Error(t('common:asyncQuestions.sendFailed'));
      }
      try {
        await agentRunsApi.answerQuestion(
          sessionId,
          question.id,
          answer,
          retryUnconfirmed
        );
      } finally {
        await queryClient.invalidateQueries({
          queryKey: ['agent-questions', sessionId],
        });
      }
    },
    [sessionId, isSessionConfigReady, executorConfig, queryClient, t]
  );

  const currentDraft = useRef<SessionDraftSubmission>({
    scope: '',
    revision: 0,
    content: '',
  });
  const composerMounted = useRef(true);
  useEffect(() => {
    composerMounted.current = true;
    return () => {
      composerMounted.current = false;
    };
  }, []);
  currentDraft.current = {
    scope: JSON.stringify([hostId, workspaceId, sessionId, scratchId]),
    revision: getDraftRevision(),
    content: JSON.stringify({
      localMessage,
      executorConfig,
      selectedSkills,
      localAttachments,
      comments: reviewContext?.comments,
      commentDrafts: reviewContext?.drafts,
      stagedResumeSession,
      resumeScopePath,
    }),
  };
  const isCurrentSubmission = useCallback(
    (submission: SessionDraftSubmission) =>
      composerMounted.current &&
      isSessionDraftSubmissionCurrent(
        { ...currentDraft.current, revision: getDraftRevision() },
        submission
      ),
    [getDraftRevision]
  );

  const isConsultation = Boolean(consultation);
  const submissionConfig = useMemo(
    () =>
      isConsultation && executorConfig
        ? { ...executorConfig, execution_mode: ExecutionMode.review }
        : executorConfig,
    [isConsultation, executorConfig]
  );

  const handleSend = useCallback(async () => {
    if (!isSessionConfigReady || attachmentUploadInProgress()) return;
    if (!executorConfig || (consultation && !localMessage.trim())) return;
    const submission = {
      ...currentDraft.current,
      revision: getDraftRevision(),
    };
    cancelDebouncedSave();
    // Ordered with conditional deletion, including when launch is faster than
    // persistence. Newer edits enqueue after this snapshot and are retained.
    void saveToScratch(localMessage, executorConfig);
    const { prompt, isSlashCommand } = consultation
      ? { prompt: localMessage.trim(), isSlashCommand: false }
      : buildAgentPrompt(localMessage, [reviewMarkdown]);

    onScrollToBottom('auto');

    const success = await send(prompt, isSlashCommand ? [] : selectedSkills, {
      executorConfig: submissionConfig ?? undefined,
      resumeSessionId: consultation
        ? undefined
        : stagedResumeSession?.agent_session_id,
      resumeScopePath: consultation ? undefined : resumeScopePath,
    });
    if (success?.createdSessionId && success.workspaceId && consultation) {
      consultation.onStarted(success.workspaceId, success.createdSessionId);
    }
    if (success && isCurrentSubmission(submission)) {
      cancelDebouncedSave();
      setLocalMessage('');
      setSelectedSkills([]);
      setStagedResumeSession(null);
      clearUploadedAttachments();
      void clearDraft({
        type: 'DRAFT_FOLLOW_UP',
        data: { message: localMessage, executor_config: executorConfig },
      }).catch((error) =>
        console.error('Failed to acknowledge submitted draft', error)
      );
      if (!isSlashCommand) {
        reviewContext?.clearComments();
      }
      if (success.createdSessionId && !consultation) {
        onSelectSession?.(success.createdSessionId);
      }
      // Follow intent was enabled at submission. A delayed ACK must not
      // override a subsequent deliberate scroll into history.
    }
  }, [
    onScrollToBottom,
    isSessionConfigReady,
    attachmentUploadInProgress,
    executorConfig,
    getDraftRevision,
    saveToScratch,
    isCurrentSubmission,
    onSelectSession,
    send,
    localMessage,
    reviewMarkdown,
    selectedSkills,
    stagedResumeSession?.agent_session_id,
    resumeScopePath,
    submissionConfig,
    cancelDebouncedSave,
    setLocalMessage,
    clearUploadedAttachments,
    clearDraft,
    reviewContext,
    consultation,
  ]);

  // Track canonical run discovery for queue refresh.
  const agentRunCount = canonicalTimeline?.runs.length ?? 0;
  const prevAgentRunCountRef = useRef(agentRunCount);

  // Refresh queue status when a canonical run stops or a new run appears.
  useEffect(() => {
    const prevCount = prevAgentRunCountRef.current;
    prevAgentRunCountRef.current = agentRunCount;

    if (!workspaceId) return;

    if (!isAgentRunActive) {
      refreshQueueStatus();
      return;
    }

    if (agentRunCount > prevCount) {
      refreshQueueStatus();
    }
  }, [agentRunCount, isAgentRunActive, workspaceId, refreshQueueStatus]);

  // Queue message handler
  const handleRunningMessage = useCallback(
    async (steer: boolean) => {
      if (
        attachmentUploadInProgress() ||
        !isSessionConfigReady ||
        (consultation &&
          (steer || consultationQueuePending.current || !localMessage.trim()))
      )
        return;
      if (steer && !steerRunId) return;
      // Allow queueing if there's a message OR review comments, and we have a config
      if (
        (!localMessage.trim() && !reviewMarkdown) ||
        !executorConfig ||
        !submissionConfig
      )
        return;
      const submission = {
        ...currentDraft.current,
        revision: getDraftRevision(),
      };

      const { prompt } = buildAgentPrompt(localMessage, [reviewMarkdown]);
      cancelDebouncedSave();
      void saveToScratch(localMessage, executorConfig);

      if (steer && steerRunId) {
        const pending = usePendingChatMessages.getState();
        const pendingId = pending.begin(
          chatMessageScope(hostId, workspaceId, sessionId),
          prompt,
          entries
        );
        onScrollToBottom('auto');
        try {
          await steerMutation.mutateAsync({
            agentRunId: steerRunId,
            content: prompt,
          });
          pending.update(pendingId, {
            state: 'accepted',
            runId: steerRunId,
          });
        } catch (error) {
          pending.update(pendingId, deliveryFailure(error));
          return;
        }
        if (!isCurrentSubmission(submission)) return;
        cancelDebouncedSave();
        setLocalMessage('');
        setSelectedSkills([]);
        clearUploadedAttachments();
        reviewContext?.clearComments();
        void clearDraft({
          type: 'DRAFT_FOLLOW_UP',
          data: { message: localMessage, executor_config: executorConfig },
        }).catch((error) =>
          console.error('Failed to acknowledge steered draft', error)
        );
        return;
      }

      let queuedPrompt = prompt;
      if (consultation) {
        consultationQueuePending.current = true;
        setConsultationQueueError(undefined);
        try {
          queuedPrompt = (
            await consultation.prepareMessage(prompt, workspaceId)
          ).prompt;
        } catch (error) {
          setConsultationQueueError(
            `${tasksT('sessionRuntime.preparationFailed')} ${errorDiagnostic(error)}`
          );
          consultationQueuePending.current = false;
          return;
        }
      }
      try {
        await queueMessage(queuedPrompt, submissionConfig, selectedSkills);
      } catch (error) {
        if (consultation)
          setConsultationQueueError(
            `${tasksT(
              deliveryFailure(error).state === 'failed'
                ? 'sessionRuntime.submissionRejected'
                : 'sessionRuntime.submissionUnconfirmed'
            )} ${errorDiagnostic(error)}`
          );
        return;
      } finally {
        consultationQueuePending.current = false;
      }

      if (!isCurrentSubmission(submission)) return;

      // Clear local state after queueing (same as handleSend)
      setLocalMessage('');
      setSelectedSkills([]);
      clearUploadedAttachments();
      reviewContext?.clearComments();
      void clearDraft({
        type: 'DRAFT_FOLLOW_UP',
        data: { message: localMessage, executor_config: executorConfig },
      }).catch((error) =>
        console.error('Failed to acknowledge queued draft', error)
      );
    },
    [
      isSessionConfigReady,
      attachmentUploadInProgress,
      isCurrentSubmission,
      getDraftRevision,
      clearDraft,
      selectedSkills,
      localMessage,
      reviewMarkdown,
      executorConfig,
      queueMessage,
      submissionConfig,
      cancelDebouncedSave,
      saveToScratch,
      setLocalMessage,
      clearUploadedAttachments,
      reviewContext,
      steerRunId,
      steerMutation,
      hostId,
      workspaceId,
      sessionId,
      entries,
      onScrollToBottom,
      consultation,
      tasksT,
    ]
  );

  // Editor change handler
  const handleEditorChange = useCallback(
    (value: string) => {
      if (value.trim()) onNewSessionDraft?.();
      if (executorConfig) {
        handleMessageChange(value, executorConfig);
      } else {
        setLocalMessage(value);
      }
      if (sendError) clearError();
    },
    [
      handleMessageChange,
      executorConfig,
      onNewSessionDraft,
      sendError,
      clearError,
      setLocalMessage,
    ]
  );

  // Handle feedback submission
  const handleSubmitFeedback = useCallback(async () => {
    if (!feedbackContext || !localMessage.trim()) return;
    const submission = {
      ...currentDraft.current,
      revision: getDraftRevision(),
    };
    try {
      await feedbackContext.submitFeedback(localMessage);
      if (!isCurrentSubmission(submission)) return;
      cancelDebouncedSave();
      setLocalMessage('');
      if (scratchData)
        await clearDraft({ type: 'DRAFT_FOLLOW_UP', data: scratchData });
    } catch {
      // Error is handled in context
    }
  }, [
    feedbackContext,
    localMessage,
    cancelDebouncedSave,
    setLocalMessage,
    clearDraft,
    scratchData,
    getDraftRevision,
    isCurrentSubmission,
  ]);

  // Handle cancel feedback mode
  const handleCancelFeedback = useCallback(() => {
    feedbackContext?.exitFeedbackMode();
  }, [feedbackContext]);

  // Message edit retry mutation
  const editRetryMutation = useMessageEditRetry(sessionId ?? '', () => {
    // On success, clear edit mode and reset editor
    editContext.cancelEdit();
    cancelDebouncedSave();
    setLocalMessage('');
  });

  const canAttach = !!workspaceId && !workspaceQuery.data?.archived;
  const areAttachmentInputsDisabled =
    !canAttach ||
    isUploadingAttachments ||
    isSending ||
    isStopping ||
    !!feedbackContext?.isSubmitting ||
    editRetryMutation.isPending ||
    isApproving ||
    isDenying ||
    isAnswering;

  const onDrop = useCallback(
    (acceptedFiles: File[]) => {
      if (acceptedFiles.length > 0) {
        uploadFiles(acceptedFiles);
      }
    },
    [uploadFiles]
  );

  const { getRootProps, getInputProps, isDragActive } = useDropzone({
    onDrop,
    disabled: areAttachmentInputsDisabled,
    noClick: true,
    noKeyboard: true,
  });

  // Handle edit submission
  const handleSubmitEdit = useCallback(async () => {
    if (!editContext.activeEdit || !localMessage.trim() || !executorConfig)
      return;
    editRetryMutation.mutate({
      message: localMessage,
      executorConfig,
      executionProcessId: editContext.activeEdit.processId,
      branchStatus,
      processes,
    });
  }, [
    editContext.activeEdit,
    localMessage,
    executorConfig,
    branchStatus,
    processes,
    editRetryMutation,
  ]);

  // Handle cancel edit mode
  const handleCancelEdit = useCallback(() => {
    editContext.cancelEdit();
    setLocalMessage('');
  }, [editContext, setLocalMessage]);

  // Populate editor with original message when entering edit mode
  const prevEditRef = useRef(editContext.activeEdit);
  useEffect(() => {
    if (editContext.activeEdit && !prevEditRef.current) {
      // Just entered edit mode - populate with original message
      setLocalMessage(editContext.activeEdit.originalMessage);
    }
    prevEditRef.current = editContext.activeEdit;
  }, [editContext.activeEdit, setLocalMessage]);

  // Handle inserting PR comments into the message editor
  const handleInsertPrComments = useCallback(async () => {
    if (!workspaceId) return;
    const repoId = repos[0]?.id;
    if (!repoId) return;

    const result = await PrCommentsDialog.show({
      workspaceId: workspaceId,
      repoId,
    });
    if (result.comments.length > 0) {
      const markdownBlocks = result.comments.map((comment) => {
        const payload: NormalizedComment = {
          id:
            comment.comment_type === 'general'
              ? comment.id
              : comment.id.toString(),
          comment_type: comment.comment_type,
          author: comment.author,
          body: comment.body,
          created_at: comment.created_at,
          url: comment.url,
          ...(comment.comment_type === 'review' && {
            path: comment.path,
            line: comment.line != null ? Number(comment.line) : null,
            diff_hunk: comment.diff_hunk,
          }),
        };
        return '```gh-comment\n' + JSON.stringify(payload, null, 2) + '\n```';
      });
      handleInsertMarkdown(markdownBlocks.join('\n\n'));
    }
  }, [workspaceId, repos, handleInsertMarkdown]);

  // Toolbar actions handler
  const handleToolbarAction = useCallback(
    (action: ActionDefinition) => {
      if (action.requiresTarget && workspaceId) {
        executeAction(action, workspaceId);
      } else {
        executeAction(action);
      }
    },
    [executeAction, workspaceId]
  );

  // Define which actions appear in the toolbar
  const toolbarActionsList = useMemo(
    () =>
      [Actions.StartReview].filter((action) =>
        isActionVisible(action, actionCtx)
      ),
    [actionCtx]
  );

  const toolbarActionItems = useMemo(
    () =>
      toolbarActionsList.flatMap((action) => {
        if (isSpecialIcon(action.icon)) {
          return [];
        }

        const label = resolveLabel(action, undefined, t);

        return [
          {
            id: action.id,
            icon: action.icon,
            label,
            tooltip: getActionTooltip(action, actionCtx, t),
            disabled: !isActionEnabled(action, actionCtx),
            onClick: () => handleToolbarAction(action),
          },
        ];
      }),
    [toolbarActionsList, actionCtx, handleToolbarAction, t]
  );

  // Handle approve action
  const handleApprove = useCallback(async () => {
    if (pendingApproval?.kind !== 'approval') return;

    // Exit feedback mode if active
    feedbackContext?.exitFeedbackMode();

    try {
      await approveAsync({
        approvalId: pendingApproval.approvalId,
        agentRunId: pendingApproval.agentRunId,
      });

      // Invalidate workspace summary cache to update sidebar
      queryClient.invalidateQueries({ queryKey: workspaceSummaryKeys.all });
      onScrollToBottom();
    } catch {
      // Error is handled by mutation
    }
  }, [
    pendingApproval,
    feedbackContext,
    approveAsync,
    queryClient,
    onScrollToBottom,
  ]);

  // Handle request changes (deny with feedback)
  const handleRequestChanges = useCallback(async () => {
    if (pendingApproval?.kind !== 'approval' || !localMessage.trim()) return;
    const submission = {
      ...currentDraft.current,
      revision: getDraftRevision(),
    };

    try {
      await denyAsync({
        approvalId: pendingApproval.approvalId,
        agentRunId: pendingApproval.agentRunId,
        reason: localMessage.trim(),
      });
      if (!isCurrentSubmission(submission)) return;
      cancelDebouncedSave();
      setLocalMessage('');
      if (scratchData)
        await clearDraft({ type: 'DRAFT_FOLLOW_UP', data: scratchData });

      // Invalidate workspace summary cache to update sidebar
      queryClient.invalidateQueries({ queryKey: workspaceSummaryKeys.all });
      onScrollToBottom();
    } catch {
      // Error is handled by mutation
    }
  }, [
    pendingApproval,
    localMessage,
    denyAsync,
    cancelDebouncedSave,
    setLocalMessage,
    clearDraft,
    queryClient,
    onScrollToBottom,
    scratchData,
    getDraftRevision,
    isCurrentSubmission,
  ]);

  // Handle one-tap deny (reason optional): sends the typed text as the reason
  // when present, otherwise a default reason. Mirrors handleRequestChanges but
  // does not require the composer to be non-empty — this powers the mobile
  // approval footer's dedicated Deny button.
  const handleDeny = useCallback(async () => {
    if (pendingApproval?.kind !== 'approval') return;
    const submission = {
      ...currentDraft.current,
      revision: getDraftRevision(),
    };

    try {
      await denyAsync({
        approvalId: pendingApproval.approvalId,
        agentRunId: pendingApproval.agentRunId,
        reason: localMessage.trim() || 'User denied this tool use request.',
      });
      if (!isCurrentSubmission(submission)) return;
      if (localMessage.trim()) {
        cancelDebouncedSave();
        setLocalMessage('');
        if (scratchData)
          await clearDraft({ type: 'DRAFT_FOLLOW_UP', data: scratchData });
      }

      // Invalidate workspace summary cache to update sidebar
      queryClient.invalidateQueries({ queryKey: workspaceSummaryKeys.all });
      onScrollToBottom();
    } catch {
      // Error is handled by mutation
    }
  }, [
    pendingApproval,
    localMessage,
    denyAsync,
    cancelDebouncedSave,
    setLocalMessage,
    clearDraft,
    queryClient,
    onScrollToBottom,
    scratchData,
    getDraftRevision,
    isCurrentSubmission,
  ]);

  // Handle AskUserQuestion answer submission
  const handleAnswerQuestion = useCallback(
    async (answers: Array<{ question: string; answer: string[] }>) => {
      if (pendingApproval?.kind !== 'input') return;

      try {
        await answerAsync({
          agentRunId: pendingApproval.agentRunId,
          inputId: pendingApproval.inputId,
          answers,
        });
        queryClient.invalidateQueries({
          queryKey: workspaceSummaryKeys.all,
        });
        onScrollToBottom();
      } catch {
        // Error is handled by mutation
      }
    },
    [pendingApproval, answerAsync, queryClient, onScrollToBottom]
  );

  const isApprovalTimedOut = false;

  const handleStop = useCallback(() => {
    if (activeAgentRun) {
      if (
        !canonicalAgentActionPolicy.cancel.allowed ||
        isCancelAgentRunPending
      ) {
        return;
      }
      cancelAgentRun(activeAgentRun.summary.agent_run_id);
      return;
    }

    if (isStandaloneScriptActive && !isStandaloneScriptStopping) {
      void stopStandaloneScripts();
    }
  }, [
    activeAgentRun,
    cancelAgentRun,
    canonicalAgentActionPolicy.cancel.allowed,
    isCancelAgentRunPending,
    isStandaloneScriptActive,
    isStandaloneScriptStopping,
    stopStandaloneScripts,
  ]);

  const hasMessageContent =
    !isUploadingAttachments &&
    (localMessage.trim().length > 0 || reviewMarkdown.length > 0);
  const canPrepareInitialWorkspace =
    isNewSessionMode && consultation?.hasGraphTarget === true;
  const runtimeActionPolicy = useMemo(
    () =>
      deriveRuntimeActionPolicy({
        hasContent: hasMessageContent,
        hasWorkspace: !!workspaceId,
        canPrepareInitialWorkspace,
        hasSession: !!sessionId,
        hasExecutor: !!executorConfig && isSessionConfigReady,
        isNewSessionMode,
        hasPriorAgentRun: (canonicalTimeline?.runs.length ?? 0) > 0,
        isAgentRunActive,
        isAgentRunCancelling,
        isLatestAgentRunTerminal: canonicalTimeline?.isTerminal ?? false,
        isStandaloneScriptActive,
        canCancelAgentRun: canonicalAgentActionPolicy.cancel.allowed,
        canResolveApproval: canonicalAgentActionPolicy.resolve_approval.allowed,
        canSubmitInput: canonicalAgentActionPolicy.submit_input.allowed,
        isSending,
        isStopping,
        isQueueLoading: isQueueLoading || steerMutation.isPending,
        isQueued,
        hasPendingApproval: pendingApproval?.kind === 'approval',
        hasPendingQuestion: pendingApproval?.kind === 'input',
        isApprovalTimedOut,
        isApprovalSubmitting: isApproving || isDenying,
        isQuestionSubmitting: isAnswering,
        providerPolicy,
      }),
    [
      hasMessageContent,
      canPrepareInitialWorkspace,
      workspaceId,
      sessionId,
      executorConfig,
      isSessionConfigReady,
      isNewSessionMode,
      canonicalTimeline?.runs.length,
      canonicalTimeline?.isTerminal,
      isAgentRunActive,
      isAgentRunCancelling,
      canonicalAgentActionPolicy.cancel.allowed,
      canonicalAgentActionPolicy.resolve_approval.allowed,
      canonicalAgentActionPolicy.submit_input.allowed,
      isStandaloneScriptActive,
      isSending,
      isStopping,
      isQueueLoading,
      steerMutation.isPending,
      isQueued,
      pendingApproval,
      isApprovalTimedOut,
      isApproving,
      isDenying,
      isAnswering,
      providerPolicy,
    ]
  );

  const status = computeExecutionStatus({
    isInFeedbackMode,
    isInEditMode,
    isStopping,
    isQueueLoading: isQueueLoading || steerMutation.isPending,
    isSendingFollowUp: isSending,
    isQueued: false,
    isAgentRunActive: isAgentRunActive || isStandaloneScriptActive,
  });

  // Local edits mark the draft initialized even before its server snapshot arrives.
  // Do not hide those edits behind the outstanding loading request.
  const editorValue = hasInitialValue ? localMessage : '';

  const renderEditor = useCallback(
    ({
      focusKey,
      placeholder,
      value,
      onChange,
      onCmdEnter,
      disabled,
      repoIds,
      executor,
      onPasteFiles,
      localAttachments,
    }: SessionChatBoxEditorRenderProps<BaseCodingAgent>) => (
      <WYSIWYGEditor
        plainText
        key={focusKey}
        placeholder={placeholder}
        value={value}
        onChange={onChange}
        onCmdEnter={onCmdEnter}
        disabled={disabled}
        className="min-h-double max-h-[50vh] overflow-y-auto"
        repoIds={repoIds}
        executor={executor}
        discovery={discovery}
        executorVariant={selectedVariant}
        selectedSkills={selectedSkills}
        onSelectedSkillsChange={setSelectedSkills}
        workspaceId={workspaceId}
        sessionId={sessionId}
        autoFocus
        onPasteFiles={onPasteFiles}
        localAttachments={localAttachments}
        sendShortcut="Enter"
      />
    ),
    [discovery, selectedSkills, selectedVariant, sessionId, workspaceId]
  );

  const resumePickerNode =
    !consultation && resumeScopePath && effectiveExecutor ? (
      <AgentSessionResumePicker
        scopePath={resumeScopePath}
        executor={effectiveExecutor}
        selectedSessionId={stagedResumeSession?.agent_session_id}
        disabled={isSending || isStopping || isAgentRunActive}
        onSelect={setStagedResumeSession}
      />
    ) : undefined;

  const modelSelectorNode =
    effectiveExecutor || stagedResumeSession || consultation ? (
      <>
        {consultation && (
          <span
            className="inline-flex items-center gap-half px-half text-xs text-normal"
            title={t('modelSelector.reviewHint')}
          >
            <MagnifyingGlassIcon aria-hidden="true" className="size-icon-xs" />
            {t('modelSelector.modeReview')}
          </span>
        )}
        {effectiveExecutor && (
          <ModelSelectorContainer
            discovery={discovery}
            agent={effectiveExecutor}
            reviewOnly={reviewOnly}
            fixedReview={Boolean(consultation)}
            workspaceId={workspaceId}
            sessionId={sessionId}
            onAdvancedSettings={handleCustomise}
            presets={variantOptions}
            selectedPreset={selectedVariant}
            onPresetSelect={setSelectedVariant}
            onOverrideChange={setExecutorOverrides}
            executorConfig={executorConfig}
            presetOptions={presetOptions}
          />
        )}
        {effectiveExecutor === 'CLAUDE_CODE' &&
          providerPolicy?.diagnostics.map((diagnostic) => (
            <p
              key={diagnostic.kind}
              role="status"
              className="text-xs text-error"
            >
              {diagnostic.message}
            </p>
          ))}
        {stagedResumeSession && (
          <AgentSessionResumeChip
            session={stagedResumeSession}
            onClear={() => setStagedResumeSession(null)}
          />
        )}
      </>
    ) : undefined;

  // In placeholder mode, render a disabled version to maintain visual structure
  if (mode === 'placeholder') {
    return (
      <SessionChatBox<BaseCodingAgent>
        status="idle"
        renderEditor={renderEditor}
        repoIds={repoIds}
        tokenUsageInfo={tokenUsageInfo}
        supportsContextUsage={false}
        formatExecutorLabel={toPrettyCase}
        formatSessionDate={(createdAt) =>
          formatDateShortWithTime(
            createdAt instanceof Date ? createdAt.toISOString() : createdAt
          )
        }
        renderAgentIcon={(executor, className) => (
          <AgentIcon
            agent={executor as BaseCodingAgent | null | undefined}
            className={className}
          />
        )}
        editor={{
          value: '',
          onChange: () => {},
        }}
        actions={{
          onSend: () => {},
          onQueue: () => {},
          onCancelQueue: () => {},
          onStop: () => {},
        }}
        session={{
          sessions: [],
          selectedSessionId: undefined,
          onSelectSession: () => {},
          isNewSessionMode: false,
          onNewSession: undefined,
        }}
        stats={{
          filesChanged: 0,
          linesAdded: 0,
          linesRemoved: 0,
        }}
        onViewCode={disableViewCode ? undefined : handleViewCode}
      />
    );
  }

  const goalProgressNode = displayedGoal && latestAgentRun && (
    <GoalProgressCard
      key={
        activeGoal && activeAgentRun
          ? activeAgentRun.summary.agent_run_id
          : latestAgentRun.summary.agent_run_id
      }
      goal={displayedGoal}
      isRunActive={Boolean(activeGoal && activeAgentRun)}
      controllable={Boolean(activeAgentRun)}
      busy={goalControlMutation.isPending || isSending}
      error={
        goalControlMutation.error?.message ??
        steerMutation.error?.message ??
        sendError
      }
      onResumeSaved={
        !consultation &&
        !isNewSessionMode &&
        sessionId &&
        session?.executor === 'CODEX'
          ? () => {
              if (
                !executorConfig ||
                !isSessionConfigReady ||
                attachmentUploadInProgress() ||
                isAgentRunActive ||
                isSending ||
                isStopping
              )
                return;
              const request = resumeGoalRequest(executorConfig);
              // Keep drafts, attachments and skill selection untouched. The session API
              // creates a new AgentRun bound to this session's existing provider thread.
              void send(request.prompt, [], {
                executorConfig: request.executorConfig,
              });
            }
          : undefined
      }
      resumeSavedDisabled={
        !executorConfig ||
        !isSessionConfigReady ||
        executorConfig.executor !== 'CODEX' ||
        isAgentRunActive ||
        isStopping ||
        isQueued ||
        Boolean(pendingApproval) ||
        isInEditMode ||
        isInFeedbackMode ||
        hasReviewComments ||
        isUploadingAttachments ||
        localAttachments.length > 0 ||
        Boolean(stagedResumeSession) ||
        latestAgentRunState?.projection_status !== 'current'
      }
      onPause={() =>
        goalControlMutation.mutate({
          type: 'update',
          agentRunId: latestAgentRun.summary.agent_run_id,
          status: AgentGoalStatus.paused,
        })
      }
      onResume={() =>
        goalControlMutation.mutate({
          type: 'update',
          agentRunId: latestAgentRun.summary.agent_run_id,
          status: AgentGoalStatus.active,
        })
      }
      onEdit={(objective) =>
        goalControlMutation.mutate({
          type: 'update',
          agentRunId: latestAgentRun.summary.agent_run_id,
          objective,
        })
      }
      onClear={() =>
        goalControlMutation.mutate({
          type: 'clear',
          agentRunId: latestAgentRun.summary.agent_run_id,
        })
      }
      onInterruptTurn={() =>
        goalControlMutation.mutate({
          type: 'interrupt',
          agentRunId: latestAgentRun.summary.agent_run_id,
        })
      }
    />
  );

  return (
    <div className="flex w-[var(--kanban-chat-width,48rem)] max-w-full flex-col">
      <FollowUpQueue
        key={JSON.stringify([hostId, sessionId])}
        messages={queuedMessages}
        paused={queuePaused}
        pauseReason={queuePauseReason}
        busy={isQueueLoading}
        running={isAgentRunActive || isStandaloneScriptActive}
        error={consultationQueueError ?? queueError}
        onEdit={editQueue}
        onResume={resumeQueue}
      />
      {steerMutation.error && (
        <p role="alert" className="text-error">
          {t('tasks:sessionRuntime.steerUnconfirmed')}{' '}
          {steerMutation.error.message}
        </p>
      )}
      {notifiedRunId && canonicalTimeline && !notifiedRun && (
        <p className="text-sm text-low">
          {t('tasks:sessionRuntime.notifiedRunMissing')}
        </p>
      )}
      {notifiedRun && (
        <p className="text-sm text-low">
          {t('tasks:sessionRuntime.notifiedRun', {
            runId: notifiedRun.summary.agent_run_id,
            status: getSessionRunStatusLabel(
              (notifiedRun.timeline?.state ?? notifiedRun.summary.state)
                ?.status,
              tasksT
            ),
          })}
        </p>
      )}
      {notifiedControl && !notifiedControlUsesComposer && (
        <div role="status" className="space-y-half text-sm text-normal">
          <p>{t('tasks:sessionRuntime.notifiedControlWaiting')}</p>
          <p>
            {notifiedControl.kind === 'input'
              ? notifiedControl.prompt
              : notifiedControl.toolName}
          </p>
        </div>
      )}
      {notifiedQuestionUnavailable && (
        <p role="status" className="text-sm text-low">
          {t('tasks:sessionRuntime.notifiedQuestionUnavailable')}
        </p>
      )}
      {goalProgressNode}
      {isUploadingAttachments && (
        <p role="status" className="text-sm text-low">
          {t('common:kanban.attachmentUploading')}
        </p>
      )}
      {sessionId && (
        <AsyncAgentQuestions
          key={JSON.stringify([hostId, sessionId])}
          scope={JSON.stringify([hostId, sessionId])}
          questions={asyncQuestions}
          notifiedQuestionIds={notifiedQuestionIds}
          disabled={
            !isSessionConfigReady ||
            !executorConfig ||
            isSending ||
            (activeAgentRunState !== null &&
              activeAgentRunState.status !== 'running')
          }
          onAnswer={handleAsyncAnswer}
        />
      )}
      <SessionChatBox<BaseCodingAgent>
        status={status}
        isMobile={isMobile}
        onViewCode={disableViewCode ? undefined : handleViewCode}
        onOpenWorkspace={
          showOpenWorkspaceButton && workspaceId
            ? handleOpenWorkspace
            : undefined
        }
        onScrollToPreviousMessage={onScrollToPreviousMessage}
        userMessageTurns={userMessageTurns}
        onScrollToUserMessage={onScrollToUserMessage}
        getActiveTurnPatchKey={getActiveTurnPatchKey}
        renderEditor={renderEditor}
        repoIds={repoIds}
        tokenUsageInfo={tokenUsageInfo}
        supportsContextUsage={supportsContextUsage}
        formatExecutorLabel={toPrettyCase}
        formatSessionDate={(createdAt) =>
          formatDateShortWithTime(
            createdAt instanceof Date ? createdAt.toISOString() : createdAt
          )
        }
        renderAgentIcon={(executor, className) => (
          <AgentIcon
            agent={executor as BaseCodingAgent | null | undefined}
            className={className}
          />
        )}
        editor={{
          value: editorValue,
          onChange: handleEditorChange,
        }}
        actions={{
          onSend: handleSend,
          onQueue: () => {
            void handleRunningMessage(false);
          },
          onSteer: steerRunId
            ? () => {
                void handleRunningMessage(true);
              }
            : undefined,
          onCancelQueue: () => {
            void cancelQueue().catch(() => {});
          },
          onStop: handleStop,
          onPasteFiles: canAttach ? uploadFiles : undefined,
        }}
        actionPolicy={runtimeActionPolicy}
        isUploadingAttachments={isUploadingAttachments}
        session={{
          sessions,
          selectedSessionId: sessionId,
          onSelectSession: onSelectSession ?? (() => {}),
          isInitialSendMode: isNewSessionMode,
          isNewSessionMode: needsExecutorSelection,
          onNewSession: onStartNewSession,
          onRenameSession: handleRenameSession,
        }}
        toolbarActions={{
          items: toolbarActionItems,
        }}
        onPrCommentClick={
          actionCtx.hasOpenPR ? handleInsertPrComments : undefined
        }
        stats={{
          filesChanged,
          diffStatsStatus,
          linesAdded,
          linesRemoved,
          hasConflicts,
          conflictedFilesCount,
          onResolveConflicts: handleResolveConflicts,
        }}
        error={
          sessionConfig.error
            ? t('tasks:sessionRuntime.configUnavailable')
            : (sendError ??
              (attachmentUploadFailed
                ? t('common:kanban.attachments.placementFailed')
                : undefined))
        }
        agent={effectiveExecutor}
        todos={todos}
        inProgressTodo={inProgressTodo}
        executor={
          needsExecutorSelection
            ? {
                selected: effectiveExecutor,
                options: executorOptions,
                onChange: handleExecutorChange,
                afterSelector: resumePickerNode,
              }
            : undefined
        }
        feedbackMode={
          feedbackContext
            ? {
                isActive: isInFeedbackMode,
                onSubmitFeedback: handleSubmitFeedback,
                onCancel: handleCancelFeedback,
                isSubmitting: feedbackContext.isSubmitting,
                error: feedbackContext.error,
                isTimedOut: feedbackContext.isTimedOut,
              }
            : undefined
        }
        approvalMode={
          pendingApproval?.kind === 'approval'
            ? {
                isActive: true,
                details: (
                  <ExecutionApprovalDetails
                    projectId={approvalProjectId}
                    workspaceId={workspaceId}
                    sessionId={sessionId}
                    agentRunId={pendingApproval.agentRunId}
                    approvalId={pendingApproval.approvalId}
                    toolName={pendingApproval.toolName}
                    operation={pendingApproval.operation}
                    arguments={pendingApproval.arguments}
                  />
                ),
                onApprove: handleApprove,
                onRequestChanges: handleRequestChanges,
                onDeny: handleDeny,
                isSubmitting: isApproving || isDenying,
                isTimedOut: isApprovalTimedOut,
                error: denyError
                  ? `${t('tasks:approval.responseUnconfirmed')} ${denyError}`
                  : null,
              }
            : undefined
        }
        askQuestionMode={
          pendingApproval?.kind === 'input'
            ? {
                isActive: true,
                questions: pendingApproval.questions,
                onSubmitAnswers: handleAnswerQuestion,
                isSubmitting: isAnswering,
                isTimedOut: isApprovalTimedOut,
                error: answerError
                  ? `${t('tasks:approval.responseUnconfirmed')} ${answerError}`
                  : null,
              }
            : undefined
        }
        editMode={{
          isActive: isInEditMode,
          onSubmitEdit: handleSubmitEdit,
          onCancel: handleCancelEdit,
          isSubmitting: editRetryMutation.isPending,
        }}
        reviewComments={
          hasReviewComments && reviewContext
            ? {
                count: reviewContext.comments.length,
                previewMarkdown: reviewMarkdown,
                onClear: reviewContext.clearComments,
              }
            : undefined
        }
        localAttachments={localAttachments}
        dropzone={
          canAttach ? { getRootProps, getInputProps, isDragActive } : undefined
        }
        modelSelector={modelSelectorNode}
        resumeSelector={needsExecutorSelection ? undefined : resumePickerNode}
      />
    </div>
  );
}
