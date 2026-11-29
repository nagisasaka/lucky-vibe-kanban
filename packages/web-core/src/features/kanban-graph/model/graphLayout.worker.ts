import { createGraphLayout } from './graphLayout';
import type { GraphLayoutRequest, GraphLayoutResponse } from './types';

self.onmessage = ({ data }: MessageEvent<GraphLayoutRequest>) => {
  let response: GraphLayoutResponse;
  try {
    response = { layout: createGraphLayout(data) };
  } catch (error) {
    response = {
      error: error instanceof Error ? error.message : String(error),
    };
  }
  self.postMessage(response);
};
