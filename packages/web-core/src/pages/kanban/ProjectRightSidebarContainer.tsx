import { createPortal } from 'react-dom';
import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ComponentProps,
  type ReactNode,
} from 'react';
import { useTranslation } from 'react-i18next';
import type { Issue } from 'shared/remote-types';
import { ArrowDownIcon, ArrowsOutIcon, XIcon } from '@phosphor-icons/react';
import { useProjectContext } from '@/shared/hooks/useProjectContext';
import { useUserContext } from '@/shared/hooks/useUserContext';
import { useWorkspaceContext } from '@/shared/hooks/useWorkspaceContext';
import { ExecutionProcessesProvider } from '@/shared/providers/ExecutionProcessesProvider';
import { ApprovalFeedbackProvider } from '@/features/workspace-chat/model/contexts/ApprovalFeedbackContext';
import { EntriesProvider } from '@/features/workspace-chat/model/contexts/EntriesContext';
import { MessageEditProvider } from '@/features/workspace-chat/model/contexts/MessageEditContext';
import { CreateModeProvider } from '@/features/create-mode/model/CreateModeProvider';
import { useWorkspaceSessions } from '@/shared/hooks/useWorkspaceSessions';
import { useWorkspaceRecord } from '@/shared/hooks/useWorkspaceRecord';
import { SessionChatBoxContainer } from '@/features/workspace-chat/ui/SessionChatBoxContainer';
import { CreateChatBoxContainer } from '@/shared/components/CreateChatBoxContainer';
import { KanbanIssuePanelContainer } from './KanbanIssuePanelContainer';
import {
  ConversationList,
  type ConversationListHandle,
} from '@/features/workspace-chat/ui/ConversationListContainer';
import { RetryUiProvider } from '@/features/workspace-chat/model/contexts/RetryUiContext';
import { createWorkspaceWithSession } from '@/shared/types/attempt';
import { useAppNavigation } from '@/shared/hooks/useAppNavigation';
import { useCurrentKanbanRouteState } from '@/shared/hooks/useCurrentKanbanRouteState';
import {
  buildKanbanIssueComposerKey,
  closeKanbanIssueComposer,
  useKanbanIssueComposer,
  useKanbanIssueComposerStore,
} from '@/shared/stores/useKanbanIssueComposerStore';

interface WorkspaceSessionPanelProps {
  workspaceId?: string;
  consultationToolbar?: HTMLElement | null;
  consultationNotice?: ReactNode;
  consultation?: ComponentProps<typeof SessionChatBoxContainer>['consultation'];
  preferredSessionId?: string | null;
  onSessionSelected?: (id: string) => void;
  onClose: () => void;
}

interface WorkspaceCreatePanelProps {
  linkedIssueId: string | null;
  linkedIssueSimpleId: string | null;
  onOpenIssue: (issueId: string) => void;
  onClose: () => void;
  children: ReactNode;
}

type IssuePanelResolution = 'resolving' | 'ready' | 'missing';

type RightPanelState =
  | { kind: 'closed' }
  | { kind: 'create-issue' }
  | { kind: 'issue'; issueId: string; resolution: IssuePanelResolution }
  | { kind: 'issue-workspace'; workspaceId: string }
  | { kind: 'workspace-create'; draftId: string; issueId: string | null };

function resolveIssuePanelResolution({
  issueId,
  hasIssue,
  isProjectLoading,
  expectedIssueId,
}: {
  issueId: string;
  hasIssue: boolean;
  isProjectLoading: boolean;
  expectedIssueId: string | null;
}): IssuePanelResolution {
  if (isProjectLoading) {
    return 'resolving';
  }

  if (hasIssue) {
    return 'ready';
  }

  if (expectedIssueId === issueId) {
    return 'resolving';
  }

  return 'missing';
}

