import { useCallback, useMemo, useState } from 'react';
import type { PatchType } from 'shared/types';
import { useJsonPatchWsStream } from '@/shared/hooks/useJsonPatchWsStream';
import { useHostId } from '@/shared/providers/HostIdProvider';
import { useTranslation } from 'react-i18next';

interface RepoDiffEntries {
  [filePath: string]: PatchType;
}

interface DiffEntries {
  [repoName: string]: RepoDiffEntries;
}

type DiffStreamEvent = {
  entries: DiffEntries;
  includesCommittedSnapshot?: boolean;
  unavailable?: boolean;
};

export const useDiffStream = (
  workspaceId: string | null,
  enabled: boolean,
  snapshotKey: string
) => {
  const hostId = useHostId();
  const { t } = useTranslation('tasks');
  const [revision, setRevision] = useState(0);
  const refresh = useCallback(() => setRevision((value) => value + 1), []);
  const endpoint = workspaceId
    ? `/api/workspaces/${workspaceId}/git/diff/ws?${new URLSearchParams({ revision: String(revision), host: hostId ?? '', snapshot: snapshotKey })}`
    : undefined;

  const initialData = useCallback(
    (): DiffStreamEvent => ({
      entries: {},
    }),
    []
  );

  const { data, error, isInitialized } = useJsonPatchWsStream<DiffStreamEvent>(
    endpoint,
    enabled && !!workspaceId,
    initialData
    // No need for injectInitialEntry or deduplicatePatches for diffs
  );

  const diffs = useMemo(() => {
    if (data?.unavailable) return [];
    return Object.values(data?.entries ?? {})
      .flatMap((repoEntries) => Object.values(repoEntries ?? {}))
      .filter(
        (entry): entry is Extract<PatchType, { type: 'DIFF' }> =>
          entry?.type === 'DIFF'
      )
      .map((entry) => entry.content);
  }, [data?.entries]);

  return {
    diffs,
    error: data?.unavailable ? t('diff.unavailable') : error,
    isInitialized,
    refresh,
    includesCommittedSnapshot: Boolean(
      !data?.unavailable && data?.includesCommittedSnapshot
    ),
  };
};
