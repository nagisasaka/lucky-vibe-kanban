import { useCallback, useMemo, useRef, useEffect, useState } from 'react';
import { create, useModal } from '@ebay/nice-modal-react';
import { useTranslation } from 'react-i18next';
import { defineModal } from '@/shared/lib/modals';
import { CommandDialog } from '@vibe/ui/components/Command';
import {
  MultiSelectCommandBar,
  type MultiSelectOption,
} from '@vibe/ui/components/MultiSelectCommandBar';
import { UserAvatar } from '@vibe/ui/components/UserAvatar';
import { useBoardMembers } from '@/shared/hooks/useBoardMembers';
import { ProjectProvider } from '@/shared/providers/remote/ProjectProvider';
import { useProjectContext } from '@/shared/hooks/useProjectContext';
import { useCurrentAppDestination } from '@/shared/hooks/useCurrentAppDestination';
import {
  getDestinationHostId,
  getProjectDestination,
} from '@/shared/lib/routes/appNavigation';
import {
  buildKanbanIssueComposerKey,
  patchKanbanIssueComposer,
  useKanbanIssueComposer,
} from '@/shared/stores/useKanbanIssueComposerStore';
export interface AssigneeSelectionDialogProps {
  projectId: string;
  issueIds: string[];
  isCreateMode?: boolean;
  /** Initial assignee IDs for create mode (used instead of URL params when provided) */
  createModeAssigneeIds?: string[];
  /** Callback for create-mode assignee changes (bypasses URL params when provided) */
  onCreateModeAssigneesChange?: (assigneeIds: string[]) => void;
  /** Optional additional options for create-mode selection (e.g. "Me", "Unassigned"). */
  additionalOptions?: MultiSelectOption<string>[];
}

/** Inner component that uses contexts to render the selection UI */
function AssigneeSelectionContent({
  projectId,
  issueIds,
  isCreateMode,
  createModeAssigneeIds,
  onCreateModeAssigneesChange,
  additionalOptions,
}: {
  projectId: string;
  issueIds: string[];
  isCreateMode: boolean;
  createModeAssigneeIds?: string[];
  onCreateModeAssigneesChange?: (assigneeIds: string[]) => void;
  additionalOptions?: MultiSelectOption<string>[];
}) {
  const { t } = useTranslation('common');
  const modal = useModal();
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const hasCreateCallback = onCreateModeAssigneesChange != null;
  const destination = useCurrentAppDestination();
  const projectDestination = useMemo(
    () => getProjectDestination(destination),
    [destination]
  );
  const resolvedProjectId = projectId || projectDestination?.projectId || null;
  const issueComposerKey = useMemo(() => {
    if (!resolvedProjectId) return null;
    const hostId = getDestinationHostId(projectDestination);
    return buildKanbanIssueComposerKey(hostId, resolvedProjectId);
  }, [resolvedProjectId, projectDestination]);
  const issueComposer = useKanbanIssueComposer(issueComposerKey);

  const { membersWithProfilesById } = useBoardMembers();
  const users = useMemo(
    () => [...membersWithProfilesById.values()],
    [membersWithProfilesById]
  );

  // Get issue assignees and mutation functions from ProjectContext
  const { issueAssignees, insertIssueAssignee, removeIssueAssignee } =
    useProjectContext();

  // Local state for create mode when using callback pattern
  const [localCreateAssignees, setLocalCreateAssignees] = useState<string[]>(
    createModeAssigneeIds ?? []
  );

  // Keep local create-mode state aligned with incoming source-of-truth values.
  // This avoids stale selections when the draft is reset outside the dialog.
  useEffect(() => {
    if (!hasCreateCallback) return;
    setLocalCreateAssignees(createModeAssigneeIds ?? []);
  }, [hasCreateCallback, createModeAssigneeIds, modal.visible]);

  // Fallback: get/set create mode defaults from shared in-memory state.
  const issueComposerAssigneeIds = issueComposer?.draft.assigneeIds ?? [];

  const setIssueComposerAssigneeIds = useCallback(
    (assigneeIds: string[]) => {
      if (!issueComposerKey) return;
      patchKanbanIssueComposer(issueComposerKey, { assigneeIds });
    },
    [issueComposerKey]
  );

  // Derive selected assignee IDs based on mode and callback availability
  const selectedIds = useMemo(() => {
    if (isCreateMode) {
      return hasCreateCallback
        ? localCreateAssignees
        : issueComposerAssigneeIds;
    }
    return issueAssignees
      .filter((a) => issueIds.includes(a.issue_id))
      .map((a) => a.user_id);
  }, [
    isCreateMode,
    issueIds,
    issueAssignees,
    hasCreateCallback,
    localCreateAssignees,
    issueComposerAssigneeIds,
  ]);

  const [search, setSearch] = useState('');

  // Capture focus when dialog opens and reset search
  useEffect(() => {
    if (modal.visible) {
      previousFocusRef.current = document.activeElement as HTMLElement;
      setSearch('');
    }
  }, [modal.visible]);

  const options: MultiSelectOption<string>[] = useMemo(() => {
    const userOptions = users.map((user) => ({
      value: user.user_id,
      label: user.display_name || 'User',
      searchValue: `${user.user_id} ${user.display_name || 'User'}`,
      renderOption: () => (
        <div className="flex items-center gap-base">
          <UserAvatar user={user} className="h-5 w-5 text-[10px]" />
          <span>{user.display_name || 'User'}</span>
        </div>
      ),
    }));

    if (!isCreateMode || !additionalOptions || additionalOptions.length === 0) {
      return userOptions;
    }

    return [...additionalOptions, ...userOptions];
  }, [users, isCreateMode, additionalOptions]);

  const handleToggle = useCallback(
    (userId: string) => {
      const isSelected = selectedIds.includes(userId);

      if (isCreateMode) {
        const newIds = isSelected
          ? selectedIds.filter((id: string) => id !== userId)
          : [...selectedIds, userId];
        if (onCreateModeAssigneesChange) {
          setLocalCreateAssignees(newIds);
          onCreateModeAssigneesChange(newIds);
        } else {
          setIssueComposerAssigneeIds(newIds);
        }
      } else {
        // Edit mode: apply mutation immediately for each issue
        for (const issueId of issueIds) {
          if (isSelected) {
            // Remove the assignee
            const record = issueAssignees.find(
              (a) => a.issue_id === issueId && a.user_id === userId
            );
            if (record) {
              removeIssueAssignee(record.id);
            }
          } else {
            // Add the assignee
            insertIssueAssignee({ issue_id: issueId, user_id: userId });
          }
        }
      }

      setSearch('');
    },
    [
      isCreateMode,
      selectedIds,
      issueIds,
      issueAssignees,
      onCreateModeAssigneesChange,
      setIssueComposerAssigneeIds,
      insertIssueAssignee,
      removeIssueAssignee,
    ]
  );

  const handleClose = useCallback(() => {
    modal.hide();
  }, [modal]);

  // Restore focus when dialog closes
  const handleCloseAutoFocus = useCallback((event: Event) => {
    event.preventDefault();
    previousFocusRef.current?.focus();
  }, []);

  return (
    <CommandDialog
      open={modal.visible}
      onOpenChange={(open) => !open && modal.hide()}
      onCloseAutoFocus={handleCloseAutoFocus}
    >
      <MultiSelectCommandBar
        title={t('kanban.selectAssignees', 'Select assignees...')}
        options={options}
        selectedValues={selectedIds}
        onToggle={handleToggle}
        onClose={handleClose}
        search={search}
        onSearchChange={setSearch}
      />
    </CommandDialog>
  );
}

