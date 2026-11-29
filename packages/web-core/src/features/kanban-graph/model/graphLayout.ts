import { decodeGraphVectors } from './graphVectors';
import { lineageLayout } from './lineageLayout';
import { semanticLayout } from './semanticLayout';
import type { GraphLayout, GraphLayoutRequest } from './types';

export function createGraphLayout({
  input,
  mode,
  experiment,
  lineageTimeZone,
}: GraphLayoutRequest): GraphLayout {
  const vectors = decodeGraphVectors(input);
  const indexedIds = [...vectors.keys()];
  const layout =
    mode === 'semantic'
      ? { ...semanticLayout(vectors, experiment), edges: [] }
      : lineageLayout(input, vectors, lineageTimeZone);
  return { ...layout, indexedIds };
}
