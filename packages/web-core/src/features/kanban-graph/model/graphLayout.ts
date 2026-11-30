import { lineageLayout } from './lineageLayout';
import { prepareExploration } from './graphExploration';
import type { GraphLayout, GraphLayoutRequest } from './types';

export function createGraphLayout({
  input,
  lineageTimeZone,
}: GraphLayoutRequest): GraphLayout {
  return {
    ...lineageLayout(input, lineageTimeZone),
    exploration: prepareExploration(input),
  };
}
