import { useQuery } from '@tanstack/react-query';
import { getIssueDetail } from '@/shared/lib/remoteApi';
import { FileApiProvider } from '@/features/workspace-files/model/FileApiProvider';
import {
  WorkspaceFilePreviewPanel,
  type WorkspaceFilePreviewTarget,
} from '@/features/workspace-files';
import { WorkspaceWikiProvider } from '@/features/wiki/ui/WorkspaceWikiProvider';
import { WorkspaceWikiArticle } from '@/features/wiki/ui/WorkspaceWikiPanel';
import {
  projectUtilitiesApi,
  readUtility,
  type MainRepo,
} from '@/shared/lib/projectUtilitiesApi';
import { ProjectUtilities } from './ProjectUtilities';
import { useUiPreferencesStore } from '@/shared/stores/useUiPreferencesStore';
import { useTodoViewStore } from '@/features/todos/model/todoViewStore';
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ComponentProps,
  type ReactNode,
} from 'react';
import { useTranslation } from 'react-i18next';
import { Group, type Layout, Panel, Separator } from 'react-resizable-panels';
import { KanbanContainer } from '@/features/kanban/ui/KanbanContainer';
import { useRunObservationIssueRefresh } from '@/features/kanban/ui/useRunObservationIssueRefresh';
import { useActions } from '@/shared/hooks/useActions';
import { useAppNavigation } from '@/shared/hooks/useAppNavigation';
import { useAuth } from '@/shared/hooks/auth/useAuth';
import { useCurrentKanbanRouteState } from '@/shared/hooks/useCurrentKanbanRouteState';
import { useIsMobile } from '@/shared/hooks/useIsMobile';
import { useOrgContext } from '@/shared/hooks/useOrgContext';
import { useOrganizationProjects } from '@/shared/hooks/useOrganizationProjects';
import { usePageTitle } from '@/shared/hooks/usePageTitle';
import { useProjectContext } from '@/shared/hooks/useProjectContext';
import { useUserOrganizations } from '@/shared/hooks/useUserOrganizations';
import { ProjectProvider } from '@/shared/providers/remote/ProjectProvider';
import { OrgProvider } from '@/shared/providers/remote/OrgProvider';
import {
  buildKanbanIssueComposerKey,
  closeKanbanIssueComposer,
} from '@/shared/stores/useKanbanIssueComposerStore';
import { useOrganizationStore } from '@/shared/stores/useOrganizationStore';
import {
  PERSIST_KEYS,
  usePaneSize,
} from '@/shared/stores/useUiPreferencesStore';

import type { GraphConsultationCapture } from '@/features/kanban-graph/model/graphConsultation';
import { GraphConsultationPanel } from './GraphConsultationPanel';
import { ProjectRightSidebarContainer } from './ProjectRightSidebarContainer';

const KANBAN_DEFAULT_LEFT_PANEL_SIZE = 75;
const KANBAN_BOARD_MIN_PERCENT = 35;
const KANBAN_BOARD_MIN_SIZE = `${KANBAN_BOARD_MIN_PERCENT}%`;
const KANBAN_RIGHT_PANEL_MIN_SIZE = '25%';

function getClampedKanbanLeftPanelSize(size: number | string) {
  if (typeof size !== 'number' || !Number.isFinite(size)) {
    return KANBAN_DEFAULT_LEFT_PANEL_SIZE;
  }

  return Math.max(size, KANBAN_BOARD_MIN_PERCENT);
}

/**
 * Component that registers project mutations with ActionsContext.
 * Must be rendered inside both ActionsProvider and ProjectProvider.
 */
