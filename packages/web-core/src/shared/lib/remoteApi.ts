import type {
  CreateIssueRequest,
  CreateTagRequest,
  Issue,
  IssueTag,
  Tag,
  UpdateIssueRequest,
  UpdateProjectRequest,
  UpdateProjectStatusRequest,
} from 'shared/remote-types';
import { makeLocalApiRequest } from '@/shared/lib/localApiTransport';

export function isLocalRemoteApiEnabled(): boolean {
  return true;
}
export const makeRequest = (
  path: string,
  options: RequestInit = {}
): Promise<Response> => {
  const headers = new Headers(options.headers);
  if (!headers.has('Content-Type'))
    headers.set('Content-Type', 'application/json');
  return makeLocalApiRequest(`/api/local/${path.replace(/^\/+/, '')}`, {
    ...options,
    headers,
    hostScope: 'none',
  });
};

export async function addIssueTag(
  issueId: string,
  tagId: string
): Promise<void> {
  const response = await makeRequest('/v1/issue_tags', {
    method: 'POST',
    body: JSON.stringify({ issue_id: issueId, tag_id: tagId }),
  });
  const result = (await response.json().catch(() => null)) as {
    data?: IssueTag;
    message?: string;
  } | null;
  if (
    !response.ok ||
    !result?.data?.id ||
    result.data.issue_id !== issueId ||
    result.data.tag_id !== tagId
  ) {
    throw new Error(
      result?.message || `Tag attachment failed (${response.status})`
    );
  }
}

export async function createProjectIssue(
  data: CreateIssueRequest
): Promise<Issue> {
  const response = await makeRequest('/v1/issues', {
    method: 'POST',
    body: JSON.stringify(data),
  });
  const result = (await response.json().catch(() => null)) as {
    data?: Issue;
    message?: string;
  } | null;
  if (
    !response.ok ||
    !result?.data?.id ||
    !result.data.simple_id ||
    result.data.project_id !== data.project_id
  ) {
    throw new Error(
      result?.message || `Issue request failed (${response.status})`
    );
  }
  return result.data;
}

export async function createProjectTag(data: CreateTagRequest): Promise<Tag> {
  const response = await makeRequest('/v1/tags', {
    method: 'POST',
    body: JSON.stringify(data),
  });
  const result = (await response.json().catch(() => null)) as {
    data?: Tag;
    message?: string;
  } | null;
  if (
    !response.ok ||
    !result?.data?.id ||
    result.data.project_id !== data.project_id
  ) {
    throw new Error(
      result?.message || `Tag request failed (${response.status})`
    );
  }
  return result.data;
}

export interface BulkUpdateIssueItem {
  id: string;
  expected_sort_order?: number;
  changes: Partial<UpdateIssueRequest>;
}

export interface BulkUpdateProjectItem {
  id: string;
  changes: Partial<UpdateProjectRequest>;
}

export async function bulkUpdateProjects(
  updates: BulkUpdateProjectItem[]
): Promise<void> {
  const response = await makeRequest('/v1/projects/bulk', {
    method: 'POST',
    body: JSON.stringify({
      updates: updates.map((u) => ({ id: u.id, ...u.changes })),
    }),
  });
  if (!response.ok) {
    const error = await response.json();
    throw new Error(error.message || 'Failed to bulk update projects');
  }
}

export async function bulkUpdateIssues(
  updates: BulkUpdateIssueItem[],
  signal?: AbortSignal
): Promise<void> {
  const response = await makeRequest('/v1/issues/bulk', {
    method: 'POST',
    signal,
    body: JSON.stringify({
      updates: updates.map((u) => ({
        id: u.id,
        expected_sort_order: u.expected_sort_order,
        ...u.changes,
      })),
    }),
  });
  if (!response.ok) {
    const error = await response.json();
    throw new Error(error.message || 'Failed to bulk update issues');
  }
}

export interface BulkUpdateProjectStatusItem {
  id: string;
  changes: Partial<UpdateProjectStatusRequest>;
}

export async function bulkUpdateProjectStatuses(
  updates: BulkUpdateProjectStatusItem[]
): Promise<void> {
  const response = await makeRequest('/v1/project_statuses/bulk', {
    method: 'POST',
    body: JSON.stringify({
      updates: updates.map((u) => ({ id: u.id, ...u.changes })),
    }),
  });
  if (!response.ok) {
    const error = await response.json();
    throw new Error(error.message || 'Failed to bulk update project statuses');
  }
}

export async function getIssueDetail(
  issueId: string,
  signal?: AbortSignal
): Promise<Issue> {
  const response = await makeRequest(
    `/v1/issues/${encodeURIComponent(issueId)}`,
    {
      signal,
    }
  );
  if (!response.ok) {
    throw new Error(`Failed to load issue (${response.status})`);
  }
  const result = (await response.json()) as { issue: Issue };
  return result.issue;
}
