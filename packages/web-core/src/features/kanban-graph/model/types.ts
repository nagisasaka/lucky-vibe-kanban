import type {
  CodeHistoryEvidence,
  KanbanGraphInput,
  KanbanGraphIssue,
  KanbanGraphRelationship,
} from 'shared/types';

export const GRAPH_NODE_WIDTH = 220;
export const GRAPH_NODE_HEIGHT = 94;
const GRAPH_CARD_GAP = 64;
export const GRAPH_ROW_HEIGHT = GRAPH_NODE_HEIGHT + GRAPH_CARD_GAP;
export const LINEAGE_COLUMN_WIDTH = GRAPH_NODE_WIDTH + GRAPH_CARD_GAP;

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

export interface CodeEdgeStyle {
  kind: 'blame' | 'overlap' | 'path';
  baseWidth?: number;
  arrowStart: boolean;
  arrowEnd: boolean;
}

export interface GraphEdge extends GraphEndpoints {
  kind: GraphRelationship['kind'] | 'parent' | 'code';
  codeReasons?: readonly string[];
  codeEvidence?: readonly CodeHistoryEvidence[];
  codeStyle?: CodeEdgeStyle;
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
  timeline?: { timeZone: string; columns: LineageDateColumn[] };
  exploration: GraphExploration;
}

export type GraphExploration = Record<string, readonly string[]>;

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