function ProjectMutationsRegistration({ children }: { children: ReactNode }) {
  const { i18n } = useTranslation('common');
  const { registerProjectMutations } = useActions();
  const { removeIssue, insertIssue, getIssue, getAssigneesForIssue, issues } =
    useProjectContext();

  // Use ref to always access latest issues and avoid stale closures.
  const issuesRef = useRef(issues);
  useEffect(() => {
    issuesRef.current = issues;
  }, [issues]);

  useEffect(() => {
    registerProjectMutations({
      removeIssue: (id) => {
        removeIssue(id);
      },
      duplicateIssue: async (issueId) => {
        const issue = await getIssueDetail(issueId);

        const currentIssues = issuesRef.current;
        const statusIssues = currentIssues.filter(
          (candidate) => candidate.status_id === issue.status_id
        );
        const minSortOrder =
          statusIssues.length > 0
            ? Math.min(...statusIssues.map((candidate) => candidate.sort_order))
            : 0;

        insertIssue({
          project_id: issue.project_id,
          status_id: issue.status_id,
          title: i18n.t('common:kanban.copyTitle', { title: issue.title }),
          description: issue.description,
          priority: issue.priority,
          sort_order: minSortOrder - 1,
          start_date: issue.start_date,
          target_date: issue.target_date,
          completed_at: null,
          parent_issue_id: issue.parent_issue_id,
          parent_issue_sort_order: issue.parent_issue_sort_order,
          extension_metadata: issue.extension_metadata,
        });
      },
      getIssue,
      getAssigneesForIssue,
    });

    return () => {
      registerProjectMutations(null);
    };
  }, [
    registerProjectMutations,
    removeIssue,
    insertIssue,
    getIssue,
    getAssigneesForIssue,
    i18n,
  ]);

  return <>{children}</>;
}

function ProjectKanbanBoard(props: ComponentProps<typeof KanbanContainer>) {
  return (
    <div className="h-full min-h-0 w-full">
      <KanbanContainer {...props} />
    </div>
  );
}

function ProjectKanbanLayout({ projectName }: { projectName: string }) {
  const { projectId } = useProjectContext();
  // Above pane and loading remounts, so detail/mobile switches keep one subscription.
  useRunObservationIssueRefresh(projectId);
  const { issueId } = useCurrentKanbanRouteState();
  const [detail, setDetail] = useState<'file' | 'wiki' | null>(null);
  useEffect(() => setDetail(null), [issueId]);
  const [file, setFile] = useState<WorkspaceFilePreviewTarget | null>(null);
  const visible = useUiPreferencesStore((s) => s.isRightSidebarVisible);
  const toggle = useUiPreferencesStore((s) => s.toggleRightSidebar);
  const info = useQuery({
    queryKey: ['project-main-utilities', projectId],
    queryFn: () =>
      readUtility<{ repos: MainRepo[] }>(
        `/api/projects/${projectId}/utilities/info`
      ),
    staleTime: 30000,
  });
  const api = useMemo(() => projectUtilitiesApi(projectId), [projectId]);
  const close = () => setDetail(null);
  const body = detail ? (
    <div className="h-full flex flex-col">
      <div className="flex-1 min-h-0">
        {detail === 'wiki' ? (
          <WorkspaceWikiArticle />
        ) : (
          <WorkspaceFilePreviewPanel target={file} onClearTarget={close} />
        )}
      </div>
    </div>
  ) : null;
  return (
    <FileApiProvider api={api}>
      <WorkspaceWikiProvider
        workspace={undefined}
        repos={[]}
        projectId={projectId}
        mainRepos={info.isError ? [] : info.data?.repos}
      >
        <div className="relative flex h-full min-w-0" data-kanban-graph-region>
          <div className="flex-1 min-w-0 h-full">
            <ProjectKanbanPanes projectName={projectName} utilityBody={body} />
          </div>
          {
            <div
              hidden={!visible}
              data-kanban-graph-occlusion
              className={`${!visible ? 'hidden' : ''} absolute right-0 inset-y-0 z-30 w-[min(320px,100%)] xl:relative xl:w-80 shrink-0 shadow-lg xl:shadow-none`}
            >
              <ProjectUtilities
                projectId={projectId}
                repos={info.isError ? [] : (info.data?.repos ?? [])}
                error={info.isError}
                selectedFile={file}
                onClose={toggle}
                onFile={(target) => {
                  setFile(target);
                  setDetail('file');
                  if (window.matchMedia('(max-width: 1279px)').matches)
                    toggle();
                }}
                onWiki={() => {
                  setDetail('wiki');
                  if (window.matchMedia('(max-width: 1279px)').matches)
                    toggle();
                }}
              />
            </div>
          }
        </div>
      </WorkspaceWikiProvider>
    </FileApiProvider>
  );
}

