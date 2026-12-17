import i18n from '@/i18n/config';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type {
  Session,
  Workspace,
  WorkspaceExecutionView,
  AgentHostStatus,
} from 'shared/types';
import { ExecutionInspectionPanel } from './ExecutionInspectionPanel';

const fixture = vi.hoisted(() => ({
  data: undefined as WorkspaceExecutionView | undefined,
  pending: null as unknown,
  host: undefined as AgentHostStatus | undefined,
  stop: vi.fn(),
  response: vi.fn(),
}));
vi.mock('@/shared/hooks/useWorkspaceOwner', () => ({
  useWorkspaceOwnerView: () => ({
    data: fixture.data,
    stop: { mutate: fixture.stop, isPending: false },
  }),
}));
vi.mock(
  '@/features/workspace-chat/model/hooks/useWorkspacePendingApproval',
  () => ({ useWorkspacePendingApproval: () => fixture.pending })
);
vi.mock('../model/contexts/EntriesContext', () => ({
  useCanonicalAgentSession: () => ({
    timeline: {
      activeRun: { summary: { agent_run_id: 'run' } },
      latestRun: {
        summary: {
          state: {
            agent_run_id: 'run',
            last_run_attempt_id: 'attempt',
            status: 'cancelling',
          },
        },
      },
    },
  }),
}));
vi.mock('@/features/workspace-chat/model/canonicalAgentControls', () => ({
  canonicalAgentControls: {},
}));
vi.mock('@/shared/lib/agentRunApi', () => ({ agentRunsApi: {} }));
vi.mock('@tanstack/react-query', () => ({
  useQueryClient: () => ({ invalidateQueries: vi.fn() }),
  useQuery: () => ({ data: fixture.host }),
  useMutation: () => ({ mutate: fixture.response, isPending: false }),
}));
vi.mock('@vibe/ui/components/PrimaryButton', () => ({
  PrimaryButton: ({
    children,
    variant: _variant,
    ...props
  }: {
    children: string;
    variant?: string;
  }) => createElement('button', props, children),
}));
const workspace = {
  id: 'execution',
  usage: 'execution_only',
  execution_owner: { kind: 'future_owner' },
} as Workspace;
function render() {
  return renderToStaticMarkup(
    createElement(ExecutionInspectionPanel, {
      workspace,
      sessions: [{ id: 'session', name: 'Saved log' } as Session],
      selectedSessionId: 'session',
      onSelectSession: vi.fn(),
    })
  );
}

