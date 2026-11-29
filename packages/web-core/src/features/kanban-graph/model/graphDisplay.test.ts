import { describe, expect, it } from 'vitest';
import {
  initialGraphViewport,
  projectDateColumns,
  rebaseDateViewport,
} from './graphDisplay';
import { LINEAGE_COLUMN_WIDTH as step } from './types';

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
