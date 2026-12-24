import type {
  WorkspaceFileContent,
  WorkspaceFileDirectoryResponse,
  WorkspaceFileEntry,
} from 'shared/types';

export type {
  WorkspaceFileContent,
  WorkspaceFileDirectoryResponse,
  WorkspaceFileEntry,
};

export type WorkspaceFilePreviewSource =
  | 'file-tree'
  | 'chat'
  | 'diff'
  | 'artifact';

export interface WorkspaceFilePreviewTarget {
  workspaceId: string;
  repoId?: string;
  path: string;
  source: WorkspaceFilePreviewSource;
  sessionId?: string;
  line?: number;
}

export type WorkspaceFileViewKind =
  | 'code'
  | 'text'
  | 'markdown'
  | 'image'
  | 'unsupported';

export interface WorkspaceFileDisplayInfo {
  viewKind: WorkspaceFileViewKind;
  language: string | null;
  label: string;
  isPreviewable: boolean;
}

export interface WorkspaceFileTreeNode {
  id: string;
  repoId?: string;
  name: string;
  path: string;
  type: 'file' | 'folder';
  entry: WorkspaceFileEntry;
  children?: WorkspaceFileTreeNode[];
  hasLoadedChildren?: boolean;
  truncated?: boolean;
}

export interface WorkspaceFileRepoTree {
  repoId: string;
  repoName: string;
  repoDisplayName: string;
  children: WorkspaceFileTreeNode[];
  truncated: boolean;
}
