import { describe, expect, it } from 'vitest';
import { AgentRunStatus } from 'shared/types';
import type { WorkspaceWithStats } from '@vibe/ui/components/IssueWorkspaceCard';
import i18n from '@/i18n/config';
import { buildTaskAttempts } from './taskAttempt';

const english = i18n.getFixedT('en', 'common');
function workspace(
  values: Partial<WorkspaceWithStats> = {}
): WorkspaceWithStats {
  return {
    id: 'remote-workspace-1',
    localWorkspaceId: 'workspace-1',
    name: 'Codex try',
    archived: false,
    updatedAt: '2026-05-14T01:00:00Z',
    prs: [],
    owner: null,
    isOwnedByCurrentUser: true,
    ...values,
  };
}
describe('task attempt view model', () => {
  it('projects canonical waiting, failure, and cancellation states', () => {
    const attempts = buildTaskAttempts(
      [
        workspace({
          id: 'waiting-workspace',
          name: 'Waiting agent',
          latestProcessStatus: AgentRunStatus.awaiting_approval,
          updatedAt: '2026-05-14T03:00:00Z',
        }),
        workspace({
          id: 'crashed-workspace',
          name: 'Crashed agent',
          latestProcessStatus: AgentRunStatus.crashed,
          updatedAt: '2026-05-14T02:00:00Z',
        }),
        workspace({
          id: 'cancelled-workspace',
          name: 'Cancelled agent',
          latestProcessStatus: AgentRunStatus.cancelled,
          updatedAt: '2026-05-14T01:00:00Z',
        }),
      ],
      english
    );
    expect(
      attempts.map(({ statusLabel, statusTone }) => ({
        statusLabel,
        statusTone,
      }))
    ).toEqual([
      { statusLabel: 'Waiting for approval', statusTone: 'waiting' },
      { statusLabel: 'Failed', statusTone: 'failed' },
      { statusLabel: 'Canceled', statusTone: 'canceled' },
    ]);
  });
});

it.each([AgentRunStatus.pending, AgentRunStatus.starting])(
  'shows %s as preparing without claiming a concurrency wait',
  (status) => {
    const [attempt] = buildTaskAttempts(
      [
        workspace({
          id: 'reserved',
          localWorkspaceId: 'local',
          name: 'Agent',
          latestProcessStatus: status,
        }),
      ],
      english
    );
    expect(attempt).toMatchObject({
      statusLabel: 'Preparing',
      statusTone: 'waiting',
    });
  }
);

it.each(['en', 'ja'])(
  'preserves workspace names and localizes missing names in %s',
  (locale) => {
    const t = i18n.getFixedT(locale, 'common');
    expect(
      buildTaskAttempts([workspace({ name: 'Raw {{count}} 原文' })], t)[0].title
    ).toBe('Raw {{count}} 原文');
    expect(buildTaskAttempts([workspace({ name: null })], t)[0].title).toBe(
      locale === 'ja' ? '単一エージェント試行' : 'Single-agent attempt'
    );
  }
);
