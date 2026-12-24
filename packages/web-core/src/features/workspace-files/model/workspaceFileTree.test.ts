import { describe, expect, it } from 'vitest';
import type {
  WorkspaceFileEntry,
  WorkspaceFileDirectoryResponse,
} from 'shared/types';
import type { ProjectFileRepo } from '@/shared/lib/projectUtilitiesApi';
import {
  filterWorkspaceFileRepos,
  mapWorkspaceFileEntries,
  filterWorkspaceFileNodes,
  getExpandedWorkspaceFileFolderKeysForSearch,
  getWorkspaceFileNodeId,
  mapWorkspaceFileRepos,
} from './workspaceFileTree';

function entry(
  path: string,
  kind: WorkspaceFileEntry['kind']
): WorkspaceFileEntry {
  return {
    workspace_id: 'workspace-1',
    path,
    name: path.split('/').pop() ?? path,
    kind,
    size_bytes: kind === 'file' ? 12n : null,
    modified_at: null,
    mime_type: kind === 'file' ? 'text/plain' : null,
    is_binary: kind === 'file' ? false : null,
  };
}

function repo(repoId: string, entries: WorkspaceFileEntry[]): ProjectFileRepo {
  return {
    repo_id: repoId,
    repo_name: repoId === 'repo-1' ? 'api' : 'web',
    repo_display_name: repoId === 'repo-1' ? 'API' : 'Web',
    entries,
    truncated: false,
  };
}

describe('workspace file tree mapping', () => {
  it('distinguishes common files and matches in loaded folders by full path', () => {
    const paths = ['.lvk', '.lvk/local', 'one', 'two'];
    const roots = [
      entry('note.md', 'file'),
      ...paths
        .filter((p) => !p.includes('/'))
        .map((p) => entry(p, 'directory')),
    ];
    const loaded = new Map(
      paths.map((path) => [
        path,
        {
          workspace_id: 'workspace-1',
          path,
          truncated: false,
          entries:
            path === '.lvk'
              ? [entry('.lvk/local', 'directory')]
              : [entry(path + '/note.md', 'file')],
        },
      ])
    );
    const nodes = mapWorkspaceFileEntries(roots, loaded);
    expect(filterWorkspaceFileNodes(nodes, 'note.md').map((n) => n.id)).toEqual(
      ['.lvk', 'one', 'two', 'note.md']
    );
    expect(
      filterWorkspaceFileNodes(nodes, 'two/note.md').map((n) => n.id)
    ).toEqual(['two']);
    expect(
      getExpandedWorkspaceFileFolderKeysForSearch(nodes, 'note.md')
    ).toEqual(new Set(paths));
    expect(
      getExpandedWorkspaceFileFolderKeysForSearch(nodes, 'one/note.md')
    ).toEqual(new Set(['one']));
    expect(
      filterWorkspaceFileNodes(mapWorkspaceFileEntries(roots), 'one/note.md')
    ).toEqual([]);
  });

  it('preserves repo boundaries and selected node identities', () => {
    const repos = mapWorkspaceFileRepos([
      repo('repo-1', [entry('src', 'directory')]),
      repo('repo-2', [entry('src', 'directory')]),
    ]);

    expect(repos.map((item) => item.repoId)).toEqual(['repo-1', 'repo-2']);
    expect(repos[0].children[0].id).toBe(
      getWorkspaceFileNodeId('repo-1', 'src')
    );
    expect(repos[1].children[0].id).toBe(
      getWorkspaceFileNodeId('repo-2', 'src')
    );
    expect(repos[0].children[0].id).not.toBe(repos[1].children[0].id);
  });

  it('attaches lazy-loaded directory children by repo and path', () => {
    const directoryEntries = new Map<string, WorkspaceFileDirectoryResponse>([
      [
        getWorkspaceFileNodeId('repo-1', 'src'),
        {
          workspace_id: 'workspace-1',
          path: 'src',
          truncated: false,
          entries: [entry('src/main.rs', 'file')],
        },
      ],
    ]);

    const repos = mapWorkspaceFileRepos(
      [repo('repo-1', [entry('src', 'directory')])],
      directoryEntries
    );

    expect(repos[0].children[0].hasLoadedChildren).toBe(true);
    expect(repos[0].children[0].children?.[0]).toMatchObject({
      repoId: 'repo-1',
      path: 'src/main.rs',
      type: 'file',
    });
  });

  it('filters files without mixing matches across repos', () => {
    const repos = mapWorkspaceFileRepos([
      repo('repo-1', [entry('server.rs', 'file')]),
      repo('repo-2', [entry('client.tsx', 'file')]),
    ]);

    const filtered = filterWorkspaceFileRepos(repos, 'client');

    expect(filtered).toHaveLength(1);
    expect(filtered[0].repoId).toBe('repo-2');
    expect(filtered[0].children[0].path).toBe('client.tsx');
  });
});
