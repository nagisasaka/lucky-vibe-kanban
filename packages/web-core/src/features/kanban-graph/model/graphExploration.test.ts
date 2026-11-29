import { describe, expect, it } from 'vitest';
import { exploreIssue, prepareExploration } from './graphExploration';
import { graphTerms, prepareGraphTerms } from './graphTerms';
import type { GraphInput } from './types';

function inputFor(records: [string, number, string?][]): GraphInput {
  return {
    issues: records.map(([id, day, parent]) => ({
      id,
      created_at: new Date(Date.UTC(2026, 10, day)).toISOString(),
      parent_issue_id: parent ?? null,
    })),
    relationships: [],
    vectors: {},
  };
}

function vector(degrees: number) {
  const radians = (degrees * Math.PI) / 180;
  return [Math.cos(radians), Math.sin(radians)];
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
    const { direct, semantic } = exploreIssue(
      prepareExploration(input, new Map()),
      'focus',
      1,
      eligible
    );
    expect([...direct].sort()).toEqual([
      'child',
      'focus',
      'parent',
      'related',
      'to',
    ]);
    expect(semantic.size).toBe(0);
  });

  it('limits monotone chains to three hops per direction, checks both distances, and breaks ties by ID', () => {
    const input = inputFor([
      ['origin', 8],
      ['same-time', 8],
      ['old1', 7],
      ['old2', 6],
      ['old3', 5],
      ['old4', 4],
      ['future-a', 9],
      ['future-z', 9],
      ['future2', 10],
      ['drift', 11],
      ['jump', 11],
      ['unindexed', 12],
    ]);
    const vectors = new Map(
      Object.entries({
        origin: vector(0),
        'same-time': vector(0),
        old1: vector(-5),
        old2: vector(-10),
        old3: vector(-15),
        old4: vector(-20),
        'future-a': vector(10),
        'future-z': vector(10),
        future2: vector(25),
        drift: vector(35),
        jump: vector(-25),
      })
    );
    const index = prepareExploration(input, vectors);
    const eligible = new Set(input.issues.map(({ id }) => id));
    expect([...exploreIssue(index, 'origin', 0.14, eligible).semantic]).toEqual(
      ['old1', 'old2', 'old3', 'future-a', 'future2']
    );
    expect(exploreIssue(index, 'origin', 0.001, eligible).semantic.size).toBe(
      0
    );
  });

  it('counts distinct titles and omits terms with no cross-issue support', () => {
    const terms = prepareGraphTerms(
      [
        ['a', 'SQLite SQLite SQLite 改善'],
        ['b', 'SQLite の設計'],
        ['c', 'ブラウザーの設計'],
        ...Array.from({ length: 10 }, (_, i): [string, string] => [
          'other' + i,
          '運用 ドキュメント',
        ]),
      ],
      'ja'
    );
    expect(graphTerms(terms, new Set(['a', 'b']))).toEqual(['sqlite']);
    expect(graphTerms(terms, new Set(['a']))).toEqual([]);
  });
});
