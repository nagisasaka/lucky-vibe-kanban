import '@/i18n/config';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import { GitIdentitySettings } from './GitIdentitySettings';

describe('GitIdentitySettings', () => {
  it('displays only the selected repository identity without saving it', () => {
    const query = new QueryClient();
    const client = {
      queryScopeKey: ['machine', 'main'] as const,
      getGitIdentity: vi.fn(),
      saveGitIdentity: vi.fn(),
    };
    const render = (repoId: string, name: string, email: string) => {
      query.setQueryData([...client.queryScopeKey, 'git-identity', repoId], {
        name,
        email,
      });
      return renderToStaticMarkup(
        <QueryClientProvider client={query}>
          <GitIdentitySettings repoId={repoId} client={client} />
        </QueryClientProvider>
      );
    };
    const configured = render('a', 'Alice', 'alice@localhost');
    expect(configured).toContain('value="Alice"');
    expect(configured).toContain('value="alice@localhost"');
    const partial = render('b', 'Bob', '');
    expect(partial).not.toContain('alice@localhost');
    expect(partial).toMatch(/<button[^>]*disabled=/);
    expect(render('b', '', '')).not.toMatch(/<button[^>]*disabled=/);
    expect(client.saveGitIdentity).not.toHaveBeenCalled();
  });
});
