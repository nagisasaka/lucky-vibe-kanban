import { useMemo } from 'react';
import { useTodoViewStore } from '@/features/todos/model/todoViewStore';
import { useRouterState } from '@tanstack/react-router';
import { useCurrentKanbanRouteState } from './useCurrentKanbanRouteState';
import { useKanbanDisplayStore } from '@/shared/stores/useKanbanDisplayStore';
import {
  resolveKanbanProjectState,
  useUiPreferencesStore,
} from '@/shared/stores/useUiPreferencesStore';

/** The board fetches archive summaries only while a consumer needs them. */
export function useProjectIssueParams(projectId: string) {
  const route = useCurrentKanbanRouteState();
  const savedFilter = useRouterState({
    select: (state) =>
      (state.location.search as { savedFilter?: string }).savedFilter,
  });
  const archiveScope = useKanbanDisplayStore((s) =>
    s.projectId === projectId ? s.scope : 'active'
  );
  const searchQuery = useUiPreferencesStore((s) => {
    const state = resolveKanbanProjectState(
      s.kanbanProjectViewSelections[projectId]
    );
    return (
      s.kanbanProjectViewPreferences[projectId]?.[state.activeViewId]
        ?.filters ?? state.filters
    ).searchQuery;
  });
  const graphVisible = useTodoViewStore(
    (s) => s.projectViews[projectId] === 'kanban-graph'
  );
  const scope =
    graphVisible ||
    archiveScope !== 'active' ||
    savedFilter !== undefined ||
    searchQuery.trim()
      ? 'all'
      : 'active';
  const selectedId = route.projectId === projectId ? route.issueId : null;
  return useMemo<Record<string, string>>(
    () => ({
      project_id: projectId,
      ...(scope === 'all' ? { scope } : {}),
      ...(selectedId && scope !== 'all'
        ? { selected_issue_id: selectedId }
        : {}),
    }),
    [projectId, scope, selectedId]
  );
}
