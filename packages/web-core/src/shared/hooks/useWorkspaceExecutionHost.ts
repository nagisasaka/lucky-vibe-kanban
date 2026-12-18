import { useQuery } from '@tanstack/react-query';
import { workspacesApi, type WorkspaceExecutionStatus } from '@/shared/lib/api';
import { useHostId } from '@/shared/providers/HostIdProvider';

export function useWorkspaceExecutionHost(workspaceId?: string, poll = false) {
  const hostId = useHostId();
  return useQuery({
    queryKey: ['workspaceExecutionHost', hostId, workspaceId],
    queryFn: () => workspacesApi.executionHost(workspaceId!),
    enabled: Boolean(workspaceId) && poll,
    retry: false,
    refetchInterval: (query) =>
      query.state.data?.execution_host_id === 'main' ? 15_000 : 4_000,
  });
}

export function inspectionOnly(status: WorkspaceExecutionStatus | undefined) {
  return (
    !!status &&
    (!status.connected ||
      !!status.collecting_attempt_id ||
      [
        'moving',
        'placement_failed',
        'placing',
        'archiving',
        'revoked',
      ].includes(status.sync_status))
  );
}
