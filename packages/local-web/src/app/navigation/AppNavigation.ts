import { router } from '@web/app/router';
import type { FileRouteTypes } from '@web/routeTree.gen';
import {
  type AppDestination,
  type AppNavigation,
  type NavigationTransition,
} from '@/shared/lib/routes/appNavigation';

type LocalRouteId = FileRouteTypes['id'];

function getPathParam(
  routeParams: Record<string, string>,
  key: string
): string | null {
  const value = routeParams[key];
  return value ? value : null;
}

function parseLocalHostIdFromPathname(pathname: string): string | null {
  const segments = pathname.split('/').filter(Boolean);
  const hostsIndex = segments.indexOf('hosts');
  if (hostsIndex === -1) {
    return null;
  }
  return segments[hostsIndex + 1] ?? null;
}

function resolveLocalDestinationFromPath(path: string): AppDestination | null {
  const { pathname } = new URL(path, 'http://localhost');
  const { foundRoute, routeParams } = router.getMatchedRoutes(pathname);

  if (!foundRoute) {
    return null;
  }

  switch (foundRoute.id as LocalRouteId) {
    case '/':
      return { kind: 'root' };
    case '/onboarding':
      return { kind: 'onboarding' };

    case '/_app/workspaces':
      return { kind: 'workspaces' };

    case '/_app/workspaces_/create':
      return { kind: 'workspaces-create' };

    case '/_app/workspaces_/$workspaceId_/workflow':
    case '/_app/workspaces_/$workspaceId': {
      const workspaceId = getPathParam(routeParams, 'workspaceId');
      return workspaceId ? { kind: 'workspace', workspaceId } : null;
    }

    case '/workspaces/$workspaceId/vscode': {
      const workspaceId = getPathParam(routeParams, 'workspaceId');
      return workspaceId ? { kind: 'workspace-vscode', workspaceId } : null;
    }

    case '/_app/projects/$projectId/board':
    case '/_app/projects/$projectId/graph':
    case '/_app/projects/$projectId': {
      const projectId = getPathParam(routeParams, 'projectId');
      const view = foundRoute.id.endsWith('/graph')
        ? 'graph'
        : foundRoute.id.endsWith('/board')
          ? 'board'
          : undefined;
      return projectId ? { kind: 'project', projectId, view } : null;
    }
    case '/_app/projects/$projectId_/workflows': {
      const projectId = getPathParam(routeParams, 'projectId');
      return projectId ? { kind: 'project-workflows', projectId } : null;
    }
    case '/_app/projects/$projectId_/workflows_/$workflowId/edit': {
      const projectId = getPathParam(routeParams, 'projectId');
      const workflowId = getPathParam(routeParams, 'workflowId');
      return projectId && workflowId
        ? { kind: 'project-workflow-edit', projectId, workflowId }
        : null;
    }
    case '/_app/projects/$projectId_/workflow-runs/$runId': {
      const projectId = getPathParam(routeParams, 'projectId');
      const runId = getPathParam(routeParams, 'runId');
      return projectId && runId
        ? { kind: 'project-workflow-run', projectId, runId }
        : null;
    }
    case '/_app/projects/$projectId_/issues/$issueId': {
      const projectId = getPathParam(routeParams, 'projectId');
      const issueId = getPathParam(routeParams, 'issueId');
      return projectId && issueId
        ? { kind: 'project-issue', projectId, issueId }
        : null;
    }
    case '/_app/projects/$projectId_/issues/$issueId_/workspaces/$workspaceId': {
      const projectId = getPathParam(routeParams, 'projectId');
      const issueId = getPathParam(routeParams, 'issueId');
      const workspaceId = getPathParam(routeParams, 'workspaceId');
      return projectId && issueId && workspaceId
        ? {
            kind: 'project-issue-workspace',
            projectId,
            issueId,
            workspaceId,
          }
        : null;
    }

    case '/_app/projects/$projectId_/issues/$issueId_/workspaces/create/$draftId': {
      const projectId = getPathParam(routeParams, 'projectId');
      const issueId = getPathParam(routeParams, 'issueId');
      const draftId = getPathParam(routeParams, 'draftId');
      return projectId && issueId && draftId
        ? {
            kind: 'project-issue-workspace-create',
            projectId,
            issueId,
            draftId,
          }
        : null;
    }

    case '/_app/projects/$projectId_/workspaces/create/$draftId': {
      const projectId = getPathParam(routeParams, 'projectId');
      const draftId = getPathParam(routeParams, 'draftId');
      return projectId && draftId
        ? {
            kind: 'project-workspace-create',
            projectId,
            draftId,
          }
        : null;
    }

    default:
      return null;
  }
}

