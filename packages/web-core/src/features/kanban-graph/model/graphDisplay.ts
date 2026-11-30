import { getViewportForBounds } from '@xyflow/react';
import {
  GRAPH_NODE_HEIGHT,
  GRAPH_NODE_WIDTH,
  GRAPH_ROW_HEIGHT,
  LINEAGE_COLUMN_WIDTH,
  type GraphNode,
  type LineageDateColumn,
} from './types';

export const GRAPH_DATE_AXIS_HEIGHT = 24;
export const GRAPH_MIN_ZOOM = 0.01;
export const GRAPH_RESULT_MARGIN = 24;

function readableGraphZoom(width: number) {
  return Math.min(1.15, Math.max(0.7, width / (5 * LINEAGE_COLUMN_WIDTH)));
}

type GraphViewport = { x: number; y: number; zoom: number };
type GraphArea = { left: number; top: number; width: number; height: number };

export function moveGraphAnchor(
  viewport: GraphViewport,
  from: Pick<GraphArea, 'left' | 'top'>,
  to: Pick<GraphArea, 'left' | 'top'>,
  previous: Pick<GraphNode, 'x' | 'y'>,
  next: Pick<GraphNode, 'x' | 'y'>,
  zoom = viewport.zoom
): GraphViewport {
  return {
    x:
      viewport.x +
      from.left -
      to.left +
      previous.x * viewport.zoom -
      next.x * zoom,
    y:
      viewport.y +
      from.top -
      to.top +
      previous.y * viewport.zoom -
      next.y * zoom,
    zoom,
  };
}

export function graphTransitionAnchor(
  visible: readonly GraphNode[],
  next: ReadonlyMap<string, GraphNode>,
  camera: GraphViewport,
  area: GraphArea,
  preferredId?: string | null
): GraphNode | undefined {
  const centerX = area.width / 2;
  const centerY = (area.height + GRAPH_DATE_AXIS_HEIGHT) / 2;
  let nearest: GraphNode | undefined;
  let best = Infinity;
  for (const node of visible) {
    if (!next.has(node.id)) continue;
    if (node.id === preferredId) return node;
    const x = (node.x + GRAPH_NODE_WIDTH / 2) * camera.zoom + camera.x;
    const y = (node.y + GRAPH_NODE_HEIGHT / 2) * camera.zoom + camera.y;
    if (
      x < 0 ||
      x > area.width ||
      y < GRAPH_DATE_AXIS_HEIGHT ||
      y > area.height
    )
      continue;
    const distance = (x - centerX) ** 2 + (y - centerY) ** 2;
    if (distance < best) {
      best = distance;
      nearest = node;
    }
  }
  return nearest;
}

function columnStart(x: number) {
  return Math.floor(x / LINEAGE_COLUMN_WIDTH) * LINEAGE_COLUMN_WIDTH;
}

export function projectDateColumns(
  columns: readonly LineageDateColumn[],
  nodes: readonly GraphNode[],
  visible: ReadonlySet<string>,
  compactRows = false
) {
  const targets = nodes.filter(({ id }) => visible.has(id));
  const occupied = new Set(targets.map(({ x }) => columnStart(x)));
  const columnsByX = new Map<number, number>();
  const displayColumns = columns.flatMap((column) => {
    if (!occupied.has(column.x)) return [];
    const x = columnsByX.size * LINEAGE_COLUMN_WIDTH;
    columnsByX.set(column.x, x);
    return [{ ...column, x }];
  });
  const rows = compactRows
    ? [...new Set(targets.map(({ y }) => y))].sort((a, b) => a - b)
    : [];
  const rowsByY = new Map(
    rows.map((y, index) => [y, index * GRAPH_ROW_HEIGHT])
  );
  const displayNodes = targets.map((node) => {
    const start = columnStart(node.x);
    return {
      ...node,
      x: (columnsByX.get(start) ?? start) + (node.x - start),
      y: rowsByY.get(node.y) ?? node.y,
    };
  });
  return {
    columns: displayColumns,
    columnsByX,
    nodes: displayNodes,
    byId: new Map(displayNodes.map((node) => [node.id, node])),
  };
}

