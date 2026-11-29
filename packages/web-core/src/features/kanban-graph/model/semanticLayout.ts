import { UMAP } from 'umap-js';
import { cosineDistance } from './graphVectors';
import {
  compareIds,
  GRAPH_NODE_HEIGHT,
  GRAPH_NODE_WIDTH,
  type GraphNode,
} from './types';

const MAX_NEIGHBORS = 15;
const CARD_GAP = 12;
const COLUMN_WIDTH = GRAPH_NODE_WIDTH + CARD_GAP;
const ROW_HEIGHT = GRAPH_NODE_HEIGHT + CARD_GAP;

function seededRandom() {
  let state = 0x540;
  return () => {
    // xorshift32 uses JS's defined 32-bit operations in every worker.
    state ^= state << 13;
    state ^= state >>> 17;
    state ^= state << 5;
    return (state >>> 0) / 0x100000000;
  };
}

function quantile(values: number[], fraction: number) {
  values.sort((a, b) => a - b);
  return values[Math.floor((values.length - 1) * fraction)];
}

function scaleProjection(points: GraphNode[]) {
  const centerX = quantile(
    points.map(({ x }) => x),
    0.5
  );
  const centerY = quantile(
    points.map(({ y }) => y),
    0.5
  );
  const centered = points.map(({ id, x, y }) => {
    const dx = x - centerX;
    const dy = y - centerY;
    return { id, x: dx, y: dy, radius: Math.hypot(dx, dy) };
  });
  const radii = centered.map(({ radius }) => radius);
  const coreRadius = quantile(radii, 0.75) || radii[radii.length - 1];
  if (!coreRadius) {
    return points;
  }
  // The UMAP extremes have no fixed distance interpretation. Ease the outer
  // radius toward twice the core radius so a remote point cannot shrink the
  // map's core to a few cells. The core keeps its original aspect and scale.
  const coreArea = points.length * 0.75 * COLUMN_WIDTH * ROW_HEIGHT * 2;
  const scale = Math.sqrt(coreArea / Math.PI) / coreRadius;
  return centered.map(({ id, x, y, radius }) => {
    const factor =
      radius > coreRadius
        ? (coreRadius / radius) * (2 - coreRadius / radius)
        : 1;
    return { id, x: x * factor * scale, y: y * factor * scale };
  });
}

function nearestFreeColumn(x: number, occupied?: ReadonlySet<number>) {
  const column = x / COLUMN_WIDTH;
  let left = Math.round(column);
  if (!occupied?.has(left)) {
    return left;
  }
  let right = left + 1;
  while (occupied.has(left)) {
    left--;
  }
  while (occupied.has(right)) {
    right++;
  }
  return column - left <= right - column ? left : right;
}

function nearestFreeCell(point: GraphNode, occupied: Map<number, Set<number>>) {
  let lower = Math.floor(point.y / ROW_HEIGHT);
  let upper = lower + 1;
  let bestDistance = Infinity;
  let best = { row: lower, column: Math.round(point.x / COLUMN_WIDTH) };
  // Visit rows by increasing vertical distance. Once that distance exceeds
  // the best full distance, no farther row can contain a closer free cell.
  while (true) {
    const row =
      point.y - lower * ROW_HEIGHT <= upper * ROW_HEIGHT - point.y
        ? lower--
        : upper++;
    const dy = row * ROW_HEIGHT - point.y;
    if (dy ** 2 >= bestDistance) {
      break;
    }
    const column = nearestFreeColumn(point.x, occupied.get(row));
    const dx = column * COLUMN_WIDTH - point.x;
    const distance = dx ** 2 + dy ** 2;
    if (distance < bestDistance) {
      best = { row, column };
      bestDistance = distance;
    }
  }
  return best;
}

export function fitSemanticCards(points: GraphNode[]) {
  const preferred = scaleProjection(points).map((point) => {
    const column = Math.round(point.x / COLUMN_WIDTH);
    const row = Math.round(point.y / ROW_HEIGHT);
    const offset =
      (column * COLUMN_WIDTH - point.x) ** 2 +
      (row * ROW_HEIGHT - point.y) ** 2;
    return { point, column, row, offset };
  });
  preferred.sort(
    (a, b) => a.offset - b.offset || compareIds(a.point.id, b.point.id)
  );
  const occupied = new Map<number, Set<number>>();
  const placed: GraphNode[] = [];
  const collisions: GraphNode[] = [];
  const place = (id: string, row: number, column: number) => {
    const columns = occupied.get(row) ?? new Set<number>();
    columns.add(column);
    occupied.set(row, columns);
    placed.push({ id, x: column * COLUMN_WIDTH, y: row * ROW_HEIGHT });
  };
  // Reserve all preferred cells before spreading crowded areas; even a big
  // pile of coincident points cannot take the anchors of other neighborhoods.
  for (const { point, row, column } of preferred) {
    if (occupied.get(row)?.has(column)) {
      collisions.push(point);
    } else {
      place(point.id, row, column);
    }
  }
  for (const point of collisions) {
    const { row, column } = nearestFreeCell(point, occupied);
    place(point.id, row, column);
  }
  return placed.sort((a, b) => compareIds(a.id, b.id));
}

export function semanticNodes(vectors: ReadonlyMap<string, number[]>) {
  const ids = [...vectors.keys()];
  if (ids.length <= 2) {
    // A pair defines no relative neighborhood. Place the valid points apart.
    return ids.map((id, index) => ({
      id,
      x: index * COLUMN_WIDTH,
      y: 0,
    }));
  }
  const umap = new UMAP({
    nComponents: 2,
    nNeighbors: Math.min(MAX_NEIGHBORS, ids.length - 1),
    distanceFn: cosineDistance,
    random: seededRandom(),
  });
  const points = umap.fit([...vectors.values()]);
  for (const [x, y] of points) {
    if (!Number.isFinite(x) || !Number.isFinite(y)) {
      throw new Error('UMAP produced a non-finite coordinate');
    }
  }
  return fitSemanticCards(
    points.map(([x, y], index) => ({ id: ids[index], x, y }))
  );
}