function ProjectKanbanPanes({
  projectName,
  utilityBody,
}: {
  projectName: string;
  utilityBody: ReactNode;
}) {
  const { t } = useTranslation('common');
  const [consultationOpened, setConsultationOpened] = useState(false);
  const [consultationVisible, setConsultationVisible] = useState(false);
  const [graphReference, setGraphReference] = useState<{ id: string }>();
  const openConversation = useCallback(() => {
    setConsultationOpened(true);
    setConsultationVisible(true);
  }, []);
  const closeConversation = useCallback(
    () => setConsultationVisible(false),
    []
  );
  const revealReference = useCallback(
    (id: string) => setGraphReference({ id }),
    []
  );
  const { issueId, isPanelOpen, view, graphPaneOpen } =
    useCurrentKanbanRouteState();
  const isMobile = useIsMobile();
  const { getIssue, projectId } = useProjectContext();
  const todoVisible = useTodoViewStore(
    (s) => s.projectViews[projectId] === 'todos'
  );
  const { userId } = useAuth();
  const graphScope = useMemo(
    () => ({ projectId, userId, view }),
    [projectId, userId, view]
  );
  const [authorizedGraph, setAuthorizedGraph] = useState<{
    scope: typeof graphScope;
    ids: ReadonlySet<string>;
  }>();
  const setGraphPopulation = useCallback(
    (ids: ReadonlySet<string> | undefined) => {
      setAuthorizedGraph(ids ? { scope: graphScope, ids } : undefined);
    },
    [graphScope]
  );
  const graphPopulation =
    authorizedGraph?.scope === graphScope ? authorizedGraph.ids : undefined;
  // Both the graph and its URL-driven detail must wait for this visit's
  // verified membership. Board collections alone do not establish access.
  const graphIssueAllowed =
    view !== 'graph' || !issueId || graphPopulation?.has(issueId) === true;
  const [authorizedCapture, setAuthorizedCapture] = useState<{
    scope: typeof graphScope;
    data: GraphConsultationCapture;
  }>();
  const publishCapture = useCallback(
    (data: GraphConsultationCapture | undefined) => {
      setAuthorizedCapture(data ? { scope: graphScope, data } : undefined);
    },
    [graphScope]
  );
  const capture =
    authorizedCapture?.scope === graphScope
      ? authorizedCapture.data
      : undefined;
  const conversationShowing =
    view === 'graph' && consultationVisible && !utilityBody;
  const rightPane = useRef<HTMLDivElement>(null);
  const conversationOverlay = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const pane = rightPane.current;
    const overlay = conversationOverlay.current;
    if (!pane || !overlay || !conversationShowing || isMobile) return;
    const sync = () => {
      overlay.style.width = `${pane.getBoundingClientRect().width}px`;
    };
    sync();
    const observer = new ResizeObserver(sync);
    observer.observe(pane);
    return () => observer.disconnect();
  }, [conversationShowing, isMobile]);

  const rightDetails = (
    <div className="flex h-full min-h-0 flex-col">
      {view === 'graph' && (
        <div className="flex shrink-0 items-center justify-between border-b border-border px-base py-half text-sm">
          <span>{t('kanbanGraph.canvas.consultation.details')}</span>
          <button
            type="button"
            className="underline"
            onClick={openConversation}
          >
            {t('kanbanGraph.canvas.consultation.conversation')}
          </button>
        </div>
      )}
      <div className="min-h-0 flex-1">
        <ProjectRightSidebarContainer graphIssueAllowed={graphIssueAllowed} />
      </div>
    </div>
  );
  const board = (
    <ProjectKanbanBoard
      graphPopulation={graphPopulation}
      onGraphPopulationChange={setGraphPopulation}
      onConsultationContextChange={publishCapture}
      graphReference={graphReference}
      onOpenGraphConsultation={openConversation}
      onOpenGraphDetails={closeConversation}
    />
  );
  const issue = issueId && graphIssueAllowed ? getIssue(issueId) : undefined;
  usePageTitle(issue?.title, projectName);
  const [kanbanLeftPanelSize, setKanbanLeftPanelSize] = usePaneSize(
    PERSIST_KEYS.kanbanLeftPanel,
    KANBAN_DEFAULT_LEFT_PANEL_SIZE
  );

  const isRightPanelOpen =
    Boolean(utilityBody) ||
    (isPanelOpen && (view !== undefined || !todoVisible));

  const split =
    !isMobile && (isRightPanelOpen || graphPaneOpen || conversationShowing);
  const panelGroup = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const element = panelGroup.current;
    if (
      view !== 'graph' ||
      !split ||
      !element ||
      window.matchMedia('(prefers-reduced-motion: reduce)').matches
    )
      return;
    element.dataset.graphOpening = '';
    const finish = () => delete element.dataset.graphOpening;
    const timeout = window.setTimeout(finish, 340);
    return () => {
      window.clearTimeout(timeout);
      finish();
    };
  }, [view, split]);

  if (isMobile && utilityBody && view !== 'graph') {
    return (
      <div className="h-full flex flex-col">
        <div className="min-h-0 flex-1">{board}</div>
        <div className="min-h-0 flex-1 border-t">{utilityBody}</div>
      </div>
    );
  }
  if (isMobile && view !== 'graph') {
    return isRightPanelOpen ? (
      <div className="h-full w-full overflow-hidden bg-secondary">
        <ProjectRightSidebarContainer />
      </div>
    ) : (
      <div className="h-full w-full overflow-hidden bg-primary">{board}</div>
    );
  }

  const clampedKanbanLeftPanelSize =
    getClampedKanbanLeftPanelSize(kanbanLeftPanelSize);

  const kanbanDefaultLayout: Layout = {
    'kanban-left': clampedKanbanLeftPanelSize,
    'kanban-right': 100 - clampedKanbanLeftPanelSize,
  };

  const onKanbanLayoutChange = (layout: Layout) => {
    const nextKanbanLeftPanelSize = layout['kanban-left'];

    if (split) {
      setKanbanLeftPanelSize(
        getClampedKanbanLeftPanelSize(nextKanbanLeftPanelSize)
      );
    }
  };

  return (
    <div className="relative flex h-full min-h-0 w-full flex-col overflow-hidden">
      <Group
        orientation="horizontal"
        elementRef={panelGroup}
        className="min-h-0 min-w-0 flex-1"
        defaultLayout={kanbanDefaultLayout}
        onLayoutChange={onKanbanLayoutChange}
      >
        <Panel
          id="kanban-left"
          minSize={KANBAN_BOARD_MIN_SIZE}
          className="h-full min-w-0 overflow-hidden bg-primary"
        >
          {board}
        </Panel>

        {split && (
          <>
            <Separator
              id="kanban-separator"
              onPointerDown={() => {
                if (panelGroup.current)
                  delete panelGroup.current.dataset.graphOpening;
              }}
              className="w-1 bg-panel outline-none hover:bg-brand/50 transition-colors cursor-col-resize"
            />
            <Panel
              id="kanban-right"
              minSize={KANBAN_RIGHT_PANEL_MIN_SIZE}
              className="h-full min-w-0 overflow-hidden bg-secondary"
            >
              <div ref={rightPane} className="h-full min-h-0">
                {utilityBody ?? (!conversationShowing && rightDetails)}
              </div>
            </Panel>
          </>
        )}
      </Group>
      {isMobile && utilityBody && (
        <div className="min-h-0 flex-1 border-t">{utilityBody}</div>
      )}
      {isMobile &&
        !utilityBody &&
        isRightPanelOpen &&
        graphIssueAllowed &&
        !conversationShowing && (
          <div className="absolute inset-0 z-10 overflow-hidden bg-secondary">
            {rightDetails}
          </div>
        )}
      {consultationOpened && (
        <div
          ref={conversationOverlay}
          className={`absolute inset-y-0 right-0 z-10 min-h-0 overflow-hidden bg-secondary ${conversationShowing ? 'flex flex-col' : 'hidden'}`}
          style={isMobile ? { width: '100%' } : undefined}
        >
          <div className="flex shrink-0 items-center justify-between gap-base border-b border-border px-base py-half text-sm">
            <button
              type="button"
              className="underline"
              onClick={closeConversation}
            >
              {t('kanbanGraph.canvas.consultation.details')}
            </button>
            <span>{t('kanbanGraph.canvas.consultation.conversation')}</span>
            <button
              type="button"
              className="text-low underline"
              onClick={closeConversation}
            >
              {t('kanbanGraph.canvas.consultation.close')}
            </button>
          </div>
          <GraphConsultationPanel
            key={JSON.stringify([projectId, userId])}
            projectId={projectId}
            viewerId={userId}
            capture={capture}
            onReference={revealReference}
            onClose={closeConversation}
          />
        </div>
      )}
    </div>
  );
}

