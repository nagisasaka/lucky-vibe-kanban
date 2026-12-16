import { z } from 'zod';
import type {
  ManifestItem,
  ManifestKey,
  ManifestPage,
  ManifestQuery,
} from 'shared/types';
import { makeLocalApiRequest } from '@/shared/lib/localApiTransport';
import { handleApiResponse } from '@/shared/lib/api';

export type Filters = ManifestQuery & { manifests?: ManifestKey[] };
export type Detail = Extract<ManifestItem, { goal: string }>;

export const identity = (m: ManifestKey) => m.repository_id + '.' + m.event_id;
const uuid = z
  .string()
  .regex(/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i)
  .transform((s) => s.toLowerCase());
const pair = z
  .string()
  .transform((s) => s.split('.'))
  .pipe(z.tuple([uuid, uuid]))
  .transform(([repository_id, event_id]) => ({ repository_id, event_id }));
const ids = z.string().transform((s) => s.split(','));
const timestamp = z.string().datetime({ offset: true });
const schema = z
  .object({
    manifests: ids.pipe(z.array(pair)).optional(),
    issues: ids.pipe(z.array(z.string().min(1))).optional(),
    repository_id: uuid.optional(),
    workspace_id: uuid.optional(),
    changed_path: z.string().min(1).optional(),
    commit_sha: z
      .string()
      .regex(/^[0-9a-f]+$/i)
      .optional(),
    since: timestamp.optional(),
    until: timestamp.optional(),
    keywords: z.array(z.string().min(1)).nonempty().optional(),
    operator: z.enum(['and', 'or']).optional(),
    selected: pair.optional(),
    tab: z.enum(['diff', 'content']).optional(),
  })
  .strict();

export function parseHistory(
  search: Record<string, unknown>,
  searchStr: string
) {
  // The router parses JSON-like URL values, including all-digit SHA prefixes.
  const raw = new URLSearchParams(searchStr);
  const input = { ...search };
  for (const key of ['commit_sha', 'changed_path']) {
    if (raw.has(key) && typeof input[key] !== 'string')
      input[key] = raw.get(key);
  }
  const result = schema.safeParse(input);
  if (!result.success) return null;
  const { issues, selected, tab, ...values } = result.data;
  const filters: Filters = { ...values, issue_ids: issues };
  if (
    selected &&
    filters.manifests &&
    !filters.manifests.some((m) => identity(m) === identity(selected))
  )
    return null;
  return { filters, selected, tab };
}

export function historySearch(
  { issue_ids, manifests, ...values }: Filters,
  selected?: ManifestKey,
  diff = false
) {
  return {
    ...values,
    issues: issue_ids?.join(','),
    manifests: manifests?.map(identity).join(','),
    selected: selected && identity(selected),
    tab: diff ? 'diff' : undefined,
  };
}

export async function post<T>(
  path: string,
  body: unknown,
  signal: AbortSignal
) {
  return handleApiResponse<T>(
    await makeLocalApiRequest(path, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
      signal,
      cache: 'no-store',
    })
  );
}

export function fetchHistory(
  project: string,
  query: Filters & { issues_only?: boolean },
  signal: AbortSignal
) {
  return post<ManifestPage>(
    `/api/projects/${project}/change-manifests/search`,
    query,
    signal
  );
}
