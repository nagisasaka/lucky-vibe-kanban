import { useMutation, useQuery } from '@tanstack/react-query';
import { agentRunsApi } from '@/shared/lib/agentRunApi';
import { errorDiagnostic } from '@/shared/lib/errorDiagnostic';
import { useHostId } from '@/shared/providers/HostIdProvider';
import { useCanonicalAgentSession } from '../model/contexts/EntriesContext';
import { canonicalAgentControls } from '../model/canonicalAgentControls';
import { AgentHostNotice } from './AgentHostNotice';

// Cancelling runs no longer accept instructions and leave activeRun. Their
// Host still needs to be observed until the Attempt has a terminal event.
export function AgentHostPanel() {
  const { timeline } = useCanonicalAgentSession();
  const latest = timeline?.latestRun;
  const state = latest?.timeline?.state ?? latest?.summary.state;
  const run = state?.agent_run_id;
  const attempt = state?.last_run_attempt_id;
  const observe =
    !!run && (timeline?.isRunning || state?.status === 'cancelling');
  const hostId = useHostId();
  const host = useQuery({
    queryKey: ['agent-host', hostId, run, attempt],
    queryFn: () => agentRunsApi.hostStatus(run!),
    enabled: observe,
    refetchInterval: 3000,
  });
  const force = useMutation({
    mutationFn: (attempt: string) =>
      canonicalAgentControls.cancel(run!, 'Force stop requested by user.', {
        run_attempt_id: attempt,
        force: true,
      }),
    onSettled: () => {
      void host.refetch();
    },
  });
  if (
    !observe ||
    !host.data ||
    host.isError ||
    (attempt && host.data.run_attempt_id !== attempt)
  )
    return null;
  return (
    <>
      <AgentHostNotice
        host={host.data}
        busy={force.isPending}
        onForce={force.mutate}
      />
      {force.error && force.variables === host.data.run_attempt_id && (
        <p role="alert" className="text-error">
          {errorDiagnostic(force.error)}
        </p>
      )}
    </>
  );
}