function ProjectKanbanInner({ projectId }: { projectId: string }) {
  const { t } = useTranslation('common');
  const { projects, isLoading } = useOrgContext();

  const project = projects.find((candidate) => candidate.id === projectId);

  if (isLoading) {
    return (
      <div className="flex items-center justify-center h-full w-full">
        <p className="text-low">{t('states.loading')}</p>
      </div>
    );
  }

  if (!project) {
    return (
      <div className="flex items-center justify-center h-full w-full">
        <p className="text-low">{t('kanban.noProjectFound')}</p>
      </div>
    );
  }

  return (
    <ProjectProvider projectId={projectId}>
      <ProjectMutationsRegistration>
        <ProjectKanbanLayout key={project.id} projectName={project.name} />
      </ProjectMutationsRegistration>
    </ProjectProvider>
  );
}

/**
 * Hook to find a project by ID, using orgId from Zustand store
 */
function useFindProjectById(projectId: string | undefined) {
  const { isLoaded: authLoaded } = useAuth();
  const { data: orgsData, isLoading: orgsLoading } = useUserOrganizations();
  const selectedOrgId = useOrganizationStore((s) => s.selectedOrgId);
  const organizations = orgsData?.organizations ?? [];

  // Use stored org ID, or fall back to first org
  const orgIdToUse = selectedOrgId ?? organizations[0]?.id ?? null;

  const { data: projects = [], isLoading: projectsLoading } =
    useOrganizationProjects(orgIdToUse);

  const project = useMemo(() => {
    if (!projectId) return undefined;
    return projects.find((candidate) => candidate.id === projectId);
  }, [projectId, projects]);

  return {
    project,
    organizationId: project?.organization_id ?? selectedOrgId,
    // Include auth loading state - we can't determine project access until auth loads
    isLoading: !authLoaded || orgsLoading || projectsLoading,
  };
}

