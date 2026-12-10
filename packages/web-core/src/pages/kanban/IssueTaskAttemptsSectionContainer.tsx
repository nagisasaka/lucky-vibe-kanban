import { useQueryClient } from '@tanstack/react-query';
import { useHostId } from '@/shared/providers/HostIdProvider';
import { workspaceSummaryKeys } from '@/shared/hooks/workspaceSummaryKeys';
import { errorDiagnostic } from '@/shared/lib/errorDiagnostic';
import i18n from '@/i18n/config';
import { useCallback, useEffect, useMemo, useState, useRef } from 'react';
import { useParams } from '@tanstack/react-router';
import { useTranslation } from 'react-i18next';
import { BaseCodingAgent } from 'shared/types';

import { useUserSystem } from '@/shared/hooks/useUserSystem';
import { useProjectWorkspaceCreateDraft } from '@/shared/hooks/useProjectWorkspaceCreateDraft';
import { WorkspaceTargetDialog } from '@/shared/dialogs/shared/WorkspaceTargetDialog';
import { LinkIcon } from '@phosphor-icons/react';
import { useProjectContext } from '@/shared/hooks/useProjectContext';
import { useAuth } from '@/shared/hooks/auth/useAuth';
import { useBoardMembers } from '@/shared/hooks/useBoardMembers';
import { useUserContext } from '@/shared/hooks/useUserContext';
import { useWorkspaceContext } from '@/shared/hooks/useWorkspaceContext';
import { useAppNavigation } from '@/shared/hooks/useAppNavigation';
import { useCurrentKanbanRouteState } from '@/shared/hooks/useCurrentKanbanRouteState';
import { workspacesApi } from '@/shared/lib/api';
import { getWorkspaceDefaults } from '@/shared/lib/workspaceDefaults';
import {
  buildLocalWorkspaceIdSet,
  buildWorkspaceCreateInitialState,
  buildLinkedIssueCreateState,
  buildWorkspaceCreatePrompt,
} from '@/shared/lib/workspaceCreateState';
import {
  buildTaskAttempts,
  type TaskAttemptView,
} from '@/features/kanban/model/taskAttempt';
import { ConfirmDialog } from '@vibe/ui/components/ConfirmDialog';
import { DeleteWorkspaceDialog } from '@vibe/ui/components/DeleteWorkspaceDialog';
import type { IssueTaskAttemptCardData } from '@vibe/ui/components/IssueTaskAttemptCard';
import { IssueTaskAttemptsSection } from '@vibe/ui/components/IssueTaskAttemptsSection';
import type { SectionAction } from '@vibe/ui/components/CollapsibleSectionHeader';
import type { WorkspaceWithStats } from '@vibe/ui/components/IssueWorkspaceCard';

interface IssueTaskAttemptsSectionContainerProps {
  issueId: string;
  issueTitle: string;
  issueDescription?: string | null;
}

