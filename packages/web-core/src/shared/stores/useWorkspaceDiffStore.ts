import { create } from 'zustand';
import type { Diff, UnifiedPrComment } from 'shared/types';
import type { NormalizedGitHubComment } from '@/shared/hooks/useWorkspaceContext';

// ---------------------------------------------------------------------------
// Zustand store for workspace diff data (diffs, stats, GitHub comments).
// Populated by WorkspaceProvider via setWorkspaceDiffData(); consumers can
// subscribe to individual slices with the exported atomic selectors below.
// ---------------------------------------------------------------------------

const EMPTY_DIFFS: Diff[] = [];
const EMPTY_DIFF_PATHS: Set<string> = new Set();
const EMPTY_COMMENTS: UnifiedPrComment[] = [];
const EMPTY_NORMALIZED: NormalizedGitHubComment[] = [];
const EMPTY_FILES: string[] = [];

const noopGetCommentsForFile = () => EMPTY_NORMALIZED;
const noopGetCommentCountForFile = () => 0;
const noopGetFilesWithComments = () => EMPTY_FILES;
const noopGetFirstCommentLine = () => null;
const noopSetShowGitHubComments = () => {};

// ---------------------------------------------------------------------------
// State shape
// ---------------------------------------------------------------------------

interface WorkspaceDiffData {
  diffError: string | null;
  isDiffInitialized: boolean;
  diffs: Diff[];
  diffPaths: Set<string>;
  refreshDiff: () => void;
  includesCommittedSnapshot: boolean;
  gitHubComments: UnifiedPrComment[];
  isGitHubCommentsLoading: boolean;
  showGitHubComments: boolean;
  setShowGitHubComments: (show: boolean) => void;
  getGitHubCommentsForFile: (filePath: string) => NormalizedGitHubComment[];
  getGitHubCommentCountForFile: (filePath: string) => number;
  getFilesWithGitHubComments: () => string[];
  getFirstCommentLineForFile: (filePath: string) => number | null;
}

interface WorkspaceDiffState extends WorkspaceDiffData {
  visibleChangesWorkspaceId: string | null;
  setVisibleChangesWorkspace: (id: string, visible: boolean) => void;
  /** Batch-update all diff data fields. Called by WorkspaceProvider. */
  setWorkspaceDiffData: (data: WorkspaceDiffData) => void;
  /** Reset to defaults. Called on workspace switch / unmount. */
  clearWorkspaceDiffData: () => void;
}

const DEFAULT_DATA: WorkspaceDiffData = {
  diffError: null,
  isDiffInitialized: false,
  diffs: EMPTY_DIFFS,
  diffPaths: EMPTY_DIFF_PATHS,
  refreshDiff: () => {},
  includesCommittedSnapshot: false,
  gitHubComments: EMPTY_COMMENTS,
  isGitHubCommentsLoading: false,
  showGitHubComments: false,
  setShowGitHubComments: noopSetShowGitHubComments,
  getGitHubCommentsForFile: noopGetCommentsForFile,
  getGitHubCommentCountForFile: noopGetCommentCountForFile,
  getFilesWithGitHubComments: noopGetFilesWithComments,
  getFirstCommentLineForFile: noopGetFirstCommentLine,
};

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

export const useWorkspaceDiffStore = create<WorkspaceDiffState>()((set) => ({
  ...DEFAULT_DATA,
  visibleChangesWorkspaceId: null,
  setVisibleChangesWorkspace: (id, visible) =>
    set((state) => {
      if (visible) return { visibleChangesWorkspaceId: id };
      return state.visibleChangesWorkspaceId === id
        ? { visibleChangesWorkspaceId: null }
        : state;
    }),

  setWorkspaceDiffData: (data) => set(data),

  clearWorkspaceDiffData: () => set(DEFAULT_DATA),
}));

// ---------------------------------------------------------------------------
// Atomic selectors — each subscribes to a single field to minimise rerenders
// ---------------------------------------------------------------------------

export const useDiffs = () => useWorkspaceDiffStore((s) => s.diffs);
export const useDiffError = () => useWorkspaceDiffStore((s) => s.diffError);
export const useIsDiffInitialized = () =>
  useWorkspaceDiffStore((s) => s.isDiffInitialized);

export const useDiffPaths = () => useWorkspaceDiffStore((s) => s.diffPaths);

export const useRefreshDiff = () => useWorkspaceDiffStore((s) => s.refreshDiff);
export const useIncludesCommittedSnapshot = () =>
  useWorkspaceDiffStore((s) => s.includesCommittedSnapshot);

export const useStoreDiffGitHubComments = () =>
  useWorkspaceDiffStore((s) => s.gitHubComments);

export const useIsGitHubCommentsLoading = () =>
  useWorkspaceDiffStore((s) => s.isGitHubCommentsLoading);

export const useShowGitHubComments = () =>
  useWorkspaceDiffStore((s) => s.showGitHubComments);

export const useSetShowGitHubComments = () =>
  useWorkspaceDiffStore((s) => s.setShowGitHubComments);

export const useGetGitHubCommentsForFile = () =>
  useWorkspaceDiffStore((s) => s.getGitHubCommentsForFile);

export const useGetGitHubCommentCountForFile = () =>
  useWorkspaceDiffStore((s) => s.getGitHubCommentCountForFile);

export const useGetFilesWithGitHubComments = () =>
  useWorkspaceDiffStore((s) => s.getFilesWithGitHubComments);

export const useGetFirstCommentLineForFile = () =>
  useWorkspaceDiffStore((s) => s.getFirstCommentLineForFile);
