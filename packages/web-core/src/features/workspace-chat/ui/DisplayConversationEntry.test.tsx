import { renderToStaticMarkup } from 'react-dom/server';
import { expect, it, vi } from 'vitest';
import type { WorkspaceWithSession } from '@/shared/types/attempt';
import type { RepoWithTargetBranch } from 'shared/types';
import DisplayConversationEntry from './DisplayConversationEntry';

vi.mock('@/integrations/vscode/bridge', () => ({}));
vi.mock('@/shared/hooks/useUserSystem', () => ({ useUserSystem: () => ({}) }));
vi.mock('@/shared/hooks/useExecutionProcessesContext', () => ({
  useExecutionProcessesContext: () => ({
    executionProcessesByIdAll: {},
    executionProcessesByIdVisible: {},
  }),
}));
vi.mock('../model/contexts/MessageEditContext', () => ({
  useMessageEditContext: () => ({ isEntryGreyed: () => false }),
}));
vi.mock('@/shared/hooks/useLogsPanel', () => ({
  useLogsPanelActions: () => ({ viewProcessInPanel: vi.fn() }),
}));

it.each([
  ['Setup Script', true],
  ['Archive Script', true],
  ['Cleanup Script', false],
] as const)(
  'renders a failed %s with the appropriate controls',
  (name, editable) => {
    const html = renderToStaticMarkup(
      <DisplayConversationEntry
        expansionKey="script"
        executionProcessId="process"
        workspaceWithSession={{ id: 'workspace' } as WorkspaceWithSession}
        repos={[{ id: 'repo' } as RepoWithTargetBranch]}
        aggregatedGroup={null}
        aggregatedDiffGroup={null}
        aggregatedFileChangeGroup={null}
        aggregatedThinkingGroup={null}
        entry={{
          timestamp: null,
          content: name,
          entry_type: {
            type: 'tool_use',
            tool_name: name,
            action_type: {
              action: 'command_run',
              command: 'echo saved',
              category: 'other',
              result: {
                output: 'saved',
                exit_status: { type: 'exit_code', code: 1 },
              },
            },
            status: { status: 'failed' },
          },
        }}
      />
    );
    expect(html).toContain(name);
    expect(html).toContain('echo saved');
    expect(html).toContain('role="button"');
    expect(html.includes('<button')).toBe(editable);
  }
);
