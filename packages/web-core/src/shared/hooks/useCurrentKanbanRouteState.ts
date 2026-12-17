import { useLocation } from '@tanstack/react-router';
import { useMemo } from 'react';
import { useCurrentAppDestination } from '@/shared/hooks/useCurrentAppDestination';
import {
  resolveKanbanRouteState,
  type KanbanRouteState,
} from '@/shared/lib/routes/appNavigation';
import {
  buildKanbanIssueComposerKey,
  useKanbanIssueComposer,
} from '@/shared/stores/useKanbanIssueComposerStore';

export function useCurrentKanbanRouteState(): KanbanRouteState & {
  view?: 'board' | 'graph' | 'change-history';
  graphPaneOpen: boolean;
  hasGraphAnchor: boolean;
} {
  const destination = useCurrentAppDestination();
  const location = useLocation();
  const view = destination?.kind === 'project' ? destination.view : undefined;
  const search = useMemo(
    () => new URLSearchParams(location.searchStr),
    [location.searchStr]
  );
  const graphPaneOpen =
    view === 'graph' &&
    (location.state as { graphPaneOpen?: boolean }).graphPaneOpen === true;
  const hasGraphAnchor = view === 'graph' && Boolean(search.get('anchor'));
  const requested =
    view && view !== 'change-history' ? search.get('issue') : null;
  const issue =
    requested &&
    /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(requested)
      ? requested.toLowerCase()
      : null;
  const routeState = useMemo(() => {
    const base = resolveKanbanRouteState(destination);
    return issue
      ? {
          ...base,
          issueId: issue,
          sidebarMode: 'issue' as const,
          isPanelOpen: true,
        }
      : base;
  }, [destination, issue]);
  const issueComposerKey = useMemo(() => {
    if (!routeState.projectId) {
      return null;
    }

    return buildKanbanIssueComposerKey(routeState.hostId, routeState.projectId);
  }, [routeState.hostId, routeState.projectId]);
  const issueComposer = useKanbanIssueComposer(issueComposerKey);
  const isCreateMode = issueComposer !== null;

  return useMemo(
    () => ({
      ...routeState,
      view,
      graphPaneOpen,
      hasGraphAnchor,
      isCreateMode,
      isPanelOpen: routeState.isPanelOpen || isCreateMode,
    }),
    [routeState, isCreateMode, view, graphPaneOpen, hasGraphAnchor]
  );
}
