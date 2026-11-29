import { describe, expect, it } from 'vitest';
import { createGraphLayout } from './graphLayout';
import {
  GRAPH_NODE_HEIGHT,
  GRAPH_NODE_WIDTH,
  LINEAGE_COLUMN_WIDTH,
  type GraphInput,
  type GraphIssue,
  type GraphNode,
  type GraphRelationship,
} from './types';

function issue(
  id: string,
  parent_issue_id: string | null = null,
  day = 1
): GraphIssue {
  return {
    id,
    parent_issue_id,
    created_at: `2026-11-${String(day).padStart(2, '0')}T00:00:00Z`,
  };
}

function vector(...values: number[]) {
  const bytes = new Uint8Array(384 * 4);
  const view = new DataView(bytes.buffer);
  values.forEach((value, i) => view.setFloat32(i * 4, value, true));
  return btoa(String.fromCharCode(...bytes));
}

function relationship(
  source: string,
  target: string,
  kind: GraphRelationship['kind'] = 'related'
): GraphRelationship {
  return { source, target, kind };
}

function expectNoOverlaps(nodes: GraphNode[]) {
  for (let i = 0; i < nodes.length; i++) {
    const current = nodes[i];
    for (let j = 0; j < i; j++) {
      const previous = nodes[j];
      const overlaps =
        Math.abs(current.x - previous.x) < GRAPH_NODE_WIDTH &&
        Math.abs(current.y - previous.y) < GRAPH_NODE_HEIGHT;
      if (overlaps) {
        throw new Error(`Cards overlap: ${current.id} and ${previous.id}`);
      }
    }
  }
}

