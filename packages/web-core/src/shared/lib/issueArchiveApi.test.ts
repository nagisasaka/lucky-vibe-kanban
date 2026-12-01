import { it, expect } from 'vitest';
import i18n from '@/i18n/config';
import { receiptMessage } from './issueArchiveNotice';

it('keeps uncertain receipt guidance, request identity and original diagnostics across locale changes', () => {
  const receipt = {
    request_id: 'raw-request',
    status: 'uncertain',
    result: '{"message":"Original diagnostic"}',
  };
  for (const language of ['en', 'ja']) {
    const text = receiptMessage(receipt, i18n.getFixedT(language, 'tasks'));
    expect(text).toContain('raw-request');
    expect(text).toContain('Original diagnostic');
    expect(text).toContain(
      language === 'ja'
        ? '自動で再実行しないでください'
        : 'do not repeat it automatically'
    );
  }
  expect(receipt.status).toBe('uncertain');
});

it('reports physical attachment and worktree failures even after successful archiving', () => {
  const receipt = {
    request_id: 'archive-123',
    status: 'succeeded',
    result: JSON.stringify({
      attachment_cleanup_completed: false,
      workspaces: [
        { workspace_id: 'workspace-1', deletion_error: 'worktree error' },
      ],
    }),
  };
  const t = i18n.getFixedT('en', 'tasks');
  const text = receiptMessage(receipt, t);
  expect(text).toContain('Issue attachment originals');
  expect(text).toContain('archive-123');
  expect(text).toContain('workspace-1');
  expect(text).toContain('worktree error');
  expect(
    receiptMessage(
      {
        ...receipt,
        result: '{"attachment_cleanup_completed":null,"workspaces":[]}',
      },
      t
    )
  ).toBe('');
});
