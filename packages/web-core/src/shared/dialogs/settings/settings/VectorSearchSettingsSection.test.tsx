import '@/i18n/config';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { EmbeddingStatus } from 'shared/types';
import { VectorSearchSettingsSection } from './VectorSearchSettingsSection';

const controls = vi.hoisted(() => ({
  canEdit: true,
}));

vi.mock('./SettingsHostContext', () => ({
  useSettingsHost: () => ({ canEdit: controls.canEdit }),
  useSettingsMachineClient: () => ({
    queryScopeKey: ['machine', 'local'],
  }),
}));

const ready: EmbeddingStatus = {
  state: 'ready',
  totalIssues: 10,
  indexedIssues: 10,
  error: null,
};

function render(status?: EmbeddingStatus) {
  const cache = new QueryClient();
  if (status)
    cache.setQueryData(['machine', 'local', 'vector-search-status'], status);
  return renderToStaticMarkup(
    createElement(
      QueryClientProvider,
      { client: cache },
      createElement(VectorSearchSettingsSection)
    )
  );
}

describe('vector search settings', () => {
  beforeEach(() => {
    controls.canEdit = true;
  });

  it('shows a single disabled model and indexed/total progress while indexing', () => {
    const html = render({ ...ready, state: 'indexing', indexedIssues: 4 });
    expect(html).toContain('Embedding Model');
    expect(html).toMatch(/<select[^>]*disabled=""/);
    expect(html).toContain(
      '<option>IBM Granite Embedding 97M Multilingual R2</option>'
    );
    expect(html.match(/<option/g)).toHaveLength(1);
    expect(html).toMatch(/<progress[^>]*max="10"[^>]*value="4"/);
    expect(html).toContain('4 of 10 issues indexed');
    expect(html).toContain('Indexing issues…');
  });

  it('distinguishes loading, empty, completed, regenerating and failed states', () => {
    expect(render()).toContain('Loading vector search status');
    const empty = render({ ...ready, totalIssues: 0, indexedIssues: 0 });
    expect(empty).toContain('0 of 0 issues indexed');
    expect(empty).toContain('There are no issues to index.');
    expect(render(ready)).toContain('Indexing complete.');
    expect(
      render({ ...ready, state: 'regenerating', indexedIssues: 0 })
    ).toContain('Regenerating the vector index');
    expect(
      render({
        ...ready,
        state: 'error',
        indexedIssues: 0,
        error: 'initialization_failed',
      })
    ).toMatch(
      /role="alert"[^>]*>[^<]*The embedding model could not initialize/
    );
  });

  it('blocks regeneration when editing is unavailable or already queued', () => {
    const disabledTrigger = /<button[^>]*disabled=""[^>]*>Regenerate/;
    expect(render({ ...ready, state: 'regenerating' })).toMatch(
      disabledTrigger
    );
    expect(
      render({ ...ready, state: 'error', error: 'initialization_failed' })
    ).toMatch(disabledTrigger);
    controls.canEdit = false;
    expect(render(ready)).toMatch(disabledTrigger);
  });
});