describe('lineage', () => {
  it('uses each issue’s local creation day and skips days with no issues', () => {
    const input = {
      issues: [
        { ...issue('parent'), created_at: '2026-11-01T14:59:00Z' },
        { ...issue('child', 'parent'), created_at: '2026-11-01T15:01:00Z' },
        { ...issue('same-day'), created_at: '2026-11-02T13:00:00Z' },
        { ...issue('grandchild', 'child'), created_at: '2026-11-10T15:02:00Z' },
      ],
      relationships: [],
      vectors: {},
    };
    const layout = createGraphLayout({
      input,
      lineageTimeZone: 'Asia/Tokyo',
    });
    expect(layout.timeline?.columns.map(({ day, x }) => [day, x])).toEqual([
      ['2026-11-01', 0],
      ['2026-11-02', LINEAGE_COLUMN_WIDTH],
      ['2026-11-11', LINEAGE_COLUMN_WIDTH * 2],
    ]);
    const columns = Object.fromEntries(
      layout.nodes.map(({ id, x }) => [id, x])
    );
    expect(columns).toEqual({
      parent: 0,
      child: LINEAGE_COLUMN_WIDTH,
      'same-day': LINEAGE_COLUMN_WIDTH,
      grandchild: LINEAGE_COLUMN_WIDTH * 2,
    });
    expectNoOverlaps(layout.nodes);
    expect(
      createGraphLayout({ input, lineageTimeZone: 'UTC' })
        .nodes.filter(({ id }) => id === 'parent' || id === 'child')
        .map(({ x }) => x)
    ).toEqual([0, 0]);
  });

  it('keeps root columns chronological across interleaved components', () => {
    const roots = Array.from({ length: 40 }, (_, index) => ({
      ...issue(String(index)),
      created_at: new Date(Date.UTC(2026, 10, index + 1)).toISOString(),
    }));
    const issues = [
      ...roots,
      issue('child', '0'),
      issue('grandchild', 'child'),
    ];
    const relationships = [
      ...roots.slice(-5).map(({ id }) => relationship('grandchild', id)),
      relationship('1', '3'),
    ];
    const input = { issues, relationships, vectors: {} };
    const layout = createGraphLayout({ input, mode: 'lineage' });
    const positions = new Map(layout.nodes.map(({ id, x }) => [id, x]));
    const columns = roots.map(({ id }) => positions.get(id));
    expect(columns).toEqual([...columns].sort((a, b) => a! - b!));
    expectNoOverlaps(layout.nodes);
    expect(
      createGraphLayout({
        input: {
          ...input,
          issues: [...issues].reverse(),
          relationships: [...relationships].reverse(),
        },
      })
    ).toEqual(layout);
  });

  it('keeps hierarchy, collapses related links, preserves blocking direction and handles cycles without an index', () => {
    const input: GraphInput = {
      issues: [
        issue('old', null, 1),
        issue('child', 'old', 3),
        issue('nested', 'child', 4),
        issue('next', null, 5),
        issue('next-child', 'next', 6),
        issue('x', 'y', 4),
        issue('y', 'x', 4),
        issue('same-day-z', null, 11),
        issue('same-day-a', null, 11),
        issue('standalone', null, 15),
      ],
      relationships: [
        relationship('old', 'next'),
        relationship('nested', 'next-child'),
        relationship('next-child', 'nested'),
        relationship('child', 'next'),
        relationship('child', 'old'),
        relationship('nested', 'next-child', 'blocking'),
        relationship('next-child', 'old', 'blocking'),
        relationship('x', 'y'),
        relationship('same-day-z', 'same-day-a', 'has_duplicate'),
        relationship('old', 'different-project', 'blocking'),
      ],
      vectors: {},
    };
    const layout = createGraphLayout({ input, mode: 'lineage' });
    expect(layout.indexedIds).toEqual([]);
    expect(layout.nodes).toHaveLength(input.issues.length);
    expect(layout.edges.filter(({ kind }) => kind === 'parent')).toHaveLength(
      5
    );
    expect(layout.edges.filter(({ kind }) => kind !== 'parent')).toEqual([
      {
        kind: 'blocking',
        source: 'next',
        target: 'old',
        origins: [{ source: 'next-child', target: 'old' }],
      },
      {
        kind: 'blocking',
        source: 'old',
        target: 'next',
        origins: [{ source: 'nested', target: 'next-child' }],
      },
      {
        kind: 'has_duplicate',
        source: 'same-day-z',
        target: 'same-day-a',
        origins: [{ source: 'same-day-z', target: 'same-day-a' }],
      },
      {
        kind: 'related',
        source: 'next',
        target: 'old',
        origins: [
          { source: 'next', target: 'child' },
          { source: 'next', target: 'old' },
          { source: 'next-child', target: 'nested' },
        ],
      },
    ]);
    const byId = new Map(layout.nodes.map((node) => [node.id, node]));
    expect(byId.get('child')!.y).toBeGreaterThan(byId.get('old')!.y);
    expect(byId.get('nested')!.y).toBeGreaterThan(byId.get('child')!.y);
    expect(byId.get('old')!.x).toBeLessThanOrEqual(byId.get('next')!.x);
    expect(byId.get('same-day-a')!.x).toBeLessThanOrEqual(
      byId.get('same-day-z')!.x
    );
    expectNoOverlaps(layout.nodes);
    expect(
      createGraphLayout({
        input: {
          ...input,
          issues: [...input.issues].reverse(),
          relationships: [...input.relationships].reverse(),
        },
      })
    ).toEqual(layout);
  });

  it('chooses the five closest roots for an isolated parent in stable order without using its children', () => {
    const candidates = ['a', 'b', 'c', 'd', 'e', 'f', 'g'];
    const input: GraphInput = {
      issues: [
        issue('isolated'),
        issue('child', 'isolated'),
        issue('unindexed'),
        ...candidates.map((id) => issue(id)),
      ],
      relationships: candidates.map((id) => relationship(id, 'unindexed')),
      vectors: {
        isolated: vector(1, 0),
        child: vector(1, 0),
        a: vector(1, 0),
        b: vector(4, 3),
        c: vector(1, 1),
        d: vector(0, 1),
        e: vector(0, 1),
        f: vector(0, 1),
        g: vector(-1, 0),
      },
    };
    const lineage = createGraphLayout({ input, mode: 'lineage' });
    const inferred = lineage.edges.filter(({ kind }) => kind === 'similarity');
    expect(inferred.map(({ source, target }) => [source, target])).toEqual(
      ['a', 'b', 'c', 'd', 'e'].map((id) => [id, 'isolated'])
    );
    expect(inferred[0].distance).toBe(0);
    expect(inferred[1].distance).toBeCloseTo(0.2, 12);
    expect(inferred[2].distance).toBeCloseTo(1 - Math.SQRT1_2, 12);
    expect(inferred[3].distance).toBe(1);
    expect(inferred[4].distance).toBe(1);
    expect(
      createGraphLayout({ input: { ...input, vectors: {} } }).nodes
    ).toEqual(lineage.nodes);
  });

  it('deduplicates reciprocal candidates and excludes a parent connected by its child', () => {
    const input: GraphInput = {
      issues: ['a', 'b', 'c', 'd', 'e', 'f'].map((id) => issue(id)),
      relationships: [],
      vectors: Object.fromEntries(
        ['a', 'b', 'c', 'd', 'e', 'f'].map((id) => [id, vector(1)])
      ),
    };
    const first = createGraphLayout({ input, mode: 'lineage' });
    expect(first.edges).toHaveLength(15);
    expect(first.edges.every(({ source, target }) => source < target)).toBe(
      true
    );
    const second = createGraphLayout({
      input: {
        ...input,
        issues: [...input.issues, issue('a-child', 'a')],
        relationships: ['b', 'c', 'd', 'e', 'f'].map((id) =>
          relationship('a-child', id, 'blocking')
        ),
      },
    });
    expect(second.edges.filter(({ kind }) => kind === 'similarity')).toEqual(
      []
    );
    expect(second.edges.filter(({ kind }) => kind === 'blocking')).toHaveLength(
      5
    );
  });

  it('places a deep hierarchy iteratively', () => {
    const issues = Array.from({ length: 1500 }, (_, index) =>
      issue(String(index), index ? String(index - 1) : null)
    );
    const layout = createGraphLayout({
      input: { issues, relationships: [], vectors: {} },
    });
    expect(layout.nodes).toHaveLength(1500);
    expect(layout.edges).toHaveLength(1499);
    expect(layout.nodes[1499].y).toBeGreaterThan(layout.nodes[0].y);
  });

  it('retains a corrupt self-parent in the layout without inventing a link', () => {
    const layout = createGraphLayout({
      input: {
        issues: [issue('a', 'a'), issue('b')],
        relationships: [relationship('a', 'a')],
        vectors: { a: vector(1), b: vector(1) },
      },
    });
    expect(layout.nodes).toHaveLength(2);
    expect(layout.edges).toEqual([]);
  });
});
