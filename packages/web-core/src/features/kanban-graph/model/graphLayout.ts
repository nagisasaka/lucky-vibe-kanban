import { decodeGraphVectors } from './graphVectors';
import { lineageLayout } from './lineageLayout';
import { semanticNodes } from './semanticLayout';
import type { GraphLayout, GraphLayoutRequest } from './types';

export function createGraphLayout({
  input,
  mode,
}: GraphLayoutRequest): GraphLayout {
  const vectors = decodeGraphVectors(input);
  const indexedIds = [...vectors.keys()];
  const layout =
    mode === 'semantic'
      ? { nodes: semanticNodes(vectors), edges: [] }
      : lineageLayout(input, vectors);
  return { ...layout, indexedIds };
}
