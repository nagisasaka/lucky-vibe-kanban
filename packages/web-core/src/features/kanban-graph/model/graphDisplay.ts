import {
  GRAPH_NODE_HEIGHT,
  GRAPH_NODE_WIDTH,
  GRAPH_ROW_HEIGHT,
  LINEAGE_COLUMN_WIDTH,
  type GraphNode,
  type LineageDateColumn,
} from './types';

export const GRAPH_DATE_AXIS_HEIGHT = 24;

type GraphViewport = { x: number; y: number; zoom: number };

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

export function rebaseGraphResultsViewport(
  viewport: GraphViewport,
  previous: ReturnType<typeof projectDateColumns> | undefined,
  next: ReturnType<typeof projectDateColumns>,
  area: { width: number; height: number }
): GraphViewport {
  if (!next.nodes.length) return viewport;

  const centerInView = (node: GraphNode, view: GraphViewport) => {
    const x = view.x + (node.x + GRAPH_NODE_WIDTH / 2) * view.zoom;
    const y = view.y + (node.y + GRAPH_NODE_HEIGHT / 2) * view.zoom;
    return (
      x >= 0 &&
      x <= area.width &&
      y >= GRAPH_DATE_AXIS_HEIGHT &&
      y <= area.height
    );
  };

  if (
    previous?.nodes.length === next.nodes.length &&
    next.nodes.every((node) => {
      const old = previous.byId.get(node.id);
      return old?.x === node.x && old.y === node.y;
    })
  )
    return viewport;

  // Keep a surviving card in the same place while both lanes and dates move.
  for (const node of next.nodes) {
    const old = previous?.byId.get(node.id);
    if (old && centerInView(old, viewport)) {
      return {
        ...viewport,
        x: viewport.x + (old.x - node.x) * viewport.zoom,
        y: viewport.y + (old.y - node.y) * viewport.zoom,
      };
    }
  }

  const dated = previous
    ? rebaseDateViewport(
        viewport,
        previous.columnsByX,
        next.columnsByX,
        area.width
      )
    : viewport;
  if (next.nodes.some((node) => centerInView(node, dated))) return dated;

  // With no common anchor (including zero results), bring the nearest result
  // into view without resetting the zoom or fitting the entire graph.
  const nearest = next.nodes.reduce((best, node) => {
    const distance = ({ x, y }: GraphNode) =>
      Math.hypot(
        dated.x + (x + GRAPH_NODE_WIDTH / 2) * dated.zoom - area.width / 2,
        dated.y + (y + GRAPH_NODE_HEIGHT / 2) * dated.zoom - area.height / 2
      );
    return distance(node) < distance(best) ? node : best;
  });
  return keepGraphNeighborhoodVisible(dated, nearest, area);
}

export function keepGraphNeighborhoodVisible(
  viewport: GraphViewport,
  card: GraphNode,
  { width, height }: { width: number; height: number },
  neighbors: readonly GraphNode[] = []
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
    let first = card[axis];
    let last = first;
    for (const neighbor of neighbors) {
      first = Math.min(first, neighbor[axis]);
      last = Math.max(last, neighbor[axis]);
    }
    const room = max - min;
    let size = (last - first + cardSize) * viewport.zoom;
    if (size > room) {
      first = card[axis];
      size = cardSize * viewport.zoom;
    }
    const start = position + first * viewport.zoom;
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
