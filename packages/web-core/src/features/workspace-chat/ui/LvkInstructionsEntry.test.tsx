import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { expect, it, vi } from 'vitest';
import { LvkInstructionsEntry } from './LvkInstructionsEntry';

vi.mock('react-i18next', async () => {
  const {
    translations: { common: messages },
  } = await import('@/i18n/locales/ja.json');
  return {
    useTranslation: () => ({
      t: (key: string) =>
        key
          .split('.')
          .reduce(
            (value: unknown, part) => (value as Record<string, unknown>)[part],
            messages
          ),
    }),
  };
});

it('starts folded and displays only the localized heading and recorded text', () => {
  const html = renderToStaticMarkup(
    createElement(LvkInstructionsEntry, {
      delivery: ['<固定文>\nRUN=2 draft_path=2.json', '補助配信'],
    })
  );
  expect(html).not.toMatch(/<details[^>]*\bopen\b/);
  expect(html.replace(/<[^>]+>/g, '')).toBe(
    'LVK システム指示&lt;固定文&gt;\nRUN=2 draft_path=2.json\n\n補助配信'
  );
});
