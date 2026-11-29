import { cosineDistance } from './graphVectors';
import {
  compareIds,
  GRAPH_NODE_HEIGHT,
  GRAPH_NODE_WIDTH,
  type GraphEdge,
  type GraphEndpoints,
  type GraphInput,
  type GraphIssue,
  type GraphNode,
} from './types';

const COLUMN_WIDTH = GRAPH_NODE_WIDTH + 64;
const ROW_HEIGHT = GRAPH_NODE_HEIGHT + 18;
const MAX_SIMILAR_NEIGHBORS = 5;

function chronologicalIssues(issues: GraphIssue[]) {
  return issues
    .map((issue) => ({
      ...issue,
      time: Date.parse(issue.created_at) || 0,
    }))
    .sort((a, b) => a.time - b.time || compareIds(a.id, b.id));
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

function familyNodes(
  root: string,
  column: number,
  row: number,
  children: ReadonlyMap<string, string[]>
) {
  const stack = [{ id: root, depth: 0 }];
  const nodes: GraphNode[] = [];
  while (stack.length) {
    const { id, depth } = stack.pop()!;
    nodes.push({
      id,
      x: column * COLUMN_WIDTH + Math.min(depth, 3) * 16,
      y: (row + nodes.length) * ROW_HEIGHT,
    });
    const descendants = children.get(id) ?? [];
    for (let index = descendants.length - 1; index >= 0; index--) {
      stack.push({ id: descendants[index], depth: depth + 1 });
    }
  }
  return nodes;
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
  children: ReadonlyMap<string, string[]>
) {
  const order = new Map(roots.map((id, index) => [id, index]));
  const components = connectedComponents(roots, neighbors, order);
  const columns = Math.min(
    roots.length,
    Math.ceil(1.5 * Math.sqrt(roots.length))
  );
  const timeColumn = (id: string) => (order.get(id)! * columns) / roots.length;
  const occupied: ColumnInterval[][] = [];
  const nodes: GraphNode[] = [];

  for (const component of components) {
    const center = timeColumn(component[Math.floor(component.length / 2)]);
    // Pull related roots toward the center of their time range while keeping
    // their relative chronological order within the connected component.
    const columnFor = (id: string) =>
      Math.floor(center + (timeColumn(id) - center) * 0.72);
    const interval = {
      first: columnFor(component[0]),
      last: columnFor(component[component.length - 1]),
    };
    const nextByColumn = new Map<number, number>();
    const rowByRoot = new Map<string, number>();
    const componentNodes: GraphNode[] = [];
    let height = 0;

    for (const id of component) {
      const column = columnFor(id);
      const neighborRows = [...(neighbors.get(id) ?? [])]
        .map((neighbor) => rowByRoot.get(neighbor))
        .filter((row): row is number => row !== undefined);
      const alignedRow = neighborRows.length
        ? Math.round(
            neighborRows.reduce((sum, row) => sum + row, 0) /
              neighborRows.length
          )
        : 0;
      const row = Math.max(nextByColumn.get(column) ?? 0, alignedRow);
      const family = familyNodes(id, column, row, children);
      rowByRoot.set(id, row);
      nextByColumn.set(column, row + family.length);
      height = Math.max(height, row + family.length);
      componentNodes.push(...family);
    }

    const lane = componentLane(occupied, interval, height);
    for (const node of componentNodes) {
      nodes.push({ ...node, y: node.y + lane * ROW_HEIGHT });
    }
  }
  return nodes;
}

function similarityEdges(
  roots: string[],
  parents: ReadonlyMap<string, string>,
  neighbors: ReadonlyMap<string, Set<string>>,
  vectors: ReadonlyMap<string, number[]>
) {
  const indexedRoots = roots.flatMap((id) => {
    const vector = vectors.get(id);
    return vector && !parents.has(id) ? [{ id, vector }] : [];
  });
  const edges = new Map<string, GraphEdge>();
  for (const source of indexedRoots) {
    if (neighbors.has(source.id)) {
      continue;
    }
    const nearest = indexedRoots
      .filter(({ id }) => id !== source.id)
      .map(({ id, vector }) => ({
        id,
        distance: cosineDistance(source.vector, vector),
      }))
      .sort((a, b) => a.distance - b.distance || compareIds(a.id, b.id))
      .slice(0, MAX_SIMILAR_NEIGHBORS);

    for (const { id, distance } of nearest) {
      const [from, to] = [source.id, id].sort(compareIds);
      const edge = {
        source: from,
        target: to,
        kind: 'similarity' as const,
        distance,
      };
      edges.set(edgeKey(edge.kind, edge), edge);
    }
  }
  return [...edges.entries()]
    .sort(([left], [right]) => compareIds(left, right))
    .map(([, edge]) => edge);
}

export function lineageLayout(
  input: GraphInput,
  vectors: ReadonlyMap<string, number[]>
) {
  const issues = chronologicalIssues(input.issues);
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
    nodes: placeComponents(roots, neighbors, children),
    edges: [
      ...edges,
      ...external,
      ...similarityEdges(roots, parents, neighbors, vectors),
    ],
  };
}
