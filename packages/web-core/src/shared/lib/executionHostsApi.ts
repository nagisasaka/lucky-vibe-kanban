import { makeLocalApiRequest } from './localApiTransport';

export type ExecutionHost = {
  execution_host_id: string;
  display_name: string;
  fingerprint: string | null;
  registered_at: string | null;
  revoked_at: string | null;
  online: boolean;
  hostname: string | null;
  os: string | null;
  arch: string | null;
  version: string | null;
  observation: unknown;
  past: boolean;
  incompatibility: string | null;
};

export type ExecutionHosts = {
  can_manage: boolean;
  can_read_usage: boolean;
  hosts: ExecutionHost[];
};

export type RegistrationToken = { token: string; expires_at: string };
export type Engine = 'codex' | 'claude_code';
export type HostQuery =
  | { kind: 'status' }
  | { kind: 'models' | 'usage'; engine: Engine };
export type QueryFailure =
  | 'unsupported'
  | 'unavailable'
  | 'not_installed'
  | 'unauthenticated';
export type AgentStatus = Record<
  Engine,
  {
    installed: boolean | null;
    version: string | null;
    authentication: 'authenticated' | QueryFailure;
  }
>;

// Never log or cache responses containing registration secrets. Use plain
// requests for operations so an offline browser cannot queue them for replay.
async function request<T>(path: string, body?: object): Promise<T> {
  const response = await makeLocalApiRequest('/api/execution-hosts' + path, {
    cache: 'no-store',
    signal: AbortSignal.timeout(path.endsWith('/query') ? 65_000 : 15_000),
    ...(body && {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    }),
  });
  if (!response.ok) throw new Error('Execution host request failed');
  const result = await response.json();
  if (!result.success) throw new Error('Execution host unavailable');
  return result.data;
}

export const executionHostsApi = {
  list: () => request<ExecutionHosts>(''),
  issue: (display_name: string) =>
    request<RegistrationToken>('/tokens', { display_name }),
  revoke: (id: string) =>
    request<null>(`/${encodeURIComponent(id)}/revoke`, {}),
  query: <T>(id: string, input: HostQuery) =>
    request<T | { status: QueryFailure }>(
      `/${encodeURIComponent(id)}/query`,
      input
    ),
};
