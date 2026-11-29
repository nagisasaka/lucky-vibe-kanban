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

export interface SemanticParameters {
  nNeighbors: number;
  minDist: number;
}

// umap-js 1.4 defaults include spread=1.
export const DEFAULT_SEMANTIC_PARAMETERS: SemanticParameters = {
  nNeighbors: 15,
  minDist: 0.1,
};
export const MIN_SEMANTIC_NEIGHBORS = 2;
export const MAX_SEMANTIC_MIN_DIST = 1;

export interface GraphLayout {
  nodes: GraphNode[];
  edges: GraphEdge[];
  indexedIds: string[];
  projection?: { points: GraphNode[]; applied: SemanticParameters };
}

export interface GraphLayoutRequest {
  mode: GraphMode;
  input: GraphInput;
  experiment?: SemanticParameters;
}

export type GraphLayoutResponse = { layout: GraphLayout } | { error: string };

export function compareIds(a: string, b: string) {
  if (a === b) {
    return 0;
  }
  return a < b ? -1 : 1;
}
