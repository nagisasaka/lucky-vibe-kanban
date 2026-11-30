import { describe, expect, it } from 'vitest';
import type { CodeHistoryEvidence } from 'shared/types';
import { codeEdgeStyle, isOutgoingBlame } from './codeEdgeStyle';

const path: CodeHistoryEvidence = {
  kind: 'path',
  repository_id: 'repo',
  path: 'file.ts',
  score: 0.5,
};
const overlap: CodeHistoryEvidence = {
  kind: 'overlap',
  repository_id: 'repo',
  path: 'file.ts',
  old_blob: 'blob',
  lines: 1,
  source_lines: 2,
  target_lines: 3,
};
const forward: CodeHistoryEvidence = {
  kind: 'blame',
  repository_id: 'repo',
  path: 'file.ts',
  old_blob: 'blob',
  source: 'a',
  target: 'b',
  lines: 1,
  target_lines: 3,
};
const reverse: CodeHistoryEvidence = { ...forward, source: 'b', target: 'a' };

describe('code edge style', () => {
  it.each([
    {
      name: 'blame with path',
      evidence: [path, forward],
      kind: 'blame',
      arrowStart: false,
      arrowEnd: true,
    },
    {
      name: 'blame with overlap',
      evidence: [reverse, overlap],
      kind: 'blame',
      arrowStart: true,
      arrowEnd: false,
    },
    {
      name: 'one-way blame',
      evidence: [forward, forward],
      kind: 'blame',
      arrowStart: false,
      arrowEnd: true,
    },
    {
      name: 'two-way blame',
      evidence: [reverse, overlap, path, forward],
      kind: 'blame',
      arrowStart: true,
      arrowEnd: true,
    },
    {
      name: 'overlap with path',
      evidence: [path, overlap],
      kind: 'overlap',
      arrowStart: false,
      arrowEnd: false,
    },
    {
      name: 'path only',
      evidence: [path],
      kind: 'path',
      arrowStart: false,
      arrowEnd: false,
    },
  ])('$name', ({ evidence, kind, arrowStart, arrowEnd }) => {
    const style = (items: CodeHistoryEvidence[]) =>
      codeEdgeStyle({ source: 'a', target: 'b', evidence: items });
    expect(style(evidence)).toEqual({
      kind,
      arrowStart,
      arrowEnd,
      ...(kind === 'path' ? {} : { baseWidth: 1.2 }),
    });
    expect(style([...evidence].reverse())).toEqual(style(evidence));
  });
});

describe('outgoing blame from the open issue', () => {
  it.each([
    { evidence: [forward, path], outgoing: 'a' },
    { evidence: [overlap, reverse], outgoing: 'b' },
    { evidence: [forward, reverse], outgoing: null },
    { evidence: [overlap], outgoing: null },
    { evidence: [path], outgoing: null },
  ])('$evidence', ({ evidence, outgoing }) => {
    const edge = { source: 'a', target: 'b', evidence };
    const style = codeEdgeStyle(edge);
    for (const focusId of ['a', 'b', 'unrelated', null]) {
      expect(isOutgoingBlame(edge, style, focusId)).toBe(
        focusId !== null && focusId === outgoing
      );
    }
  });
});

describe('code edge width', () => {
  it.each([
    [0, 1.2],
    [1, 1.2],
    [10, 2.2],
    [100, 3.2],
    [1_000, 4.2],
    [10_000, 5.2],
    [1_000_000, 6],
  ])('maps %i lines to %f px', (lines, width) => {
    const evidence = [{ ...forward, lines }];
    const edge = { source: 'a', target: 'b', evidence };
    expect(codeEdgeStyle(edge).baseWidth).toBeCloseTo(width, 10);
  });

  it('counts only the largest same-region evidence across kinds and directions', () => {
    const evidence = [
      { ...forward, lines: 40 },
      { ...reverse, lines: 60 },
      { ...overlap, lines: 100 },
      path,
    ];
    const edge = { source: 'a', target: 'b', evidence };
    expect(codeEdgeStyle(edge).baseWidth).toBeCloseTo(3.2, 10);
    expect(
      codeEdgeStyle({ ...edge, evidence: evidence.reverse() }).baseWidth
    ).toBeCloseTo(3.2, 10);
  });

  it('adds independent files, repositories, and old blobs', () => {
    const evidence = [
      { ...forward, lines: 10 },
      { ...overlap, path: 'other.ts', lines: 20 },
      { ...overlap, repository_id: 'other', lines: 30 },
      { ...reverse, old_blob: 'other', lines: 40 },
    ];
    expect(
      codeEdgeStyle({ source: 'a', target: 'b', evidence }).baseWidth
    ).toBeCloseTo(3.2, 10);
  });
});
