import { describe, expect, it } from 'vitest';
import type { InteractionEntry } from 'shared/types';
import {
  exportInteractionCsv,
  InteractionCsvError,
  previewInteractionCsv,
} from './interactionCsv';

const header = 'function,timing,mode,content\r\n';
const entries: InteractionEntry[] = [
  { function: 'get_run', timing: 'before', standard: '', content: '' },
  {
    function: 'get_run',
    timing: 'after',
    standard: 'Current practice',
    content: null,
  },
  {
    function: 'get_run_result',
    timing: 'after',
    standard: 'Review the plan',
    content: ' 指針, "考察"\r\n\n結果 📝\r  ',
  },
];
const bytes = (text: string) => new TextEncoder().encode(text).buffer;

describe('Interaction Editor CSV', () => {
  it('round trips every state, including empty defaults and multiline UTF-8, without pinning defaults', () => {
    const csv = exportInteractionCsv(entries);
    expect(csv.startsWith(header)).toBe(true);
    expect(csv).not.toContain('Current practice');
    expect(csv).toContain('""考察""');
    expect(previewInteractionCsv(bytes(csv), entries)).toEqual([]);
    const target = entries.map((entry) => ({
      ...entry,
      standard: 'New standard',
      content: 'Replaced',
    }));
    expect(previewInteractionCsv(bytes('\uFEFF' + csv), target)).toEqual(
      entries.map(({ content }, index) => ({ entry: target[index], content }))
    );
  });

  it('previews just changed pairs, including mode-only changes, without modifying the source', () => {
    const csv =
      header +
      'get_run,before,disabled,\nget_run,after,override,Current practice';
    expect(previewInteractionCsv(bytes(csv), entries)).toEqual([
      { entry: entries[1], content: 'Current practice' },
    ]);
    expect(entries[1].content).toBeNull();
    const reset = header + 'get_run,before,default,';
    expect(previewInteractionCsv(bytes(reset), entries)).toEqual([
      { entry: entries[0], content: null },
    ]);
  });

  it.each([
    ['get_auto_merge_context,before,disabled,', 'unknown'],
    ['prepare_wiki,after,default,', 'unknown'],
    ['publish_auto_merge,after,override,text', 'unknown'],
    ['missing,before,disabled,', 'unknown'],
    ['get_run,after,default,\nget_run,after,disabled,', 'duplicate'],
    ['get_run,pre,default,', 'invalid'],
    ['get_run,before,override,', 'invalid'],
    ['get_run,before,default,text', 'invalid'],
    ['get_run,before,disabled,text', 'invalid'],
    ['get_run,before,custom,text', 'invalid'],
    ['get_run,before,default', 'invalid'],
    ['get_run,before,override,too,many', 'invalid'],
    ['get_run,before,override,"unterminated', 'format'],
    ['get_run,before,override,"extra"a', 'format'],
    ['get_run,before,override,str"ay', 'format'],
  ])('rejects invalid input %s', (row, reason) => {
    expect(() => previewInteractionCsv(bytes(header + row), entries)).toThrow(
      expect.objectContaining({ reason })
    );
  });

  it('rejects non-UTF-8 data and missing or reordered headers', () => {
    for (const input of [
      new Uint8Array([0xff]).buffer,
      bytes(''),
      bytes('function,mode,timing,content'),
    ]) {
      expect(() => previewInteractionCsv(input, entries)).toThrow(
        InteractionCsvError
      );
    }
  });
});
