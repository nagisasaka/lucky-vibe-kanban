import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { expect, it, vi } from 'vitest';
import { useDiffStream } from './useDiffStream';

const fixture = vi.hoisted(() => ({ unavailable: false }));

vi.mock('@/shared/providers/HostIdProvider', () => ({
  useHostId: () => null,
}));
vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: (key: string) => key }),
}));
vi.mock('@/shared/hooks/useJsonPatchWsStream', () => ({
  useJsonPatchWsStream: () => ({
    data: {
      entries: {
        first: {
          'a.txt': { type: 'DIFF', content: { newPath: 'a.txt' } },
        },
      },
      includesCommittedSnapshot: true,
      unavailable: fixture.unavailable,
    },
    error: null,
    isInitialized: true,
  }),
}));

function readDiffStream(unavailable: boolean) {
  fixture.unavailable = unavailable;
  let result: ReturnType<typeof useDiffStream> | undefined;
  function Probe() {
    result = useDiffStream('workspace', true, 'snapshot');
    return null;
  }
  renderToStaticMarkup(createElement(Probe));
  return result!;
}

it('discards partial initial results when another repository is unavailable', () => {
  expect(readDiffStream(true)).toMatchObject({
    diffs: [],
    includesCommittedSnapshot: false,
    error: 'diff.unavailable',
  });
  expect(readDiffStream(false)).toMatchObject({
    diffs: [{ newPath: 'a.txt' }],
    includesCommittedSnapshot: true,
    error: null,
  });
});
