import type { CodeHistoryEvidence, KanbanGraphInput } from 'shared/types';
import { ApiError } from '@/shared/lib/api';
import { makeLocalApiRequest } from '@/shared/lib/localApiTransport';
import type { GraphEdge } from './types';

export interface GraphConsultationCapture {
  issue_ids: string[];
  origin: 'relationships' | 'ai-selection' | 'filters' | 'population';
  heading: string;
  anchor: string | null;
  focus: string | null;
  conditions: Record<string, string>;
  relationships: Array<{
    source: string;
    target: string;
    kind: string;
    evidence?: readonly CodeHistoryEvidence[];
  }>;
  graph_revision: string;
  code_history_state: string;
  code_history_revision: string;
}

export function captureGraphRelations(
  input: KanbanGraphInput,
  code: readonly GraphEdge[],
  visible: ReadonlySet<string>
): GraphConsultationCapture['relationships'] {
  return [
    ...input.issues.flatMap(({ id, parent_issue_id }) =>
      parent_issue_id
        ? [{ source: parent_issue_id, target: id, kind: 'parent' }]
        : []
    ),
    ...input.relationships,
    ...code.map(({ source, target, codeEvidence }) => ({
      source,
      target,
      kind: 'code',
      evidence: codeEvidence,
    })),
  ].filter(({ source, target }) => visible.has(source) && visible.has(target));
}

async function request<T>(
  projectId: string,
  options?: RequestInit
): Promise<T> {
  const response = await makeLocalApiRequest(
    `/api/projects/${encodeURIComponent(projectId)}/graph-consultation`,
    options
  );
  const body = await response.json().catch(() => undefined);
  if (!response.ok || !body?.success) {
    throw new ApiError(
      body?.message || body?.error_data?.message || `HTTP ${response.status}`,
      response.status,
      response,
      body?.error_data
    );
  }
  return body.data;
}

export function findGraphConsultation(projectId: string, signal?: AbortSignal) {
  return request<{ workspace_id: string | null }>(projectId, { signal });
}

export function prepareGraphConsultation(
  projectId: string,
  capture: GraphConsultationCapture,
  workspaceId?: string
) {
  return request<{ workspace_id: string; graph_snapshot_id: string }>(
    projectId,
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ capture, workspace_id: workspaceId }),
    }
  );
}

export function localIssueReference(
  href: string,
  origin: string,
  projectId: string
) {
  let url: URL;
  try {
    url = new URL(href, origin);
  } catch {
    return undefined;
  }
  if (url.origin !== origin) return undefined;
  const root = `/projects/${projectId}/issues/`;
  if (!url.pathname.startsWith(root)) return undefined;
  const id = url.pathname.slice(root.length);
  return /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(id)
    ? id.toLowerCase()
    : undefined;
}
