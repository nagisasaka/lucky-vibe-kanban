import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { describe, expect, it, vi } from 'vitest';
import {
  WorkspaceExecutionHost,
  hostAvailable,
  useHosts,
  ExecutionHostPicker,
} from './WorkspaceExecutionHost';
import { inspectionOnly } from '@/shared/hooks/useWorkspaceExecutionHost';
import type { WorkspaceExecutionStatus } from '@/shared/lib/api';

vi.mock('@/shared/providers/HostIdProvider', () => ({ useHostId: () => null }));
vi.mock('@/shared/lib/api', () => ({
  workspacesApi: { executionHost: vi.fn() },
}));
vi.mock('@/shared/lib/executionHostsApi', () => ({
  executionHostsApi: { list: vi.fn() },
}));
vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: (key: string) => key }),
}));
vi.mock('@vibe/ui/components/PrimaryButton', () => ({
  PrimaryButton: ({
    children,
    disabled,
  }: {
    children: string;
    disabled: boolean;
  }) => createElement('button', { disabled }, children),
}));

const status: WorkspaceExecutionStatus = {
  execution_host_id: 'worker',
  generation: 2,
  connected: true,
  last_synced_at: '2026-12-17T14:50:00Z',
  sync_status: 'synced',
  collection_error: null,
  collecting_attempt_id: null,
};

function render(data: WorkspaceExecutionStatus) {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  client.setQueryData(['workspaceExecutionHost', null, 'ws'], data);
  client.setQueryData(['execution-hosts'], {
    hosts: [
      {
        execution_host_id: 'worker',
        display_name: 'build',
        online: data.connected || data.sync_status === 'revoked',
      },
      { execution_host_id: 'spare', display_name: 'spare', online: true },
      {
        execution_host_id: 'old',
        display_name: 'old',
        revoked_at: 'yesterday',
      },
    ],
  });
  return renderToStaticMarkup(
    createElement(
      QueryClientProvider,
      { client },
      createElement(WorkspaceExecutionHost, {
        workspaceId: 'ws',
        onMoved: vi.fn(),
        localCheckout: false,
      })
    )
  );
}

describe('Workspace host controls', () => {
  it('preserves an offline selection while blocking submission and blocks sync during a move', () => {
    const hosts = {
      isError: false,
      data: {
        hosts: [
          { execution_host_id: 'worker', display_name: 'build', online: false },
        ],
      },
    } as ReturnType<typeof useHosts>;
    const markup = renderToStaticMarkup(
      createElement(ExecutionHostPicker, {
        value: 'worker',
        onChange: vi.fn(),
        disabled: false,
        hosts,
      })
    );
    expect(markup).toMatch(/<option[^>]*value="worker"[^>]*selected/);
    expect(hostAvailable(hosts, 'worker')).toBe(false);
    expect(hostAvailable(hosts, 'main')).toBe(true);
    expect(render({ ...status, sync_status: 'moving' })).toContain(
      '<button disabled="">executionHosts.sync</button>'
    );
  });
  it('keeps sync and move available for connected Workers', () => {
    const markup = render(status);
    expect(markup).toContain('executionHosts.sync');
    expect(markup).toContain('executionHosts.move');
    expect(markup).toContain('spare');
    expect(markup).not.toContain('value="old"');
    expect(markup).not.toContain('executionHosts.rescue');
    expect(inspectionOnly(status)).toBe(false);
  });
  it('allows a fresh generation on the former host after a failed offline move', () => {
    const revoked = {
      ...status,
      connected: false,
      sync_status: 'revoked',
    } as const;
    const markup = render(revoked);
    expect(markup).toContain('executionHosts.destination');
    expect(markup).toContain('<option value="worker">build</option>');
    expect(markup).toContain('executionHosts.rescueWarning');
    expect(inspectionOnly(revoked)).toBe(true);
  });
  it('separates collection failure from execution and offers collection retry', () => {
    const failed = {
      ...status,
      retry_attempt_id: 'original',
      collection_error: 'Storage full',
    };
    const markup = render(failed);
    expect(markup).toContain('Storage full');
    expect(markup).toContain('executionHosts.collect');
    expect(inspectionOnly(failed)).toBe(false);
    expect(
      render({
        ...failed,
        collecting_attempt_id: 'original',
        collection_error: null,
      })
    ).toContain('executionHosts.collecting');
  });
  it('shows rescue and possible loss on disconnection, without a queued retry', () => {
    const lost = {
      ...status,
      connected: false,
      collecting_attempt_id: 'attempt',
      collection_error: 'offline',
    };
    const markup = render(lost);
    expect(markup).toContain('executionHosts.rescueWarning');
    expect(markup).toContain('executionHosts.lastSync');
    expect(markup).not.toContain('executionHosts.sync');
    expect(markup).not.toContain('>executionHosts.collect<');
    expect(inspectionOnly(lost)).toBe(true);
  });
});
