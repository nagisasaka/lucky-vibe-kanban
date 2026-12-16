import { ApiError } from '@/shared/lib/api';
import { SettingsDialog } from '@/shared/dialogs/settings/SettingsDialog';
import { useCallback, useState } from 'react';
import { MarkdownReferenceContext } from '@/shared/providers/MarkdownReferenceContext';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import {
  findGraphConsultation,
  localIssueReference,
  prepareGraphConsultation,
  type GraphConsultationCapture,
} from '@/features/kanban-graph/model/graphConsultation';
import { WorkspaceSessionPanel } from './ProjectRightSidebarContainer';

export function GraphConsultationPanel({
  projectId,
  viewerId,
  capture,
  onReference,
  onClose,
  toolbar,
}: {
  projectId: string;
  viewerId: string | null;
  capture?: GraphConsultationCapture;
  onReference: (id: string) => void;
  onClose: () => void;
  toolbar: HTMLElement | null;
}) {
  const { t } = useTranslation('common');
  const [needsWorkingLocation, setNeedsWorkingLocation] = useState(false);
  const queryClient = useQueryClient();
  const queryKey = ['graph-consultation', projectId, viewerId] as const;
  const destination = useQuery({
    queryKey,
    queryFn: ({ signal }) => findGraphConsultation(projectId, signal),
    retry: false,
  });
  const workspaceId = destination.data?.workspace_id ?? undefined;
  const preferenceKey = JSON.stringify([
    'graph-consultation-session',
    viewerId,
    projectId,
  ]);
  const [lastSession, setLastSession] = useState(() => {
    try {
      return localStorage.getItem(preferenceKey);
    } catch {
      return null;
    }
  });
  const selectSession = useCallback(
    (sessionId: string) => {
      setLastSession(sessionId);
      try {
        localStorage.setItem(preferenceKey, sessionId);
      } catch {
        // Session selection still persists for this visit.
      }
    },
    [preferenceKey]
  );
  const prepareMessage = useCallback(
    async (workspaceId?: string) => {
      // Close over the immutable render snapshot before making any async request.
      if (!capture)
        throw new Error(t('kanbanGraph.canvas.consultation.graphPending'));
      setNeedsWorkingLocation(false);
      const prepared = await prepareGraphConsultation(
        projectId,
        capture,
        workspaceId
      ).catch((error: unknown) => {
        if (
          error instanceof ApiError &&
          (error.error_data as { code?: string } | undefined)?.code ===
            'graph_consultation_working_location'
        ) {
          setNeedsWorkingLocation(true);
          throw new Error(
            t('kanbanGraph.canvas.consultation.workingLocationRequired'),
            { cause: error }
          );
        }
        throw error;
      });
      return {
        graphSnapshotId: prepared.graph_snapshot_id,
        workspaceId: prepared.workspace_id,
      };
    },
    [capture, projectId, t]
  );

  const resolveReference = useCallback(
    (href: string) => {
      const id = localIssueReference(href, window.location.origin, projectId);
      if (id && capture?.issue_ids.includes(id)) return () => onReference(id);
    },
    [capture, onReference, projectId]
  );

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div
        className="flex flex-wrap items-baseline gap-x-base gap-y-0.5 border-b border-border px-base py-half text-xs text-low"
        aria-live="polite"
      >
        <span className="min-w-0 break-words text-sm font-medium text-normal [overflow-wrap:anywhere]">
          {capture?.heading ??
            t('kanbanGraph.canvas.consultation.graphPending')}
        </span>
        {capture && (
          <span className="tabular-nums">
            {t('kanbanGraph.canvas.consultation.count', {
              count: capture.issue_ids.length,
            })}
          </span>
        )}
        {capture?.focus && (
          <span className="min-w-0 [overflow-wrap:anywhere]">
            {t('kanbanGraph.canvas.consultation.focus', {
              id: capture.conditions.focusLabel ?? capture.focus,
            })}
          </span>
        )}
      </div>
      {destination.isPending ? (
        <p className="p-base text-sm">{t('states.loading')}</p>
      ) : destination.isError && !destination.data ? (
        <div className="p-base text-sm">
          <p role="alert" className="text-error">
            {destination.error.message}
          </p>
          <button
            type="button"
            className="underline"
            onClick={() => void destination.refetch()}
          >
            {t('kanbanGraph.retry')}
          </button>
        </div>
      ) : (
        <MarkdownReferenceContext.Provider value={resolveReference}>
          <WorkspaceSessionPanel
            workspaceId={workspaceId}
            consultationToolbar={toolbar}
            consultationNotice={
              needsWorkingLocation && (
                <div className="border-t border-border px-base py-half">
                  <button
                    type="button"
                    className="rounded-sm text-sm font-medium text-brand underline underline-offset-4 focus-visible:outline focus-visible:outline-2 focus-visible:outline-brand"
                    onClick={() =>
                      void SettingsDialog.show({
                        initialSection: 'remote-projects',
                        initialState: { projectId },
                        initialHostId: 'local',
                      })
                    }
                  >
                    {t('projectWorkspaceDefault.configure')}
                  </button>
                </div>
              )
            }
            preferredSessionId={lastSession}
            onSessionSelected={selectSession}
            onClose={onClose}
            consultation={{
              prepareMessage,
              hasGraphTarget: Boolean(capture),
              draftScopeId: projectId,
              onStarted: (id, sessionId) => {
                selectSession(sessionId);
                queryClient.setQueryData(queryKey, { workspace_id: id });
              },
            }}
          />
        </MarkdownReferenceContext.Provider>
      )}
    </div>
  );
}
