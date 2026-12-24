import '@/i18n/config';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { describe, expect, it, vi } from 'vitest';
import type { Repo, RepositoryDocumentation } from 'shared/types';
import type { MachineClient } from '@/shared/lib/machineClient';
import { RepositoryDocumentationSettings } from './RepositoryDocumentationSettings';

const { buttons, syncRepositoryWiki } = vi.hoisted(() => ({
  buttons: new Map<string, { disabled?: boolean; onClick: () => void }>(),
  syncRepositoryWiki: vi.fn().mockResolvedValue({}),
}));
vi.mock('@vibe/ui/components/PrimaryButton', async () => {
  const { createElement } = await import('react');
  return {
    PrimaryButton: (props: {
      value: string;
      disabled?: boolean;
      onClick: () => void;
    }) => {
      buttons.set(props.value, props);
      return createElement('button', { disabled: props.disabled }, props.value);
    },
  };
});

function render(
  repoId: string,
  status: RepositoryDocumentation['status'],
  active = false,
  overrides: Partial<RepositoryDocumentation> = {},
  projectId?: string
) {
  const query = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  const client = {
    target: { id: 'local', kind: 'local', apiHostId: null, label: 'Local' },
    queryScopeKey: ['machine', 'local'],
    getRepositoryDocumentation: vi
      .fn()
      .mockImplementation(async () =>
        query.getQueryData([
          'machine',
          'local',
          'repository-documentation',
          repoId,
        ])
      ),
    syncRepositoryWiki,
  } as unknown as MachineClient;
  query.setQueryData(
    [...client.queryScopeKey, 'repository-documentation', repoId],
    {
      documentation_mode: 'openwiki',
      wiki_exists: status !== 'uninitialized',
      status,
      output_language: 'ja',
      target_branch: 'main',
      active_run_id: active ? 'active-run' : null,
      maintenance_workspace_id: `maintenance-${repoId}`,
      error: status === 'error' ? 'OpenWiki finalisation failed' : null,
      ...overrides,
    }
  );
  return renderToStaticMarkup(
    createElement(
      QueryClientProvider,
      { client: query },
      createElement(RepositoryDocumentationSettings, {
        client,
        projectId,
        repo: { id: repoId, default_target_branch: 'main' } as Repo,
      })
    )
  );
}

describe('repository documentation settings', () => {
  it.each(['uninitialized', 'available'] as const)(
    'carries the selected Project for %s and preserves repository-only requests',
    (status) => {
      const label =
        status === 'uninitialized' ? 'Initialize Wiki' : 'Sync Wiki';
      for (const projectId of ['selected-project', undefined]) {
        syncRepositoryWiki.mockClear();
        render('a', status, false, {}, projectId);
        const button = buttons.get(label)!;
        expect(button.disabled).toBe(false);
        button.onClick();
        expect(syncRepositoryWiki).toHaveBeenCalledWith('a', {
          from_commit: null,
          ...(status === 'uninitialized' ? { initialize: true } : {}),
          ...(projectId ? { project_id: projectId } : {}),
        });
      }
    }
  );
  it('shows saved publication warnings while keeping the Wiki published', () => {
    const markup = render('a', 'available', false, {
      quality_warnings: [
        {
          node_id: 're-review',
          summary: 'Known coverage gap',
          findings: [
            {
              title: 'Lifecycle',
              description: 'Cancellation contract is incomplete',
              evidence_paths: ['openwiki/runtime.md'],
            },
          ],
        },
      ],
    });
    expect(markup).toContain('Known coverage gap');
    expect(markup).toContain('openwiki/runtime.md');
    expect(markup).toContain('quality warnings');
  });
  it('offers Sync based on Git Wiki presence', () => {
    const markup = render('a', 'available');
    expect(markup).toContain('Sync Wiki');
    expect(markup).toContain('Compare with current main');
    expect(markup).not.toContain('>Initialize Wiki<');
  });
  it('keeps the coverage limit visible after scoped adoption', () => {
    const markup = render('a', 'available', false, {
      unverified_before: 'abcd1234',
    });
    expect(markup).toContain('Only changes after abcd1234');
    expect(markup).toContain('Earlier Wiki content has not been verified');
  });
  it('offers initialisation for a new branch despite an earlier branch success', () => {
    const markup = render('a', 'uninitialized');
    expect(markup).toContain('Initialize Wiki');
    expect(markup).not.toContain('>Sync Wiki<');
  });
  it('links to the active initialization workspace', () => {
    const markup = render('a', 'initializing', true, {
      maintenance_session_id: 'writer',
    });
    expect(markup).toContain('disabled=""');
    expect(markup).toContain(
      'href="/workspaces/maintenance-a?session_id=writer"'
    );
  });
  it('distinguishes initialisation and sync and exposes errors without claiming current', () => {
    expect(render('a', 'uninitialized')).toContain('Initialize Wiki');
    const error = render('a', 'error');
    expect(error).toContain('Sync Wiki');
    expect(error).toContain('OpenWiki finalisation failed');
    expect(error).toContain('retry Sync Wiki');
    expect(error).not.toContain('Status: current');
  });
  it.each([
    ['disabled', 'Disabled'],
    ['general', 'General documentation'],
  ] as const)(
    'offers deletion but no generation for an existing Wiki in %s mode',
    (documentation_mode, label) => {
      const html = render('a', 'disabled', false, { documentation_mode });
      expect(html).toContain(label);
      expect(html).toContain('Save settings');
      expect(html).not.toContain('Sync Wiki');
      expect(html).not.toContain('Initialize Wiki');
      expect(html).not.toContain('openwiki-language-a');
      expect(html).toContain('Delete generated Wiki');
      expect(html).not.toContain('Rebuild using existing Wiki');
      expect(html).not.toContain('wiki-file-.openwikiignore');
      expect(
        render('a', 'disabled', false, {
          documentation_mode,
          wiki_exists: false,
        })
      ).not.toContain('Delete generated Wiki');
    }
  );
  it('keeps repository file publication active without a model run', () => {
    render('a', 'available', false, {
      file_operation: {
        id: 'operation',
        workspace_id: 'workspace',
        branch: 'main',
        source: 'a'.repeat(40),
        paths: ['openwiki/index.md'],
        delete: true,
      },
    });
    expect(buttons.get('Sync Wiki')?.disabled).toBe(true);
  });
  it('disables conflicting operations during maintenance and isolates repositories', () => {
    expect(render('a', 'reconciling', true)).toContain('disabled=""');
    expect(render('b', 'available')).toContain('maintenance-b');
    expect(render('b', 'available')).not.toContain('maintenance-a');
  });
});
