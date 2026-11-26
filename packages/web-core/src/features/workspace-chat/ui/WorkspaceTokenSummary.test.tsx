import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import type { WorkspaceTokenUsage } from 'shared/types';
import { WorkspaceTokenSummaryView } from './WorkspaceTokenSummary';

vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: (key: string) => key.split('.').at(-1) }),
}));
vi.mock('@/shared/lib/api', () => ({ workspacesApi: {} }));

const usage: WorkspaceTokenUsage = {
  workspace_id: 'workspace',
  total_tokens: 150n,
  input_tokens: 120n,
  output_tokens: 30n,
  cached_input_tokens: 40n,
  reasoning_tokens: 8n,
  cached_input_observed_threads: 2n,
  reasoning_observed_threads: 2n,
  thread_count: 2n,
  completeness: 'complete',
  scope: 'verified observations',
  providers: ['codex'],
  requested_models: [],
  first_observed_at: '2026-11-26T08:00:00Z',
  updated_at: '2026-11-26T08:01:00Z',
};

function render(
  data?: WorkspaceTokenUsage,
  isError = false,
  isPending = false
) {
  const html = renderToStaticMarkup(
    createElement(WorkspaceTokenSummaryView, { data, isError, isPending })
  );
  const [summary, details] = html.split('</summary>');
  expect(summary).toMatch(/^<details class=/);
  expect(summary).not.toMatch(/<details[^>]*\sopen[\s=>]/);
  expect(summary.match(/\|/g)).toHaveLength(1);
  return { summary, details };
}

describe('Workspace cumulative tokens', () => {
  it('keeps the normal and partial statuses in the collapsed summary', () => {
    const complete = render(usage);
    expect(complete.summary).toContain('label: 150 | complete');
    expect(complete.details).toContain('difference: 80');
    expect(complete.details).toContain('output: 30（reasoning: 8');
    expect(complete.details).toContain(usage.updated_at);
    expect(render({ ...usage, completeness: 'partial' }).summary).toContain(
      'label: 150 | partial'
    );
  });

  it('limits a missing reasoning breakdown to the reasoning detail', () => {
    const { summary, details } = render({
      ...usage,
      reasoning_observed_threads: 1n,
    });
    expect(summary).toContain('150 | complete');
    expect(details).toContain('output: 30（reasoning: 8 · partial');
  });

  it('distinguishes a missing report, pending fetch and failed refresh', () => {
    expect(render({ ...usage, total_tokens: null }).summary).toContain(
      'unknown | unavailable'
    );
    expect(render(undefined, false, true).summary).toContain(
      'unknown | loading'
    );
    const failure = render(usage, true);
    expect(failure.summary).toContain('unknown | error');
    expect(failure.details).toBe('</details>');
  });
});
