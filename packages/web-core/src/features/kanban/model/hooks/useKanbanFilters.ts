import { useMemo } from 'react';
import { searchKanbanIssues } from '../searchKanbanIssues';
import {
  KANBAN_ASSIGNEE_FILTER_VALUES,
  type KanbanFilterState,
} from '@/shared/stores/useUiPreferencesStore';
import type {
  IssueSummary as Issue,
  IssueAssignee,
  IssueRelationship,
  IssueTag,
  IssuePriority,
} from 'shared/remote-types';

type UseKanbanFiltersParams = {
  includeRelatedIssues?: boolean;
  issues: Issue[];
  issueAssignees: IssueAssignee[];
  issueTags: IssueTag[];
  issueRelationships: IssueRelationship[];
  issuesById: Map<string, Issue>;
  graphPopulation?: ReadonlySet<string>;
  doneStatusIds: Set<string>;
  filters: KanbanFilterState;
  showSubIssues: boolean;
  hideBlocked: boolean;
  currentUserId: string | null;
};

type UseKanbanFiltersResult = {
  filteredIssues: Issue[];
};

export const PRIORITY_ORDER: Record<IssuePriority, number> = {
  urgent: 0,
  high: 1,
  medium: 2,
  low: 3,
};

export function useKanbanFilters({
  includeRelatedIssues = true,
  issues,
  issueAssignees,
  issueTags,
  issueRelationships,
  issuesById,
  graphPopulation,
  doneStatusIds,
  filters,
  showSubIssues,
  hideBlocked,
  currentUserId,
}: UseKanbanFiltersParams): UseKanbanFiltersResult {
  // Create lookup maps for efficient filtering
  const assigneesByIssue = useMemo(() => {
    const map: Record<string, string[]> = {};
    for (const ia of issueAssignees) {
      if (!map[ia.issue_id]) {
        map[ia.issue_id] = [];
      }
      map[ia.issue_id].push(ia.user_id);
    }
    return map;
  }, [issueAssignees]);

  const tagsByIssue = useMemo(() => {
    const map: Record<string, string[]> = {};
    for (const it of issueTags) {
      if (!map[it.issue_id]) {
        map[it.issue_id] = [];
      }
      map[it.issue_id].push(it.tag_id);
    }
    return map;
  }, [issueTags]);

  const relationships = useMemo(
    () =>
      graphPopulation
        ? issueRelationships.filter(
            ({ issue_id, related_issue_id }) =>
              graphPopulation.has(issue_id) &&
              graphPopulation.has(related_issue_id)
          )
        : issueRelationships,
    [graphPopulation, issueRelationships]
  );

  // Filter issues
  const filteredIssues = useMemo(() => {
    let result = issues;

    // Filter sub-issues based on per-project preference
    if (!showSubIssues) {
      result = result.filter(
        ({ parent_issue_id }) =>
          parent_issue_id === null ||
          graphPopulation?.has(parent_issue_id) === false
      );
    }

    // Search all authorised project issues before applying display filters.
    const searchIds = searchKanbanIssues(
      issues,
      relationships,
      filters.searchQuery,
      includeRelatedIssues
    );
    result = result.filter((issue) => searchIds.has(issue.id));

    // Priority filter (OR within)
    if (filters.priorities.length > 0) {
      result = result.filter(
        (issue) =>
          issue.priority !== null && filters.priorities.includes(issue.priority)
      );
    }

    // Assignee filter (OR within)
    if (filters.assigneeIds.length > 0) {
      const includeUnassigned = filters.assigneeIds.includes(
        KANBAN_ASSIGNEE_FILTER_VALUES.UNASSIGNED
      );
      const selectedAssigneeIds = new Set(
        filters.assigneeIds.flatMap((assigneeId) => {
          if (assigneeId === KANBAN_ASSIGNEE_FILTER_VALUES.SELF) {
            return currentUserId ? [currentUserId] : [];
          }
          if (assigneeId === KANBAN_ASSIGNEE_FILTER_VALUES.UNASSIGNED) {
            return [];
          }
          return [assigneeId];
        })
      );

      result = result.filter((issue) => {
        const issueAssigneeIds = assigneesByIssue[issue.id] ?? [];

        // Check for 'unassigned' special case
        if (includeUnassigned) {
          if (issueAssigneeIds.length === 0) return true;
        }

        // Check if any of the issue's assignees match the filter
        return issueAssigneeIds.some((assigneeId) =>
          selectedAssigneeIds.has(assigneeId)
        );
      });
    }

    // Tags filter (OR within)
    if (filters.tagIds.length > 0) {
      result = result.filter((issue) => {
        const issueTagIds = tagsByIssue[issue.id] ?? [];
        return issueTagIds.some((tagId) => filters.tagIds.includes(tagId));
      });
    }

    // Hide blocked: filter out issues that are blocked by an unresolved issue
    if (hideBlocked) {
      result = result.filter((issue) => {
        return !relationships.some((r) => {
          if (r.relationship_type !== 'blocking') return false;
          if (r.related_issue_id !== issue.id) return false;
          const blockingIssue = issuesById.get(r.issue_id);
          if (blockingIssue == null) return false;
          // Blocker is resolved if it's in a done status
          return !doneStatusIds.has(blockingIssue.status_id);
        });
      });
    }

    // Note: Sorting is handled in KanbanContainer after grouping by status
    // so that sort order is applied within each column

    return result;
  }, [
    includeRelatedIssues,
    issues,
    filters,
    assigneesByIssue,
    tagsByIssue,
    showSubIssues,
    hideBlocked,
    relationships,
    issuesById,
    graphPopulation,
    doneStatusIds,
    currentUserId,
  ]);

  return {
    filteredIssues,
  };
}
