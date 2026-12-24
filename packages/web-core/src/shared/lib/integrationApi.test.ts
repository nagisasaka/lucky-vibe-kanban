import i18n from '@/i18n/config';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { IntegrationSelection, WorkspaceActivity } from 'shared/types';

const { transport } = vi.hoisted(() => ({ transport: vi.fn() }));
vi.mock('@/shared/lib/localApiTransport', () => ({
  makeLocalApiRequest: transport,
}));
vi.mock('@/shared/lib/api', () => ({
  handleApiResponse: async (response: Response) => (await response.json()).data,
}));
import {
  integrationApi,
  integrationCanCancel,
  integrationCanRecover,
  integrationStatusLabel,
  integrationWikiLabel,
  integrationSelectionCommit,
  integrationSelectionIsCurrent,
} from './integrationApi';

const selection: IntegrationSelection = {
  card_id: 'card-a',
  workspace_id: 'workspace-a',
  expected_commit: 'a'.repeat(40),
};
const activity = {
  current_issue_id: 'card-a',
  workspace_id: 'workspace-a',
  observed_head_oid: 'a'.repeat(40),
  active_agent_runs: 0,
  active_scripts: 0,
} as unknown as WorkspaceActivity;

describe('formal Integration selection and controls', () => {
  it('keeps adopted HEAD fixed when polling observes a newer commit or relink', () => {
    expect(integrationSelectionIsCurrent([selection], [activity])).toBe(true);
    for (const changed of [
      { observed_head_oid: 'b'.repeat(40) },
      { current_issue_id: 'card-b' },
      { workspace_id: 'workspace-b' },
    ]) {
      expect(
        integrationSelectionIsCurrent(
          [selection],
          [{ ...activity, ...changed } as WorkspaceActivity]
        )
      ).toBe(false);
    }
    expect(
      integrationSelectionIsCurrent(
        [selection],
        [{ ...activity, active_agent_runs: 1n, active_scripts: 1n }]
      )
    ).toBe(true);
    expect(selection.expected_commit).toBe('a'.repeat(40));
    expect(integrationSelectionIsCurrent([], [activity])).toBe(false);
    expect(
      integrationSelectionIsCurrent(
        [{ ...selection, expected_commit: '' }],
        [activity]
      )
    ).toBe(false);
    expect(integrationSelectionIsCurrent([selection], [])).toBe(false);
  });
  it('pins an explicitly chosen pre-Wiki commit independently of the worker HEAD', () => {
    const code = 'c'.repeat(40);
    const candidate = { ...activity, integration_code_commit: code };
    const adopted = { ...selection, expected_commit: code };
    expect(integrationSelectionCommit(activity)).toBe(
      selection.expected_commit
    );
    expect(integrationSelectionCommit(candidate)).toBe(code);
    expect(integrationSelectionIsCurrent([selection], [candidate])).toBe(false);
    expect(integrationSelectionIsCurrent([adopted], [candidate])).toBe(true);
    expect(
      integrationSelectionIsCurrent(
        [adopted],
        [{ ...candidate, observed_head_oid: 'b'.repeat(40) }]
      )
    ).toBe(true);
    for (const replacement of [null, 'd'.repeat(40)]) {
      const updated = { ...candidate, integration_code_commit: replacement };
      expect(integrationSelectionIsCurrent([adopted], [updated])).toBe(false);
      expect(integrationSelectionIsCurrent([selection], [updated])).toBe(false);
    }
    expect(
      integrationSelectionCommit({
        ...candidate,
        integration_code_commit: null,
      })
    ).toBeNull();
  });
  it('limits Auto-merge to the Workspace recorded merge target', () => {
    const recorded = { ...activity, target_branch: 'stable' };
    expect(
      integrationSelectionIsCurrent([selection], [recorded], 'stable')
    ).toBe(true);
    expect(integrationSelectionIsCurrent([selection], [recorded], 'main')).toBe(
      false
    );
  });
  it('never exposes cancel as Git undo during or after publication', () => {
    for (const state of ['queued', 'integrating', 'blocked'])
      expect(integrationCanCancel(state)).toBe(true);
    for (const state of [
      'validating',
      'publishing',
      'post_processing',
      'succeeded',
      'failed',
      'cancelled',
      'recovery_required',
      'cancelling',
    ])
      expect(integrationCanCancel(state)).toBe(false);
  });
  it('does not cancel a blocked publication reconciliation', () => {
    expect(integrationCanCancel('blocked', true)).toBe(false);
  });
  it('offers recovery only for unfinished publication', () => {
    expect(integrationCanRecover('succeeded')).toBe(false);
    expect(integrationCanRecover('blocked')).toBe(false);
    expect(integrationCanRecover('post_processing')).toBe(true);
    expect(integrationCanRecover('recovery_required')).toBe(true);
  });
  beforeEach(() => transport.mockReset());
  it('follows activity pagination without selecting or starting anything', async () => {
    transport
      .mockResolvedValueOnce(
        new Response(
          JSON.stringify({
            data: { activities: [activity], next_workspace: 'next-id' },
          })
        )
      )
      .mockResolvedValueOnce(
        new Response(
          JSON.stringify({
            data: {
              activities: [{ ...activity, workspace_id: 'workspace-b' }],
              next_workspace: null,
            },
          })
        )
      );
    const result = await integrationApi.activities('repo-id');
    expect(result.map((a) => a.workspace_id)).toEqual([
      'workspace-a',
      'workspace-b',
    ]);
    expect(transport.mock.calls.map(([path]) => path)).toEqual([
      '/api/repos/repo-id/parallel-context?limit=100',
      '/api/repos/repo-id/parallel-context?limit=100&after_workspace=next-id',
    ]);
    expect(transport.mock.calls.every(([, init]) => !init.method)).toBe(true);
  });
  it('retries the exact explicit request identity and source OID', async () => {
    transport.mockImplementation(
      async () => new Response(JSON.stringify({ data: { id: 'same-run' } }))
    );
    const request = {
      request_id: 'stable-request',
      project_id: 'project',
      repository_id: 'repo',
      target_branch: 'test/integration',
      selections: [selection],
      executor_config: null,
    };
    await integrationApi.create(request);
    await integrationApi.create(request);
    expect(transport.mock.calls[0][1].body).toBe(
      transport.mock.calls[1][1].body
    );
    expect(JSON.parse(transport.mock.calls[0][1].body).selections).toEqual([
      selection,
    ]);
  });
});

it('localizes owned integration receipts and statuses without displaying arbitrary receipt bodies', () => {
  for (const language of ['en', 'ja']) {
    const t = i18n.getFixedT(language, 'common');
    expect(integrationStatusLabel('succeeded', t)).toBe(
      language === 'ja' ? '完了' : 'Succeeded'
    );
    expect(integrationStatusLabel('queued', t)).toBe(
      language === 'ja' ? '待機中' : 'Queued'
    );
    expect(integrationStatusLabel('constructor', t)).toBe(
      integrationStatusLabel('future-status', t)
    );
    const payload = {
      wiki_enabled: true,
      published: true,
      publication_request: { code_commit: 'code', wiki_commit: 'code' },
    } as Parameters<typeof integrationWikiLabel>[0];
    expect(integrationWikiLabel(payload, t)).toBe(
      language === 'ja' ? '変更なし' : 'no changes'
    );
    expect(integrationWikiLabel({ ...payload, wiki_enabled: false }, t)).toBe(
      language === 'ja' ? '無効' : 'disabled'
    );
  }
});
