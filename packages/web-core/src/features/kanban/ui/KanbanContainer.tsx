import type { GraphConsultationCapture } from '@/features/kanban-graph/model/graphConsultation';
import { useLocation } from '@tanstack/react-router';
import { useProjectIssueParams } from '@/shared/hooks/useProjectIssueParams';
import { usePendingAsyncQuestions } from './usePendingAsyncQuestions';
import { useSavedFilter } from '@/shared/hooks/useSavedFilter';
import { SavedFilterBar } from '@/shared/components/saved-filters/SavedFilterBar';
import type { TFunction } from 'i18next';
import { dropRankAfterActivity } from './kanbanOrder';
import { projectKanbanItems, type KanbanItems } from './kanbanProjection';
import { KanbanServerMotion } from './KanbanServerMotion';
import { snapshotActivity } from '@/shared/lib/electric/snapshotActivity';
import {
  buildSourceKey,
  refreshShapeFallback,
} from '@/shared/lib/electric/collections';
import { PROJECT_ISSUES_SHAPE } from 'shared/remote-types';
import { KanbanDropSync, type DropRow } from './kanbanDropSync';
import { useKanbanDisplayStore } from '@/shared/stores/useKanbanDisplayStore';
import { KanbanGrid, KanbanGridCard, KanbanGridCards } from './KanbanGrid';
import { KanbanCardDetails } from './KanbanCardDetails';
import { DesignNotePanel } from '@/features/design-notes/ui/DesignNotePanel';
import { TodoPanel } from '@/features/todos/ui/TodoPanel';
import { useTodoViewStore } from '@/features/todos/model/todoViewStore';
import {
  lazy,
  Suspense,
  useMemo,
  useCallback,
  useState,
  useEffect,
  useRef,
  type MouseEvent,
} from 'react';
import { useTranslation } from 'react-i18next';
import { useProjectContext } from '@/shared/hooks/useProjectContext';
import { isLocalRemoteApiEnabled } from '@/shared/lib/remoteApi';
import { IntegrationPanel } from './IntegrationPanel';
import { RunSpeechToggle } from './RunSpeechToggle';
import { useOrgContext } from '@/shared/hooks/useOrgContext';
import { useWorkspaceContext } from '@/shared/hooks/useWorkspaceContext';
import { useActions } from '@/shared/hooks/useActions';
import { useAuth } from '@/shared/hooks/auth/useAuth';
import { useAppNavigation } from '@/shared/hooks/useAppNavigation';
import { useIsMobile } from '@/shared/hooks/useIsMobile';
import { useProjectWorkflowAttempts } from '@/shared/hooks/useWorkflowAttempts';
import { cn } from '@/shared/lib/utils';
import { useCurrentKanbanRouteState } from '@/shared/hooks/useCurrentKanbanRouteState';
import {
  useUiPreferencesStore,
  resolveKanbanProjectState,
  KANBAN_ASSIGNEE_FILTER_VALUES,
  KANBAN_PROJECT_VIEW_IDS,
  DEFAULT_KANBAN_FILTER_STATE,
  type KanbanFilterState,
  type KanbanSortField,
} from '@/shared/stores/useUiPreferencesStore';
import {
  useKanbanFilters,
  PRIORITY_ORDER,
} from '../model/hooks/useKanbanFilters';
import { bulkUpdateIssues, makeRequest } from '@/shared/lib/remoteApi';
import {
  PlusIcon,
  DotsThreeIcon,
  SidebarSimpleIcon,
} from '@phosphor-icons/react';
import { Actions } from '@/shared/actions';
import {
  buildKanbanIssueComposerKey,
  closeKanbanIssueComposer,
  openKanbanIssueComposer,
  type ProjectIssueCreateOptions,
  useKanbanIssueComposer,
} from '@/shared/stores/useKanbanIssueComposerStore';
import type {
  OrganizationMemberWithProfile,
  WorkflowAttemptResponse,
} from 'shared/types';
import {
  KanbanProvider,
  KanbanBoard,
  KanbanHeader,
  type DropResult,
} from '@vibe/ui/components/KanbanBoard';
import { KanbanCardContent } from '@vibe/ui/components/KanbanCardContent';
import {
  IssueWorkspaceCard,
  type WorkspaceWithStats,
  type WorkspacePr,
} from '@vibe/ui/components/IssueWorkspaceCard';
import {
  IssueWorkflowAttemptCard,
  type IssueWorkflowAttemptCardData,
} from '@vibe/ui/components/IssueWorkflowAttemptCard';
import { resolveRelationshipsForIssue } from '@/shared/lib/resolveRelationships';
import { KanbanFilterBar } from '@vibe/ui/components/KanbanFilterBar';
import {
  ViewNavTabs,
  type IssueArchiveScope,
} from '@vibe/ui/components/ViewNavTabs';
import { IssueListView } from '@vibe/ui/components/IssueListView';
import { CommandBarDialog } from '@/shared/dialogs/command-bar/CommandBarDialog';
import { KanbanFiltersDialog } from '@/shared/dialogs/kanban/KanbanFiltersDialog';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from '@vibe/ui/components/Dropdown';
import { SearchableTagDropdownContainer } from '@/shared/components/SearchableTagDropdownContainer';
import { ProjectWorkspaceDefaultContext } from '@/shared/components/ProjectWorkspaceDefaultContext';
import type { IssuePriority } from 'shared/remote-types';
import { useIssueMultiSelect } from '@/shared/hooks/useIssueMultiSelect';
import { useIssueSelectionStore } from '@/shared/stores/useIssueSelectionStore';
import { BulkActionBarContainer } from './BulkActionBarContainer';
import {
  getWorkflowAttemptWorkspaceIds,
  workflowAttemptStatusLabel,
  workflowAttemptStatusTone,
} from '@/features/workflow/model/taskAttempt';

const KanbanGraph = lazy(async () => {
  const { KanbanGraph } = await import(
    '@/features/kanban-graph/ui/KanbanGraph'
  );
  return { default: KanbanGraph };
});

const areStringSetsEqual = (left: string[], right: string[]): boolean => {
  if (left.length !== right.length) {
    return false;
  }

  const rightSet = new Set(right);
  return left.every((value) => rightSet.has(value));
};

const areKanbanFiltersEqual = (
  left: KanbanFilterState,
  right: KanbanFilterState
): boolean => {
  if (left.searchQuery.trim() !== right.searchQuery.trim()) {
    return false;
  }

  if (!areStringSetsEqual(left.priorities, right.priorities)) {
    return false;
  }

  if (!areStringSetsEqual(left.assigneeIds, right.assigneeIds)) {
    return false;
  }

  if (!areStringSetsEqual(left.tagIds, right.tagIds)) {
    return false;
  }

  return (
    left.sortField === right.sortField &&
    left.sortDirection === right.sortDirection
  );
};

function workflowAttemptToKanbanCard(
  attempt: WorkflowAttemptResponse,
  t: TFunction<'common'>
): IssueWorkflowAttemptCardData {
  return {
    id: attempt.id,
    title: attempt.name || t('attempts.workflowFallbackTitle'),
    subtitle: attempt.latest_run_id
      ? t('attempts.latestRun', { id: attempt.latest_run_id.slice(0, 8) })
      : t('attempts.workflowDraftReady'),
    statusLabel: workflowAttemptStatusLabel(attempt.status, t),
    statusTone: workflowAttemptStatusTone(attempt.status),
  };
}

function LoadingState() {
  const { t } = useTranslation('common');
  return (
    <div className="flex items-center justify-center h-full">
      <p className="text-low">{t('states.loading')}</p>
    </div>
  );
}

/**
 * KanbanContainer displays the kanban board using data from ProjectContext and OrgContext.
 * Must be rendered within both OrgProvider and ProjectProvider.
 */
