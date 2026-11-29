import type {
  KanbanGraphInput,
  KanbanGraphIssue,
  KanbanGraphRelationship,
} from 'shared/types';

export const GRAPH_NODE_WIDTH = 184;
export const GRAPH_NODE_HEIGHT = 52;

export type GraphMode = 'semantic' | 'lineage';

export type GraphIssue = KanbanGraphIssue;
export type GraphRelationship = KanbanGraphRelationship;
export type GraphInput = KanbanGraphInput;

export interface GraphEndpoints {
  source: string;
  target: string;
}

export interface GraphNode {
  id: string;
  // Positions are the top-left corners of the cards.
  x: number;
  y: number;
}

export interface GraphEdge extends GraphEndpoints {
  kind: GraphRelationship['kind'] | 'parent' | 'similarity';
  distance?: number;
  origins?: GraphEndpoints[];
}

export interface GraphLayout {
  nodes: GraphNode[];
  edges: GraphEdge[];
  indexedIds: string[];
}

export interface GraphLayoutRequest {
  mode: GraphMode;
  input: GraphInput;
}

export type GraphLayoutResponse = { layout: GraphLayout } | { error: string };

export function compareIds(a: string, b: string) {
  if (a === b) {
    return 0;
  }
  return a < b ? -1 : 1;
}
