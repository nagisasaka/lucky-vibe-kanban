import {
  GRAPH_NODE_WIDTH,
  LINEAGE_COLUMN_WIDTH,
  type GraphNode,
  type LineageDateColumn,
} from './types';

type GraphViewport = { x: number; y: number; zoom: number };

function columnStart(x: number) {
  return Math.floor(x / LINEAGE_COLUMN_WIDTH) * LINEAGE_COLUMN_WIDTH;
}

export function projectDateColumns(
  columns: readonly LineageDateColumn[],
  nodes: readonly GraphNode[],
  visible: ReadonlySet<string>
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
  const displayNodes = targets.map((node) => {
    const start = columnStart(node.x);
    return { ...node, x: (columnsByX.get(start) ?? start) + (node.x - start) };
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
  const zoom = Math.min(
    1.15,
    Math.max(0.7, width / (5 * LINEAGE_COLUMN_WIDTH))
  );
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