describe('active execution controls', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('en');
    fixture.data = undefined;
    fixture.pending = null;
    fixture.host = undefined;
    vi.clearAllMocks();
  });
  it('fails closed while ownership loads and offers existing sessions only', () => {
    const html = render();
    expect(html).toContain('Loading execution');
    expect(html).toContain('disabled=""');
    expect(html).toContain('Saved log');
    expect(html).not.toContain('<textarea');
    expect(html).not.toContain('New session');
    expect(fixture.stop).not.toHaveBeenCalled();
  });
  it('uses the owner outcome, not an Agent success, and never recreates missing files', () => {
    fixture.data = {
      status: 'finalizing',
      can_stop: false,
      terminal: false,
      published: false,
      files_available: false,
    } as WorkspaceExecutionView;
    expect(render()).toContain('Publication not confirmed');
    expect(render()).toContain('will not recreate the worktree');
    fixture.data = {
      ...fixture.data,
      status: 'succeeded',
      terminal: true,
      published: true,
    };
    expect(render()).toContain('Published result');
    expect(render()).toContain('disabled=""');
  });
  it('shows owner cancellation state without enabling arbitrary messages', () => {
    fixture.data = {
      status: 'running',
      can_stop: true,
      terminal: false,
      files_available: true,
    } as WorkspaceExecutionView;
    expect(render()).not.toContain('disabled=""');
    fixture.data = { ...fixture.data, can_stop: false, stop_requested: true };
    expect(render()).toContain('Stopping');
    expect(render()).not.toContain('<textarea');
  });
  it('shows connection failures independently and only offers explicit force for the matching Attempt', () => {
    fixture.host = {
      run_attempt_id: 'attempt',
      connection_failed: true,
      cancelling_since: null,
      cancellation_stalled: false,
      force_allowed: false,
    };
    expect(render()).toContain('Unable to reconnect');
    expect(render()).not.toContain('Force stop host');
    fixture.host = {
      ...fixture.host,
      connection_failed: false,
      cancelling_since: '2026-12-16T12:34:56Z',
      cancellation_stalled: true,
    };
    expect(render()).toContain('Cancellation accepted');
    expect(render()).toContain('taking longer');
    expect(render()).not.toContain('Force stop host');
    fixture.host.force_allowed = true;
    expect(render()).toContain('Force stop host');
    fixture.host.run_attempt_id = 'replaced';
    expect(render()).not.toContain('Force stop host');
    expect(fixture.response).not.toHaveBeenCalled();
    fixture.host = undefined;
  });
  it('offers Wiki instructions only while its owner can accept controls', () => {
    workspace.execution_owner = {
      kind: 'openwiki_sync',
    } as Workspace['execution_owner'];
    fixture.data = {
      status: 'running',
      can_stop: true,
      terminal: false,
    } as WorkspaceExecutionView;
    expect(render()).toContain('OpenWiki instructions');
    fixture.data = { ...fixture.data, can_stop: false, status: 'finalizing' };
    expect(render()).not.toContain('OpenWiki instructions');
    workspace.execution_owner = {
      kind: 'future_owner',
    } as Workspace['execution_owner'];
  });
  it('offers a response only for an outstanding owner request', () => {
    fixture.data = {
      status: 'awaiting_input',
      can_stop: true,
    } as WorkspaceExecutionView;
    fixture.pending = {
      kind: 'input',
      controlId: 'request',
      agentRunId: 'run',
      inputId: 'input',
      prompt: 'Choose a destination',
      notice: 'Delivery unconfirmed. Repeating may duplicate delivery.',
    };
    expect(render()).toContain('Owner request response');
    expect(render()).toContain('Choose a destination');
    expect(render()).toContain('Repeating may duplicate delivery.');
    expect(render()).not.toContain('New session');
  });
});

it('does not expose removed integration review controls', () => {
  fixture.data = {
    status: 'blocked',
    owner: { kind: 'integration', run_id: 'integration' },
  } as WorkspaceExecutionView;
  expect(render()).not.toContain('Integration intervention');
  fixture.data = {
    status: 'blocked',
    owner: { kind: 'openwiki_sync', run_id: 'wiki' },
  } as WorkspaceExecutionView;
  expect(render()).not.toContain('Integration intervention');
});

it.each(['publishing', 'recovery_required'])(
  'delegates Integration publication to the full run and keeps stop disabled (%s)',
  (status) => {
    const owner = { kind: 'integration', run_id: 'integration' } as NonNullable<
      Workspace['execution_owner']
    >;
    const originalOwner = workspace.execution_owner;
    workspace.execution_owner = owner;
    try {
      fixture.data = {
        status,
        owner,
        published: false,
        can_stop: false,
        files_available: true,
      } as WorkspaceExecutionView;
      const html = render();
      expect(html).not.toContain('Integration intervention');
      expect(html).not.toContain('Approve conflict resolution');
      expect(html).toMatch(/<button[^>]*disabled=""[^>]*>Stop execution/);
    } finally {
      workspace.execution_owner = originalOwner;
    }
  }
);

it('renders Japanese publication and stop controls while preserving raw session identity', async () => {
  await i18n.changeLanguage('ja');
  fixture.data = {
    status: 'publishing',
    can_stop: false,
    published: false,
    error: 'PRIVATE_SERVER_BODY',
  } as WorkspaceExecutionView;
  const html = render();
  expect(html).toContain('公開処理中');
  expect(html).toContain('実行を停止');
  expect(html).toContain('公開を確認できません');
  expect(html).toContain('Saved log');
  expect(html).not.toContain('PRIVATE_SERVER_BODY');
});
