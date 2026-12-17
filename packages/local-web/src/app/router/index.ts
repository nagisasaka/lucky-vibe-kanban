import {
  createRouter,
  defaultParseSearch,
  defaultStringifySearch,
} from '@tanstack/react-router';
import { routeTree } from '@web/routeTree.gen';
import { routeLoadOptions } from '@/shared/components/RouteLoadState';
import { publicRouterBasepath } from './publicBasepath';

// These MCP link fields are literal strings, even when they look like JSON
// (for example SHA prefix 1e2). Keep both directions of the URL codec symmetric.
const literalFields = ['commit_sha', 'changed_path'] as const;

export const router = createRouter({
  routeTree,
  parseSearch(raw) {
    const search = defaultParseSearch(raw) as Record<string, unknown>;
    const params = new URLSearchParams(raw);
    for (const field of literalFields) {
      const values = params.getAll(field);
      if (values.length === 1) search[field] = values[0];
    }
    return search;
  },
  stringifySearch(search) {
    const encoded = defaultStringifySearch(search);
    if (!literalFields.some((key) => typeof search[key] === 'string'))
      return encoded;
    const params = new URLSearchParams(encoded);
    for (const field of literalFields) {
      if (typeof search[field] === 'string') params.set(field, search[field]);
    }
    return '?' + params.toString();
  },
  basepath: publicRouterBasepath(),
  ...routeLoadOptions,
});

declare module '@tanstack/react-router' {
  interface Register {
    router: typeof router;
  }
}
