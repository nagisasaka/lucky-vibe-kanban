import {
  compareIds,
  GRAPH_ROW_HEIGHT,
  LINEAGE_COLUMN_WIDTH,
  type LineageDateColumn,
  type GraphEdge,
  type GraphEndpoints,
  type GraphInput,
  type GraphIssue,
  type GraphNode,
} from './types';

function chronologicalIssues(issues: GraphIssue[]) {
  return issues
    .map((issue) => ({
      ...issue,
      time: Date.parse(issue.created_at),
    }))
    .sort(
      (a, b) =>
        (Number.isFinite(a.time) ? a.time : Infinity) -
          (Number.isFinite(b.time) ? b.time : Infinity) ||
        compareIds(a.id, b.id)
    );
}

function dateColumns(
  issues: ReturnType<typeof chronologicalIssues>,
  timeZone: string
) {
  const formatter = new Intl.DateTimeFormat('en', {
    calendar: 'iso8601',
    numberingSystem: 'latn',
    timeZone,
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
  });
  const timeByDay = new Map<string | null, number | null>();
  const dayById = new Map<string, string | null>();
  for (const { id, time } of issues) {
    let day: string | null = null;
    if (Number.isFinite(time)) {
      const parts = formatter.formatToParts(time);
      day = ['year', 'month', 'day']
        .map((key) => parts.find(({ type }) => type === key)?.value)
        .join('-');
    }
    if (!timeByDay.has(day)) timeByDay.set(day, day === null ? null : time);
    dayById.set(id, day);
  }
  const days = [...timeByDay.keys()].sort((a, b) => {
    if (a === null) return 1;
    if (b === null) return -1;
    return compareIds(a, b);
  });
  const columnByDay = new Map(days.map((day, index) => [day, index]));
  const columns: LineageDateColumn[] = days.map((day, index) => ({
    day,
    time: timeByDay.get(day)!,
    x: index * LINEAGE_COLUMN_WIDTH,
  }));
  const columnById = new Map(
    [...dayById].map(([id, day]) => [id, columnByDay.get(day)!])
  );
  return { columns, columnById };
}

function resolveRoots(issues: GraphIssue[], parents: Map<string, string>) {
  const roots = new Map<string, string>();
  for (const { id } of issues) {
    let current = id;
    const path: string[] = [];
    const visited = new Map<string, number>();
    while (parents.has(current) && !roots.has(current)) {
      const cycleStart = visited.get(current);
      if (cycleStart !== undefined) {
        current = path.slice(cycleStart).sort(compareIds)[0];
        // Keep every original parent edge. Break the cycle for placement only.
        parents.delete(current);
        break;
      }
      visited.set(current, path.length);
      path.push(current);
      current = parents.get(current)!;
    }
    const root = roots.get(current) ?? current;
    roots.set(root, root);
    for (const member of path) {
      roots.set(member, root);
    }
  }
  return roots;
}

function edgeKey(kind: GraphEdge['kind'], { source, target }: GraphEndpoints) {
  return JSON.stringify([kind, source, target]);
}

function externalEdges(
  relationships: GraphInput['relationships'],
  roots: ReadonlyMap<string, string>
) {
  const edges = new Map<string, GraphEdge & { origins: GraphEndpoints[] }>();
  const seenOrigins = new Set<string>();
  for (const relation of relationships) {
    const { kind } = relation;
    if (kind !== 'related' && kind !== 'blocking') continue;
    let { source, target } = relation;
    let from = roots.get(source);
    let to = roots.get(target);
    if (from === undefined || to === undefined || from === to) {
      continue;
    }
    if (kind === 'related' && compareIds(from, to) > 0) {
      [from, to] = [to, from];
      [source, target] = [target, source];
    }
    const key = edgeKey(kind, { source: from, target: to });
    const originKey = edgeKey(kind, { source, target });
    if (seenOrigins.has(originKey)) {
      continue;
    }
    seenOrigins.add(originKey);
    const edge = edges.get(key) ?? {
      kind,
      source: from,
      target: to,
      origins: [],
    };
    edge.origins.push({ source, target });
    edges.set(key, edge);
  }
  return [...edges.entries()]
    .sort(([left], [right]) => compareIds(left, right))
    .map(([, edge]) => ({
      ...edge,
      origins: edge.origins.sort(
        (a, b) =>
          compareIds(a.source, b.source) || compareIds(a.target, b.target)
      ),
    }));
}