/**
 * ProjectKanban page - displays the Kanban board for a specific project
 *
 * URL patterns:
 * - /projects/:projectId - Kanban board with no issue selected
 * - /projects/:projectId/issues/:issueId - Kanban with issue panel open
 * - /projects/:projectId/issues/:issueId/workspaces/:workspaceId - Kanban with workspace session panel open
 * - /projects/:projectId/issues/:issueId/workspaces/create/:draftId - Kanban with workspace create panel
 *
 * Note: issue creation is composer-store state on top of /projects/:projectId.
 *
 * Note: This component is rendered inside SharedAppLayout which provides
 * NavbarContainer, AppBar, and SyncErrorProvider.
 */
export function ProjectKanban() {
  const { projectId, hostId, hasInvalidWorkspaceCreateDraftId } =
    useCurrentKanbanRouteState();
  const appNavigation = useAppNavigation();
  const { t } = useTranslation('common');
  const { isLoaded: authLoaded } = useAuth();
  const issueComposerKey = useMemo(() => {
    if (!projectId) {
      return null;
    }
    return buildKanbanIssueComposerKey(hostId, projectId);
  }, [hostId, projectId]);
  const previousIssueComposerKeyRef = useRef<string | null>(null);

  useEffect(() => {
    const previousKey = previousIssueComposerKeyRef.current;
    if (previousKey && previousKey !== issueComposerKey) {
      closeKanbanIssueComposer(previousKey);
    }

    previousIssueComposerKeyRef.current = issueComposerKey;
  }, [issueComposerKey]);

  // Redirect invalid workspace-create draft URLs back to the closed project view.
  useEffect(() => {
    if (!projectId) return;

    if (hasInvalidWorkspaceCreateDraftId) {
      appNavigation.goToProject(projectId, {
        replace: true,
      });
    }
  }, [projectId, hasInvalidWorkspaceCreateDraftId, appNavigation]);

  // Find the project and get its organization
  const { organizationId, isLoading } = useFindProjectById(
    projectId ?? undefined
  );

  // Show loading while auth state is being determined
  if (!authLoaded || isLoading) {
    return (
      <div className="flex items-center justify-center h-full w-full">
        <p className="text-low">{t('states.loading')}</p>
      </div>
    );
  }

  // If not signed in, prompt user to log in

  if (!projectId || !organizationId) {
    return (
      <div className="flex items-center justify-center h-full w-full">
        <p className="text-low">{t('kanban.noProjectFound')}</p>
      </div>
    );
  }

  return (
    <OrgProvider organizationId={organizationId}>
      <ProjectKanbanInner projectId={projectId} />
    </OrgProvider>
  );
}
