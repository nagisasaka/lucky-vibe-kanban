import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { describe, expect, it, vi } from 'vitest';
import type { AttachmentResponse } from 'shared/types';
import { IssueAttachmentsSection } from './IssueAttachmentsSection';
import { issueAttachmentsApi } from '@/shared/lib/api';
import { issueAttachmentsQueryKey } from '@/shared/lib/workspaceAttachments';

const { queries } = vi.hoisted(() => ({ queries: [] as unknown[] }));
vi.mock('@tanstack/react-query', async (original) => {
  const actual = await original<typeof import('@tanstack/react-query')>();
  return {
    ...actual,
    useQuery: (options: Parameters<typeof actual.useQuery>[0]) => {
      queries.push(options);
      return actual.useQuery(options);
    },
  };
});
vi.mock('@/shared/lib/api', () => ({
  issueAttachmentsApi: { list: vi.fn(), upload: vi.fn(), download: vi.fn() },
}));
vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: (key: string) => key, i18n: { language: 'ja' } }),
}));

const attachment = (name: string): AttachmentResponse => ({
  id: name,
  original_name: name,
  size_bytes: 1536n,
  file_path: name,
  mime_type: 'text/plain',
  hash: name,
  created_at: '',
  updated_at: '',
  issue_id: 'issue',
  deleted_at: null,
  deletion_pending: false,
});

describe('issue attachment panel', () => {
  it('keeps delayed responses separate when switching Issue and Project', async () => {
    const client = new QueryClient({
      defaultOptions: {
        queries: { retry: false, retryOnMount: false, staleTime: Infinity },
      },
    });
    let resolveOld!: (value: AttachmentResponse[]) => void;
    vi.mocked(issueAttachmentsApi.list).mockImplementation((project, issue) =>
      issue === 'old'
        ? new Promise((resolve) => {
            resolveOld = resolve;
          })
        : Promise.resolve([attachment(`${project}-${issue}.txt`)])
    );
    const render = (projectId: string, issueId: string) =>
      renderToStaticMarkup(
        createElement(
          QueryClientProvider,
          { client },
          createElement(IssueAttachmentsSection, { projectId, issueId })
        )
      );
    const load = () =>
      client.fetchQuery(
        queries.at(-1) as Parameters<typeof client.fetchQuery>[0]
      );
    try {
      expect(render('project-a', 'old')).toContain('states.loading');
      const delayed = load();
      render('project-a', 'current');
      await load();
      expect(render('project-a', 'current')).toContain('project-a-current.txt');
      resolveOld([attachment('old-private.txt')]);
      await delayed;
      expect(render('project-a', 'current')).not.toContain('old-private.txt');
      expect(render('project-b', 'current')).not.toContain(
        'project-a-current.txt'
      );
      await load();
      expect(render('project-b', 'current')).toContain('project-b-current.txt');
      expect(render('project-b', 'current')).toContain('1.5 KB');
    } finally {
      client.clear();
    }
  });

  it('keeps removed originals in the list without a download action', () => {
    const client = new QueryClient();
    const queryKey = issueAttachmentsQueryKey('issue', 'project');
    client.setQueryData(queryKey, [
      { ...attachment('deleted.txt'), deleted_at: '2026-12-01T12:00:00Z' },
      {
        ...attachment('pending.txt'),
        deleted_at: '2026-12-01T12:00:00Z',
        deletion_pending: true,
      },
      attachment('available.txt'),
    ]);
    try {
      const markup = renderToStaticMarkup(
        createElement(
          QueryClientProvider,
          { client },
          createElement(IssueAttachmentsSection, {
            projectId: 'project',
            issueId: 'issue',
            archived: true,
          })
        )
      );
      expect(markup).not.toContain('kanban.attachments.add');
      expect(markup).toContain('deleted.txt');
      expect(markup).toContain('kanban.attachments.originalDeleted');
      expect(markup).not.toContain('kanban.downloadAttachment: deleted.txt');
      expect(markup).toContain('pending.txt');
      expect(markup).toContain('kanban.attachments.deletionPending');
      expect(markup).not.toContain('kanban.downloadAttachment: pending.txt');
      expect(markup).toContain('kanban.downloadAttachment: available.txt');

      const { refetchInterval } = queries.at(-1) as {
        refetchInterval: (query: {
          state: { data?: AttachmentResponse[] };
        }) => number | false;
      };
      const currentInterval = () =>
        refetchInterval({ state: { data: client.getQueryData(queryKey) } });
      expect(currentInterval()).toBe(30_000);
      client.setQueryData<AttachmentResponse[]>(queryKey, (current) =>
        current?.map((item) => ({ ...item, deletion_pending: false }))
      );
      expect(currentInterval()).toBe(false);
    } finally {
      client.clear();
    }
  });

  it('shows empty and failed lists with a refresh action', async () => {
    const client = new QueryClient({
      defaultOptions: {
        queries: { retry: false, retryOnMount: false, staleTime: Infinity },
      },
    });
    const render = (issueId: string) =>
      renderToStaticMarkup(
        createElement(
          QueryClientProvider,
          { client },
          createElement(IssueAttachmentsSection, {
            projectId: 'project',
            issueId,
          })
        )
      );
    try {
      client.setQueryData(issueAttachmentsQueryKey('empty', 'project'), []);
      expect(render('empty')).toContain('kanban.attachments.empty');
      vi.mocked(issueAttachmentsApi.list).mockRejectedValue(
        new Error('denied')
      );
      render('denied');
      await expect(
        client.fetchQuery(
          queries.at(-1) as Parameters<typeof client.fetchQuery>[0]
        )
      ).rejects.toThrow('denied');
      const markup = render('denied');
      expect(markup).toContain('role="alert"');
      expect(markup).toContain('kanban.attachments.loadFailed');
      expect(markup).toContain('kanban.attachments.retry');
    } finally {
      client.clear();
    }
  });
});
