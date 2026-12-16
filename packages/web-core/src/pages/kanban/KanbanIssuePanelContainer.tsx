import { useIssueDetail } from '@/shared/hooks/useIssueDetail';
import { isSystemTag } from '@vibe/ui/lib/issue-classification';
import {
  useState,
  useCallback,
  useEffect,
  useReducer,
  useRef,
  useMemo,
} from 'react';

import { useTranslation } from 'react-i18next';
import type { Issue, IssuePriority } from 'shared/remote-types';
import { useDebouncedCallback } from '@/shared/hooks/useDebouncedCallback';
import { useProjectContext } from '@/shared/hooks/useProjectContext';
import {
  useBoardMembers,
  type BoardMemberProfile,
} from '@/shared/hooks/useBoardMembers';
import { useProjectWorkspaceCreateDraft } from '@/shared/hooks/useProjectWorkspaceCreateDraft';
import { ProjectIssueEditor } from '@/shared/components/ProjectIssueEditor';
import { IssueVersionEditor } from './IssueVersionEditor';
import { SearchableTagDropdownContainer } from '@/shared/components/SearchableTagDropdownContainer';
import { ProjectWorkspaceDefaultContext } from '@/shared/components/ProjectWorkspaceDefaultContext';
import { IssueAttachmentsSection } from './IssueAttachmentsSection';
import { IssueCommentsSectionContainer } from './IssueCommentsSectionContainer';
import { IssueSubIssuesSectionContainer } from './IssueSubIssuesSectionContainer';
import { IssueRelationshipsSectionContainer } from './IssueRelationshipsSectionContainer';
import { IssueTaskAttemptsSectionContainer } from './IssueTaskAttemptsSectionContainer';
import {
  KanbanIssuePanel,
  type IssueFormData,
} from '@vibe/ui/components/KanbanIssuePanel';
import { useActions } from '@/shared/hooks/useActions';
import { useAuth } from '@/shared/hooks/auth/useAuth';
import { useUserContext } from '@/shared/hooks/useUserContext';
import { useWorkspaceContext } from '@/shared/hooks/useWorkspaceContext';
import { CommandBarDialog } from '@/shared/dialogs/command-bar/CommandBarDialog';
import { getWorkspaceDefaults } from '@/shared/lib/workspaceDefaults';
import {
  buildLinkedIssueCreateState,
  buildWorkspaceCreateInitialState,
  buildWorkspaceCreatePrompt,
} from '@/shared/lib/workspaceCreateState';
import {
  createBlankCreateFormData,
  createInitialKanbanIssuePanelFormState,
  kanbanIssuePanelFormReducer,
  selectDisplayData,
  selectIsCreateDraftDirty,
} from './kanban-issue-panel-state';
import { useUiPreferencesStore } from '@/shared/stores/useUiPreferencesStore';

import { ConfirmDialog } from '@vibe/ui/components/ConfirmDialog';
import { ErrorAlert } from '@vibe/ui/components/ErrorAlert';
import { PrimaryButton } from '@vibe/ui/components/PrimaryButton';
import { useAppNavigation } from '@/shared/hooks/useAppNavigation';
import { useCurrentKanbanRouteState } from '@/shared/hooks/useCurrentKanbanRouteState';
import {
  buildKanbanIssueComposerKey,
  closeKanbanIssueComposer,
  patchKanbanIssueComposer,
  resetKanbanIssueComposer,
  useKanbanIssueComposer,
  useKanbanIssueComposerStore,
} from '@/shared/stores/useKanbanIssueComposerStore';

interface KanbanIssuePanelContainerProps {
  issueResolution: 'resolving' | 'ready' | 'missing' | null;
  hideCloseButton?: boolean;
  onExpectIssueOpen: (issue: Issue) => void;
  expectedIssue: Issue | null;
}

/**
 * KanbanIssuePanelContainer manages the issue detail/create panel.
 * Uses ProjectContext for data and mutations.
 * Must be rendered within ProjectProvider.
 */
