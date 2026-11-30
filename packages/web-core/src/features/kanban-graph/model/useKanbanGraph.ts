import { useRef } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { refreshShapeFallback } from '@/shared/lib/electric/collections';
import { makeLocalApiRequest } from '@/shared/lib/localApiTransport';
import {
  PROJECT_ISSUES_SHAPE,
  PROJECT_ISSUE_RELATIONSHIPS_SHAPE,
  PROJECT_PROJECT_STATUSES_SHAPE,
} from 'shared/remote-types';
import type { KanbanGraphSnapshot } from 'shared/types';
import type { GraphInput, GraphLayout, GraphLayoutResponse } from './types';

class GraphRequestError extends Error {
  constructor(readonly status: number) {
    super(`HTTP ${status}`);
  }
}

function deniesAccess(error: unknown) {
  return (
    error instanceof GraphRequestError && [401, 403, 404].includes(error.status)
  );
}

type GeneratedGraph = {
  revision: string;
  layout: GraphLayout;
  input: GraphInput;
};

async function readSnapshot(
  projectId: string,
  signal: AbortSignal,
  includeInput = false,
  refreshHistory = false,
  legacyInput = false
): Promise<KanbanGraphSnapshot> {
  const flags = new URLSearchParams();
  // The API accepts the legacy flag as an input request. This also keeps
  // the frontend usable with an existing backend during a staged rollout.
  if (includeInput)
    flags.set(legacyInput ? 'include_vectors' : 'include_input', 'true');
  if (refreshHistory) flags.set('refresh_history', 'true');
  const query = flags.size ? `?${flags}` : '';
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
  input: GraphInput,
  signal: AbortSignal,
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
      worker.postMessage({ input, lineageTimeZone });
    } catch (error) {
      cleanup();
      reject(error);
    }
  });
}

export function useKanbanGraph(projectId: string, userId: string | null) {
  const client = useQueryClient();
  // The layout cache tracks explicit graph inputs independently of code history.
  const scope = ['kanban-graph-v5', projectId, userId] as const;
  const statusKey = [...scope, 'status'];
  const visit = useRef<{
    projectId: string;
    userId: string | null;
    updates: number;
  }>();
  if (
    visit.current?.projectId !== projectId ||
    visit.current.userId !== userId
  ) {
    visit.current = {
      projectId,
      userId,
      updates: client.getQueryState(statusKey)?.dataUpdateCount ?? 0,
    };
  }
  const status = useQuery({
    queryKey: statusKey,
    queryFn: async ({ signal }) => {
      try {
        return await readSnapshot(projectId, signal);
      } catch (error) {
        // A denial replaces the authorization decision in the cache. A
        // subsequent transient error must not bring the previous data back.
        if (deniesAccess(error)) return null;
        throw error;
      }
    },
    refetchOnMount: 'always',
    refetchOnWindowFocus: 'always',
    refetchInterval: 10000,
    retry: false,
  });

  // Subscribe to the query's successful update even when structural sharing
  // keeps its data identical. The update count distinguishes visits.
  const checkedThisVisit =
    status.dataUpdatedAt > 0 &&
    (client.getQueryState(statusKey)?.dataUpdateCount ?? 0) >
      visit.current.updates;
  const snapshot = checkedThisVisit ? (status.data ?? undefined) : undefined;
  const denied = checkedThisVisit && status.data === null;
  const statusFailed = status.isError || status.isPaused;

  const lineageTimeZone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  const generated = useQuery<GeneratedGraph>({
    queryKey: [...scope, 'layout', lineageTimeZone, snapshot?.revision],
    placeholderData: (previous) => previous,
    queryFn: async ({ signal }): Promise<GeneratedGraph> => {
      const source = await readSnapshot(
        projectId,
        signal,
        true,
        false,
        !snapshot?.code_history
      ).catch((error: unknown) => {
        if (!signal.aborted && deniesAccess(error)) {
          client.setQueryData(statusKey, null);
        }
        throw error;
      });
      if (!source.input) throw new Error('Kanban graph input is missing');
      // The layout uses snapshot IDs, while cards and blocker filters read the
      // board collections. Refresh them before displaying newly generated nodes.
      const params = { project_id: projectId };
      const [layout] = await Promise.all([
        generateLayout(source.input, signal, lineageTimeZone),
        refreshShapeFallback(PROJECT_ISSUES_SHAPE, params),
        refreshShapeFallback(PROJECT_ISSUE_RELATIONSHIPS_SHAPE, params),
        refreshShapeFallback(PROJECT_PROJECT_STATUSES_SHAPE, params),
      ]);
      // The worker could finish after a deletion or an access change. The
      // latest authorized membership governs visibility, including during retry.
      await client.invalidateQueries({ queryKey: statusKey, exact: true });
      signal.throwIfAborted();
      return {
        revision: source.revision,
        layout,
        input: source.input,
      };
    },
    enabled: snapshot !== undefined,
    staleTime: Infinity,
    gcTime: 30 * 60 * 1000,
    retry: false,
    structuralSharing: false,
  });

  const refresh = useMutation({
    mutationFn: async () => {
      if (!snapshot) {
        const result = await status.refetch({
          cancelRefetch: false,
          throwOnError: true,
        });
        if (!result.data)
          throw new Error('Graph access could not be confirmed');
        return;
      }
      if (generated.isError) {
        await generated.refetch({ cancelRefetch: false, throwOnError: true });
        return;
      }
      try {
        await readSnapshot(projectId, AbortSignal.timeout(10000), false, true);
      } catch (error) {
        if (deniesAccess(error)) client.setQueryData(statusKey, null);
        throw error;
      } finally {
        await status.refetch({ cancelRefetch: false });
      }
    },
  });

  return {
    snapshot,
    result: snapshot ? generated.data : undefined,
    checking: !snapshot && !denied && !statusFailed,
    loading: snapshot !== undefined && generated.isFetching,
    failed: denied || statusFailed || generated.isError,
    denied,
    regenerate: refresh.mutate,
    regenerateStatus: refresh.status,
  };
}
