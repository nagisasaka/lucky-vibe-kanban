import { decodeGraphVectors } from './graphVectors';
import { lineageLayout } from './lineageLayout';
import { prepareExploration } from './graphExploration';
import type { GraphLayout, GraphLayoutRequest } from './types';

export function createGraphLayout({
  input,
  lineageTimeZone,
}: GraphLayoutRequest): GraphLayout {
  const vectors = decodeGraphVectors(input);
  return {
    ...lineageLayout(input, vectors, lineageTimeZone),
    indexedIds: [...vectors.keys()],
    exploration: prepareExploration(input, vectors),
  };
}