function WorkspaceCreatePanel({
  linkedIssueId,
  linkedIssueSimpleId,
  onOpenIssue,
  onClose,
  children,
}: WorkspaceCreatePanelProps) {
  const { t } = useTranslation('tasks');
  const breadcrumbButtonClass =
    'min-w-0 text-sm text-normal truncate rounded-sm px-1 py-0.5 hover:bg-panel hover:text-high transition-colors';

  const handleOpenIssue = useCallback(() => {
    if (linkedIssueId) {
      onOpenIssue(linkedIssueId);
      return;
    }
    onClose();
  }, [linkedIssueId, onOpenIssue, onClose]);

  return (
    <div className="relative flex h-full flex-1 flex-col bg-primary">
      <div className="flex items-center justify-between px-base py-half border-b shrink-0">
        <div className="flex items-center gap-half min-w-0 font-ibm-plex-mono">
          <button
            type="button"
            onClick={handleOpenIssue}
            className={`${breadcrumbButtonClass} shrink-0`}
            aria-label={t('common:workspaces.openLinkedIssue')}
          >
            {linkedIssueSimpleId ?? 'Issue'}
          </button>
          <span className="text-low text-sm shrink-0">/</span>
          <span className={breadcrumbButtonClass}>
            {t('createWorkspaceFromPr.createWorkspace')}
          </span>
        </div>
        <div className="flex items-center gap-half">
          <button
            type="button"
            onClick={onClose}
            className="p-half rounded-sm text-low hover:text-normal hover:bg-panel transition-colors"
            aria-label={t('common:workspaces.closeCreationView')}
          >
            <XIcon className="size-icon-sm" weight="bold" />
          </button>
        </div>
      </div>
      <div className="flex-1 min-h-0">{children}</div>
    </div>
  );
}