function destinationToLocalTarget(
  destination: AppDestination,
  options: { currentHostId: string | null }
) {
  const destinationHostId =
    'hostId' in destination ? (destination.hostId ?? null) : null;
  const effectiveHostId = destinationHostId ?? options.currentHostId;

  if (effectiveHostId)
    throw new Error('Remote Access hosts are no longer supported');
  switch (destination.kind) {
    case 'root':
      return { to: '/' } as const;
    case 'onboarding':
      return { to: '/onboarding' } as const;

    case 'onboarding-sign-in':
    case 'workspaces':
      return { to: '/workspaces' } as const;
    case 'workspaces-create':
      return { to: '/workspaces/create' } as const;
    case 'workspace':
      return {
        to: '/workspaces/$workspaceId',
        params: { workspaceId: destination.workspaceId },
        ...(destination.sessionId
          ? { search: { session_id: destination.sessionId } }
          : {}),
      } as const;
    case 'workspace-vscode':
      return {
        to: '/workspaces/$workspaceId/vscode',
        params: { workspaceId: destination.workspaceId },
      } as const;
    case 'export':
      throw new Error('Cloud export is no longer available');
    case 'project':
      return {
        to:
          destination.view === 'graph'
            ? '/projects/$projectId/graph'
            : destination.view === 'board'
              ? '/projects/$projectId/board'
              : '/projects/$projectId',
        params: { projectId: destination.projectId },
      } as const;
    case 'project-workflows':
      return {
        to: '/projects/$projectId/workflows',
        params: { projectId: destination.projectId },
      } as const;
    case 'project-workflow-edit':
      return {
        to: '/projects/$projectId/workflows/$workflowId/edit',
        params: {
          projectId: destination.projectId,
          workflowId: destination.workflowId,
        },
      } as const;
    case 'project-workflow-run':
      return {
        to: '/projects/$projectId/workflow-runs/$runId',
        params: {
          projectId: destination.projectId,
          runId: destination.runId,
        },
      } as const;
    case 'project-issue':
      return {
        to: '/projects/$projectId/issues/$issueId',
        params: {
          projectId: destination.projectId,
          issueId: destination.issueId,
        },
      } as const;
    case 'project-issue-workspace':
      return {
        to: '/projects/$projectId/issues/$issueId/workspaces/$workspaceId',
        params: {
          projectId: destination.projectId,
          issueId: destination.issueId,
          workspaceId: destination.workspaceId,
        },
      } as const;
    case 'project-issue-workspace-create':
      return {
        to: '/projects/$projectId/issues/$issueId/workspaces/create/$draftId',
        params: {
          projectId: destination.projectId,
          issueId: destination.issueId,
          draftId: destination.draftId,
        },
      } as const;
    case 'project-workspace-create':
      return {
        to: '/projects/$projectId/workspaces/create/$draftId',
        params: {
          projectId: destination.projectId,
          draftId: destination.draftId,
        },
      } as const;
  }
}