export function initialGraphViewport(
  nodes: readonly GraphNode[],
  width: number,
  focus: GraphNode | undefined = undefined
): GraphViewport | undefined {
  if (!nodes.length || width <= 0) return undefined;
  const latest = nodes.reduce((x, node) => Math.max(x, node.x), 0);
  const top = nodes.reduce(
    (y, node) =>
      node.x >= latest - 4 * LINEAGE_COLUMN_WIDTH ? Math.min(y, node.y) : y,
    Infinity
  );
  const zoom = readableGraphZoom(width);
  const contentWidth = (latest + GRAPH_NODE_WIDTH) * zoom;
  return {
    x: focus
      ? width / 2 - (focus.x + GRAPH_NODE_WIDTH / 2) * zoom
      : Math.min(width - contentWidth - 24 * zoom, (width - contentWidth) / 2),
    y: 68 - (focus?.y ?? top) * zoom,
    zoom,
  };
}

export function rebaseDateViewport(
  viewport: GraphViewport,
  previous: ReadonlyMap<number, number>,
  next: ReadonlyMap<number, number>,
  width: number
): GraphViewport {
  if (
    !next.size ||
    (previous.size === next.size &&
      [...next].every(([date, x]) => previous.get(date) === x))
  )
    return viewport;
  let nearest = Infinity;
  let offset: number | undefined;
  for (const [date, x] of next) {
    const oldX = previous.get(date);
    if (oldX === undefined) continue;
    const center = viewport.x + (oldX + GRAPH_NODE_WIDTH / 2) * viewport.zoom;
    if (center < 0 || center > width) continue;
    const distance = Math.abs(center - width / 2);
    if (distance < nearest) {
      nearest = distance;
      offset = (oldX - x) * viewport.zoom;
    }
  }
  if (offset === undefined) {
    const latestX = (next.size - 1) * LINEAGE_COLUMN_WIDTH;
    offset =
      width / 2 - (latestX + GRAPH_NODE_WIDTH / 2) * viewport.zoom - viewport.x;
  }
  return { ...viewport, x: viewport.x + offset };
}

export function fitGraphResultsViewport(
  nodes: readonly GraphNode[],
  area: { width: number; height: number }
): GraphViewport | undefined {
  const width = area.width - 2 * GRAPH_RESULT_MARGIN;
  const height = area.height - GRAPH_DATE_AXIS_HEIGHT - 2 * GRAPH_RESULT_MARGIN;
  if (!nodes.length || width <= 0 || height <= 0) return undefined;

  let left = Infinity;
  let top = Infinity;
  let right = -Infinity;
  let bottom = -Infinity;
  for (const { x, y } of nodes) {
    left = Math.min(left, x);
    top = Math.min(top, y);
    right = Math.max(right, x + GRAPH_NODE_WIDTH);
    bottom = Math.max(bottom, y + GRAPH_NODE_HEIGHT);
  }
  const { zoom } = getViewportForBounds(
    { x: left, y: top, width: right - left, height: bottom - top },
    width,
    height,
    GRAPH_MIN_ZOOM,
    readableGraphZoom(area.width),
    0
  );
  return {
    zoom,
    x: (area.width - (left + right) * zoom) / 2,
    y: (area.height + GRAPH_DATE_AXIS_HEIGHT - (top + bottom) * zoom) / 2,
  };
}

export function keepGraphCardVisible(
  viewport: GraphViewport,
  card: GraphNode,
  { width, height }: { width: number; height: number }
): GraphViewport {
  if (width <= 0 || height <= GRAPH_DATE_AXIS_HEIGHT) return viewport;
  const margin = 8;
  const offset = (
    axis: 'x' | 'y',
    position: number,
    cardSize: number,
    min: number,
    max: number
  ) => {
    const room = max - min;
    const size = cardSize * viewport.zoom;
    const start = position + card[axis] * viewport.zoom;
    if (size > room) return (min + max - size) / 2 - start;
    return Math.max(min, Math.min(start, max - size)) - start;
  };
  const { x, y, zoom } = viewport;
  return {
    x: x + offset('x', x, GRAPH_NODE_WIDTH, margin, width - margin),
    y:
      y +
      offset(
        'y',
        y,
        GRAPH_NODE_HEIGHT,
        GRAPH_DATE_AXIS_HEIGHT + margin,
        height - margin
      ),
    zoom,
  };
}
