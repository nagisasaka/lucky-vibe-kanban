import i18n from '@/i18n/config';
import { beforeEach } from 'vitest';
beforeEach(async () => {
  await i18n.changeLanguage('en');
});
import { createElement } from 'react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { WorkspaceWikiPanel } from './WorkspaceWikiPanel';
import type { Workspace } from 'shared/types';

vi.mock('@/shared/hooks/useTheme', () => ({
  useTheme: () => ({ theme: 'light' }),
  getResolvedTheme: () => 'light',
}));
vi.mock('@/shared/components/MarkdownPreview', () => ({
  MarkdownPreview: () => null,
}));

afterEach(() => vi.unstubAllGlobals());

describe('OpenWiki-only Viewer', () => {
  const workspace = {
    id: 'workspace-one',
    workspace_kind: 'worktree',
    name: 'Current repo',
  } as Workspace;
  it('opens on the canonical table of contents without an article', () => {
    const html = renderToStaticMarkup(
      createElement(
        QueryClientProvider,
        { client: new QueryClient() },
        createElement(WorkspaceWikiPanel, {
          workspace,
          repos: [],
          onClose: vi.fn(),
        })
      )
    );
    expect(html).toContain('Wiki pages');
    expect(html).not.toContain('Wiki article');
    expect(html).toContain('Main repository OpenWiki');
  });
});
