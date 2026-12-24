import { useQueries, useQuery } from '@tanstack/react-query';
import { useMemo, useState } from 'react';
import { workspacesApi } from '@/shared/lib/api';
import { useFileApi } from './FileApiProvider';
import { useHostId } from '@/shared/providers/HostIdProvider';
import type { WorkspaceFileDirectoryResponse } from 'shared/types';
import { workspaceFileKeys } from './workspaceFileKeys';
import {
  getWorkspaceFileNodeId,
  mapWorkspaceFileEntries,
  mapWorkspaceFileRepos,
} from './workspaceFileTree';

type Folder = { repoId?: string; path: string };

export function useWorkspaceFileTree(workspaceId: string) {
  const hostId = useHostId();
  const project = useFileApi();
  const [opened, setOpened] = useState(new Map<string, Folder>());
  const root = useQuery({
    queryKey: workspaceFileKeys.tree(workspaceId, hostId, !!project),
    queryFn: async () =>
      project ? project.tree() : workspacesApi.files.directory(workspaceId),
  });

  // Keep the former initial search depth: load each worktree's immediate
  // children even when collapsed. Deeper folders load only on first expansion.
  const folders = new Map(opened);
  const directory = root.data && 'entries' in root.data ? root.data : undefined;
  for (const entry of directory?.entries ?? []) {
    if (entry.kind === 'directory' && entry.path !== '.lvk') {
      folders.set(entry.path, { path: entry.path });
    }
  }
  const paths = [...folders];
  const queries = useQueries({
    queries: paths.map(([, { repoId, path }]) => ({
      queryKey: workspaceFileKeys.directory(workspaceId, repoId, path, hostId),
      queryFn: () =>
        project
          ? project.directory(repoId!, path)
          : workspacesApi.files.directory(workspaceId, path),
    })),
    combine: (results) =>
      results.map(({ data, isLoading, isFetching, error, refetch }, i) => ({
        key: paths[i][0],
        data,
        isLoading,
        isFetching,
        error,
        refetch,
      })),
  });
  const tree = useMemo(() => {
    const directories = new Map<string, WorkspaceFileDirectoryResponse>();
    const loadingDirectoryKeys = new Set<string>();
    const directoryErrors = new Map<string, Error>();
    for (const { key, data, isLoading, error } of queries) {
      if (data) directories.set(key, data);
      if (isLoading) loadingDirectoryKeys.add(key);
      if (error) directoryErrors.set(key, error);
    }
    return {
      repos:
        root.data && 'repos' in root.data
          ? mapWorkspaceFileRepos(root.data.repos, directories)
          : [],
      nodes: mapWorkspaceFileEntries(directory?.entries ?? [], directories),
      loadingDirectoryKeys,
      directoryErrors,
    };
  }, [queries, root.data, directory]);

  function loadDirectory(repoId: string | undefined, path: string) {
    const key = getWorkspaceFileNodeId(repoId, path);
    if (!folders.has(key)) {
      setOpened((prev) => new Map(prev).set(key, { repoId, path }));
    } else if (tree.directoryErrors.has(key)) {
      void queries.find((q) => q.key === key)?.refetch();
    }
  }

  return {
    ...tree,
    grouped: !!project,
    truncated: directory?.truncated,
    isLoading: root.isLoading,
    isFetching: root.isFetching || queries.some((q) => q.isFetching),
    error: root.error,
    refetch: () =>
      Promise.all([root.refetch(), ...queries.map((q) => q.refetch())]),
    loadDirectory,
  };
}
