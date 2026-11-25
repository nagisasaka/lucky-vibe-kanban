import { useCallback, useMemo, useSyncExternalStore } from 'react';
import { useRunObservations } from './RunSpeechProvider';
import type { RunObservationPage } from '../model/runObservationPolling';

const emptySubscribe = () => () => {};
const emptySnapshot = () => '[]';

export function pendingAsyncWorkspaceIds(page: RunObservationPage | null) {
  return new Set(
    page?.pending.flatMap((question) =>
      question.needs_async_answer && question.workspace_id
        ? [question.workspace_id]
        : []
    ) ?? []
  );
}

/** Derive attention from the server snapshot, never the speech/event queue. */
export function usePendingAsyncQuestions(projectId: string | undefined) {
  const observation = useRunObservations();
  const hub = observation?.projectId === projectId ? observation : null;
  // Select stable workspace identities so unchanged one-second snapshots do
  // not rerender every card. UUIDs are sorted independently of event order.
  const getSnapshot = useCallback(
    () =>
      JSON.stringify(
        [...pendingAsyncWorkspaceIds(hub?.getSnapshot() ?? null)].sort()
      ),
    [hub]
  );
  const workspaceIds = useSyncExternalStore(
    hub?.subscribeSnapshot ?? emptySubscribe,
    getSnapshot,
    emptySnapshot
  );
  return useMemo(
    () => new Set<string>(JSON.parse(workspaceIds)),
    [workspaceIds]
  );
}