export function createLocalAppNavigation(): AppNavigation {
  const navigateTo = (
    destination: AppDestination,
    transition?: NavigationTransition
  ) => {
    const currentHostId =
      typeof window === 'undefined'
        ? null
        : parseLocalHostIdFromPathname(router.state.location.pathname);

    const currentDestination = resolveLocalDestinationFromPath(
      router.state.location.pathname
    );
    const savedFilter =
      'projectId' in destination &&
      currentDestination &&
      'projectId' in currentDestination &&
      destination.projectId === currentDestination.projectId
        ? (router.state.location.search as { savedFilter?: string }).savedFilter
        : undefined;
    void router.navigate({
      ...destinationToLocalTarget(destination, { currentHostId }),
      search: { savedFilter },
      ...(transition?.replace !== undefined
        ? { replace: transition.replace }
        : {}),
    });
  };

  const projectView = (projectId: string) => {
    const current = resolveLocalDestinationFromPath(
      router.state.location.pathname
    );
    return current?.kind === 'project' && current.projectId === projectId
      ? current.view
      : undefined;
  };
  type GraphHistory = {
    graphEntry?: string;
    graphReleaseFrom?: string;
    graphEnterFrom?: string;
    graphPaneOpen?: boolean;
  };
  const graphVisits = new Map<
    string,
    GraphHistory & { search: Record<string, unknown>; graphEntry: string }
  >();
  const updateGraph = (
    projectId: string,
    search: (previous: Record<string, unknown>) => Record<string, unknown>,
    transition?: NavigationTransition,
    state: GraphHistory = {}
  ) => {
    const previousHref = router.state.location.href;
    void router.navigate({
      to: '/projects/$projectId/graph',
      params: { projectId },
      search,
      replace: transition?.replace,
      resetScroll: false,
      state: (previous) => ({
        ...previous,
        graphEntry:
          (previous as typeof previous & GraphHistory).graphEntry ??
          previous.__TSR_key ??
          previousHref,
        graphReleaseFrom: undefined,
        graphEnterFrom: undefined,
        ...state,
      }),
    });
  };

  const navigation: AppNavigation = {
    resolveFromPath: (path) => resolveLocalDestinationFromPath(path),
    goToRoot: (transition) => navigateTo({ kind: 'root' }, transition),
    goToOnboarding: (transition) =>
      navigateTo({ kind: 'onboarding' }, transition),
    goToOnboardingSignIn: (transition) =>
      navigateTo({ kind: 'onboarding-sign-in' }, transition),
    goToWorkspaces: (transition) =>
      navigateTo({ kind: 'workspaces' }, transition),
    goToWorkspacesCreate: (transition) =>
      navigateTo({ kind: 'workspaces-create' }, transition),
    goToWorkspace: (workspaceId, transition, sessionId) =>
      navigateTo({ kind: 'workspace', workspaceId, sessionId }, transition),
    goToWorkspaceVsCode: (workspaceId, transition) =>
      navigateTo({ kind: 'workspace-vscode', workspaceId }, transition),
    goToExport: (transition) => navigateTo({ kind: 'export' }, transition),
    setProjectSavedFilter: (projectId, savedFilter) => {
      const current = resolveLocalDestinationFromPath(
        router.state.location.pathname
      );
      const destination: AppDestination =
        current && 'projectId' in current && current.projectId === projectId
          ? current
          : { kind: 'project', projectId };
      if (destination.kind === 'project' && destination.view === 'graph') {
        updateGraph(
          projectId,
          (previous) => ({
            ...previous,
            savedFilter,
            anchor: undefined,
            scope: 'all',
          }),
          undefined,
          { graphEntry: undefined }
        );
        return;
      }
      void router.navigate({
        ...destinationToLocalTarget(destination, {
          currentHostId: parseLocalHostIdFromPathname(
            router.state.location.pathname
          ),
        }),
        search: (previous) => ({ ...previous, savedFilter }),
      });
    },
    goToProjectView: (projectId, view, viewerId) => {
      const key = viewerId ? JSON.stringify([viewerId, projectId]) : null;
      const location = router.state.location;
      if (key && projectView(projectId) === 'graph') {
        const state = location.state as typeof location.state & GraphHistory;
        const graphEntry = state.graphEntry ?? state.__TSR_key ?? location.href;
        if (graphEntry) {
          graphVisits.delete(key);
          graphVisits.set(key, {
            search: location.search,
            graphEntry,
            graphPaneOpen: state.graphPaneOpen,
          });
          if (graphVisits.size > 30)
            graphVisits.delete(graphVisits.keys().next().value!);
        }
      }
      const saved = key && view === 'graph' ? graphVisits.get(key) : undefined;
      if (saved) {
        void router.navigate({
          to: '/projects/$projectId/graph',
          params: { projectId },
          search: saved.search,
          state: (previous) => ({
            ...previous,
            graphEntry: saved.graphEntry,
            graphPaneOpen: saved.graphPaneOpen,
          }),
        });
      } else {
        navigateTo({ kind: 'project', projectId, view });
      }
    },
    setGraphScope: (projectId, all) => {
      const issue = router.state.location.search.issue;
      updateGraph(
        projectId,
        (previous) => ({
          issues: previous.issues,
          title: previous.title,
          scope: all ? 'all' : undefined,
        }),
        undefined,
        { graphEntry: undefined, ...(issue ? { graphPaneOpen: true } : {}) }
      );
    },
    clearGraphFocus: (projectId) =>
      updateGraph(
        projectId,
        (previous) => ({ ...previous, issue: undefined }),
        { replace: true },
        { graphPaneOpen: true }
      ),
    selectGraphIssue: (projectId, issueId, { anchor, normalize }) => {
      const state = router.state.location.state as GraphHistory & {
        __TSR_key?: string;
      };
      updateGraph(
        projectId,
        (previous) => ({
          ...previous,
          issue: issueId,
          anchor: anchor ?? previous.anchor,
          scope: anchor || previous.issues ? previous.scope : 'all',
        }),
        { replace: !anchor || !!normalize },
        {
          ...(anchor && !normalize
            ? {
                graphEntry: undefined,
                graphEnterFrom:
                  state.graphEntry ??
                  state.__TSR_key ??
                  router.state.location.href,
              }
            : {}),
          graphPaneOpen: true,
        }
      );
    },
    clearGraphSelection: (projectId) => {
      const location = router.state.location;
      const state = location.state as typeof location.state & GraphHistory;
      updateGraph(projectId, () => ({ scope: 'all' }), undefined, {
        graphEntry: undefined,
        graphReleaseFrom: state.graphEntry ?? state.__TSR_key ?? location.href,
        graphPaneOpen: state.graphPaneOpen ?? !!location.search.issue,
      });
    },
    setGraphFilters: (projectId, values, replace) =>
      updateGraph(
        projectId,
        (previous) => ({
          ...previous,
          ...values,
          anchor: undefined,
          scope: 'all',
        }),
        { replace },
        replace ? {} : { graphEntry: undefined }
      ),
    goToProject: (projectId, transition) => {
      if (projectView(projectId) === 'graph') {
        updateGraph(
          projectId,
          (previous) => ({ ...previous, issue: undefined }),
          { ...transition, replace: transition?.replace ?? true },
          { graphPaneOpen: false }
        );
      } else {
        navigateTo({ kind: 'project', projectId, view: 'board' }, transition);
      }
    },
    goToProjectWorkflows: (projectId, transition) =>
      navigateTo({ kind: 'project-workflows', projectId }, transition),
    goToProjectWorkflowEdit: (projectId, workflowId, transition) =>
      navigateTo(
        { kind: 'project-workflow-edit', projectId, workflowId },
        transition
      ),
    goToProjectWorkflowRun: (projectId, runId, transition) =>
      navigateTo(
        { kind: 'project-workflow-run', projectId, runId },
        transition
      ),
    goToProjectIssue: (projectId, issueId, transition) => {
      if (projectView(projectId) === 'graph') {
        updateGraph(
          projectId,
          (previous) => ({ ...previous, issue: issueId }),
          transition,
          { graphPaneOpen: true }
        );
      } else {
        void router.navigate({
          to: '/projects/$projectId/board',
          params: { projectId },
          search: {
            issue: issueId,
            savedFilter: (() => {
              const current = resolveLocalDestinationFromPath(
                router.state.location.pathname
              );
              return current &&
                'projectId' in current &&
                current.projectId === projectId
                ? router.state.location.search.savedFilter
                : undefined;
            })(),
          },
          replace: transition?.replace,
        });
      }
    },
    goToProjectIssueWorkspace: (projectId, issueId, workspaceId, transition) =>
      navigateTo(
        { kind: 'project-issue-workspace', projectId, issueId, workspaceId },
        transition
      ),
    goToProjectIssueWorkspaceCreate: (
      projectId,
      issueId,
      draftId,
      transition
    ) =>
      navigateTo(
        { kind: 'project-issue-workspace-create', projectId, issueId, draftId },
        transition
      ),
    goToProjectWorkspaceCreate: (projectId, draftId, transition) =>
      navigateTo(
        { kind: 'project-workspace-create', projectId, draftId },
        transition
      ),
  };

  return navigation;
}

export const localAppNavigation = createLocalAppNavigation();
