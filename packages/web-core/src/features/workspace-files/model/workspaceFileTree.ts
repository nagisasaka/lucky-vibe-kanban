import type {
  WorkspaceFileEntry,
  WorkspaceFileDirectoryResponse,
} from 'shared/types';
import type { ProjectFileRepo } from '@/shared/lib/projectUtilitiesApi';
import type { WorkspaceFileRepoTree, WorkspaceFileTreeNode } from './types';
import { normalizeWorkspaceFilePath } from './previewTarget';

export function getWorkspaceFileNodeId(
  repoId: string | undefined,
  path: string
): string {
  const normalized = normalizeWorkspaceFilePath(path);
  return repoId ? `${repoId}:${normalized}` : normalized;
}

type Directories = Map<string, WorkspaceFileDirectoryResponse>;

export function mapWorkspaceFileRepos(
  repos: ProjectFileRepo[],
  directories: Directories = new Map()
): WorkspaceFileRepoTree[] {
  return repos.map((repo) => ({
    repoId: repo.repo_id,
    repoName: repo.repo_name,
    repoDisplayName: repo.repo_display_name || repo.repo_name,
    children: mapWorkspaceFileEntries(repo.entries, directories, repo.repo_id),
    truncated: repo.truncated,
  }));
}

export function mapWorkspaceFileEntries(
  entries: WorkspaceFileEntry[],
  directories: Directories = new Map(),
  repoId?: string
): WorkspaceFileTreeNode[] {
  return sortWorkspaceFileNodes(
    entries.map((entry) => {
      const path = normalizeWorkspaceFilePath(entry.path);
      const id = getWorkspaceFileNodeId(repoId, path);
      const loaded = directories.get(id);
      return {
        id,
        repoId,
        name: entry.name,
        path,
        type: entry.kind === 'directory' ? 'folder' : 'file',
        entry,
        children: loaded
          ? mapWorkspaceFileEntries(loaded.entries, directories, repoId)
          : undefined,
        hasLoadedChildren: !!loaded,
        truncated: loaded?.truncated,
      };
    })
  );
}

export function filterWorkspaceFileRepos(
  repos: WorkspaceFileRepoTree[],
  searchQuery: string
): WorkspaceFileRepoTree[] {
  const query = searchQuery.trim().toLowerCase();
  if (!query) return repos;

  return repos
    .map((repo) => {
      const children = filterWorkspaceFileNodes(repo.children, query);
      const repoMatches =
        repo.repoDisplayName.toLowerCase().includes(query) ||
        repo.repoName.toLowerCase().includes(query);

      if (!repoMatches && children.length === 0) return null;

      return {
        ...repo,
        children: repoMatches ? repo.children : children,
      };
    })
    .filter((repo): repo is WorkspaceFileRepoTree => repo !== null);
}

export function getExpandedWorkspaceFileFolderKeysForSearch(
  nodes: WorkspaceFileTreeNode[],
  searchQuery: string
): Set<string> {
  const query = searchQuery.trim().toLowerCase();
  const keys = new Set<string>();
  if (!query) return keys;

  const visit = (node: WorkspaceFileTreeNode, parents: string[]) => {
    const matches =
      node.name.toLowerCase().includes(query) ||
      node.path.toLowerCase().includes(query);
    if (node.type === 'file' && matches) {
      parents.forEach((key) => keys.add(key));
    }

    node.children?.forEach((child) =>
      visit(child, node.type === 'folder' ? [...parents, node.id] : parents)
    );
  };

  nodes.forEach((node) => visit(node, []));
  return keys;
}

export function filterWorkspaceFileNodes(
  nodes: WorkspaceFileTreeNode[],
  query: string
): WorkspaceFileTreeNode[] {
  return nodes
    .map((node) => {
      const selfMatches =
        node.name.toLowerCase().includes(query) ||
        node.path.toLowerCase().includes(query);

      if (node.type === 'folder') {
        const children = node.children
          ? filterWorkspaceFileNodes(node.children, query)
          : [];

        if (selfMatches) return node;
        if (children.length > 0) return { ...node, children };
        return null;
      }

      return selfMatches ? node : null;
    })
    .filter((node): node is WorkspaceFileTreeNode => node !== null);
}

function sortWorkspaceFileNodes(
  nodes: WorkspaceFileTreeNode[]
): WorkspaceFileTreeNode[] {
  return [...nodes].sort((left, right) => {
    if (left.type !== right.type) {
      return left.type === 'folder' ? -1 : 1;
    }

    return left.name.localeCompare(right.name);
  });
}
