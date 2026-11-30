import { useCallback, useState, type MouseEvent } from 'react';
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
}: {
  projectId: string;
  viewerId: string | null;
  capture?: GraphConsultationCapture;
  onReference: (id: string) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation('common');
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
    async (prompt: string, workspaceId?: string) => {
      // Close over the immutable render snapshot before making any async request.
      if (!capture)
        throw new Error(t('kanbanGraph.canvas.consultation.graphPending'));
      const prepared = await prepareGraphConsultation(
        projectId,
        capture,
        workspaceId
      );
      return {
        prompt: `Question:\n${prompt}\n\n${prepared.context}`,
        workspaceId: prepared.workspace_id,
      };
    },
    [capture, projectId, t]
  );

  function revealReference(event: MouseEvent<HTMLDivElement>) {
    if (
      event.button !== 0 ||
      event.metaKey ||
      event.ctrlKey ||
      event.shiftKey ||
      event.altKey
    )
      return;
    const link = (event.target as HTMLElement)?.closest('a[href]');
    if (!link) return;
    const id = localIssueReference(
      link.getAttribute('href') ?? '',
      window.location.origin,
      projectId
    );
    if (!id || !capture?.issue_ids.includes(id)) return;
    event.preventDefault();
    event.stopPropagation();
    onReference(id);
  }

  return (
    <div
      className="flex min-h-0 flex-1 flex-col"
      onClickCapture={revealReference}
    >
      <div
        className="border-b border-border px-base py-half text-sm text-normal"
        aria-live="polite"
      >
        {capture
          ? t('kanbanGraph.canvas.consultation.target', {
              heading: capture.heading,
              count: capture.issue_ids.length,
            })
          : t('kanbanGraph.canvas.consultation.graphPending')}
        {capture?.focus && (
          <div className="break-all text-xs text-low">
            {t('kanbanGraph.canvas.consultation.focus', {
              id: capture.conditions.focusLabel ?? capture.focus,
            })}
          </div>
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
        <>
          {!workspaceId && (
            <p className="p-base text-sm text-low">
              {t('kanbanGraph.canvas.consultation.firstQuestion')}
            </p>
          )}
          <WorkspaceSessionPanel
            workspaceId={workspaceId}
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
        </>
      )}
    </div>
  );
}