export function KanbanIssuePanelContainer({
  issueResolution,
  onExpectIssueOpen,
  expectedIssue,
  hideCloseButton,
}: KanbanIssuePanelContainerProps) {
  const { t } = useTranslation('common');
  const appNavigation = useAppNavigation();
  const routeState = useCurrentKanbanRouteState();

  const { openWorkspaceCreateFromState } = useProjectWorkspaceCreateDraft();
  const { workspaces } = useUserContext();
  const { userId } = useAuth();
  const { activeWorkspaces, archivedWorkspaces } = useWorkspaceContext();

  // Build set of local workspace IDs that exist on this machine
  const localWorkspaceIds = useMemo(
    () =>
      new Set([
        ...activeWorkspaces.map((w) => w.id),
        ...archivedWorkspaces.map((w) => w.id),
      ]),
    [activeWorkspaces, archivedWorkspaces]
  );

  // Get data from contexts
  const {
    projectId,
    issues,
    statuses,
    tags,
    issueAssignees,
    issueTags,
    createIssue,
    updateIssue,
    insertIssueAssignee,
    insertIssueTag,
    removeIssueTag,
    createTag,
    ensureIssueTag,
    getTagsForIssue,
    getPullRequestsForIssue,
    isLoading: projectLoading,
  } = useProjectContext();
  const selectedKanbanIssueId = routeState.issueId;
  const [versionDescription, setVersionDescription] = useState<{
    issueId: string;
    description: string | null;
  } | null>(null);
  const handleCurrentVersionDescription = useCallback(
    (description: string | null | undefined) => {
      if (selectedKanbanIssueId)
        setVersionDescription(
          description === undefined
            ? null
            : { issueId: selectedKanbanIssueId, description }
        );
    },
    [selectedKanbanIssueId]
  );
  const issueComposerKey = useMemo(
    () => buildKanbanIssueComposerKey(routeState.hostId, projectId),
    [routeState.hostId, projectId]
  );
  const issueComposer = useKanbanIssueComposer(issueComposerKey);
  const kanbanCreateMode = issueComposer !== null;
  const createComposerInitial = issueComposer?.initial ?? null;
  const [tagEditorScope, setTagEditorScope] = useState({
    initial: createComposerInitial,
    revision: 0,
  });
  if (tagEditorScope.initial !== createComposerInitial) {
    setTagEditorScope({
      initial: createComposerInitial,
      revision: tagEditorScope.revision + 1,
    });
  }
  const kanbanCreateDefaultStatusId = createComposerInitial?.statusId ?? null;
  const kanbanCreateDefaultPriority =
    createComposerInitial?.priority ?? 'medium';
  const kanbanCreateDefaultAssigneeIds =
    createComposerInitial?.assigneeIds ?? null;
  const kanbanCreateDefaultParentIssueId =
    createComposerInitial?.parentIssueId ?? null;
  const createDraftWorkspaceByDefault = useUiPreferencesStore(
    (state) => state.createDraftWorkspaceByDefault
  );
  const setCreateDraftWorkspaceByDefault = useUiPreferencesStore(
    (state) => state.setCreateDraftWorkspaceByDefault
  );
  const openIssue = useCallback(
    (issueId: string) => {
      if (kanbanCreateMode && issueComposerKey) {
        closeKanbanIssueComposer(issueComposerKey);
      }
      appNavigation.goToProjectIssue(projectId, issueId);
    },
    [kanbanCreateMode, issueComposerKey, appNavigation, projectId]
  );
  const closeKanbanIssuePanel = useCallback(() => {
    if (kanbanCreateMode && issueComposerKey) {
      closeKanbanIssueComposer(issueComposerKey);
    }
    appNavigation.goToProject(projectId);
  }, [kanbanCreateMode, issueComposerKey, appNavigation, projectId]);
  const updateIssueComposerDraft = useCallback(
    (patch: {
      statusId?: string;
      priority?: IssuePriority | null;
      assigneeIds?: string[];
      parentIssueId?: string;
      title?: string;
      description?: string | null;
      acceptanceCriteria?: string | null;
      tagIds?: string[];
      createDraftWorkspace?: boolean;
    }) => {
      if (!kanbanCreateMode || !issueComposerKey) {
        return;
      }

      patchKanbanIssueComposer(issueComposerKey, patch);
    },
    [kanbanCreateMode, issueComposerKey]
  );
  const resetIssueComposerDraft = useCallback(() => {
    if (!issueComposerKey) {
      return;
    }

    resetKanbanIssueComposer(issueComposerKey);
  }, [issueComposerKey]);

  const { isLoading: membersLoading, membersWithProfilesById } =
    useBoardMembers();

  // Get action methods from actions context
  const { openStatusSelection, openPrioritySelection, openAssigneeSelection } =
    useActions();

  // Find selected issue if in edit mode
  const selectedSummary = useMemo(() => {
    if (kanbanCreateMode || !selectedKanbanIssueId) return null;
    return issues.find((i) => i.id === selectedKanbanIssueId) ?? null;
  }, [issues, selectedKanbanIssueId, kanbanCreateMode]);

  const issueForDetail = selectedSummary ?? expectedIssue;
  const detail = useIssueDetail(issueForDetail?.id, issueForDetail?.updated_at);
  const selectedIssue = useMemo(
    () =>
      issueForDetail && detail.data
        ? { ...issueForDetail, description: detail.data.description }
        : expectedIssue,
    [issueForDetail, detail.data, expectedIssue]
  );

  const creatorUserId = selectedIssue?.creator_user_id ?? null;
  const issueCreator = useMemo(() => {
    if (!creatorUserId) return null;
    return membersWithProfilesById.get(creatorUserId) ?? null;
  }, [membersWithProfilesById, creatorUserId]);

  // Find parent issue if current issue has one
  const parentIssue = useMemo(() => {
    if (!selectedIssue?.parent_issue_id) return null;
    const parent = issues.find((i) => i.id === selectedIssue.parent_issue_id);
    if (!parent) return null;
    return { id: parent.id, simpleId: parent.simple_id };
  }, [issues, selectedIssue]);

  // Handler for clicking on parent issue - navigate to that issue
  const handleParentIssueClick = useCallback(() => {
    if (parentIssue) {
      openIssue(parentIssue.id);
    }
  }, [parentIssue, openIssue]);

  const handleRemoveParentIssue = useCallback(() => {
    if (!selectedKanbanIssueId || !selectedIssue?.parent_issue_id) return;
    updateIssue(selectedKanbanIssueId, {
      parent_issue_id: null,
      parent_issue_sort_order: null,
    });
  }, [selectedKanbanIssueId, selectedIssue?.parent_issue_id, updateIssue]);

  // Get all current assignees from issue_assignees
  const currentAssigneeIds = useMemo(() => {
    if (!selectedKanbanIssueId) return [];
    return issueAssignees
      .filter((a) => a.issue_id === selectedKanbanIssueId)
      .map((a) => a.user_id);
  }, [issueAssignees, selectedKanbanIssueId]);

  // Get current tag IDs from issue_tags junction table
  const currentTagIds = useMemo(() => {
    if (!selectedKanbanIssueId) return [];
    const tagLinks = getTagsForIssue(selectedKanbanIssueId);
    return tagLinks.map((it) => it.tag_id);
  }, [getTagsForIssue, selectedKanbanIssueId]);

  // Get linked PRs for the issue
  const linkedPrs = useMemo(() => {
    if (!selectedKanbanIssueId) return [];
    return getPullRequestsForIssue(selectedKanbanIssueId).map((pr) => ({
      id: pr.id,
      number: pr.number,
      url: pr.url,
      status: pr.status,
    }));
  }, [getPullRequestsForIssue, selectedKanbanIssueId]);

  // Determine mode from composer state (create) or issue route (edit).
  const mode = kanbanCreateMode ? 'create' : 'edit';

  // Sort statuses by sort_order
  const sortedStatuses = useMemo(
    () => [...statuses].sort((a, b) => a.sort_order - b.sort_order),
    [statuses]
  );

  const defaultStatusId =
    kanbanCreateDefaultStatusId ??
    sortedStatuses.find((status) => status.kind === 'todo')?.id ??
    '';

  // Default create form values for the current create-default state + project context
  const createModeDefaults = useMemo<IssueFormData>(
    () => ({
      title: '',
      description: null,
      statusId: defaultStatusId,
      priority: kanbanCreateDefaultPriority ?? 'medium',
      assigneeIds: [...(kanbanCreateDefaultAssigneeIds ?? [])],
      tagIds: [],
      createDraftWorkspace: createDraftWorkspaceByDefault,
    }),
    [
      defaultStatusId,
      kanbanCreateDefaultPriority,
      kanbanCreateDefaultAssigneeIds,
      createDraftWorkspaceByDefault,
    ]
  );

  // Track previous issue ID to detect actual issue switches (not just data updates)
  const prevIssueIdRef = useRef<string | null>(null);
  const titleInputRef = useRef<HTMLTextAreaElement>(null);

  const [formState, dispatchFormState] = useReducer(
    kanbanIssuePanelFormReducer,
    undefined,
    createInitialKanbanIssuePanelFormState
  );
  const createFormData = formState.createFormData;

  useEffect(() => {
    if (mode !== 'create') return;

    const titleInput = titleInputRef.current;
    if (!titleInput || document.activeElement === titleInput) return;

    const frameId = requestAnimationFrame(() => {
      const node = titleInputRef.current;
      if (!node || document.activeElement === node) return;

      node.focus();
      const caretIndex = node.value.length;
      node.setSelectionRange(caretIndex, caretIndex);
    });

    return () => cancelAnimationFrame(frameId);
  }, [mode, selectedKanbanIssueId, createFormData?.title]);

  // Display ID: use real simple_id in edit mode, placeholder for create mode
  const displayId = useMemo(() => {
    if (mode === 'edit' && selectedIssue) {
      return selectedIssue.simple_id;
    }
    return t('kanban.newIssue');
  }, [mode, selectedIssue, t]);

  // Compute display values based on mode
  // - Create mode: createFormData is the single source of truth.
  // - Edit mode: text fields come from explicit local edit state, dropdown fields from server.
  const displayData = useMemo((): IssueFormData => {
    const data = selectDisplayData({
      state: formState,
      mode,
      createModeDefaults,
      selectedIssue,
      currentAssigneeIds,
      currentTagIds,
    });
    return mode === 'edit' &&
      versionDescription?.issueId === selectedKanbanIssueId
      ? { ...data, description: versionDescription.description }
      : data;
  }, [
    formState,
    mode,
    createModeDefaults,
    selectedIssue,
    currentAssigneeIds,
    currentTagIds,
    versionDescription,
    selectedKanbanIssueId,
  ]);
  const createAcceptanceCriteria = issueComposer?.draft.acceptanceCriteria;
  const isCreateDraftDirty = useMemo(() => {
    return (
      !!createAcceptanceCriteria ||
      selectIsCreateDraftDirty({
        state: formState,
        mode,
        createModeDefaults,
      })
    );
  }, [formState, mode, createModeDefaults, createAcceptanceCriteria]);

  // Resolve assignee IDs to full profiles for avatar display
  const displayAssigneeUsers = useMemo(() => {
    return displayData.assigneeIds
      .map((id) => membersWithProfilesById.get(id))
      .filter((m): m is BoardMemberProfile => m != null);
  }, [displayData.assigneeIds, membersWithProfilesById]);

  const isSubmitting = issueComposer?.submission?.saving ?? false;
  const pendingTags = issueComposer?.submission?.pendingTags;
  const [submitError, setSubmitError] = useState<string | null>(null);

  // Debounced save for title changes
  const { debounced: debouncedSaveTitle, cancel: cancelDebouncedTitle } =
    useDebouncedCallback((title: string) => {
      if (selectedKanbanIssueId && !kanbanCreateMode) {
        updateIssue(selectedKanbanIssueId, { title });
      }
    }, 500);

  const createFormFallback = useMemo(
    () =>
      createBlankCreateFormData(defaultStatusId, createDraftWorkspaceByDefault),
    [defaultStatusId, createDraftWorkspaceByDefault]
  );

  // Reset local state when switching issues or modes.
  useEffect(() => {
    const currentIssueId = selectedKanbanIssueId;
    const isNewIssue = currentIssueId !== prevIssueIdRef.current;
    const shouldSeedCreateForm = mode === 'create' && createFormData === null;

    if (!isNewIssue && !shouldSeedCreateForm) {
      // Same issue - no reset needed
      // (dropdown fields derive from server state, text fields preserve local edits)
      return;
    }

    // Track the new issue ID
    prevIssueIdRef.current = currentIssueId;

    // Cancel any pending debounced saves when switching issues
    cancelDebouncedTitle();

    let nextCreateFormData: IssueFormData | null = null;
    let restoredFromScratch = false;

    if (mode === 'create') {
      // Check if the composer store has a saved draft (e.g., restored from
      // the composer). Use it to seed the form instead of defaults.
      const composerDraft =
        useKanbanIssueComposerStore.getState().byKey[issueComposerKey]?.draft;
      const hasSavedDraft =
        composerDraft != null &&
        (composerDraft.title !== '' || composerDraft.description != null);

      if (hasSavedDraft) {
        nextCreateFormData = {
          title: composerDraft.title,
          description: composerDraft.description ?? null,
          statusId: composerDraft.statusId ?? createModeDefaults.statusId,
          priority:
            composerDraft.priority == null
              ? createModeDefaults.priority
              : composerDraft.priority,
          assigneeIds:
            composerDraft.assigneeIds ?? createModeDefaults.assigneeIds,
          tagIds: composerDraft.tagIds ?? createModeDefaults.tagIds,
          createDraftWorkspace:
            composerDraft.createDraftWorkspace ??
            createModeDefaults.createDraftWorkspace,
        };
        restoredFromScratch = true;
      } else {
        nextCreateFormData = createModeDefaults;
      }
    }

    dispatchFormState({
      type: 'resetForIssueChange',
      mode,
      createFormData: nextCreateFormData,
      hasRestoredFromScratch: restoredFromScratch,
    });
  }, [
    mode,
    createFormData,
    selectedKanbanIssueId,
    cancelDebouncedTitle,
    createModeDefaults,
    issueComposerKey,
  ]);

  // Form change handler - persists changes immediately in edit mode
  const handlePropertyChange = useCallback(
    async <K extends keyof IssueFormData>(
      field: K,
      value: IssueFormData[K]
    ) => {
      setSubmitError(null);

      // Create mode: update in-panel form state and composer draft.
      if (kanbanCreateMode) {
        // For statusId, open the status selection dialog with callback
        if (field === 'statusId') {
          const { ProjectSelectionDialog } = await import(
            '@/shared/dialogs/command-bar/selections/ProjectSelectionDialog'
          );
          const result = await ProjectSelectionDialog.show({
            projectId,
            selection: { type: 'status', issueIds: [], isCreateMode: true },
          });
          if (result && typeof result === 'object' && 'statusId' in result) {
            const statusId = result.statusId as string;
            updateIssueComposerDraft({ statusId });
            dispatchFormState({
              type: 'patchCreateFormData',
              patch: { statusId },
              fallback: createFormFallback,
            });
          }
          return;
        }

        // For priority, open the priority selection dialog with callback
        if (field === 'priority') {
          const { ProjectSelectionDialog } = await import(
            '@/shared/dialogs/command-bar/selections/ProjectSelectionDialog'
          );
          const result = await ProjectSelectionDialog.show({
            projectId,
            selection: { type: 'priority', issueIds: [], isCreateMode: true },
          });
          if (result && typeof result === 'object' && 'priority' in result) {
            const priority = (result as { priority: IssuePriority | null })
              .priority;
            updateIssueComposerDraft({ priority });
            dispatchFormState({
              type: 'patchCreateFormData',
              patch: { priority },
              fallback: createFormFallback,
            });
          }
          return;
        }

        // For assigneeIds, open the assignee selection dialog with callback
        if (field === 'assigneeIds') {
          const { AssigneeSelectionDialog } = await import(
            '@/shared/dialogs/kanban/AssigneeSelectionDialog'
          );
          await AssigneeSelectionDialog.show({
            projectId,
            issueIds: [],
            isCreateMode: true,
            createModeAssigneeIds: createFormData?.assigneeIds ?? [],
            onCreateModeAssigneesChange: (assigneeIds: string[]) => {
              updateIssueComposerDraft({ assigneeIds });
              dispatchFormState({
                type: 'setCreateAssigneeIds',
                assigneeIds,
              });
            },
          });
          return;
        }

        // For other fields, just update the form data
        dispatchFormState({
          type: 'patchCreateFormData',
          patch: { [field]: value } as Partial<IssueFormData>,
          fallback: createFormFallback,
        });
        updateIssueComposerDraft({ [field]: value } as Partial<IssueFormData>);
        if (field === 'createDraftWorkspace') {
          setCreateDraftWorkspaceByDefault(value as boolean);
        }
        return;
      }

      if (!selectedKanbanIssueId) {
        return;
      }

      // Edit mode: handle text fields vs dropdown fields differently
      if (field === 'title') {
        // Text field: update local state, then debounced save
        dispatchFormState({
          type: 'setEditTitle',
          title: value as string,
        });
        debouncedSaveTitle(value as string);
      } else if (field === 'statusId') {
        // Status changes go through the command bar status selection
        openStatusSelection(projectId, [selectedKanbanIssueId]);
      } else if (field === 'priority') {
        // Priority changes go through the command bar priority selection
        openPrioritySelection(projectId, [selectedKanbanIssueId]);
      } else if (field === 'assigneeIds') {
        // Assignee changes go through the assignee selection dialog
        openAssigneeSelection(projectId, [selectedKanbanIssueId], false);
      } else if (field === 'tagIds') {
        // Handle tag changes via junction table
        const newTagIds = value as string[];
        const currentIssueTags = issueTags.filter(
          (it) => it.issue_id === selectedKanbanIssueId
        );
        const currentTagIdSet = new Set(
          currentIssueTags.map((it) => it.tag_id)
        );
        const newTagIdSet = new Set(newTagIds);

        // Remove tags that are no longer selected
        for (const issueTag of currentIssueTags) {
          if (
            !newTagIdSet.has(issueTag.tag_id) &&
            !tags.some((tag) => tag.id === issueTag.tag_id && isSystemTag(tag))
          ) {
            removeIssueTag(issueTag.id);
          }
        }

        // Add newly selected tags
        for (const tagId of newTagIds) {
          if (
            !currentTagIdSet.has(tagId) &&
            !tags.some((tag) => tag.id === tagId && isSystemTag(tag))
          ) {
            insertIssueTag({
              issue_id: selectedKanbanIssueId,
              tag_id: tagId,
            });
          }
        }
      }
    },
    [
      kanbanCreateMode,
      selectedKanbanIssueId,
      projectId,
      createFormFallback,
      createFormData,
      debouncedSaveTitle,
      openStatusSelection,
      openPrioritySelection,
      openAssigneeSelection,
      updateIssueComposerDraft,
      setCreateDraftWorkspaceByDefault,
      issueTags,
      tags,
      insertIssueTag,
      removeIssueTag,
    ]
  );

  // Submit handler
  const handleSubmit = useCallback(async () => {
    if (mode !== 'create') {
      closeKanbanIssuePanel();
      return;
    }
    const store = useKanbanIssueComposerStore.getState();
    const current = store.byKey[issueComposerKey];
    if (
      !current ||
      current.initial !== createComposerInitial ||
      current.submission?.saving
    )
      return;

    const retry = current.submission?.pendingTags;
    if (!retry && !displayData.title.trim()) return;

    const saveSubmission = (submission: typeof current.submission) =>
      store.setSubmission(issueComposerKey, current.initial, submission);
    const isCurrentComposer = () =>
      useKanbanIssueComposerStore.getState().byKey[issueComposerKey]
        ?.initial === current.initial;

    setSubmitError(null);
    saveSubmission({ saving: true, pendingTags: retry });
    try {
      let syncedIssue = retry?.issue;
      if (!syncedIssue) {
        syncedIssue = await createIssue({
          project_id: projectId,
          status_id: displayData.statusId,
          title: displayData.title,
          description: displayData.description,
          acceptance_criteria: current.draft.acceptanceCriteria ?? undefined,
          priority: displayData.priority,
          start_date: null,
          target_date: null,
          completed_at: null,
          parent_issue_id: kanbanCreateDefaultParentIssueId,
          parent_issue_sort_order: null,
          extension_metadata: null,
        });
        for (const userId of displayData.assigneeIds) {
          insertIssueAssignee({ issue_id: syncedIssue.id, user_id: userId });
        }
      }

      const issueId = syncedIssue.id;
      const tagIds = retry?.tagIds ?? displayData.tagIds;
      const outcomes = await Promise.allSettled(
        tagIds.map((tagId) => ensureIssueTag(issueId, tagId))
      );
      const failedTagIds = tagIds.filter(
        (_, index) => outcomes[index].status === 'rejected'
      );
      if (failedTagIds.length > 0) {
        const failure = outcomes.find((result) => result.status === 'rejected');
        saveSubmission({
          saving: false,
          pendingTags: {
            issue: syncedIssue,
            tagIds: failedTagIds,
            error: String(failure?.reason),
          },
        });
        return;
      }

      if (!isCurrentComposer()) return;
      closeKanbanIssueComposer(issueComposerKey);

      if (displayData.createDraftWorkspace) {
        const initialPrompt = buildWorkspaceCreatePrompt(
          displayData.title,
          displayData.description
        );

        // Project-linked creation uses only the visible project working
        // location. Recent workspace history is standalone-only.
        const defaults = await getWorkspaceDefaults(
          workspaces,
          localWorkspaceIds,
          projectId,
          routeState.hostId
        );

        const createState = buildWorkspaceCreateInitialState({
          prompt: initialPrompt,
          issuePrefill: true,
          defaults,
          linkedIssue: buildLinkedIssueCreateState(syncedIssue, projectId),
        });
        const draftId = await openWorkspaceCreateFromState(createState, {
          issueId: syncedIssue.id,
        });
        if (!draftId) {
          await ConfirmDialog.show({
            title: t('common:error'),
            message: t(
              'workspaces.createDraftError',
              'Failed to prepare workspace draft. Please try again.'
            ),
            confirmText: t('common:ok'),
            showCancelButton: false,
          });
          onExpectIssueOpen(syncedIssue);
          openIssue(syncedIssue.id);
        }
        return; // Don't open issue panel since we're navigating away
      }

      // Open the newly created issue
      onExpectIssueOpen(syncedIssue);
      openIssue(syncedIssue.id);
    } catch (error) {
      console.error('Failed to save issue:', error);
      if (isCurrentComposer())
        setSubmitError(error instanceof Error ? error.message : String(error));
      saveSubmission({ saving: false, pendingTags: retry });
    }
  }, [
    mode,
    displayData,
    projectId,
    createIssue,
    insertIssueAssignee,
    ensureIssueTag,
    openIssue,
    kanbanCreateDefaultParentIssueId,
    openWorkspaceCreateFromState,
    workspaces,
    localWorkspaceIds,
    routeState.hostId,
    closeKanbanIssuePanel,
    issueComposerKey,
    createComposerInitial,
    onExpectIssueOpen,
    t,
  ]);

  useEffect(() => {
    setSubmitError(null);
  }, [mode, selectedKanbanIssueId, projectId]);

  const handleCmdEnterSubmit = useCallback(() => {
    if (mode !== 'create') return;
    void handleSubmit();
  }, [mode, handleSubmit]);

  const handleDeleteDraft = useCallback(() => {
    setTagEditorScope((scope) => ({ ...scope, revision: scope.revision + 1 }));
    dispatchFormState({
      type: 'setCreateFormData',
      createFormData: createModeDefaults,
    });
    resetIssueComposerDraft();
  }, [createModeDefaults, resetIssueComposerDraft]);

  const handleCreateTag = useCallback(
    async (data: { name: string; color: string }) => (await createTag(data)).id,
    [createTag]
  );

  const handleSelectCreatedTag = async (tagId: string) => {
    if (mode === 'edit') {
      if (selectedKanbanIssueId)
        await ensureIssueTag(selectedKanbanIssueId, tagId);
      return;
    }
    const current =
      useKanbanIssueComposerStore.getState().byKey[issueComposerKey];
    if (!current || current.initial !== createComposerInitial) return;
    const tagIds = current.draft.tagIds ?? displayData.tagIds;
    if (!tagIds.includes(tagId)) {
      await handlePropertyChange('tagIds', [...tagIds, tagId]);
    }
  };

  // Copy link callback - copies issue URL to clipboard
  const handleCopyLink = useCallback(() => {
    if (!selectedKanbanIssueId || !projectId) return;
    const url = `${window.location.origin}/projects/${projectId}/issues/${selectedKanbanIssueId}`;
    navigator.clipboard.writeText(url);
  }, [projectId, selectedKanbanIssueId]);

  // More actions callback - opens command bar with issue actions
  const handleMoreActions = useCallback(async () => {
    if (!selectedKanbanIssueId || !projectId) return;
    await CommandBarDialog.show({
      page: 'issueActions',
      projectId,
      issueIds: [selectedKanbanIssueId],
    });
  }, [selectedKanbanIssueId, projectId]);

  // Loading state
  const isLoading = membersLoading || (projectLoading && !selectedIssue);
  const isResolvingExpectedIssue =
    mode === 'edit' &&
    selectedKanbanIssueId !== null &&
    issueResolution === 'resolving' &&
    !selectedIssue;
  const hasMissingIssueDataInEditMode =
    mode === 'edit' && selectedKanbanIssueId !== null && selectedIssue === null;

  if (pendingTags) {
    return (
      <div className="flex flex-col gap-base p-base">
        <ErrorAlert
          message={`${t('kanban.issueTagAttachmentsFailed', {
            issue: pendingTags.issue.simple_id,
          })} ${pendingTags.error}`}
        />
        <div className="flex gap-half">
          <PrimaryButton
            value={t('actions.retry')}
            onClick={handleSubmit}
            disabled={isSubmitting}
          />
          <PrimaryButton
            variant="secondary"
            value={pendingTags.issue.simple_id}
            onClick={() => {
              onExpectIssueOpen(pendingTags.issue);
              openIssue(pendingTags.issue.id);
            }}
            disabled={isSubmitting}
          />
        </div>
      </div>
    );
  }

  if (detail.isError && !detail.data && !selectedIssue) {
    return (
      <div role="alert" className="p-base text-error">
        {detail.error.message}
        <button type="button" onClick={() => void detail.refetch()}>
          {t('actions.retry')}
        </button>
      </div>
    );
  }
  if (isLoading || isResolvingExpectedIssue || hasMissingIssueDataInEditMode) {
    return (
      <div className="flex items-center justify-center h-full bg-secondary">
        <p className="text-low">{t('states.loading')}</p>
      </div>
    );
  }

  return (
    <>
      {detail.isError && (
        <div role="alert" className="p-base text-error">
          {detail.error.message}
        </div>
      )}
      <KanbanIssuePanel
        mode={mode}
        displayId={displayId}
        formData={displayData}
        assigneeUsers={displayAssigneeUsers}
        onFormChange={handlePropertyChange}
        statuses={sortedStatuses}
        tags={tags}
        issueId={selectedKanbanIssueId}
        creatorUser={issueCreator}
        createdAt={selectedIssue?.created_at}
        parentIssue={parentIssue}
        onParentIssueClick={handleParentIssueClick}
        onRemoveParentIssue={handleRemoveParentIssue}
        linkedPrs={linkedPrs}
        onClose={closeKanbanIssuePanel}
        hideCloseButton={hideCloseButton}
        onSubmit={handleSubmit}
        onCmdEnterSubmit={handleCmdEnterSubmit}
        onCreateTag={handleCreateTag}
        renderAddTagControl={({
          tags,
          selectedTagIds,
          onTagToggle,
          onCreateTag,
          disabled,
          trigger,
        }) => (
          <SearchableTagDropdownContainer
            key={JSON.stringify([
              issueComposerKey,
              mode,
              selectedKanbanIssueId,
              tagEditorScope.revision,
              isSubmitting,
            ])}
            tags={tags}
            selectedTagIds={selectedTagIds}
            onTagToggle={onTagToggle}
            onCreateTag={onCreateTag}
            onSelectCreatedTag={handleSelectCreatedTag}
            disabled={disabled}
            contentClassName=""
            trigger={trigger}
          />
        )}
        isSubmitting={isSubmitting}
        submitError={
          submitError
            ? `${t('kanban.issueSaveUnconfirmed')} ${submitError}`
            : null
        }
        onDismissSubmitError={() => setSubmitError(null)}
        titleInputRef={titleInputRef}
        onDeleteDraft={
          mode === 'create' && isCreateDraftDirty
            ? handleDeleteDraft
            : undefined
        }
        onCopyLink={mode === 'edit' ? handleCopyLink : undefined}
        onHistory={
          mode === 'edit' && selectedKanbanIssueId
            ? () =>
                appNavigation.goToProjectView(
                  projectId,
                  'change-history',
                  userId,
                  { issues: selectedKanbanIssueId }
                )
            : undefined
        }
        onMoreActions={mode === 'edit' ? handleMoreActions : undefined}
        renderDescriptionEditor={(props) =>
          mode === 'edit' && selectedKanbanIssueId ? (
            <IssueVersionEditor
              key={JSON.stringify([userId, projectId, selectedKanbanIssueId])}
              issueId={selectedKanbanIssueId}
              projectId={projectId}
              userId={userId ?? 'local'}
              guardNavigation
              editorProps={props}
              observedIssueRevision={selectedIssue?.updated_at}
              onCurrentDescription={handleCurrentVersionDescription}
            />
          ) : (
            <>
              <ProjectIssueEditor
                {...props}
                inputLocked={isSubmitting}
                projectId={projectId}
                renderMermaid
              />
              {mode === 'create' && (
                <section
                  aria-label={t('issueVersions.acceptanceCriteria')}
                  className="mt-base border-t px-base pt-base"
                >
                  <h3 className="text-sm font-medium text-high">
                    {t('issueVersions.acceptanceCriteria')}
                  </h3>
                  <ProjectIssueEditor
                    projectId={projectId}
                    contentKey={`${issueComposerKey}:acceptance-criteria`}
                    value={createAcceptanceCriteria ?? ''}
                    onChange={(value) =>
                      updateIssueComposerDraft({
                        acceptanceCriteria: value || null,
                      })
                    }
                    onCmdEnter={props.onCmdEnter}
                    disabled={props.disabled}
                    inputLocked
                    placeholder={t('issueVersions.optionalMarkdown')}
                    className="min-h-[2rem]"
                    renderMermaid
                    hideActions
                  />
                </section>
              )}
            </>
          )
        }
        renderProjectWorkspaceContext={
          mode === 'create'
            ? () => (
                <ProjectWorkspaceDefaultContext
                  projectId={projectId}
                  hostId={routeState.hostId}
                  variant="panel"
                />
              )
            : undefined
        }
        renderWorkspacesSection={(issueId) => (
          <>
            <IssueTaskAttemptsSectionContainer
              issueId={issueId}
              issueTitle={displayData.title}
              issueDescription={displayData.description}
            />
          </>
        )}
        renderRelationshipsSection={(issueId) => (
          <IssueRelationshipsSectionContainer issueId={issueId} />
        )}
        renderSubIssuesSection={(issueId) => (
          <IssueSubIssuesSectionContainer issueId={issueId} />
        )}
        renderAttachmentsSection={(issueId) => (
          <IssueAttachmentsSection
            key={`${projectId}:${issueId}`}
            projectId={projectId}
            issueId={issueId}
            archived={selectedIssue?.archived}
          />
        )}
        renderCommentsSection={(issueId) => (
          <IssueCommentsSectionContainer
            issueId={issueId}
            projectId={projectId}
          />
        )}
      />
    </>
  );
}
