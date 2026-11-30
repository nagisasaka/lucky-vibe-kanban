import { describe, expect, it } from 'vitest';
import {
  initialGraphViewport,
  keepGraphNeighborhoodVisible,
  projectDateColumns,
  rebaseDateViewport,
  rebaseGraphResultsViewport,
} from './graphDisplay';
import {
  GRAPH_NODE_HEIGHT,
  GRAPH_NODE_WIDTH,
  GRAPH_ROW_HEIGHT,
  LINEAGE_COLUMN_WIDTH as step,
} from './types';

const columns = [1, 2, 9, 20].map((day, index) => ({
  day: `2026-11-${String(day).padStart(2, '0')}`,
  time: day,
  x: index * step,
}));
const nodes = [
  { id: 'parent', x: 8, y: 11 },
  { id: 'excluded', x: step, y: 22 },
  { id: 'child', x: 2 * step + 4, y: 33 },
  { id: 'peer', x: 2 * step + 15, y: 199 },
  { id: 'latest', x: 3 * step, y: 1100 },
];

describe('displaying occupied graph dates', () => {
  it('compacts only hidden days while preserving date order, in-column offset and Y', () => {
    const display = projectDateColumns(
      columns,
      nodes,
      new Set(['parent', 'child', 'peer'])
    );
    expect(display.columns).toEqual([columns[0], { ...columns[2], x: step }]);
    expect(display.nodes).toEqual([
      nodes[0],
      { ...nodes[2], x: step + 4 },
      { ...nodes[3], x: step + 15 },
    ]);
    expect(nodes[2].x).toBe(2 * step + 4);
  });

  it('uses the same readable scale for a single date and many dates, and handles an empty view', () => {
    const width = 5 * step;
    const display = projectDateColumns(columns, nodes, new Set(['latest']));
    expect(display.columns).toEqual([{ ...columns[3], x: 0 }]);
    const dayView = initialGraphViewport(display.nodes, width)!;
    expect(dayView.zoom).toBe(initialGraphViewport(nodes, width)!.zoom);
    expect(dayView.y + nodes[4].y * dayView.zoom).toBe(68);

    const anchored = initialGraphViewport(nodes, width, nodes[2])!;
    expect(anchored.y + nodes[2].y * anchored.zoom).toBe(68);
    const empty = projectDateColumns(columns, nodes, new Set());
    expect(empty.columns).toEqual([]);
    expect(initialGraphViewport(empty.nodes, width)).toBeUndefined();
  });

  it('rebases a visible date after filtering without changing zoom or vertical pan', () => {
    const viewport = { x: -step, y: 50, zoom: 1 };
    const previous = projectDateColumns(
      columns,
      nodes,
      new Set(nodes.map(({ id }) => id))
    );
    const next = projectDateColumns(columns, nodes, new Set(['child', 'peer']));
    expect(
      rebaseDateViewport(
        viewport,
        previous.columnsByX,
        next.columnsByX,
        3 * step
      )
    ).toEqual({ x: step, y: 50, zoom: 1 });
    expect(
      rebaseDateViewport(viewport, next.columnsByX, new Map(), 3 * step)
    ).toBe(viewport);
  });
});

describe('filtering the graph projection', () => {
  it('closes both gaps for surviving dates and restores the base layout on clear', () => {
    const baseline = projectDateColumns(
      columns,
      nodes,
      new Set(nodes.map(({ id }) => id))
    );
    const results = projectDateColumns(
      columns,
      nodes,
      new Set(['parent', 'latest']),
      true
    );
    expect(results.columns).toEqual([
      { ...columns[0], x: 0 },
      { ...columns[3], x: step },
    ]);
    expect(results.nodes).toEqual([
      { id: 'parent', x: 8, y: 0 },
      { id: 'latest', x: step, y: GRAPH_ROW_HEIGHT },
    ]);

    const viewport = { x: -3 * step, y: -1250, zoom: 1.2 };
    const area = { width: 800, height: 480 };
    const filtered = rebaseGraphResultsViewport(
      viewport,
      baseline,
      results,
      area
    );
    expect(filtered.x + step * filtered.zoom).toBeCloseTo(
      viewport.x + 3 * step * viewport.zoom
    );
    expect(filtered.y + GRAPH_ROW_HEIGHT * filtered.zoom).toBeCloseTo(
      viewport.y + nodes[4].y * viewport.zoom
    );
    expect(filtered.zoom).toBe(viewport.zoom);

    const cleared = projectDateColumns(
      columns,
      nodes,
      new Set(nodes.map(({ id }) => id))
    );
    expect(cleared).toEqual(baseline);
    expect(
      rebaseGraphResultsViewport(filtered, results, cleared, area)
    ).toEqual(viewport);
  });

  it('keeps the zoom through zero results and brings an offscreen result back into view', () => {
    const area = { width: 760, height: 480 };
    const viewport = { x: -2000, y: -1750, zoom: 1 };
    const empty = projectDateColumns(columns, nodes, new Set(), true);
    expect(empty.columns).toEqual([]);
    expect(empty.nodes).toEqual([]);
    expect(rebaseGraphResultsViewport(viewport, undefined, empty, area)).toBe(
      viewport
    );
    const results = projectDateColumns(
      columns,
      nodes,
      new Set(['latest']),
      true
    );
    expect(rebaseGraphResultsViewport(viewport, empty, results, area)).toEqual({
      x: 270,
      y: 32,
      zoom: 1,
    });
  });
});

describe('displaying the neighborhood', () => {
  it('packs occupied rows in order and keeps same-row cards together across dates', () => {
    const sameRow = { id: 'same-row', x: step * 2, y: nodes[0].y };
    const display = projectDateColumns(
      columns,
      [...nodes, sameRow],
      new Set(['parent', 'same-row', 'peer', 'latest']),
      true
    );
    expect(display.byId.get('parent')).toMatchObject({ x: 8, y: 0 });
    expect(display.byId.get('same-row')).toMatchObject({ x: step, y: 0 });
    expect(display.byId.get('peer')).toMatchObject({
      x: step + 15,
      y: GRAPH_ROW_HEIGHT,
    });
    expect(display.byId.get('latest')).toMatchObject({
      x: step * 2,
      y: GRAPH_ROW_HEIGHT * 2,
    });
    expect(GRAPH_ROW_HEIGHT).toBeGreaterThan(GRAPH_NODE_HEIGHT);
    expect(nodes[4].y).toBe(1100);
  });

  it('moves the camera only enough to show the card in the available pane at the same zoom', () => {
    const card = { id: 'right-card', x: 5 * step, y: 0 };
    const area = { width: 760, height: 580 };
    const camera = { x: -200, y: -13, zoom: 0.72 };
    const result = keepGraphNeighborhoodVisible(camera, card, area);
    expect(result.zoom).toBe(camera.zoom);
    expect(result.x + (card.x + GRAPH_NODE_WIDTH) * result.zoom).toBeCloseTo(
      752
    );
    expect(result.y).toBe(32);
    expect(keepGraphNeighborhoodVisible(result, card, area)).toEqual(result);
  });
  it('keeps nearby rows in view even when the neighborhood is too wide', () => {
    const focus = { id: 'focus', x: step * 2, y: GRAPH_ROW_HEIGHT };
    const other = { id: 'other', x: 0, y: 0 };
    const viewport = { x: -step, y: -80, zoom: 1 };
    const result = keepGraphNeighborhoodVisible(
      viewport,
      focus,
      { width: 520, height: 340 },
      [other]
    );
    expect(result.x).toBe(viewport.x);
    expect(result.y).toBe(32);
    expect(result.zoom).toBe(1);
  });
});