export function KanbanContainer({
  graphPopulation,
  onGraphPopulationChange,
  onConsultationContextChange,
  graphReference,
  onOpenGraphPane,
  onOpenGraphDetails,
}: {
  graphReference?: { id: string };
  onOpenGraphPane?: () => void;
  onOpenGraphDetails: () => void;
  onConsultationContextChange: (
    capture: GraphConsultationCapture | undefined
  ) => void;
  graphPopulation?: ReadonlySet<string>;
  onGraphPopulationChange: (ids: ReadonlySet<string> | undefined) => void;
}) {
  const isMobile = useIsMobile();
  const { t } = useTranslation('common');
  const appNavigation = useAppNavigation();
  const routeState = useCurrentKanbanRouteState();

  // Get data from contexts (set up by WorkspacesLayout)
  const {
    projectId,
    issues,
    statuses,
    tags,
    issueAssignees,
    issueTags,
    issueRelationships,
    getTagObjectsForIssue,
    getTagsForIssue,
    getPullRequestsForIssue,
    getWorkspacesForIssue,
    getRelationshipsForIssue,
    issuesById,
    insertIssueTag,
    removeIssueTag,
    insertTag,
    pullRequests,
    isLoading: projectLoading,
  } = useProjectContext();

  const {
    organizationId,
    projects,
    membersWithProfilesById,
    isLoading: orgLoading,
  } = useOrgContext();
  const { activeWorkspaces } = useWorkspaceContext();
  const { userId } = useAuth();
  const storedView = useTodoViewStore(
    (s) => s.projectViews[projectId] ?? 'kanban'
  );
  const setProjectView = useTodoViewStore((s) => s.setProjectView);
  const graphVisible = routeState.view === 'graph';
  const projectView = graphVisible
    ? 'kanban-graph'
    : routeState.view === 'board' ||
        routeState.issueId ||
        storedView === 'kanban-graph'
      ? 'kanban'
      : storedView;
  const location = useLocation();
  const parsedGraphQuery = (location.search as Record<string, unknown>).q;
  const graphSearch = useMemo(
    () => new URLSearchParams(location.searchStr),
    [location.searchStr]
  );
  const consultationConditions = useMemo(
    () =>
      Object.fromEntries(
        [...graphSearch.entries()]
          .filter(([key]) =>
            [
              'q',
              'archived',
              'children',
              'related',
              'priority',
              'assignee',
              'tag',
              'savedFilter',
              'issues',
              'title',
              'scope',
            ].includes(key)
          )
          .map(([key, value]) => [
            key,
            key === 'q' && typeof parsedGraphQuery === 'string'
              ? parsedGraphQuery
              : value,
          ])
      ),
    [graphSearch, parsedGraphQuery]
  );
  const graphHistory = location.state as typeof location.state & {
    graphEntry?: string;
    graphEnterFrom?: string;
    graphReleaseFrom?: string;
  };
  const selectedIds = graphVisible ? graphSearch.get('issues') : null;
  const relationAnchor = graphVisible ? graphSearch.get('anchor') : null;
  const selectionOnly =
    selectedIds !== null &&
    !relationAnchor &&
    graphSearch.get('scope') !== 'all';
  const bypassGraphFilters =
    graphVisible && (selectionOnly || !!relationAnchor);
  const issueViewVisible = graphVisible || projectView === 'kanban';
  const graphArchive = graphSearch.get('archived');
  const graphArchiveScope =
    graphArchive === 'active' || graphArchive === 'archived'
      ? graphArchive
      : 'all';
  const graphShowsSubIssues = graphSearch.get('children') !== 'hidden';
  const updateGraphFilters = (
    values: Record<string, string | undefined>,
    replace = false
  ) => appNavigation.setGraphFilters(projectId, values, replace);
  const setGraphArchiveScope = (scope: IssueArchiveScope) =>
    updateGraphFilters({ archived: scope === 'all' ? undefined : scope });
  const setGraphShowsSubIssues = (show: boolean) =>
    updateGraphFilters({ children: show ? undefined : 'hidden' });
  const graphFilters = useMemo<KanbanFilterState>(() => {
    const values = (key: string) =>
      graphSearch.get(key)?.split(',').filter(Boolean) ?? [];
    return {
      ...DEFAULT_KANBAN_FILTER_STATE,
      // TanStack serializes JSON-like strings such as a bare issue number.
      // Use its decoded string, and retain the spelling of raw numeric links.
      searchQuery:
        typeof parsedGraphQuery === 'string'
          ? parsedGraphQuery
          : (graphSearch.get('q') ?? ''),
      priorities: values('priority').filter((value): value is IssuePriority =>
        Object.hasOwn(PRIORITY_ORDER, value)
      ),
      assigneeIds: values('assignee'),
      tagIds: values('tag'),
    };
  }, [graphSearch, parsedGraphQuery]);
  // Get project name by finding the project matching current projectId
  const projectName = projects.find((p) => p.id === projectId)?.name ?? '';

  const selectedKanbanIssueId = routeState.issueId;
  const issueComposerKey = useMemo(
    () => buildKanbanIssueComposerKey(routeState.hostId, projectId),
    [routeState.hostId, projectId]
  );
  const issueComposer = useKanbanIssueComposer(issueComposerKey);
  const isIssueComposerOpen = issueComposer !== null;
  const openIssue = useCallback(
    (issueId: string) => {
      if (isIssueComposerOpen) {
        closeKanbanIssueComposer(issueComposerKey);
      }

      appNavigation.goToProjectIssue(projectId, issueId);
    },
    [isIssueComposerOpen, issueComposerKey, appNavigation, projectId]
  );
  const openIssueWorkspace = useCallback(
    (issueId: string, workspaceAttemptId: string) => {
      appNavigation.goToProjectIssueWorkspace(
        projectId,
        issueId,
        workspaceAttemptId
      );
    },
    [appNavigation, projectId]
  );
  const openIssueWorkflowAttempt = useCallback(
    (workflowId: string) => {
      appNavigation.goToProjectWorkflowEdit(projectId, workflowId);
    },
    [appNavigation, projectId]
  );
  const startCreate = useCallback(
    (options?: ProjectIssueCreateOptions) => {
      openKanbanIssueComposer(issueComposerKey, options);
    },
    [issueComposerKey]
  );

  // Get setter and executor from ActionsContext
  const {
    setDefaultCreateStatusId,
    executeAction,
    openPrioritySelection,
    openAssigneeSelection,
  } = useActions();
  const openProjectsGuide = useCallback(() => {
    executeAction(Actions.ProjectsGuide);
  }, [executeAction]);

  const savedFilter = useSavedFilter(!selectionOnly);
  useEffect(() => {
    if (savedFilter.selected && !graphVisible)
      setProjectView(projectId, 'kanban');
  }, [
    savedFilter.id,
    savedFilter.selected,
    projectId,
    setProjectView,
    graphVisible,
  ]);

  const projectViewSelection = useUiPreferencesStore(
    (s) => s.kanbanProjectViewSelections[projectId]
  );
  const projectViewPreferencesById = useUiPreferencesStore(
    (s) => s.kanbanProjectViewPreferences[projectId]
  );
  const setKanbanProjectView = useUiPreferencesStore(
    (s) => s.setKanbanProjectView
  );
  const setKanbanProjectViewFilters = useUiPreferencesStore(
    (s) => s.setKanbanProjectViewFilters
  );
  const setKanbanProjectViewShowSubIssues = useUiPreferencesStore(
    (s) => s.setKanbanProjectViewShowSubIssues
  );
  const setKanbanProjectViewShowWorkspaces = useUiPreferencesStore(
    (s) => s.setKanbanProjectViewShowWorkspaces
  );
  const setKanbanProjectViewHideBlocked = useUiPreferencesStore(
    (s) => s.setKanbanProjectViewHideBlocked
  );
  const clearKanbanProjectViewPreferences = useUiPreferencesStore(
    (s) => s.clearKanbanProjectViewPreferences
  );
  const resolvedProjectState = useMemo(
    () => resolveKanbanProjectState(projectViewSelection),
    [projectViewSelection]
  );
  const {
    activeViewId,
    filters: defaultKanbanFilters,
    showSubIssues: defaultShowSubIssues,
    showWorkspaces: defaultShowWorkspaces,
    hideBlocked: defaultHideBlocked,
  } = resolvedProjectState;
  const projectViewPreferences = projectViewPreferencesById?.[activeViewId];
  const kanbanFilters = graphVisible
    ? graphFilters
    : (projectViewPreferences?.filters ?? defaultKanbanFilters);
  const showSubIssues =
    projectViewPreferences?.showSubIssues ?? defaultShowSubIssues;
  const showWorkspaces =
    projectViewPreferences?.showWorkspaces ?? defaultShowWorkspaces;
  const hideBlocked = graphVisible
    ? graphSearch.get('blocked') === 'hidden'
    : (projectViewPreferences?.hideBlocked ?? defaultHideBlocked);
  // Workflow attention states stay visible even when workspace details are hidden.
  const { data: projectWorkflowAttemptData } =
    useProjectWorkflowAttempts(projectId);

  const hasActiveFilters = useMemo(
    () =>
      !areKanbanFiltersEqual(kanbanFilters, defaultKanbanFilters) ||
      showSubIssues !== defaultShowSubIssues ||
      showWorkspaces !== defaultShowWorkspaces ||
      hideBlocked !== defaultHideBlocked,
    [
      kanbanFilters,
      defaultKanbanFilters,
      showSubIssues,
      defaultShowSubIssues,
      showWorkspaces,
      defaultShowWorkspaces,
      hideBlocked,
      defaultHideBlocked,
    ]
  );
  const shouldAnimateCreateButton = issues.length === 0;

  const doneStatusIds = useMemo(
    () =>
      new Set(
        statuses
          .filter(({ kind }) => kind === 'done' || kind === 'cancelled')
          .map(({ id }) => id)
      ),
    [statuses]
  );

  const archiveScope = useKanbanDisplayStore((s) =>
    s.projectId === projectId ? s.scope : 'active'
  );
  const [boardIncludesRelated, setBoardIncludesRelated] = useState(true);
  const includeRelatedIssues = graphVisible
    ? graphSearch.get('related') !== 'off'
    : boardIncludesRelated;
  const setIncludeRelatedIssues = (include: boolean) => {
    if (graphVisible)
      updateGraphFilters({ related: include ? undefined : 'off' });
    else setBoardIncludesRelated(include);
  };
  const setArchiveScope = useKanbanDisplayStore((s) => s.setScope);
  const graphFilterIssues = useMemo(
    () =>
      graphVisible
        ? issues.filter(({ id }) => graphPopulation?.has(id))
        : issues,
    [graphVisible, graphPopulation, issues]
  );
  const { filteredIssues: matchingIssues } = useKanbanFilters({
    includeRelatedIssues,
    issues: graphFilterIssues,
    issueAssignees,
    issueTags,
    issueRelationships,
    graphPopulation: graphVisible ? graphPopulation : undefined,
    issuesById,
    doneStatusIds,
    filters: kanbanFilters,
    showSubIssues: graphVisible ? graphShowsSubIssues : showSubIssues,
    hideBlocked,
    currentUserId: userId,
  });

  const issueArchiveScope = graphVisible ? graphArchiveScope : archiveScope;
  const filteredIssues = useMemo(
    () =>
      savedFilter.selected
        ? savedFilter.ready
          ? (graphVisible ? matchingIssues : graphFilterIssues).filter(
              (issue) =>
                savedFilter.issueIds?.has(issue.id) &&
                (!graphVisible ||
                  issueArchiveScope === 'all' ||
                  issue.archived === (issueArchiveScope === 'archived'))
            )
          : []
        : matchingIssues.filter(
            (issue) =>
              (graphVisible ||
                statuses.some(
                  (status) => status.id === issue.status_id && !status.hidden
                )) &&
              (issueArchiveScope === 'all' ||
                issue.archived === (issueArchiveScope === 'archived'))
          ),
    [
      matchingIssues,
      statuses,
      graphVisible,
      issueArchiveScope,
      graphFilterIssues,
      savedFilter.selected,
      savedFilter.ready,
      savedFilter.issueIds,
    ]
  );

  const setKanbanSearchQuery = useCallback(
    (searchQuery: string) => {
      if (graphVisible) {
        appNavigation.setGraphFilters(
          projectId,
          { q: searchQuery || undefined },
          !!kanbanFilters.searchQuery.trim() &&
            !!searchQuery.trim() &&
            !relationAnchor
        );
        return;
      }
      setKanbanProjectViewFilters(projectId, activeViewId, {
        ...kanbanFilters,
        searchQuery,
      });
    },
    [
      graphVisible,
      appNavigation,
      relationAnchor,
      activeViewId,
      kanbanFilters,
      projectId,
      setKanbanProjectViewFilters,
    ]
  );

  const setKanbanPriorities = useCallback(
    (priorities: IssuePriority[]) => {
      if (graphVisible) {
        appNavigation.setGraphFilters(
          projectId,
          { priority: priorities.join(',') || undefined },
          false
        );
        return;
      }
      setKanbanProjectViewFilters(projectId, activeViewId, {
        ...kanbanFilters,
        priorities,
      });
    },
    [
      graphVisible,
      appNavigation,
      activeViewId,
      kanbanFilters,
      projectId,
      setKanbanProjectViewFilters,
    ]
  );

  const setKanbanAssignees = useCallback(
    (assigneeIds: string[]) => {
      if (graphVisible) {
        appNavigation.setGraphFilters(
          projectId,
          { assignee: assigneeIds.join(',') || undefined },
          false
        );
        return;
      }
      setKanbanProjectViewFilters(projectId, activeViewId, {
        ...kanbanFilters,
        assigneeIds,
      });
    },
    [
      graphVisible,
      appNavigation,
      activeViewId,
      kanbanFilters,
      projectId,
      setKanbanProjectViewFilters,
    ]
  );

  const setKanbanTags = useCallback(
    (tagIds: string[]) => {
      if (graphVisible) {
        appNavigation.setGraphFilters(
          projectId,
          { tag: tagIds.join(',') || undefined },
          false
        );
        return;
      }
      setKanbanProjectViewFilters(projectId, activeViewId, {
        ...kanbanFilters,
        tagIds,
      });
    },
    [
      graphVisible,
      appNavigation,
      activeViewId,
      kanbanFilters,
      projectId,
      setKanbanProjectViewFilters,
    ]
  );

  const setKanbanSort = useCallback(
    (sortField: KanbanSortField, sortDirection: 'asc' | 'desc') => {
      setKanbanProjectViewFilters(projectId, activeViewId, {
        ...kanbanFilters,
        sortField,
        sortDirection,
      });
    },
    [activeViewId, kanbanFilters, projectId, setKanbanProjectViewFilters]
  );

  const setShowSubIssues = useCallback(
    (show: boolean) => {
      setKanbanProjectViewShowSubIssues(projectId, activeViewId, show);
    },
    [activeViewId, projectId, setKanbanProjectViewShowSubIssues]
  );

  const setShowWorkspaces = useCallback(
    (show: boolean) => {
      setKanbanProjectViewShowWorkspaces(projectId, activeViewId, show);
    },
    [activeViewId, projectId, setKanbanProjectViewShowWorkspaces]
  );

  const setHideBlocked = useCallback(
    (hide: boolean) => {
      if (graphVisible) {
        appNavigation.setGraphFilters(
          projectId,
          { blocked: hide ? 'hidden' : undefined },
          false
        );
        return;
      }
      setKanbanProjectViewHideBlocked(projectId, activeViewId, hide);
    },
    [
      activeViewId,
      appNavigation,
      graphVisible,
      projectId,
      setKanbanProjectViewHideBlocked,
    ]
  );

  const clearKanbanFilters = useCallback(() => {
    clearKanbanProjectViewPreferences(projectId, activeViewId);
  }, [activeViewId, clearKanbanProjectViewPreferences, projectId]);

  const clearGraphFilters = () => {
    updateGraphFilters({
      q: undefined,
      savedFilter: undefined,
      archived: undefined,
      children: undefined,
      priority: undefined,
      assignee: undefined,
      tag: undefined,
      blocked: undefined,
      related: undefined,
    });
  };

  const handleKanbanProjectViewChange = useCallback(
    (viewId: string) => {
      setKanbanProjectView(projectId, viewId);
    },
    [projectId, setKanbanProjectView]
  );
  const kanbanViewMode = useKanbanDisplayStore((s) =>
    s.projectId === projectId ? s.mode : 'kanban'
  );
  const toggleKanbanView = useKanbanDisplayStore((s) => s.toggleMode);
  const [orderSyncRevision, setOrderSyncRevision] = useState(0);
  const [dropNotice, setDropNotice] = useState<
    'save' | 'sync' | 'conflict' | null
  >(null);
  const issueParams = useProjectIssueParams(projectId);
  const refreshDropIssues = useCallback(
    () => refreshShapeFallback(PROJECT_ISSUES_SHAPE, { project_id: projectId }),
    [projectId]
  );
  const dropSync = useMemo(
    () =>
      new KanbanDropSync(
        async (drop) =>
          bulkUpdateIssues(
            [
              {
                id: drop.id,
                expected_sort_order: drop.expected,
                changes: {
                  ...(drop.crossColumn ? { status_id: drop.status_id } : {}),
                  sort_order: drop.sort_order,
                },
              },
            ],
            AbortSignal.timeout(15000)
          ),
        async () => {
          const response = await makeRequest(
            `/v1/fallback/issues?${new URLSearchParams(issueParams)}`,
            { cache: 'no-store', signal: AbortSignal.timeout(15000) }
          );
          if (!response.ok) throw new Error('Failed to confirm drop');
          return ((await response.json()) as { issues: DropRow[] }).issues;
        },
        () => setOrderSyncRevision((revision) => revision + 1),
        setDropNotice,
        () => refreshDropIssues()
      ),
    [issueParams, refreshDropIssues]
  );
  useEffect(() => {
    dropSync.activate();
    setDropNotice(null);
    return () => dropSync.dispose();
  }, [dropSync]);
  useEffect(() => {
    if (!dropSync.pending.size) return;
    const timer = setTimeout(() => {
      if (!dropSync.pending.size) return;
      setDropNotice('sync');
      refreshDropIssues();
    }, 15000);
    return () => clearTimeout(timer);
  }, [dropSync, orderSyncRevision, refreshDropIssues]);
  const [isDragging, setIsDragging] = useState(false);
  const dragStartOrders = useRef<Record<string, number>>({});

  // Sort all statuses for display settings
  const sortedStatuses = useMemo(
    () => [...statuses].sort((a, b) => a.sort_order - b.sort_order),
    [statuses]
  );

  // Filter statuses: visible (non-hidden) for kanban, hidden for tabs
  const visibleStatuses = useMemo(
    () => sortedStatuses.filter((s) => savedFilter.selected || !s.hidden),
    [sortedStatuses, savedFilter.selected]
  );

  const defaultCreateStatusId = sortedStatuses.find(
    (status) => !status.hidden
  )?.id;

  // Update default create status for command bar based on current tab
  useEffect(() => {
    setDefaultCreateStatusId(defaultCreateStatusId);
  }, [defaultCreateStatusId, setDefaultCreateStatusId]);

  const createAssigneeIds = useMemo(() => {
    const assigneeIds = new Set<string>();
    if (savedFilter.selected) return [];

    for (const assigneeId of kanbanFilters.assigneeIds) {
      if (assigneeId === KANBAN_ASSIGNEE_FILTER_VALUES.UNASSIGNED) {
        continue;
      }

      if (assigneeId === KANBAN_ASSIGNEE_FILTER_VALUES.SELF) {
        if (userId) {
          assigneeIds.add(userId);
        }
        continue;
      }

      assigneeIds.add(assigneeId);
    }

    return [...assigneeIds];
  }, [kanbanFilters.assigneeIds, userId, savedFilter.selected]);

  const listViewStatuses = visibleStatuses;

  // Track items as arrays of IDs grouped by status
  const derivedItems = useMemo(() => {
    const { sortField, sortDirection } = kanbanFilters;
    const grouped: Record<string, string[]> = {};

    for (const status of statuses) {
      // Filter issues for this status
      let statusIssues = filteredIssues.filter(
        (i) => i.status_id === status.id
      );

      // Sort within column based on user preference
      statusIssues = [...statusIssues].sort((a, b) => {
        let comparison = 0;
        switch (sortField) {
          case 'priority':
            comparison =
              (a.priority ? PRIORITY_ORDER[a.priority] : Infinity) -
              (b.priority ? PRIORITY_ORDER[b.priority] : Infinity);
            break;
          case 'created_at':
            comparison =
              new Date(a.created_at).getTime() -
              new Date(b.created_at).getTime();
            break;
          case 'updated_at':
            comparison =
              new Date(a.updated_at).getTime() -
              new Date(b.updated_at).getTime();
            break;
          case 'title':
            comparison = a.title.localeCompare(b.title);
            break;
          case 'sort_order':
          default:
            comparison = a.sort_order - b.sort_order;
        }
        return sortDirection === 'desc' ? -comparison : comparison;
      });

      grouped[status.id] = statusIssues.map((i) => i.id);
    }
    return grouped;
  }, [kanbanFilters, statuses, filteredIssues]);
  const [storedItems, setItems] = useState<Record<string, string[]>>({});
  const items = savedFilter.selected ? derivedItems : storedItems;
  const [dragPreview, setDragPreview] = useState<KanbanItems | null>(null);
  const handleDragPreview = useCallback(
    (result: DropResult | null) => {
      setDragPreview(
        result?.destination
          ? projectKanbanItems(items, result.draggableId, result.destination)
          : null
      );
    },
    [items]
  );
  const [isFiltersDialogOpen, setIsFiltersDialogOpen] = useState(false);

  const motionScope = JSON.stringify([
    projectId,
    savedFilter.id,
    kanbanFilters,
    activeViewId,
    archiveScope,
    showSubIssues,
    hideBlocked,
    kanbanViewMode,
    visibleStatuses.map(({ id, sort_order }) => [id, sort_order]),
  ]);
  const [layoutScope, setLayoutScope] = useState(motionScope);
  const motionActivity = useMemo(
    () =>
      snapshotActivity(buildSourceKey(PROJECT_ISSUES_SHAPE.table, issueParams)),
    [issueParams]
  );

  // Sync items from filtered issues when they change
  useEffect(() => {
    // Skip rebuild during drag-drop sync to prevent flicker
    if (dropSync.observe(issues) || isDragging) {
      return;
    }

    setItems(derivedItems);
    setLayoutScope(motionScope);
  }, [
    derivedItems,
    motionScope,
    isDragging,
    orderSyncRevision,
    dropSync,
    issues,
  ]);

  // Create a lookup map for issue data
  const issueMap = useMemo(() => {
    const map: Record<string, (typeof issues)[0]> = {};
    for (const issue of issues) {
      map[issue.id] = issue;
    }
    return map;
  }, [issues]);

  // Create a lookup map for issue assignees (issue_id -> OrganizationMemberWithProfile[])
  const issueAssigneesMap = useMemo(() => {
    const map: Record<string, OrganizationMemberWithProfile[]> = {};
    for (const assignee of issueAssignees) {
      const member = membersWithProfilesById.get(assignee.user_id);
      if (member) {
        if (!map[assignee.issue_id]) {
          map[assignee.issue_id] = [];
        }
        map[assignee.issue_id].push(member);
      }
    }
    return map;
  }, [issueAssignees, membersWithProfilesById]);

  const membersWithProfiles = useMemo(
    () => [...membersWithProfilesById.values()],
    [membersWithProfilesById]
  );

  const localWorkspacesById = useMemo(() => {
    const map = new Map<string, (typeof activeWorkspaces)[number]>();

    for (const workspace of activeWorkspaces) {
      map.set(workspace.id, workspace);
    }

    return map;
  }, [activeWorkspaces]);

  const prsByWorkspaceId = useMemo(() => {
    const map = new Map<string, WorkspacePr[]>();

    for (const pr of pullRequests) {
      if (!pr.workspace_id) continue;

      const prs = map.get(pr.workspace_id) ?? [];
      prs.push({
        number: pr.number,
        url: pr.url,
        status: pr.status as 'open' | 'merged' | 'closed',
      });
      map.set(pr.workspace_id, prs);
    }

    return map;
  }, [pullRequests]);

  const projectWorkflowAttempts = useMemo(
    () => projectWorkflowAttemptData?.attempts ?? [],
    [projectWorkflowAttemptData?.attempts]
  );

  const workflowWorkspaceIds = useMemo(
    () => getWorkflowAttemptWorkspaceIds(projectWorkflowAttempts),
    [projectWorkflowAttempts]
  );

  const workflowAttemptsByIssueId = useMemo(() => {
    const map = new Map<string, WorkflowAttemptResponse[]>();
    for (const attempt of projectWorkflowAttempts) {
      const attempts = map.get(attempt.issue_id) ?? [];
      attempts.push(attempt);
      map.set(attempt.issue_id, attempts);
    }
    return map;
  }, [projectWorkflowAttempts]);

  const pendingAsyncWorkspaces = usePendingAsyncQuestions(projectId);
  const workspacesByIssueId = useMemo(() => {
    const map = new Map<string, WorkspaceWithStats[]>();

    for (const issue of issues) {
      const nonArchivedWorkspaces = getWorkspacesForIssue(issue.id)
        .filter(
          (workspace) =>
            !workspace.archived &&
            !!workspace.local_workspace_id &&
            localWorkspacesById.has(workspace.local_workspace_id)
        )
        .map((workspace) => {
          const localWorkspace = localWorkspacesById.get(
            workspace.local_workspace_id!
          );

          return {
            id: workspace.id,
            localWorkspaceId: workspace.local_workspace_id,
            name: workspace.name,
            archived: workspace.archived,
            filesChanged: localWorkspace?.filesChanged,
            linesAdded: localWorkspace?.linesAdded,
            linesRemoved: localWorkspace?.linesRemoved,
            prs: prsByWorkspaceId.get(workspace.id) ?? [],
            owner: membersWithProfilesById.get(workspace.owner_user_id) ?? null,
            updatedAt: workspace.updated_at,
            isOwnedByCurrentUser: workspace.owner_user_id === userId,
            canManageWorkspace:
              isLocalRemoteApiEnabled() || workspace.owner_user_id === userId,
            isRunning: localWorkspace?.isRunning,
            hasPendingApproval: localWorkspace?.hasPendingApproval,
            hasPendingInput: localWorkspace?.hasPendingInput,
            hasPendingAsyncQuestion: pendingAsyncWorkspaces.has(
              workspace.local_workspace_id!
            ),
            hasBlockedGoal: localWorkspace?.hasBlockedGoal,
            hasRunningDevServer: localWorkspace?.hasRunningDevServer,
            hasUnseenActivity: localWorkspace?.hasUnseenActivity,
            latestProcessStartedAt: localWorkspace?.latestProcessStartedAt,
            latestProcessCompletedAt: localWorkspace?.latestProcessCompletedAt,
            latestProcessStatus: localWorkspace?.latestProcessStatus,
          };
        });

      if (nonArchivedWorkspaces.length > 0) {
        map.set(issue.id, nonArchivedWorkspaces);
      }
    }

    return map;
  }, [
    issues,
    pendingAsyncWorkspaces,
    getWorkspacesForIssue,
    localWorkspacesById,
    prsByWorkspaceId,
    membersWithProfilesById,
    userId,
  ]);

  // Simple onDragEnd handler - the library handles all visual movement
  const handleDragEnd = useCallback(
    (result: DropResult) => {
      const { destination, draggableId: moved } = result;

      // Dropped outside a valid droppable
      if (!destination) return;

      // Resolve the source from the latest displayed layout. DnD metadata can
      // still reference a previous container immediately after a column move.
      const sourceId = Object.keys(items).find((id) =>
        items[id].includes(moved)
      );
      if (!sourceId || !issueMap[moved]) return;
      const sourceIndex = items[sourceId].indexOf(moved);
      const destId = destination.droppableId;

      // No movement
      if (sourceId === destId && sourceIndex === destination.index) {
        return;
      }

      const isManualSort = kanbanFilters.sortField === 'sort_order';

      // Block within-column reordering when not in manual sort mode
      // (cross-column moves are always allowed for status changes)
      if (sourceId === destId && !isManualSort) {
        return;
      }

      const isCrossColumn = sourceId !== destId;

      // Keep the frozen drag layout, but persist only the dragged card. A
      // concurrent activity promotion must not be overwritten by renumbering
      // every card in either column.
      const sourceItems = [...(items[sourceId] ?? [])];
      sourceItems.splice(sourceIndex, 1);
      const destItems = isCrossColumn
        ? [...(items[destId] ?? [])]
        : sourceItems;
      destItems.splice(destination.index, 0, moved);
      setItems({ ...items, [sourceId]: sourceItems, [destId]: destItems });
      const rank = dropRankAfterActivity({
        ids: destItems,
        index: destination.index,
        moved,
        startOrders: dragStartOrders.current,
        currentOrders: Object.fromEntries(
          issues
            .filter(
              (issue) =>
                (dropSync.pending.get(issue.id)?.status_id ??
                  issue.status_id) === destId || issue.id === moved
            )
            .map((issue) => [
              issue.id,
              dropSync.pending.get(issue.id)?.sort_order ?? issue.sort_order,
            ])
        ),
        descending: kanbanFilters.sortDirection === 'desc',
        manual: isManualSort,
      });
      setDropNotice(null);
      void dropSync.enqueue({
        id: moved,
        status_id: destId,
        sort_order: rank,
        expected: dragStartOrders.current[moved],
        crossColumn: isCrossColumn,
      });
    },
    [
      kanbanFilters.sortField,
      kanbanFilters.sortDirection,
      items,
      issueMap,
      issues,
      dropSync,
    ]
  );

  // Multi-select support
  const {
    selectedIssueIds,
    isMultiSelectActive,
    handleIssueClick,
    handleCheckboxChange,
    clearSelection,
  } = useIssueMultiSelect();
  const setOrderedIssueIds = useIssueSelectionStore(
    (s) => s.setOrderedIssueIds
  );
  const setAnchor = useIssueSelectionStore((s) => s.setAnchor);

  // Compute ordered issue IDs for range selection
  const orderedIssueIds = useMemo(() => {
    const statusOrder =
      kanbanViewMode === 'kanban' ? visibleStatuses : listViewStatuses;
    return statusOrder.flatMap((status) => items[status.id] ?? []);
  }, [kanbanViewMode, visibleStatuses, listViewStatuses, items]);

  useEffect(() => {
    setOrderedIssueIds(orderedIssueIds);
  }, [orderedIssueIds, setOrderedIssueIds]);

  useEffect(() => {
    if (!selectedKanbanIssueId || projectLoading) return;

    if (graphVisible) {
      const deleted = !issuesById.has(selectedKanbanIssueId);
      const excludedBySavedFilter =
        savedFilter.selected &&
        savedFilter.ready &&
        !savedFilter.stale &&
        !bypassGraphFilters &&
        !savedFilter.issueIds?.has(selectedKanbanIssueId);
      const excludedFromGraph =
        graphPopulation && !graphPopulation.has(selectedKanbanIssueId);
      if (deleted || excludedFromGraph || excludedBySavedFilter) {
        appNavigation.goToProject(projectId, { replace: true });
      }
    } else if (
      (!savedFilter.selected || savedFilter.ready) &&
      !filteredIssues.some((issue) => issue.id === selectedKanbanIssueId)
    ) {
      appNavigation.goToProject(projectId);
    }
  }, [
    selectedKanbanIssueId,
    appNavigation,
    projectId,
    projectLoading,
    graphVisible,
    graphPopulation,
    bypassGraphFilters,
    issuesById,
    filteredIssues,
    savedFilter.selected,
    savedFilter.ready,
    savedFilter.stale,
    savedFilter.issueIds,
  ]);

  // Clear multi-selection when project or view mode changes
  useEffect(() => {
    clearSelection();
  }, [projectId, kanbanViewMode, projectView, clearSelection]);

  // Keep anchor in sync with the currently opened issue (e.g. from URL on
  // page load) so Shift/Cmd+Click on another issue includes it.
  useEffect(() => {
    if (selectedKanbanIssueId) {
      setAnchor(selectedKanbanIssueId);
    }
  }, [selectedKanbanIssueId, setAnchor]);

  const handleCardClick = useCallback(
    (issueId: string, e?: MouseEvent) => {
      if (e && (e.metaKey || e.ctrlKey || e.shiftKey)) {
        handleIssueClick(issueId, e);
      } else {
        if (selectedIssueIds.size > 0) {
          clearSelection();
        }
        // Set as anchor so Shift+Click from this issue works
        setAnchor(issueId);
        openIssue(issueId);
      }
    },
    [
      openIssue,
      handleIssueClick,
      selectedIssueIds.size,
      clearSelection,
      setAnchor,
    ]
  );

  const handleAddTask = useCallback(
    (statusId?: string) => {
      const createPayload = {
        statusId: statusId ?? defaultCreateStatusId,
        ...(createAssigneeIds.length > 0
          ? { assigneeIds: createAssigneeIds }
          : {}),
      };
      startCreate(createPayload);
    },
    [createAssigneeIds, defaultCreateStatusId, startCreate]
  );

  // Inline editing callbacks for kanban cards
  // When multi-select is active, apply to all selected issues
  const handleCardPriorityClick = useCallback(
    (issueId: string) => {
      const ids = isMultiSelectActive ? [...selectedIssueIds] : [issueId];
      openPrioritySelection(projectId, ids);
    },
    [projectId, openPrioritySelection, selectedIssueIds, isMultiSelectActive]
  );

  const handleCardAssigneeClick = useCallback(
    (issueId: string) => {
      const ids = isMultiSelectActive ? [...selectedIssueIds] : [issueId];
      openAssigneeSelection(projectId, ids);
    },
    [projectId, openAssigneeSelection, selectedIssueIds, isMultiSelectActive]
  );

  const handleCardMoreActionsClick = useCallback(
    (issueId: string) => {
      const ids = isMultiSelectActive ? [...selectedIssueIds] : [issueId];
      CommandBarDialog.show({
        page: 'issueActions',
        projectId,
        issueIds: ids,
      });
    },
    [projectId, selectedIssueIds, isMultiSelectActive]
  );

  const handleCardTagToggle = useCallback(
    (issueId: string, tagId: string) => {
      const currentIssueTags = getTagsForIssue(issueId);
      const existing = currentIssueTags.find((it) => it.tag_id === tagId);
      if (existing) {
        removeIssueTag(existing.id);
      } else {
        insertIssueTag({ issue_id: issueId, tag_id: tagId });
      }
    },
    [getTagsForIssue, insertIssueTag, removeIssueTag]
  );

  const getResolvedRelationshipsForIssue = useCallback(
    (issueId: string) =>
      resolveRelationshipsForIssue(
        issueId,
        getRelationshipsForIssue(issueId),
        issuesById
      ),
    [getRelationshipsForIssue, issuesById]
  );

  const handleCreateTag = useCallback(
    (data: { name: string; color: string }): string => {
      const { data: newTag } = insertTag({
        project_id: projectId,
        name: data.name,
        color: data.color,
      });
      return newTag.id;
    },
    [insertTag, projectId]
  );

  const isLoading = projectLoading || orgLoading;

  if (isLoading) {
    return <LoadingState />;
  }

  return (
    <div className="flex flex-col h-full space-y-base">
      <div
        className={cn(
          'px-double pt-double space-y-base',
          isMobile && 'px-base pt-base'
        )}
      >
        <div
          className={cn(
            'min-w-0 items-center gap-half',
            isMobile
              ? 'grid grid-cols-[minmax(0,1fr)_auto_auto]'
              : 'flex flex-wrap'
          )}
        >
          <h2
            className={cn(
              'text-2xl font-medium',
              isMobile && 'min-w-0 truncate text-lg'
            )}
            title={projectName}
          >
            {projectName}
          </h2>

          <ProjectWorkspaceDefaultContext
            projectId={projectId}
            organizationId={organizationId}
            hostId={routeState.hostId}
            variant="inline"
            className={cn(
              isMobile
                ? 'col-span-full row-start-2 w-full min-w-0 max-w-full'
                : 'min-w-[12rem] max-w-full flex-1 basis-[20rem] sm:max-w-[min(560px,60vw)]'
            )}
          />

          <div
            className={cn(
              'inline-flex max-w-full flex-wrap shrink-0 rounded-sm border border-border p-half',
              isMobile && 'col-span-full'
            )}
            role="group"
            aria-label={t('kanban.projectDisplay')}
          >
            {(['kanban', 'kanban-graph', 'todos', 'design-notes'] as const).map(
              (view) => (
                <button
                  type="button"
                  key={view}
                  aria-pressed={projectView === view}
                  onClick={() => {
                    if (view === projectView) return;
                    setProjectView(projectId, view);
                    appNavigation.goToProjectView(
                      projectId,
                      view === 'kanban-graph'
                        ? 'graph'
                        : view === 'kanban'
                          ? 'board'
                          : undefined,
                      userId
                    );
                  }}
                  className={cn(
                    'rounded-sm px-base py-half text-sm focus-visible:ring-1 focus-visible:ring-brand',
                    projectView === view
                      ? 'bg-panel text-high'
                      : 'text-low hover:text-normal'
                  )}
                >
                  {view === 'design-notes'
                    ? t('designNotes.title')
                    : view === 'kanban-graph'
                      ? t('kanbanGraph.title')
                      : t(view === 'kanban' ? 'todo.board' : 'todo.title')}
                </button>
              )
            )}
          </div>
          {isLocalRemoteApiEnabled() && !routeState.hostId && (
            <IntegrationPanel
              key={projectId}
              focusedRunId={null}
              onClearFocus={() => {}}
            />
          )}
          {projectView === 'kanban' &&
            isLocalRemoteApiEnabled() &&
            !routeState.hostId && <RunSpeechToggle />}
          {graphVisible && onOpenGraphPane && (
            <button
              type="button"
              aria-label={t('kanbanGraph.canvas.consultation.openPane')}
              title={t('kanbanGraph.canvas.consultation.openPane')}
              onClick={onOpenGraphPane}
              className={cn(
                'ml-auto grid size-8 shrink-0 place-items-center rounded-sm text-low hover:bg-secondary hover:text-high focus-visible:outline focus-visible:outline-2 focus-visible:outline-brand',
                isMobile && 'col-start-2 row-start-1'
              )}
            >
              <SidebarSimpleIcon
                aria-hidden
                className="size-icon-sm -scale-x-100"
              />
            </button>
          )}
          <DropdownMenu>
            {/* Remote Board's existing merge/PR routes remain unchanged. */}
            <DropdownMenuTrigger asChild>
              <button
                type="button"
                className={cn(
                  'p-half rounded-sm text-low hover:text-normal hover:bg-secondary transition-colors',
                  isMobile && 'col-start-3 row-start-1'
                )}
                aria-label={t('kanban.projectMenu')}
              >
                <DotsThreeIcon className="size-icon-sm" weight="bold" />
              </button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              <DropdownMenuItem
                onClick={() => appNavigation.goToProjectWorkflows(projectId)}
              >
                {t('workflow.templates.title')}
              </DropdownMenuItem>
              <DropdownMenuItem onClick={openProjectsGuide}>
                {t('kanban.openProjectsGuide', 'Projects guide')}
              </DropdownMenuItem>
              <DropdownMenuItem
                onClick={() => executeAction(Actions.ProjectSettings)}
              >
                {t('kanban.editProjectSettings', 'Edit project settings')}
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        </div>

        {issueViewVisible && (
          <SavedFilterBar view={savedFilter} count={filteredIssues.length} />
        )}
        {issueViewVisible && (graphVisible || !savedFilter.selected) && (
          <div
            className={cn(
              'flex gap-base',
              isMobile
                ? 'flex-col items-start'
                : 'min-w-0 flex-nowrap items-start overflow-hidden'
            )}
          >
            <ViewNavTabs
              scope={issueArchiveScope}
              onScopeChange={
                graphVisible ? setGraphArchiveScope : setArchiveScope
              }
              className={isMobile ? undefined : 'shrink-0'}
            />
            <KanbanFilterBar
              className={isMobile ? undefined : 'min-w-0 flex-1'}
              viewMode={kanbanViewMode}
              onToggleView={graphVisible ? undefined : toggleKanbanView}
              isFiltersDialogOpen={isFiltersDialogOpen}
              onFiltersDialogOpenChange={setIsFiltersDialogOpen}
              tags={tags}
              users={membersWithProfiles}
              activeViewId={activeViewId}
              onViewChange={handleKanbanProjectViewChange}
              viewIds={KANBAN_PROJECT_VIEW_IDS}
              projectId={projectId}
              currentUserId={userId}
              filters={kanbanFilters}
              showSubIssues={graphVisible ? graphShowsSubIssues : showSubIssues}
              showWorkspaces={showWorkspaces}
              hasActiveFilters={
                hasActiveFilters ||
                (graphVisible &&
                  (!graphShowsSubIssues || graphArchiveScope !== 'all'))
              }
              includeRelatedIssues={includeRelatedIssues}
              onIncludeRelatedIssuesChange={setIncludeRelatedIssues}
              onSearchQueryChange={setKanbanSearchQuery}
              onPrioritiesChange={setKanbanPriorities}
              onAssigneesChange={setKanbanAssignees}
              onTagsChange={setKanbanTags}
              onSortChange={setKanbanSort}
              onShowSubIssuesChange={
                graphVisible ? setGraphShowsSubIssues : setShowSubIssues
              }
              onShowWorkspacesChange={setShowWorkspaces}
              hideBlocked={hideBlocked}
              onHideBlockedChange={setHideBlocked}
              onClearFilters={
                graphVisible ? clearGraphFilters : clearKanbanFilters
              }
              onCreateIssue={graphVisible ? undefined : handleAddTask}
              shouldAnimateCreateButton={shouldAnimateCreateButton}
              renderFiltersDialog={(props) => (
                <KanbanFiltersDialog {...props} graph={graphVisible} />
              )}
              isMobile={isMobile}
            />
          </div>
        )}
      </div>

      {!graphVisible && dropNotice && (
        <div role="alert" className="px-double text-error">
          {t(
            (
              {
                save: 'kanban.drop.save',
                sync: 'kanban.drop.sync',
                conflict: 'kanban.drop.conflict',
              } as const
            )[dropNotice]
          )}{' '}
          <button
            className="underline"
            onClick={() => {
              refreshDropIssues();
              void dropSync.retry();
            }}
          >
            {t('kanban.drop.retry')}
          </button>
          <button
            className="ml-base underline"
            onClick={() => setDropNotice(null)}
          >
            {t('kanban.drop.dismiss')}
          </button>
        </div>
      )}
      {graphVisible ? (
        <Suspense fallback={<LoadingState />}>
          <KanbanGraph
            key={JSON.stringify([projectId, userId])}
            projectId={projectId}
            userId={userId}
            issues={issuesById}
            filteredIssues={filteredIssues}
            filterReady={
              bypassGraphFilters ||
              (!projectLoading && (!savedFilter.selected || savedFilter.ready))
            }
            filtersActive={
              !selectionOnly &&
              (!!savedFilter.selected ||
                !!kanbanFilters.searchQuery.trim() ||
                kanbanFilters.priorities.length > 0 ||
                kanbanFilters.assigneeIds.length > 0 ||
                kanbanFilters.tagIds.length > 0 ||
                hideBlocked ||
                !graphShowsSubIssues ||
                graphArchiveScope !== 'all')
            }
            filterTitle={
              [
                kanbanFilters.searchQuery.trim(),
                savedFilter.definition.data?.name,
              ]
                .filter(Boolean)
                .join(' · ') || undefined
            }
            selection={selectedIds}
            selectionOnly={selectionOnly}
            relationAnchor={relationAnchor}
            explicitScope={
              graphSearch.has('scope') || graphSearch.has('anchor')
            }
            title={graphSearch.get('title')?.slice(0, 160)}
            issueId={selectedKanbanIssueId}
            entryKey={
              graphHistory.graphEntry ?? graphHistory.__TSR_key ?? location.href
            }
            cameraAction={
              graphHistory.graphReleaseFrom
                ? {
                    fromEntryKey: graphHistory.graphReleaseFrom,
                    kind: 'background-release',
                  }
                : graphHistory.graphEnterFrom
                  ? {
                      fromEntryKey: graphHistory.graphEnterFrom,
                      kind: 'enter-relation',
                      anchorId: relationAnchor ?? undefined,
                    }
                  : undefined
            }
            onOpenDetails={onOpenGraphDetails}
            onSelectIssue={(id, options) =>
              appNavigation.selectGraphIssue(projectId, id, options)
            }
            onClearIssue={() => appNavigation.clearGraphFocus(projectId)}
            onClearSelection={() =>
              appNavigation.clearGraphSelection(projectId)
            }
            onScopeChange={(all) => appNavigation.setGraphScope(projectId, all)}
            statuses={statuses}
            onPopulationChange={onGraphPopulationChange}
            consultationConditions={consultationConditions}
            onConsultationContextChange={onConsultationContextChange}
            reference={graphReference}
          />
        </Suspense>
      ) : projectView === 'design-notes' ? (
        <div className="flex-1 min-h-0">
          <DesignNotePanel key={projectId} projectId={projectId} />
        </div>
      ) : projectView === 'todos' ? (
        <div className="flex-1 min-h-0">
          <TodoPanel key={projectId} projectId={projectId} grid />
        </div>
      ) : savedFilter.selected && !savedFilter.ready ? (
        <div
          className="flex-1"
          aria-busy={savedFilter.state === 'evaluating'}
        />
      ) : kanbanViewMode === 'kanban' ? (
        visibleStatuses.length === 0 ? (
          <div className="flex-1 flex items-center justify-center">
            <p className="text-low">{t('kanban.noVisibleStatuses')}</p>
          </div>
        ) : (
          <div className="flex-1 overflow-x-auto px-double">
            <KanbanServerMotion
              key={projectId}
              items={dragPreview ?? items}
              // Stop immediately when the view changes, and also suppress the
              // subsequent effect that installs that view's ID arrays.
              scope={JSON.stringify([motionScope, layoutScope])}
              activity={motionActivity}
              disabled={isDragging || dropSync.pending.size > 0}
            >
              <KanbanGrid
                onDragEnd={handleDragEnd}
                onDragPreview={
                  kanbanFilters.sortField === 'sort_order'
                    ? handleDragPreview
                    : undefined
                }
                onDraggingChange={(dragging) => {
                  if (dragging)
                    dragStartOrders.current = Object.fromEntries(
                      issues.map((issue) => [
                        issue.id,
                        dropSync.pending.get(issue.id)?.sort_order ??
                          issue.sort_order,
                      ])
                    );
                  setIsDragging(dragging);
                }}
              >
                {visibleStatuses.map((status) => {
                  const issueIds = (dragPreview ?? items)[status.id] ?? [];

                  return (
                    <KanbanBoard key={status.id}>
                      <KanbanHeader>
                        <div
                          data-kanban-header
                          className="border-t sticky border-b top-0 z-20 flex shrink-0 items-center justify-between gap-2 p-base bg-secondary"
                        >
                          <div className="flex min-w-0 items-center gap-2">
                            <div
                              className="h-2 w-2 rounded-full shrink-0"
                              style={{
                                backgroundColor: `hsl(${status.color})`,
                              }}
                            />
                            <p className="m-0 flex min-w-0 items-center gap-1 text-sm">
                              <span
                                className="truncate"
                                title={
                                  status.kind === 'todo'
                                    ? t('kanban.todoColumnHint', {
                                        ns: 'common',
                                      })
                                    : status.kind === 'ready'
                                      ? t('kanban.readyColumnHint', {
                                          ns: 'common',
                                        })
                                      : status.name
                                }
                              >
                                {status.name}
                              </span>
                              <span className="shrink-0">
                                ({issueIds.length})
                              </span>
                            </p>
                          </div>
                          <button
                            type="button"
                            onClick={() => handleAddTask(status.id)}
                            className="shrink-0 p-half rounded-sm text-low hover:text-normal hover:bg-secondary transition-colors"
                            aria-label={t('kanban.createNewIssue')}
                          >
                            <PlusIcon className="size-icon-xs" weight="bold" />
                          </button>
                        </div>
                      </KanbanHeader>
                      <KanbanGridCards id={status.id} items={issueIds}>
                        {issueIds.map((issueId) => {
                          const issue = issueMap[issueId];
                          if (!issue) return null;
                          const issueWorkflowAttempts =
                            workflowAttemptsByIssueId.get(issue.id) ?? [];
                          const issueWorkspaces =
                            workspacesByIssueId.get(issue.id) ?? [];
                          const workspaceIdsShownOnCard = new Set(
                            issueWorkspaces.map((workspace) => workspace.id)
                          );
                          const issueCardPullRequests = getPullRequestsForIssue(
                            issue.id
                          ).filter((pr) => {
                            if (!pr.workspace_id) {
                              return true;
                            }

                            // If this PR is already visible under a workspace card,
                            // do not render it again at the issue level.
                            return !workspaceIdsShownOnCard.has(
                              pr.workspace_id
                            );
                          });

                          return (
                            <KanbanGridCard
                              key={issue.id}
                              id={issue.id}
                              name={issue.title}
                              onClick={(e) => handleCardClick(issue.id, e)}
                              isOpen={selectedKanbanIssueId === issue.id}
                              isSelected={selectedIssueIds.has(issue.id)}
                              dragDisabled={isMultiSelectActive}
                            >
                              <KanbanCardContent
                                displayId={issue.simple_id}
                                title={issue.title}
                                description={issue.description_preview}
                                priority={issue.priority}
                                tags={getTagObjectsForIssue(issue.id)}
                                assignees={issueAssigneesMap[issue.id] ?? []}
                                pullRequests={issueCardPullRequests}
                                relationships={resolveRelationshipsForIssue(
                                  issue.id,
                                  getRelationshipsForIssue(issue.id),
                                  issuesById
                                )}
                                isSubIssue={!!issue.parent_issue_id}
                                isMobile={isMobile}
                                onPriorityClick={(e) => {
                                  e.stopPropagation();
                                  handleCardPriorityClick(issue.id);
                                }}
                                onAssigneeClick={(e) => {
                                  e.stopPropagation();
                                  handleCardAssigneeClick(issue.id);
                                }}
                                onMoreActionsClick={() =>
                                  handleCardMoreActionsClick(issue.id)
                                }
                                tagEditProps={{
                                  allTags: tags,
                                  selectedTagIds: getTagsForIssue(issue.id).map(
                                    (it) => it.tag_id
                                  ),
                                  onTagToggle: (tagId) =>
                                    handleCardTagToggle(issue.id, tagId),
                                  onCreateTag: handleCreateTag,
                                  renderTagEditor: ({
                                    allTags,
                                    selectedTagIds,
                                    onTagToggle,
                                    onCreateTag,
                                    trigger,
                                  }) => (
                                    <SearchableTagDropdownContainer
                                      tags={allTags}
                                      selectedTagIds={selectedTagIds}
                                      onTagToggle={onTagToggle}
                                      onCreateTag={onCreateTag}
                                      disabled={false}
                                      contentClassName=""
                                      trigger={trigger}
                                    />
                                  ),
                                }}
                              />
                              {issueWorkflowAttempts.map((attempt) => (
                                <IssueWorkflowAttemptCard
                                  key={attempt.id}
                                  attempt={workflowAttemptToKanbanCard(
                                    attempt,
                                    t
                                  )}
                                  onClick={() =>
                                    openIssueWorkflowAttempt(
                                      attempt.workflow_id
                                    )
                                  }
                                />
                              ))}
                              <KanbanCardDetails
                                count={
                                  getWorkspacesForIssue(issue.id).filter(
                                    (workspace) => !workspace.archived
                                  ).length
                                }
                                description={issue.description_preview}
                              />
                              {showWorkspaces &&
                                (issueWorkflowAttempts.length > 0 ||
                                  issueWorkspaces.length > 0) && (
                                  <div className="mt-base flex flex-col gap-half">
                                    {issueWorkspaces
                                      .filter(
                                        (workspace) =>
                                          !workflowWorkspaceIds.has(
                                            workspace.id
                                          )
                                      )
                                      .map((workspace) => (
                                        <IssueWorkspaceCard
                                          key={workspace.id}
                                          workspace={workspace}
                                          onClick={
                                            workspace.localWorkspaceId
                                              ? () =>
                                                  openIssueWorkspace(
                                                    issue.id,
                                                    workspace.localWorkspaceId!
                                                  )
                                              : undefined
                                          }
                                          showOwner={false}
                                          showStatusBadge={false}
                                          showNoPrText={false}
                                        />
                                      ))}
                                  </div>
                                )}
                            </KanbanGridCard>
                          );
                        })}
                      </KanbanGridCards>
                    </KanbanBoard>
                  );
                })}
              </KanbanGrid>
            </KanbanServerMotion>
          </div>
        )
      ) : (
        <div className="flex-1 overflow-y-auto px-double">
          <KanbanProvider onDragEnd={handleDragEnd} className="!block !w-full">
            <IssueListView
              statuses={listViewStatuses}
              items={items}
              issueMap={issueMap}
              issueAssigneesMap={issueAssigneesMap}
              getTagObjectsForIssue={getTagObjectsForIssue}
              getResolvedRelationshipsForIssue={
                getResolvedRelationshipsForIssue
              }
              onIssueClick={handleCardClick}
              onIssueMoreActions={handleCardMoreActionsClick}
              selectedIssueId={selectedKanbanIssueId}
              selectedIssueIds={selectedIssueIds}
              isMultiSelectActive={isMultiSelectActive}
              onIssueCheckboxChange={handleCheckboxChange}
            />
          </KanbanProvider>
        </div>
      )}

      {projectView === 'kanban' &&
        isMultiSelectActive &&
        (!savedFilter.selected ||
          (savedFilter.ready &&
            [...selectedIssueIds].every((id) =>
              savedFilter.issueIds?.has(id)
            ))) && <BulkActionBarContainer projectId={projectId} />}
    </div>
  );
}
