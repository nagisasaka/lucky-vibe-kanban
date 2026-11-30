import { describe, expect, it } from 'vitest';
import { createGraphLayout } from './graphLayout';
import {
  GRAPH_NODE_HEIGHT,
  GRAPH_NODE_WIDTH,
  GRAPH_ROW_HEIGHT,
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

  it('packs each date while reserving only the rows required by a cross-date family', () => {
    const input = {
      issues: [
        issue('a', null, 1),
        issue('child', 'a', 2),
        issue('grandchild', 'child', 1),
        issue('b', null, 1),
        issue('c', null, 1),
        issue('d', null, 2),
        issue('e', null, 2),
      ],
      relationships: [],
    };
    const layout = createGraphLayout({ input, lineageTimeZone: 'UTC' });
    const row = (id: string) =>
      layout.nodes.find((node) => node.id === id)!.y / GRAPH_ROW_HEIGHT;
    expect(['a', 'grandchild', 'b', 'c'].map(row)).toEqual([0, 2, 3, 4]);
    expect(['child', 'd', 'e'].map(row)).toEqual([1, 2, 3]);
    expectNoOverlaps(layout.nodes);
    expect(
      createGraphLayout({
        input: { ...input, issues: [...input.issues].reverse() },
        lineageTimeZone: 'UTC',
      })
    ).toEqual(layout);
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
    const input = { issues, relationships };
    const layout = createGraphLayout({ input });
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
    };
    const layout = createGraphLayout({ input });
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
      },
    });
    expect(layout.nodes).toHaveLength(2);
    expect(layout.edges).toEqual([]);
  });
});
