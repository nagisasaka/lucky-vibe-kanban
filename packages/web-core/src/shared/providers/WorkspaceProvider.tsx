import {
  ReactNode,
  useMemo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from 'react';
import { useHostId } from '@/shared/providers/HostIdProvider';
import { useParams } from '@tanstack/react-router';
import { useQueryClient } from '@tanstack/react-query';
import { useWorkspaces } from '@/shared/hooks/useWorkspaces';
import { workspaceSummaryKeys } from '@/shared/hooks/workspaceSummaryKeys';
import {
  useWorkspaceRecord,
  workspaceRecordKeys,
} from '@/shared/hooks/useWorkspaceRecord';
import { useWorkspaceRepo } from '@/shared/hooks/useWorkspaceRepo';
import { useWorkspaceSessions } from '@/shared/hooks/useWorkspaceSessions';
import { useGitHubComments } from '@/shared/hooks/useGitHubComments';
import { useDiffStream } from '@/shared/hooks/useDiffStream';
import { workspacesApi } from '@/shared/lib/api';
import { useWorkspaceDiffStore } from '@/shared/stores/useWorkspaceDiffStore';
import { useAppNavigation } from '@/shared/hooks/useAppNavigation';
import { useCurrentAppDestination } from '@/shared/hooks/useCurrentAppDestination';

import { WorkspaceContext } from '@/shared/hooks/useWorkspaceContext';

interface WorkspaceProviderProps {
  children: ReactNode;
}

export function WorkspaceProvider({ children }: WorkspaceProviderProps) {
  const { workspaceId } = useParams({ strict: false });
  const hostId = useHostId();
  const appNavigation = useAppNavigation();
  const currentDestination = useCurrentAppDestination();
  const queryClient = useQueryClient();

  const [workspaceTargetRequest, setWorkspaceTargetRequest] = useState(0);

  const isCreateMode = currentDestination?.kind === 'workspaces-create';

  const {
    workspaces: activeWorkspaces,
    archivedWorkspaces,
    isLoading: isLoadingList,
  } = useWorkspaces();

  const { data: workspace, isLoading: isLoadingWorkspace } = useWorkspaceRecord(
    workspaceId,
    { enabled: !!workspaceId && !isCreateMode }
  );

  const isArchivedTarget =
    !!workspaceId &&
    (workspace?.archived ||
      archivedWorkspaces.some((item) => item.id === workspaceId));
  useEffect(() => {
    if (isArchivedTarget) {
      void queryClient.invalidateQueries({
        queryKey: workspaceSummaryKeys.byArchived(true, hostId),
      });
    }
  }, [workspaceId, isArchivedTarget, hostId, queryClient]);

  const {
    sessions,
    selectedSession,
    selectedSessionId,
    selectSession,
    selectLatestSession,
    isLoading: isSessionsLoading,
    isNewSessionMode,
    startNewSession,
  } = useWorkspaceSessions(workspaceId, { enabled: !isCreateMode });

  const { repos, isLoading: isReposLoading } = useWorkspaceRepo(workspaceId, {
    enabled: !isCreateMode,
  });

  // TODO: Support multiple repos - currently only fetches comments from the primary repo.
  const primaryRepoId = repos[0]?.id;

  const currentWorkspaceSummary = activeWorkspaces.find(
    (w) => w.id === workspaceId
  );
  const observedUsage =
    currentWorkspaceSummary?.usage ??
    archivedWorkspaces.find((item) => item.id === workspaceId)?.usage;
  // Reservation release arrives on the list stream. Refresh detail caches too,
  // so the composer and file/Git controls unlock without a page reload.
  useEffect(() => {
    if (
      !workspaceId ||
      !workspace?.usage ||
      !observedUsage ||
      workspace.usage === observedUsage
    )
      return;
    void queryClient.invalidateQueries({
      queryKey: workspaceRecordKeys.byId(workspaceId, hostId),
    });
    void queryClient.invalidateQueries({
      queryKey: ['workspace', workspaceId],
    });
    void queryClient.invalidateQueries({
      queryKey: ['workspaceWithSession', workspaceId],
    });
  }, [workspaceId, hostId, observedUsage, workspace?.usage, queryClient]);

  const hasPrAttached = !!currentWorkspaceSummary?.prStatus;

  const {
    gitHubComments,
    isGitHubCommentsLoading,
    showGitHubComments,
    setShowGitHubComments,
    getGitHubCommentsForFile,
    getGitHubCommentCountForFile,
    getFilesWithGitHubComments,
    getFirstCommentLineForFile,
  } = useGitHubComments({
    workspaceId,
    repoId: primaryRepoId,
    enabled: !isCreateMode && hasPrAttached,
  });

  const visibleChangesWorkspaceId = useWorkspaceDiffStore(
    (state) => state.visibleChangesWorkspaceId
  );
  const changesVisible =
    currentDestination?.kind === 'workspace' &&
    workspace?.workspace_kind === 'worktree' &&
    !isReposLoading &&
    workspaceId === visibleChangesWorkspaceId;

  const snapshotKey = [
    workspace?.archived,
    workspace?.worktree_deleted,
    Boolean(workspace?.container_ref),
    ...repos.map((repo) => repo.id).sort(),
  ].join(':');

  const {
    diffs,
    error: diffError,
    isInitialized: isDiffInitialized,
    refresh: refreshDiff,
    includesCommittedSnapshot,
  } = useDiffStream(workspaceId ?? null, changesVisible, snapshotKey);

  const diffPaths = useMemo(
    () =>
      new Set(diffs.map((d) => d.newPath || d.oldPath || '').filter(Boolean)),
    [diffs]
  );

  const rafRef = useRef<number | null>(null);
  const batchCountRef = useRef(0);

  const latestDiffDataRef = useRef({
    diffError,
    isDiffInitialized,
    diffs,
    diffPaths,
    refreshDiff,
    includesCommittedSnapshot,
    gitHubComments,
    isGitHubCommentsLoading,
    showGitHubComments,
    setShowGitHubComments,
    getGitHubCommentsForFile,
    getGitHubCommentCountForFile,
    getFilesWithGitHubComments,
    getFirstCommentLineForFile,
  });
  latestDiffDataRef.current = {
    diffError,
    isDiffInitialized,
    diffs,
    diffPaths,
    refreshDiff,
    includesCommittedSnapshot,
    gitHubComments,
    isGitHubCommentsLoading,
    showGitHubComments,
    setShowGitHubComments,
    getGitHubCommentsForFile,
    getGitHubCommentCountForFile,
    getFilesWithGitHubComments,
    getFirstCommentLineForFile,
  };

  // Do not display a previous Host/Workspace's global diff slice even for one
  // frame. Normal same-workspace patch updates remain animation-frame batched.
  useLayoutEffect(() => {
    useWorkspaceDiffStore
      .getState()
      .setWorkspaceDiffData(latestDiffDataRef.current);
    return () => useWorkspaceDiffStore.getState().clearWorkspaceDiffData();
  }, [hostId, workspaceId, changesVisible]);

  useEffect(() => {
    batchCountRef.current++;
    if (rafRef.current === null) {
      rafRef.current = requestAnimationFrame(() => {
        rafRef.current = null;
        batchCountRef.current = 0;
        useWorkspaceDiffStore
          .getState()
          .setWorkspaceDiffData(latestDiffDataRef.current);
      });
    }
    return () => {
      if (rafRef.current !== null) {
        cancelAnimationFrame(rafRef.current);
        rafRef.current = null;
      }
    };
  }, [
    diffError,
    isDiffInitialized,
    diffs,
    diffPaths,
    refreshDiff,
    includesCommittedSnapshot,
    gitHubComments,
    isGitHubCommentsLoading,
    showGitHubComments,
    setShowGitHubComments,
    getGitHubCommentsForFile,
    getGitHubCommentCountForFile,
    getFilesWithGitHubComments,
    getFirstCommentLineForFile,
  ]);

  useEffect(() => {
    return () => {
      useWorkspaceDiffStore.getState().clearWorkspaceDiffData();
    };
  }, []);

  // The selected workspace does not depend on the sidebar list finishing.
  const isLoading = isLoadingWorkspace;

  useEffect(() => {
    if (!workspaceId || isCreateMode) return;

    workspacesApi
      .markSeen(workspaceId)
      .then(() => {
        queryClient.invalidateQueries({ queryKey: workspaceSummaryKeys.all });
      })
      .catch((error) => {
        console.warn('Failed to mark workspace as seen:', error);
      });
  }, [workspaceId, isCreateMode, queryClient]);

  const selectWorkspace = useCallback(
    (id: string) => {
      appNavigation.goToWorkspace(id);
    },
    [appNavigation]
  );

  const navigateToCreate = useMemo(
    () => () => {
      setWorkspaceTargetRequest((request) => request + 1);
      appNavigation.goToWorkspacesCreate();
    },
    [appNavigation]
  );

  const coreValue = useMemo(
    () => ({
      workspaceId,
      workspace,
      activeWorkspaces,
      archivedWorkspaces,
      isWorkspacesListLoading: isLoadingList,
      isLoading,
      isCreateMode,
      selectWorkspace,
      navigateToCreate,
      workspaceTargetRequest,
      sessions,
      selectedSession,
      selectedSessionId,
      selectSession,
      selectLatestSession,
      isSessionsLoading,
      isNewSessionMode,
      startNewSession,
      repos,
      isReposLoading,
    }),
    [
      workspaceId,
      workspace,
      activeWorkspaces,
      archivedWorkspaces,
      isLoadingList,
      isLoading,
      isCreateMode,
      selectWorkspace,
      navigateToCreate,
      workspaceTargetRequest,
      sessions,
      selectedSession,
      selectedSessionId,
      selectSession,
      selectLatestSession,
      isSessionsLoading,
      isNewSessionMode,
      startNewSession,
      repos,
      isReposLoading,
    ]
  );

  return (
    <WorkspaceContext.Provider value={coreValue}>
      {children}
    </WorkspaceContext.Provider>
  );
}
