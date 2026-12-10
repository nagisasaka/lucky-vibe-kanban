import type { TFunction } from 'i18next';
import type {
  IssueTaskAttemptCardData,
  IssueTaskAttemptStatusTone,
} from '@vibe/ui/components/IssueTaskAttemptCard';
import type { WorkspaceWithStats } from '@vibe/ui/components/IssueWorkspaceCard';

export interface TaskAttemptView extends IssueTaskAttemptCardData {
  localWorkspaceId?: string | null;
}

export function buildTaskAttempts(
  workspaces: WorkspaceWithStats[],
  t: TFunction<'common'>
): TaskAttemptView[] {
  return workspaces
    .map((workspace) => workspaceToTaskAttempt(workspace, t))
    .sort(
      (left, right) =>
        new Date(right.updatedAt).getTime() - new Date(left.updatedAt).getTime()
    );
}

function workspaceToTaskAttempt(
  workspace: WorkspaceWithStats,
  t: TFunction<'common'>
): TaskAttemptView {
  return {
    id: workspace.id,
    title: workspace.name || t('attempts.singleAgentFallbackTitle'),
    subtitle: workspace.localWorkspaceId
      ? t('attempts.workspace', { id: workspace.localWorkspaceId.slice(0, 8) })
      : t('attempts.remoteWorkspace'),
    statusLabel: workspaceStatusLabel(workspace, t),
    statusTone: workspaceStatusTone(workspace),
    updatedAt: workspace.latestProcessCompletedAt ?? workspace.updatedAt,
    primaryActionLabel: t('attempts.openSession'),
    localWorkspaceId: workspace.localWorkspaceId,
    filesChanged: workspace.filesChanged,
    linesAdded: workspace.linesAdded,
    linesRemoved: workspace.linesRemoved,
  };
}

function workspaceStatusLabel(
  workspace: WorkspaceWithStats,
  t: TFunction<'common'>
): string {
  if (workspace.archived) return t('attempts.status.archived');
  switch (workspace.latestProcessStatus) {
    case 'pending':
    case 'starting':
      return t('attempts.status.preparing');
    case 'running':
      return t('attempts.status.running');
    case 'awaiting_input':
      return t('attempts.status.awaitingInput');
    case 'awaiting_approval':
      return t('attempts.status.awaitingApproval');
    case 'cancelling':
      return t('attempts.status.cancelling');
    case 'succeeded':
      return t('attempts.status.completed');
    case 'failed':
    case 'crashed':
    case 'audit_failed':
      return t('attempts.status.failed');
    case 'cancelled':
      return t('attempts.status.canceled');
    default:
      return t('attempts.status.active');
  }
}

function workspaceStatusTone(
  workspace: WorkspaceWithStats
): IssueTaskAttemptStatusTone {
  if (workspace.archived) return 'canceled';
  switch (workspace.latestProcessStatus) {
    case 'pending':
    case 'starting':
      return 'waiting';
    case 'running':
      return 'running';
    case 'awaiting_input':
    case 'awaiting_approval':
    case 'cancelling':
      return 'waiting';
    case 'succeeded':
      return 'succeeded';
    case 'failed':
    case 'crashed':
    case 'audit_failed':
      return 'failed';
    case 'cancelled':
      return 'canceled';
    default:
      return 'neutral';
  }
}