function connectedComponents(
  roots: string[],
  neighbors: ReadonlyMap<string, Set<string>>,
  order: ReadonlyMap<string, number>
) {
  const visited = new Set<string>();
  const components: string[][] = [];
  for (const root of roots) {
    if (visited.has(root)) {
      continue;
    }
    visited.add(root);
    const component = [root];
    for (let index = 0; index < component.length; index++) {
      for (const neighbor of neighbors.get(component[index]) ?? []) {
        if (!visited.has(neighbor)) {
          visited.add(neighbor);
          component.push(neighbor);
        }
      }
    }
    component.sort((a, b) => order.get(a)! - order.get(b)!);
    components.push(component);
  }
  return components;
}

function familyIds(root: string, children: ReadonlyMap<string, string[]>) {
  const stack = [root];
  const family: string[] = [];
  while (stack.length) {
    const id = stack.pop()!;
    family.push(id);
    const descendants = children.get(id) ?? [];
    for (let index = descendants.length - 1; index >= 0; index--) {
      stack.push(descendants[index]);
    }
  }
  return family;
}

type ColumnInterval = { first: number; last: number };

function componentLane(
  occupied: ColumnInterval[][],
  interval: ColumnInterval,
  height: number
) {
  // Components sharing columns occupy separate lanes. Components in different
  // time ranges can share a lane, including standalone issues.
  let lane = 0;
  while (lane < occupied.length) {
    const conflict = occupied
      .slice(lane, lane + height + 1)
      .findIndex((row) =>
        row?.some(
          ({ first, last }) => first <= interval.last && last >= interval.first
        )
      );
    if (conflict === -1) {
      break;
    }
    lane += conflict + 1;
  }
  for (let offset = 0; offset <= height; offset++) {
    (occupied[lane + offset] ??= []).push(interval);
  }
  return lane;
}

function placeComponents(
  roots: string[],
  neighbors: ReadonlyMap<string, Set<string>>,
  children: ReadonlyMap<string, string[]>,
  columnById: ReadonlyMap<string, number>
) {
  const order = new Map(roots.map((id, index) => [id, index]));
  const components = connectedComponents(roots, neighbors, order);
  const occupied: ColumnInterval[][] = [];
  const nodes: GraphNode[] = [];

  for (const component of components) {
    const occupiedRows = new Map<number, Set<number>>();
    const rowByRoot = new Map<string, number>();
    const componentNodes: GraphNode[] = [];
    let first = Infinity;
    let last = -Infinity;
    let height = 0;

    for (const id of component) {
      const family = familyIds(id, children).map((member) => ({
        id: member,
        column: columnById.get(member)!,
      }));
      const neighborRows = [...(neighbors.get(id) ?? [])]
        .map((neighbor) => rowByRoot.get(neighbor))
        .filter((row): row is number => row !== undefined);
      let row = neighborRows.length
        ? Math.round(
            neighborRows.reduce((sum, value) => sum + value, 0) /
              neighborRows.length
          )
        : 0;
      // Keep the family together while resolving conflicts only on the y axis.
      while (
        family.some(({ column }, offset) =>
          occupiedRows.get(column)?.has(row + offset)
        )
      ) {
        row++;
      }
      rowByRoot.set(id, row);
      height = Math.max(height, row + family.length);
      family.forEach(({ id, column }, offset) => {
        const rows = occupiedRows.get(column) ?? new Set<number>();
        rows.add(row + offset);
        occupiedRows.set(column, rows);
        first = Math.min(first, column);
        last = Math.max(last, column);
        componentNodes.push({
          id,
          x: column * LINEAGE_COLUMN_WIDTH,
          y: (row + offset) * GRAPH_ROW_HEIGHT,
        });
      });
    }

    const lane = componentLane(occupied, { first, last }, height);
    for (const node of componentNodes) {
      nodes.push({ ...node, y: node.y + lane * GRAPH_ROW_HEIGHT });
    }
  }
  return nodes;
}

