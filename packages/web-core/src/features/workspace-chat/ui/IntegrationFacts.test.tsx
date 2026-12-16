import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { beforeEach, expect, it, vi } from 'vitest';
import type { IntegrationRun, Workspace } from 'shared/types';
import { IntegrationFacts } from './IntegrationFacts';
const fixture = vi.hoisted(() => ({
  run: undefined as IntegrationRun | undefined,
}));
vi.mock('@tanstack/react-query', () => ({
  useQuery: (options: { refetchInterval: number; enabled: boolean }) => {
    expect(options.refetchInterval).toBe(5000);
    expect(options.enabled).toBe(true);
    return { data: fixture.run };
  },
}));
vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: (key: string) => key }),
}));
vi.mock('@/shared/lib/integrationApi', () => ({
  integrationApi: { get: vi.fn() },
}));
const workspace = {
  execution_owner: { kind: 'integration', run_id: 'job' },
} as Workspace;
const render = () =>
  renderToStaticMarkup(createElement(IntegrationFacts, { workspace }));
beforeEach(() => {
  fixture.run = {
    target_ref: 'refs/heads/main',
    payload: {
      result_commit: 'R2',
      published: false,
      publication_intent: false,
    },
  } as IntegrationRun;
});
it('shows Git facts without presenting legacy verification records as a Run report', () => {
  Object.assign(fixture.run!.payload, {
    evidence: [{ code_commit: 'R1', result: 'failed', reason: 'old check' }],
    semantic_summary: 'old report',
  });
  const html = render();
  expect(html).toContain('refs/heads/main');
  expect(html).toContain('R2');
  expect(html).toContain('integrationFacts.unpublished');
  expect(html).not.toContain('R1');
  expect(html).not.toContain('old check');
  expect(html).not.toContain('old report');
});
it('uses the host publication receipt, distinguishing intent and Wiki commit', () => {
  fixture.run!.status = 'recovery_required';
  fixture.run!.payload.publication_intent = true;
  expect(render()).toContain('integrationFacts.reconciling');
  fixture.run!.payload.publication_request = {
    wiki_commit: 'WIKI',
    code_commit: 'CODE',
    candidate_commit: 'WORKER',
  } as IntegrationRun['payload']['publication_request'];
  fixture.run!.status = 'succeeded';
  fixture.run!.payload.published = true;
  const html = render();
  expect(html).toContain('font-bold text-success');
  expect(html).toContain('integrationFacts.code: <code>CODE</code>');
  expect(html).toContain('integrationFacts.wiki: <code>WIKI</code>');
  expect(html).toContain('integrationFacts.published: <code>R2</code>');
  expect(html).not.toContain('WORKER');
  expect(html).not.toContain('integrationFacts.candidate');
  expect(html).not.toContain('integrationFacts.reconciling');
});

it('shows the stopped next action and exposes raw error only in details', () => {
  fixture.run!.status = 'blocked';
  fixture.run!.error = 'raw execution failure';
  fixture.run!.payload.stop = {
    stage: 'conversation',
    category: 'unpublished',
    next_action: 'Continue in this conversation',
  };
  const html = render();
  expect(html).toContain('Continue in this conversation');
  expect(html).toContain('<details>');
  expect(html).toContain('raw execution failure');
  expect(html).not.toContain('integrationFacts.published');
});

it('keeps a succeeded Run unpublished until the host settles publication', () => {
  fixture.run!.status = 'succeeded';
  expect(render()).toContain('integrationFacts.unpublished');
  fixture.run!.payload.publication_request = {
    code_commit: 'R2',
    candidate_commit: 'R2',
    wiki_commit: 'LEGACY-WORKER',
  } as IntegrationRun['payload']['publication_request'];
  const html = render();
  expect(html).toContain('integrationFacts.pendingSettlement');
  expect(html).not.toContain('LEGACY-WORKER');
});
