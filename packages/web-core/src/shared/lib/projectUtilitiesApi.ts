import { makeLocalApiRequest } from './localApiTransport';
import type {
  WorkspaceFileContent,
  WorkspaceFileDirectoryResponse,
  WorkspaceFileEntry,
} from 'shared/types';
export async function readUtility<T>(url: string): Promise<T> {
  const response = await makeLocalApiRequest(url, {
    cache: 'no-store',
    signal: AbortSignal.timeout(15000),
  });
  if (!response.ok) throw new Error('Utility unavailable');
  const body = await response.json();
  if (!body.success) throw new Error(body.message ?? 'Utility unavailable');
  return body.data as T;
}
export interface MainRepo {
  id: string;
  name: string;
  path: string;
  wiki_enabled: boolean | null;
}
export interface ProjectFileRepo {
  repo_id: string;
  repo_name: string;
  repo_display_name: string;
  entries: WorkspaceFileEntry[];
  truncated: boolean;
}

export function projectUtilitiesApi(projectId: string) {
  const url = (kind: string, repoId: string, path: string) =>
    `/api/projects/${projectId}/utilities/${kind}?${new URLSearchParams({ repo_id: repoId, path })}`;
  return {
    tree: () =>
      readUtility<{ repos: ProjectFileRepo[] }>(
        `/api/projects/${projectId}/utilities/tree`
      ),
    directory: (repoId: string, path: string) =>
      readUtility<WorkspaceFileDirectoryResponse>(
        url('directory', repoId, path)
      ),
    content: (repoId: string, path: string) =>
      readUtility<WorkspaceFileContent & { repo_name: string }>(
        url('content', repoId, path)
      ),
  };
}