/** Wrapper that provides ProjectContext */
function AssigneeSelectionWithContext({
  projectId,
  issueIds,
  isCreateMode = false,
  createModeAssigneeIds,
  onCreateModeAssigneesChange,
  additionalOptions,
}: AssigneeSelectionDialogProps) {
  const destination = useCurrentAppDestination();
  const projectDestination = useMemo(
    () => getProjectDestination(destination),
    [destination]
  );
  const resolvedProjectId = projectId || projectDestination?.projectId;
  if (!resolvedProjectId) {
    return null;
  }

  return (
    <ProjectProvider projectId={resolvedProjectId}>
      <AssigneeSelectionContent
        projectId={resolvedProjectId}
        issueIds={issueIds}
        isCreateMode={isCreateMode}
        createModeAssigneeIds={createModeAssigneeIds}
        onCreateModeAssigneesChange={onCreateModeAssigneesChange}
        additionalOptions={additionalOptions}
      />
    </ProjectProvider>
  );
}

const AssigneeSelectionDialogImpl = create<AssigneeSelectionDialogProps>(
  ({
    projectId,
    issueIds,
    isCreateMode,
    createModeAssigneeIds,
    onCreateModeAssigneesChange,
    additionalOptions,
  }) => {
    return (
      <AssigneeSelectionWithContext
        projectId={projectId}
        issueIds={issueIds}
        isCreateMode={isCreateMode}
        createModeAssigneeIds={createModeAssigneeIds}
        onCreateModeAssigneesChange={onCreateModeAssigneesChange}
        additionalOptions={additionalOptions}
      />
    );
  }
);

export const AssigneeSelectionDialog = defineModal<
  AssigneeSelectionDialogProps,
  void
>(AssigneeSelectionDialogImpl);