// Shift each family as a unit. A column's consecutive cards constrain how far
// its families can move up, even when their other members lie on different days.
function compactColumns(
  nodes: GraphNode[],
  roots: ReadonlyMap<string, string>
): GraphNode[] {
  const startByRoot = new Map<string, number>();
  const columns = new Map<number, GraphNode[]>();
  for (const node of nodes) {
    const root = roots.get(node.id)!;
    startByRoot.set(root, Math.min(startByRoot.get(root) ?? Infinity, node.y));
    const column = columns.get(node.x) ?? [];
    column.push(node);
    columns.set(node.x, column);
  }

  const offset = (node: GraphNode) =>
    node.y - startByRoot.get(roots.get(node.id)!)!;
  const below = new Map<string, { root: string; distance: number }[]>();
  for (const column of columns.values()) {
    column.sort((a, b) => a.y - b.y);
    for (let i = 1; i < column.length; i++) {
      const upper = column[i - 1];
      const lower = column[i];
      const from = roots.get(upper.id)!;
      const to = roots.get(lower.id)!;
      if (from === to) continue;
      const constraints = below.get(from) ?? [];
      constraints.push({
        root: to,
        distance: offset(upper) - offset(lower) + GRAPH_ROW_HEIGHT,
      });
      below.set(from, constraints);
    }
  }

  // Starting from the top, propagate only required spacing. The original
  // placement satisfies every bound, including interleaved family constraints.
  const queue = new Set(startByRoot.keys());
  const packed = new Map([...queue].map((root) => [root, 0]));
  for (const root of queue) {
    queue.delete(root);
    for (const { root: lower, distance } of below.get(root) ?? []) {
      const minimum = packed.get(root)! + distance;
      if (minimum > packed.get(lower)!) {
        packed.set(lower, minimum);
        queue.add(lower);
      }
    }
  }
  return nodes.map((node) => ({
    ...node,
    y: packed.get(roots.get(node.id)!)! + offset(node),
  }));
}

export function lineageLayout(
  input: GraphInput,
  timeZone = Intl.DateTimeFormat().resolvedOptions().timeZone
) {
  const issues = chronologicalIssues(input.issues);
  const { columns, columnById } = dateColumns(issues, timeZone);
  const issueIds = new Set(issues.map(({ id }) => id));
  const parents = new Map<string, string>();
  for (const { id, parent_issue_id } of issues) {
    if (parent_issue_id && issueIds.has(parent_issue_id)) {
      parents.set(id, parent_issue_id);
    }
  }
  const edges: GraphEdge[] = [...parents]
    .filter(([target, source]) => source !== target)
    .map(([target, source]) => ({ kind: 'parent', source, target }));
  const layoutParents = new Map(parents);
  const rootsByIssue = resolveRoots(issues, layoutParents);
  const external = externalEdges(input.relationships, rootsByIssue);
  const children = new Map<string, string[]>();
  const neighbors = new Map<string, Set<string>>();

  for (const [child, parent] of layoutParents) {
    const siblings = children.get(parent) ?? [];
    siblings.push(child);
    children.set(parent, siblings);
  }
  for (const { source, target } of external) {
    for (const [id, other] of [
      [source, target],
      [target, source],
    ]) {
      const adjacent = neighbors.get(id) ?? new Set<string>();
      adjacent.add(other);
      neighbors.set(id, adjacent);
    }
  }

  const roots = issues
    .filter(({ id }) => !layoutParents.has(id))
    .map(({ id }) => id);
  return {
    nodes: compactColumns(
      placeComponents(roots, neighbors, children, columnById),
      rootsByIssue
    ),
    timeline: { timeZone, columns },
    edges: [...edges, ...external],
  };
}
