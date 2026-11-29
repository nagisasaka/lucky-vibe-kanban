import type {
  KanbanGraphInput,
  KanbanGraphIssue,
  KanbanGraphRelationship,
} from 'shared/types';

export const GRAPH_NODE_WIDTH = 220;
export const GRAPH_NODE_HEIGHT = 94;
export const GRAPH_ROW_HEIGHT = GRAPH_NODE_HEIGHT + 18;

export const LINEAGE_COLUMN_WIDTH = GRAPH_NODE_WIDTH + 64;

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

export interface LineageDateColumn {
  day: string | null;
  time: number | null;
  x: number;
}

export interface GraphLayout {
  nodes: GraphNode[];
  edges: GraphEdge[];
  indexedIds: string[];
  timeline?: { timeZone: string; columns: LineageDateColumn[] };
  exploration: GraphExploration;
}

export interface GraphExploration {
  direct: Record<string, string[]>;
  issues: { id: string; time: number; vector?: number[] }[];
}

export interface GraphLayoutRequest {
  input: GraphInput;
  lineageTimeZone?: string;
}

export type GraphLayoutResponse = { layout: GraphLayout } | { error: string };

export function compareIds(a: string, b: string) {
  if (a === b) {
    return 0;
  }
  return a < b ? -1 : 1;
}