export function WorkspaceSessionPanel({
  workspaceId,
  consultation,
  consultationToolbar,
  consultationNotice,
  preferredSessionId,
  onSessionSelected,
  onClose,
}: WorkspaceSessionPanelProps) {
  const { t } = useTranslation('common');
  const appNavigation = useAppNavigation();
  const { projectId, getIssue } = useProjectContext();
  const routeState = useCurrentKanbanRouteState();
  const { workspaces: remoteWorkspaces } = useUserContext();
  const { activeWorkspaces, archivedWorkspaces } = useWorkspaceContext();
  const conversationListRef = useRef<ConversationListHandle>(null);
  const [isAtBottom, setIsAtBottom] = useState(true);
  const { data: workspace, isLoading: isWorkspaceLoading } = useWorkspaceRecord(
    workspaceId,
    { enabled: !!workspaceId }
  );
  const {
    sessions,
    selectedSession,
    selectedSessionId,
    selectSession,
    isLoading: isSessionsLoading,
    isNewSessionMode,
    startNewSession,
  } = useWorkspaceSessions(workspaceId, {
    enabled: !!workspaceId,
    preferredSessionId,
  });
  const chooseSession = useCallback(
    (id: string) => {
      selectSession(id);
      onSessionSelected?.(id);
    },
    [selectSession, onSessionSelected]
  );

  const workspaceSummary = useMemo(
    () =>
      [...activeWorkspaces, ...archivedWorkspaces].find(
        (workspace) => workspace.id === workspaceId
      ),
    [activeWorkspaces, archivedWorkspaces, workspaceId]
  );

  const linkedWorkspace = useMemo(
    () =>
      remoteWorkspaces.find(
        (ws) =>
          ws.local_workspace_id === workspaceId && ws.project_id === projectId
      ) ?? null,
    [remoteWorkspaces, workspaceId, projectId]
  );

  const linkedIssueId = linkedWorkspace?.issue_id ?? null;
  const breadcrumbIssueId = routeState.issueId ?? linkedIssueId;

  const issueSimpleId = useMemo(() => {
    if (!breadcrumbIssueId) return null;
    return getIssue(breadcrumbIssueId)?.simple_id ?? null;
  }, [breadcrumbIssueId, getIssue]);

  const workspaceBranch = workspace?.branch ?? workspaceSummary?.branch ?? null;

  const handleOpenIssuePanel = useCallback(() => {
    if (projectId && breadcrumbIssueId) {
      appNavigation.goToProjectIssue(projectId, breadcrumbIssueId);
      return;
    }
    onClose();
  }, [projectId, breadcrumbIssueId, appNavigation, onClose]);

  const handleOpenWorkspaceView = useCallback(() => {
    if (workspaceId) {
      appNavigation.goToWorkspace(
        workspaceId,
        undefined,
        consultation ? selectedSessionId : undefined
      );
    }
  }, [appNavigation, workspaceId, consultation, selectedSessionId]);

  const breadcrumbButtonClass =
    'min-w-0 text-sm text-normal truncate rounded-sm px-1 py-0.5 hover:bg-panel hover:text-high transition-colors';

  const workspaceWithSession = useMemo(() => {
    if (!workspace) return undefined;
    return createWorkspaceWithSession(workspace, selectedSession);
  }, [workspace, selectedSession]);

  const handleScrollToPreviousMessage = useCallback(() => {
    conversationListRef.current?.scrollToPreviousUserMessage();
  }, []);

  const handleScrollToUserMessage = useCallback((patchKey: string) => {
    conversationListRef.current?.scrollToEntryByPatchKey(patchKey);
  }, []);

  const handleGetActiveTurnPatchKey = useCallback(() => {
    return conversationListRef.current?.getVisibleUserMessagePatchKey() ?? null;
  }, []);

  const handleScrollToBottom = useCallback(
    (behavior: 'auto' | 'smooth' = 'smooth') => {
      conversationListRef.current?.scrollToBottom(behavior);
    },
    []
  );

  const handleAtBottomChange = useCallback((atBottom: boolean) => {
    setIsAtBottom(atBottom);
  }, []);

  return (
    <ExecutionProcessesProvider
      key={`${workspaceId}-${selectedSessionId ?? 'new'}`}
      sessionId={selectedSessionId}
    >
      <ApprovalFeedbackProvider>
        <EntriesProvider
          key={`${workspaceId}-${selectedSessionId ?? 'new'}`}
          sessionId={selectedSessionId}
        >
          <MessageEditProvider>
            <div className="kanban-workspace-pane relative flex h-full min-w-0 flex-1 flex-col bg-primary">
              {consultation ? (
                workspaceId &&
                consultationToolbar &&
                createPortal(
                  <button
                    type="button"
                    title={t('kanbanGraph.canvas.consultation.openWorkspace')}
                    aria-label={t(
                      'kanbanGraph.canvas.consultation.openWorkspace'
                    )}
                    className="grid size-7 place-items-center rounded-sm text-low hover:bg-panel hover:text-high focus-visible:outline focus-visible:outline-2 focus-visible:outline-brand"
                    onClick={handleOpenWorkspaceView}
                  >
                    <ArrowsOutIcon
                      aria-hidden="true"
                      className="size-icon-sm"
                    />
                  </button>,
                  consultationToolbar
                )
              ) : (
                <div className="flex items-center justify-between px-base py-half border-b shrink-0">
                  <div className="flex items-center gap-half min-w-0 font-ibm-plex-mono">
                    <button
                      type="button"
                      onClick={handleOpenIssuePanel}
                      className={`${breadcrumbButtonClass} shrink-0`}
                      aria-label={t('common:workspaces.openLinkedIssue')}
                    >
                      {issueSimpleId ?? 'Issue'}
                    </button>
                    <span className="text-low text-sm shrink-0">/</span>
                    <button
                      type="button"
                      onClick={handleOpenWorkspaceView}
                      className={breadcrumbButtonClass}
                      aria-label={t('common:workspaces.open')}
                    >
                      {workspaceBranch ?? t('workspaces.fallbackLabel')}
                    </button>
                  </div>

                  <div className="flex items-center gap-half">
                    <button
                      type="button"
                      onClick={handleOpenWorkspaceView}
                      className="p-half rounded-sm text-low hover:text-normal hover:bg-panel transition-colors"
                      aria-label={t('common:workspaces.openView')}
                    >
                      <ArrowsOutIcon className="size-icon-sm" weight="bold" />
                    </button>
                    <button
                      type="button"
                      onClick={onClose}
                      className="p-half rounded-sm text-low hover:text-normal hover:bg-panel transition-colors"
                      aria-label={t('common:workspaces.closeConversation')}
                    >
                      <XIcon className="size-icon-sm" weight="bold" />
                    </button>
                  </div>
                </div>
              )}

              {workspaceWithSession ? (
                <div className="flex flex-1 min-h-0 overflow-hidden justify-center">
                  <div className="w-[var(--kanban-chat-width,48rem)] max-w-full h-full">
                    <RetryUiProvider workspaceId={workspaceWithSession.id}>
                      <ConversationList
                        key={`${workspaceId}-${selectedSessionId ?? 'new'}`}
                        ref={conversationListRef}
                        attempt={workspaceWithSession}
                        onAtBottomChange={handleAtBottomChange}
                        sessionScopeId={selectedSessionId}
                      />
                    </RetryUiProvider>
                  </div>
                </div>
              ) : (
                <div className="flex-1" />
              )}

              {workspaceWithSession && !isAtBottom && (
                <div className="flex justify-center pointer-events-none">
                  <div className="w-[var(--kanban-chat-width,48rem)] max-w-full relative">
                    <button
                      type="button"
                      onClick={() => handleScrollToBottom('auto')}
                      className="absolute bottom-2 right-4 z-10 pointer-events-auto flex items-center justify-center size-8 rounded-full bg-secondary/80 backdrop-blur-sm border border-secondary text-low hover:text-normal hover:bg-secondary shadow-md transition-all"
                      aria-label={t('common:workspaces.scrollToBottom')}
                      title={t('common:workspaces.scrollToBottom')}
                    >
                      <ArrowDownIcon className="size-icon-base" weight="bold" />
                    </button>
                  </div>
                </div>
              )}

              {consultationNotice}
              <div className="flex justify-center @container">
                <SessionChatBoxContainer
                  {...(isSessionsLoading || isWorkspaceLoading
                    ? {
                        mode: 'placeholder' as const,
                      }
                    : isNewSessionMode
                      ? {
                          mode: 'new-session' as const,
                          workspaceId,
                          onSelectSession: chooseSession,
                          onNewSessionDraft: startNewSession,
                        }
                      : selectedSession
                        ? {
                            mode: 'existing-session' as const,
                            session: selectedSession,
                            onSelectSession: chooseSession,
                            onStartNewSession: startNewSession,
                          }
                        : {
                            mode: 'placeholder' as const,
                          })}
                  sessions={sessions}
                  consultation={consultation}
                  workspaceDiffStats={{
                    filesChanged: workspaceSummary?.filesChanged,
                    linesAdded: workspaceSummary?.linesAdded,
                    linesRemoved: workspaceSummary?.linesRemoved,
                  }}
                  disableViewCode
                  showOpenWorkspaceButton={!consultation}
                  onScrollToPreviousMessage={handleScrollToPreviousMessage}
                  onScrollToBottom={handleScrollToBottom}
                  onScrollToUserMessage={handleScrollToUserMessage}
                  getActiveTurnPatchKey={handleGetActiveTurnPatchKey}
                />
              </div>
            </div>
          </MessageEditProvider>
        </EntriesProvider>
      </ApprovalFeedbackProvider>
    </ExecutionProcessesProvider>
  );
}

