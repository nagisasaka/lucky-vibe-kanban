import { PROJECTS_SHAPE, type Project } from 'shared/remote-types';
import { createShapeCollection } from '@/shared/lib/electric/collections';
import { getFirstProjectByOrder } from '@/shared/lib/projectOrder';
import { useUiPreferencesStore } from '@/shared/stores/useUiPreferencesStore';
import type { AppDestination } from '@/shared/lib/routes/appNavigation';

const FIRST_PROJECT_LOOKUP_TIMEOUT_MS = 3000;

async function getProjects(): Promise<Project[] | null> {
  const collection = createShapeCollection(PROJECTS_SHAPE, {});

  const getCollectionProjects = () =>
    collection.toArray as unknown as Project[];

  if (collection.isReady()) {
    return getCollectionProjects();
  }

  return new Promise<Project[] | null>((resolve) => {
    let settled = false;
    let timeoutId: number | undefined;
    let subscription: { unsubscribe: () => void } | undefined;

    const settle = (projects: Project[] | null) => {
      if (settled) return;
      settled = true;

      if (timeoutId !== undefined) {
        window.clearTimeout(timeoutId);
        timeoutId = undefined;
      }
      if (subscription) {
        subscription.unsubscribe();
        subscription = undefined;
      }

      resolve(projects);
    };

    const tryResolve = () => {
      if (!collection.isReady()) {
        return;
      }

      settle(getCollectionProjects());
    };

    subscription = collection.subscribeChanges(tryResolve, {
      includeInitialState: true,
    });

    timeoutId = window.setTimeout(() => {
      settle(null);
    }, FIRST_PROJECT_LOOKUP_TIMEOUT_MS);

    tryResolve();
  });
}

function waitForSavedProject(): Promise<string | null> {
  const store = useUiPreferencesStore;
  const state = store.getState();
  if (state.hasLoadedUiPreferences)
    return Promise.resolve(state.selectedProjectId);

  return new Promise((resolve) => {
    const settle = (projectId: string | null) => {
      window.clearTimeout(timeout);
      unsubscribe();
      resolve(projectId);
    };
    const timeout = window.setTimeout(
      () => settle(store.getState().selectedProjectId),
      FIRST_PROJECT_LOOKUP_TIMEOUT_MS
    );
    const unsubscribe = store.subscribe((next) => {
      if (next.hasLoadedUiPreferences) settle(next.selectedProjectId);
    });
  });
}

export async function getFirstProjectDestination(): Promise<AppDestination | null> {
  try {
    const [projects, savedProjectId] = await Promise.all([
      getProjects(),
      waitForSavedProject(),
    ]);
    if (!projects) return null;

    const project =
      projects.find(({ id }) => id === savedProjectId) ??
      getFirstProjectByOrder(projects);
    return project ? { kind: 'project', projectId: project.id } : null;
  } catch (error) {
    console.error('Failed to resolve first project destination:', error);
    return null;
  }
}
