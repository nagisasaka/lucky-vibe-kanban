import { describe, expect, it } from 'vitest';
import { exploreIssue, prepareExploration } from './graphExploration';
import type { GraphInput } from './types';

function inputFor(records: [string, number, string?][]): GraphInput {
  return {
    issues: records.map(([id, day, parent]) => ({
      id,
      created_at: new Date(Date.UTC(2026, 10, day)).toISOString(),
      parent_issue_id: parent ?? null,
    })),
    relationships: [],
  };
}

describe('lineage exploration', () => {
  it('uses only immediate parents, children, related and both blocking directions', () => {
    const input = inputFor([
      ['parent', 1],
      ['focus', 2, 'parent'],
      ['sibling', 2, 'parent'],
      ['child', 3, 'focus'],
      ['grandchild', 4, 'child'],
      ['from', 2],
      ['to', 2],
      ['related', 2],
      ['related-next', 2],
      ['duplicate', 2],
    ]);
    input.relationships = [
      { kind: 'blocking', source: 'from', target: 'focus' },
      { kind: 'blocking', source: 'focus', target: 'to' },
      { kind: 'related', source: 'related', target: 'focus' },
      { kind: 'related', source: 'related', target: 'related-next' },
      { kind: 'has_duplicate', source: 'focus', target: 'duplicate' },
    ];
    const eligible = new Set(input.issues.map(({ id }) => id));
    eligible.delete('from');
    const direct = exploreIssue(
      prepareExploration(input),
      [],
      'focus',
      eligible
    );
    expect([...direct].sort()).toEqual([
      'child',
      'focus',
      'parent',
      'related',
      'to',
    ]);
  });

  it('uses either end of each code edge without following a second hop', () => {
    const input = inputFor([
      ['parent', 1],
      ['child', 2, 'parent'],
      ['b', 3],
      ['c', 4],
      ['d', 5],
    ]);
    const code = [
      { source: 'child', target: 'b' },
      { source: 'b', target: 'c' },
      { source: 'd', target: 'child' },
    ];
    const eligible = new Set(['parent', 'child', 'b', 'c', 'd']);
    expect(
      [
        ...exploreIssue(prepareExploration(input), code, 'child', eligible),
      ].sort()
    ).toEqual(['b', 'child', 'd', 'parent']);
    eligible.delete('d');
    expect(
      [
        ...exploreIssue(prepareExploration(input), code, 'child', eligible),
      ].sort()
    ).toEqual(['b', 'child', 'parent']);
  });
});