export function IssueTaskAttemptsSectionContainer({
  issueId,
  issueTitle,
  issueDescription,
}: IssueTaskAttemptsSectionContainerProps) {
  const { t } = useTranslation('common');
  const queryClient = useQueryClient();
  const hostId = useHostId();
  useEffect(() => {
    void queryClient.invalidateQueries({
      queryKey: workspaceSummaryKeys.byArchived(true, hostId),
    });
  }, [issueId, hostId, queryClient]);
  const { projectId } = useParams({ strict: false });
  const appNavigation = useAppNavigation();
  const routeState = useCurrentKanbanRouteState();
  const { config } = useUserSystem();
  const { openWorkspaceCreateFromState } = useProjectWorkspaceCreateDraft();
  const { userId } = useAuth();
  const { workspaces } = useUserContext();
  const [error, setError] = useState<string | null>(null);
  const starting = useRef(false);

  const {
    pullRequests,
    getIssue,
    getWorkspacesForIssue,
    isLoading: projectLoading,
  } = useProjectContext();
  const { activeWorkspaces, archivedWorkspaces } = useWorkspaceContext();
  const { membersWithProfilesById, isLoading: membersLoading } =
    useBoardMembers();

  const localWorkspacesById = useMemo(() => {
    const map = new Map<string, (typeof activeWorkspaces)[number]>();

    for (const workspace of activeWorkspaces) {
      map.set(workspace.id, workspace);
    }

    for (const workspace of archivedWorkspaces) {
      map.set(workspace.id, workspace);
    }

    return map;
  }, [activeWorkspaces, archivedWorkspaces]);

  const workspacesWithStats: WorkspaceWithStats[] = useMemo(() => {
    const rawWorkspaces = getWorkspacesForIssue(issueId);

    return rawWorkspaces.map((workspace) => {
      const localWorkspace = workspace.local_workspace_id
        ? localWorkspacesById.get(workspace.local_workspace_id)
        : undefined;
      const linkedPrs = pullRequests
        .filter((pr) => pr.workspace_id === workspace.id)
        .map((pr) => ({
          number: pr.number,
          url: pr.url,
          status: pr.status as 'open' | 'merged' | 'closed',
        }));
      const owner =
        membersWithProfilesById.get(workspace.owner_user_id) ?? null;

      return {
        id: workspace.id,
        localWorkspaceId: workspace.local_workspace_id,
        name: workspace.name,
        filesChanged: localWorkspace?.filesChanged,
        linesAdded: localWorkspace?.linesAdded,
        linesRemoved: localWorkspace?.linesRemoved,
        archived: workspace.archived,
        prs: linkedPrs,
        owner,
        updatedAt: workspace.updated_at,
        isOwnedByCurrentUser: workspace.owner_user_id === userId,
        isRunning: localWorkspace?.isRunning,
        hasPendingApproval: localWorkspace?.hasPendingApproval,
        hasPendingInput: localWorkspace?.hasPendingInput,
        hasBlockedGoal: localWorkspace?.hasBlockedGoal,
        hasRunningDevServer: localWorkspace?.hasRunningDevServer,
        hasUnseenActivity: localWorkspace?.hasUnseenActivity,
        latestProcessStartedAt: localWorkspace?.latestProcessStartedAt,
        latestProcessCompletedAt: localWorkspace?.latestProcessCompletedAt,
        latestProcessStatus: localWorkspace?.latestProcessStatus,
      };
    });
  }, [
    issueId,
    getWorkspacesForIssue,
    pullRequests,
    membersWithProfilesById,
    userId,
    localWorkspacesById,
  ]);

  const attempts = useMemo(
    () => buildTaskAttempts(workspacesWithStats, t),
    [workspacesWithStats, t]
  );
  const handleAddWorkspace = useCallback(async () => {
    if (!projectId || starting.current) return;
    starting.current = true;
    setError(null);
    try {
      const defaults = await getWorkspaceDefaults(
        workspaces,
        buildLocalWorkspaceIdSet(activeWorkspaces, archivedWorkspaces),
        projectId,
        routeState.hostId
      );
      const result = await WorkspaceTargetDialog.show({
        projectId,
        hostId: routeState.hostId,
        initialRepos: defaults?.preferredRepos,
        initialExecutorConfig: config?.executor_profile ?? {
          executor: BaseCodingAgent.CODEX,
        },
      });
      if (result.kind !== 'confirmed') return;
      const selection = result.selection;
      const repos =
        selection.mode === 'worktree'
          ? selection.repos.map((v) => ({
              repo_id: v.repo.id,
              target_branch: v.targetBranch,
            }))
          : [];
      const state = buildWorkspaceCreateInitialState({
        prompt: buildWorkspaceCreatePrompt(issueTitle, issueDescription),
        issuePrefill: true,
        executorConfig: result.executorConfig,
        defaults: {
          preferredRepos: repos,
          preferredDirectoryPath:
            selection.mode === 'direct_folder' ? selection.path : null,
        },
        linkedIssue: buildLinkedIssueCreateState(getIssue(issueId), projectId),
      });
      if (!(await openWorkspaceCreateFromState(state, { issueId }))) {
        throw new Error('Failed to prepare single-agent input');
      }
    } catch (e) {
      setError(errorDiagnostic(e));
    } finally {
      starting.current = false;
    }
  }, [
    projectId,
    issueId,
    issueTitle,
    issueDescription,
    config,
    workspaces,
    activeWorkspaces,
    archivedWorkspaces,
    routeState.hostId,
    getIssue,
    openWorkspaceCreateFromState,
  ]);

  const handleLinkWorkspace = useCallback(async () => {
    if (!projectId) {
      return;
    }

    const { WorkspaceSelectionDialog } = await import(
      '@/shared/dialogs/command-bar/WorkspaceSelectionDialog'
    );
    await WorkspaceSelectionDialog.show({
      projectId,
      issueId,
      hostId: routeState.hostId,
    });
  }, [projectId, issueId, routeState.hostId]);

  const handleOpenAttempt = useCallback(
    (attemptData: IssueTaskAttemptCardData) => {
      if (!projectId) return;
      const attempt = attemptData as TaskAttemptView;

      if (attempt.localWorkspaceId) {
        appNavigation.goToProjectIssueWorkspace(
          projectId,
          issueId,
          attempt.localWorkspaceId
        );
      }
    },
    [projectId, issueId, appNavigation]
  );

  const handleUnlinkAttempt = useCallback(
    async (attemptData: IssueTaskAttemptCardData) => {
      const attempt = attemptData as TaskAttemptView;
      if (!attempt.localWorkspaceId) return;

      const result = await ConfirmDialog.show({
        title: t('workspaces.unlinkFromIssue'),
        message: t('workspaces.unlinkConfirmMessage'),
        confirmText: t('workspaces.unlink'),
        variant: 'destructive',
      });

      if (result === 'confirmed') {
        try {
          await workspacesApi.unlinkFromIssue(attempt.localWorkspaceId);
        } catch (error) {
          ConfirmDialog.show({
            title: t('common:error'),
            message: () =>
              `${i18n.t('workspaces.unlinkError', { ns: 'common' })} ${errorDiagnostic(error)}`,
            confirmText: t('common:ok'),
            showCancelButton: false,
          });
        }
      }
    },
    [t]
  );

  const handleDeleteAttempt = useCallback(
    async (attemptData: IssueTaskAttemptCardData) => {
      const attempt = attemptData as TaskAttemptView;
      if (!attempt.localWorkspaceId) return;

      const localWorkspace = localWorkspacesById.get(attempt.localWorkspaceId);
      if (!localWorkspace) {
        ConfirmDialog.show({
          title: t('common:error'),
          message: t('workspaces.deleteError'),
          confirmText: t('common:ok'),
          showCancelButton: false,
        });
        return;
      }

      const result = await DeleteWorkspaceDialog.show({
        branchName: localWorkspace.branch,
        hasOpenPR:
          workspacesWithStats
            .find(
              (workspace) =>
                workspace.localWorkspaceId === attempt.localWorkspaceId
            )
            ?.prs.some((pr) => pr.status === 'open') ?? false,
        isLinkedToIssue: true,
        linkedIssueSimpleId: getIssue(issueId)?.simple_id,
      });

      if (result.action !== 'confirmed') {
        return;
      }

      try {
        await workspacesApi.delete(
          attempt.localWorkspaceId,
          result.deleteBranches
        );
        if (result.unlinkFromIssue) {
          await workspacesApi.unlinkFromIssue(attempt.localWorkspaceId);
        }
      } catch (error) {
        ConfirmDialog.show({
          title: t('common:error'),
          message: () =>
            `${i18n.t('workspaces.deleteError', { ns: 'common' })} ${errorDiagnostic(error)}`,
          confirmText: t('common:ok'),
          showCancelButton: false,
        });
      }
    },
    [localWorkspacesById, workspacesWithStats, getIssue, issueId, t]
  );

  const issueArchived = getIssue(issueId)?.archived ?? false;
  const actions: SectionAction[] = useMemo(
    () => [
      {
        disabled: issueArchived,
        title: issueArchived ? t('kanban.restoreToUse') : undefined,
        icon: LinkIcon,
        onClick: handleLinkWorkspace,
        label: t('kanban.linkWorkspace', 'Link workspace'),
      },
    ],
    [handleLinkWorkspace, t, issueArchived]
  );

  return (
    <div>
      <IssueTaskAttemptsSection
        attempts={attempts}
        isLoading={projectLoading || membersLoading}
        actions={actions}
        onOpenAttempt={handleOpenAttempt}
        onUnlinkAttempt={handleUnlinkAttempt}
        onDeleteAttempt={handleDeleteAttempt}
        createDisabledReason={
          issueArchived ? t('kanban.restoreToUse') : undefined
        }
        onCreateSingleAgentAttempt={handleAddWorkspace}
      />
      {error ? (
        <p className="px-base pb-base text-xs text-error" role="alert">
          {error}
        </p>
      ) : null}
    </div>
  );
}
