import { describe, expect, it } from 'vitest';
import {
  initialGraphViewport,
  keepGraphCardVisible,
  projectDateColumns,
  rebaseDateViewport,
  fitGraphResultsViewport,
  graphTransitionAnchor,
  moveGraphAnchor,
  GRAPH_DATE_AXIS_HEIGHT,
  GRAPH_RESULT_MARGIN,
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

    const cleared = projectDateColumns(
      columns,
      nodes,
      new Set(nodes.map(({ id }) => id))
    );
    expect(cleared).toEqual(baseline);
  });

  it.each([
    { width: 420, height: 720 },
    { width: 1250, height: 240 },
  ])('fits the entire projected cards in the available area %j', (area) => {
    const results = projectDateColumns(
      columns,
      nodes,
      new Set(['parent', 'child', 'latest']),
      true
    );
    const { x, y, zoom } = fitGraphResultsViewport(results.nodes, area)!;
    for (const card of results.nodes) {
      expect(x + card.x * zoom).toBeGreaterThanOrEqual(
        GRAPH_RESULT_MARGIN - 0.1
      );
      expect(x + (card.x + GRAPH_NODE_WIDTH) * zoom).toBeLessThanOrEqual(
        area.width - GRAPH_RESULT_MARGIN + 0.1
      );
      expect(y + card.y * zoom).toBeGreaterThanOrEqual(
        GRAPH_DATE_AXIS_HEIGHT + GRAPH_RESULT_MARGIN - 0.1
      );
      expect(y + (card.y + GRAPH_NODE_HEIGHT) * zoom).toBeLessThanOrEqual(
        area.height - GRAPH_RESULT_MARGIN + 0.1
      );
    }
    expect(zoom).toBeLessThan(
      initialGraphViewport(results.nodes, area.width)!.zoom
    );
  });

  it('avoids fitting empty results and caps the zoom of a single card at the initial scale', () => {
    const area = { width: 760, height: 480 };
    expect(fitGraphResultsViewport([], area)).toBeUndefined();
    const single = [{ id: 'one', x: step, y: GRAPH_ROW_HEIGHT }];
    expect(fitGraphResultsViewport(single, area)?.zoom).toBe(
      initialGraphViewport(single, area.width)?.zoom
    );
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
    expect(GRAPH_ROW_HEIGHT - GRAPH_NODE_HEIGHT).toBe(step - GRAPH_NODE_WIDTH);
    expect(nodes[4].y).toBe(1100);
  });

  it('moves the camera only enough to show the card in the available pane at the same zoom', () => {
    const card = { id: 'right-card', x: 5 * step, y: 0 };
    const area = { width: 760, height: 580 };
    const camera = { x: -200, y: -13, zoom: 0.72 };
    const result = keepGraphCardVisible(camera, card, area);
    expect(result.zoom).toBe(camera.zoom);
    expect(result.x + (card.x + GRAPH_NODE_WIDTH) * result.zoom).toBeCloseTo(
      752
    );
    expect(result.y).toBe(32);
    expect(keepGraphCardVisible(result, card, area)).toEqual(result);
  });
  it('centers the focused card when its width exceeds the visible pane', () => {
    const focus = { id: 'focus', x: step * 2, y: GRAPH_ROW_HEIGHT };
    const viewport = { x: -step, y: -80, zoom: 1 };
    const result = keepGraphCardVisible(viewport, focus, {
      width: 180,
      height: 340,
    });
    expect(result.x + focus.x + GRAPH_NODE_WIDTH / 2).toBe(90);
    expect(result.y).toBe(viewport.y);
    expect(result.zoom).toBe(1);
  });
});

describe('anchoring a selection transition', () => {
  const area = { width: 760, height: 480, left: 20, top: 80 };
  const camera = { x: 5, y: 30, zoom: 0.7 };
  const selected = [
    { id: 'origin', x: 0, y: 0 },
    { id: 'read-last', x: step, y: GRAPH_ROW_HEIGHT },
  ];
  const full = new Map([
    ['origin', { id: 'origin', x: step, y: 5 * GRAPH_ROW_HEIGHT }],
    ['read-last', { id: 'read-last', x: 4 * step, y: 8 * GRAPH_ROW_HEIGHT }],
  ]);

  it('anchors the last detail rather than the origin and keeps its screen coordinates', () => {
    const last = graphTransitionAnchor(
      selected,
      full,
      camera,
      area,
      'read-last'
    )!;
    expect(last.id).toBe('read-last');
    const after = full.get(last.id)!;
    const nextArea = { ...area, left: 40, top: 100 };
    const moved = moveGraphAnchor(camera, area, nextArea, last, after);
    expect(moved.zoom).toBe(camera.zoom);
    expect(moved.x + nextArea.left + after.x * moved.zoom).toBeCloseTo(
      camera.x + area.left + last.x * camera.zoom
    );
    expect(moved.y + nextArea.top + after.y * moved.zoom).toBeCloseTo(
      camera.y + area.top + last.y * camera.zoom
    );
  });

  it('falls back to a nearby surviving card and leaves an empty view unanchored', () => {
    expect(graphTransitionAnchor(selected, full, camera, area)?.id).toBe(
      'read-last'
    );
    const removed = new Map([['origin', full.get('origin')!]]);
    expect(
      graphTransitionAnchor(selected, removed, camera, area, 'read-last')?.id
    ).toBe('origin');
    expect(graphTransitionAnchor([], full, camera, area)).toBeUndefined();
  });
});
