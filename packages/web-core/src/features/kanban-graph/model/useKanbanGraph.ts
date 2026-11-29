import { useQuery, useQueryClient } from '@tanstack/react-query';
import { refreshShapeFallback } from '@/shared/lib/electric/collections';
import { makeLocalApiRequest } from '@/shared/lib/localApiTransport';
import {
  PROJECT_ISSUES_SHAPE,
  PROJECT_ISSUE_RELATIONSHIPS_SHAPE,
  PROJECT_PROJECT_STATUSES_SHAPE,
} from 'shared/remote-types';
import type { KanbanGraphSnapshot } from 'shared/types';
import type {
  GraphInput,
  GraphLayout,
  GraphLayoutResponse,
  GraphMode,
  SemanticParameters,
} from './types';

class GraphRequestError extends Error {
  constructor(readonly status: number) {
    super(`HTTP ${status}`);
  }
}

type GeneratedGraph = {
  revision: string;
  layout: GraphLayout;
  defaultThreshold: number;
};

async function readSnapshot(
  projectId: string,
  signal: AbortSignal,
  includeVectors = false
): Promise<KanbanGraphSnapshot> {
  const query = includeVectors ? '?include_vectors=true' : '';
  const response = await makeLocalApiRequest(
    `/api/projects/${encodeURIComponent(projectId)}/kanban-graph${query}`,
    { signal, cache: 'no-store' }
  );
  if (!response.ok) throw new GraphRequestError(response.status);
  const result = await response.json();
  if (!result.success || !result.data) throw new Error(result.message);
  return result.data;
}

function generateLayout(
  mode: GraphMode,
  input: GraphInput,
  signal: AbortSignal,
  experiment?: SemanticParameters,
  lineageTimeZone?: string
) {
  signal.throwIfAborted();
  return new Promise<GraphLayout>((resolve, reject) => {
    const worker = new Worker(
      new URL('./graphLayout.worker.ts', import.meta.url),
      {
        type: 'module',
      }
    );

    const cleanup = () => {
      signal.removeEventListener('abort', abort);
      worker.terminate();
    };
    const abort = () => {
      cleanup();
      reject(signal.reason);
    };
    signal.addEventListener('abort', abort, { once: true });

    worker.onmessage = ({ data }: MessageEvent<GraphLayoutResponse>) => {
      cleanup();
      if ('layout' in data) resolve(data.layout);
      else reject(new Error(data.error));
    };
    worker.onerror = worker.onmessageerror = () => {
      cleanup();
      reject(new Error('Kanban graph worker failed'));
    };
    try {
      worker.postMessage({ mode, input, experiment, lineageTimeZone });
    } catch (error) {
      cleanup();
      reject(error);
    }
  });
}

// The first quartile keeps the default focused on the closest suggestions.
// Keeping the full candidate set allows the same layout to be explored at 0–2.
function defaultThreshold(layout: GraphLayout): number {
  const distances = layout.edges
    .flatMap((edge) => (edge.distance === undefined ? [] : [edge.distance]))
    .sort((a, b) => a - b);
  const cutoff = distances[Math.floor(distances.length / 4)];
  return cutoff === undefined ? 0 : Math.ceil(cutoff * 1000) / 1000;
}

export function useKanbanGraph(
  projectId: string,
  userId: string | null,
  mode: GraphMode,
  experiment?: SemanticParameters
) {
  const client = useQueryClient();
  // Old layouts include system Issues in geometry and candidate selection.
  const scope = ['kanban-graph-v2', projectId, userId] as const;
  const statusKey = [...scope, 'status'];
  const status = useQuery({
    queryKey: statusKey,
    queryFn: ({ signal }) => readSnapshot(projectId, signal),
    refetchOnMount: 'always',
    refetchOnWindowFocus: 'always',
    refetchInterval: 10000,
    retry: false,
  });

  // Revalidate access on each visit before displaying even a cached layout.
  const snapshot =
    status.isFetchedAfterMount && !status.isError ? status.data : undefined;

  const lineageTimeZone =
    mode === 'lineage'
      ? Intl.DateTimeFormat().resolvedOptions().timeZone
      : undefined;
  const revision = snapshot?.revision;
  const generated = useQuery({
    queryKey: experiment
      ? [...scope, 'semantic-experiment-v1', revision, experiment]
      : mode === 'semantic'
        ? [...scope, mode, 'linear-v1']
        : [...scope, mode, 'creation-day-v1', lineageTimeZone],
    queryFn: async ({ signal }): Promise<GeneratedGraph> => {
      const source = experiment
        ? await client.fetchQuery({
            queryKey: [...scope, 'semantic-experiment-input', revision],
            queryFn: async ({ signal }) => {
              const source = await readSnapshot(projectId, signal, true);
              if (source.revision !== revision) {
                await client.invalidateQueries({
                  queryKey: statusKey,
                  exact: true,
                });
                throw new Error('UMAP experiment input changed');
              }
              return source;
            },
            staleTime: Infinity,
            gcTime: 5 * 60 * 1000,
          })
        : await readSnapshot(projectId, signal, true);
      if (!source.input) throw new Error('Kanban graph input is missing');
      // The layout uses snapshot IDs, while cards and blocker filters read the
      // board collections. Refresh them before displaying newly generated nodes.
      const params = { project_id: projectId };
      const [layout] = await Promise.all([
        generateLayout(mode, source.input, signal, experiment, lineageTimeZone),
        refreshShapeFallback(PROJECT_ISSUES_SHAPE, params),
        refreshShapeFallback(PROJECT_ISSUE_RELATIONSHIPS_SHAPE, params),
        refreshShapeFallback(PROJECT_PROJECT_STATUSES_SHAPE, params),
      ]);
      // The worker could finish after a deletion or an access change. The
      // latest authorized membership governs visibility, including during retry.
      await client.invalidateQueries(
        { queryKey: statusKey, exact: true },
        { throwOnError: true }
      );
      signal.throwIfAborted();
      return {
        revision: source.revision,
        layout,
        defaultThreshold: defaultThreshold(layout),
      };
    },
    enabled: snapshot !== undefined,
    staleTime: Infinity,
    gcTime: (experiment ? 5 : 30) * 60 * 1000,
    retry: false,
    structuralSharing: false,
  });

  const accessDenied =
    generated.error instanceof GraphRequestError &&
    [401, 403, 404].includes(generated.error.status);

  return {
    snapshot: accessDenied ? undefined : snapshot,
    result: snapshot && !accessDenied ? generated.data : undefined,
    checking: !snapshot && !status.isError,
    loading: snapshot !== undefined && generated.isFetching,
    failed: status.isError || generated.isError,
    regenerate: () => {
      if (snapshot) void generated.refetch({ cancelRefetch: false });
      else void status.refetch({ cancelRefetch: false });
    },
  };
}