export function ProjectRightSidebarContainer({
  graphIssueAllowed = true,
  paneHasCloseButton = false,
}: {
  graphIssueAllowed?: boolean;
  paneHasCloseButton?: boolean;
}) {
  const { t } = useTranslation('common');
  const appNavigation = useAppNavigation();
  const {
    projectId,
    getIssue,
    isLoading: isProjectLoading,
    issuesById,
  } = useProjectContext();
  const routeState = useCurrentKanbanRouteState();
  const { issueId, workspaceId, draftId, isWorkspaceCreateMode, hostId } =
    routeState;
  const issueComposerKey = useMemo(() => {
    if (!projectId) {
      return null;
    }

    return buildKanbanIssueComposerKey(hostId, projectId);
  }, [hostId, projectId]);
  const issueComposer = useKanbanIssueComposer(issueComposerKey);
  const isCreateMode = issueComposer !== null;
  const openIssue = useCallback(
    (targetIssueId: string) => {
      if (!projectId) {
        return;
      }

      if (isCreateMode && issueComposerKey) {
        closeKanbanIssueComposer(issueComposerKey);
      }

      appNavigation.goToProjectIssue(projectId, targetIssueId);
    },
    [projectId, isCreateMode, issueComposerKey, appNavigation]
  );
  const openIssueWorkspace = useCallback(
    (targetIssueId: string, targetWorkspaceId: string) => {
      if (!projectId) {
        return;
      }

      appNavigation.goToProjectIssueWorkspace(
        projectId,
        targetIssueId,
        targetWorkspaceId
      );
    },
    [projectId, appNavigation]
  );
  const closePanel = useCallback(() => {
    if (!projectId) {
      return;
    }

    if (isCreateMode && issueComposerKey) {
      closeKanbanIssueComposer(issueComposerKey);
    }

    appNavigation.goToProject(projectId);
  }, [projectId, isCreateMode, issueComposerKey, appNavigation]);
  const expectedIssue = useKanbanIssueComposerStore((state) =>
    state.expectedIssue?.composerKey === issueComposerKey
      ? state.expectedIssue.issue
      : null
  );
  const setExpectedIssue = useKanbanIssueComposerStore(
    (state) => state.setExpectedIssue
  );
  const markExpectedIssue = useCallback(
    (issue: Issue) => {
      if (issueComposerKey) {
        setExpectedIssue({ composerKey: issueComposerKey, issue });
      }
    },
    [issueComposerKey, setExpectedIssue]
  );
  const expectedIssueForRoute =
    expectedIssue?.id === issueId ? expectedIssue : null;
  const previousIssueId = useRef(issueId);

  // Navigation can remount this sidebar. The composer store holds the
  // confirmed response until the snapshot catches up or the issue closes.
  useEffect(() => {
    const leftExpectedIssue =
      previousIssueId.current === expectedIssue?.id &&
      issueId !== expectedIssue?.id;
    previousIssueId.current = issueId;
    if (
      expectedIssue &&
      (leftExpectedIssue || issuesById.has(expectedIssue.id))
    ) {
      setExpectedIssue(null);
    }
  }, [expectedIssue, issueId, issuesById, setExpectedIssue]);

  const issuePanelResolution = useMemo<IssuePanelResolution | null>(() => {
    if (!issueId || isCreateMode || workspaceId || isWorkspaceCreateMode) {
      return null;
    }

    return resolveIssuePanelResolution({
      issueId,
      hasIssue: issuesById.has(issueId),
      isProjectLoading,
      expectedIssueId: expectedIssueForRoute?.id ?? null,
    });
  }, [
    issueId,
    isCreateMode,
    workspaceId,
    isWorkspaceCreateMode,
    issuesById,
    isProjectLoading,
    expectedIssueForRoute,
  ]);

  const rightPanelState = useMemo<RightPanelState>(() => {
    if (!graphIssueAllowed) {
      return { kind: 'closed' };
    }
    if (isCreateMode) {
      return { kind: 'create-issue' };
    }

    if (isWorkspaceCreateMode) {
      if (draftId) {
        return {
          kind: 'workspace-create',
          draftId,
          issueId,
        };
      }
      return { kind: 'closed' };
    }

    if (workspaceId) {
      return { kind: 'issue-workspace', workspaceId };
    }

    if (issueId) {
      return {
        kind: 'issue',
        issueId,
        resolution: issuePanelResolution ?? 'resolving',
      };
    }

    return { kind: 'closed' };
  }, [
    graphIssueAllowed,
    isWorkspaceCreateMode,
    draftId,
    issueId,
    workspaceId,
    isCreateMode,
    issuePanelResolution,
  ]);

  const handleOpenIssueFromCreate = useCallback(
    (targetIssueId: string) => {
      openIssue(targetIssueId);
    },
    [openIssue]
  );

  const handleWorkspaceCreated = useCallback(
    (createdWorkspaceId: string) => {
      if (issueId) {
        openIssueWorkspace(issueId, createdWorkspaceId);
        return;
      }

      appNavigation.goToWorkspace(createdWorkspaceId);
    },
    [issueId, openIssueWorkspace, appNavigation]
  );

  useEffect(() => {
    if (rightPanelState.kind !== 'issue') {
      return;
    }

    if (rightPanelState.resolution !== 'missing') {
      return;
    }

    closePanel();
  }, [rightPanelState, closePanel]);

  if (rightPanelState.kind === 'workspace-create') {
    const linkedIssueId = rightPanelState.issueId;
    const linkedIssueSimpleId = linkedIssueId
      ? (getIssue(linkedIssueId)?.simple_id ?? null)
      : null;

    return (
      <WorkspaceCreatePanel
        linkedIssueId={linkedIssueId}
        linkedIssueSimpleId={linkedIssueSimpleId}
        onOpenIssue={handleOpenIssueFromCreate}
        onClose={closePanel}
      >
        <CreateModeProvider
          key={rightPanelState.draftId}
          draftId={rightPanelState.draftId}
        >
          <CreateChatBoxContainer onWorkspaceCreated={handleWorkspaceCreated} />
        </CreateModeProvider>
      </WorkspaceCreatePanel>
    );
  }

  if (rightPanelState.kind === 'issue-workspace') {
    return (
      <WorkspaceSessionPanel
        workspaceId={rightPanelState.workspaceId}
        onClose={closePanel}
      />
    );
  }

  if (rightPanelState.kind === 'closed') {
    return routeState.graphPaneOpen && !paneHasCloseButton ? (
      <div className="flex shrink-0 justify-end border-b px-base py-half">
        <button
          type="button"
          onClick={closePanel}
          className="rounded-sm p-half text-low hover:bg-panel hover:text-normal focus-visible:outline focus-visible:outline-brand"
          aria-label={t('kanban.closePanel')}
        >
          <XIcon className="size-icon-sm" weight="bold" />
        </button>
      </div>
    ) : null;
  }

  return (
    <KanbanIssuePanelContainer
      issueResolution={
        rightPanelState.kind === 'issue' ? rightPanelState.resolution : null
      }
      onExpectIssueOpen={markExpectedIssue}
      expectedIssue={
        rightPanelState.kind === 'issue' ? expectedIssueForRoute : null
      }
      hideCloseButton={paneHasCloseButton}
    />
  );
}
