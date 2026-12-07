import { useContext } from 'react';
import { PROJECT_ISSUES_SHAPE } from 'shared/remote-types';
import { ProjectContext } from '@/shared/hooks/useProjectContext';
import { UserContext } from '@/shared/hooks/useUserContext';
import { useShape } from '@/shared/integrations/electric/hooks';

export function useIssueRunPolicy(
  projectId: string | null | undefined,
  issueId: string | null | undefined
) {
  const project = useContext(ProjectContext);
  const issue =
    project && project.projectId === projectId && issueId
      ? project.getIssue(issueId)
      : undefined;
  // An optimistic create may be visible before the board projection arrives.
  const boardPolicy = issue?.review_only;
  const enabled = Boolean(projectId && issueId && boardPolicy === undefined);
  const selected = useShape(
    PROJECT_ISSUES_SHAPE,
    {
      project_id: projectId ?? '',
      scope: 'selected',
      selected_issue_id: issueId ?? '',
    },
    { enabled }
  );
  const selectedIssue = selected.data.find((row) => row.id === issueId);

  if (enabled && selected.error) return true;
  return boardPolicy ?? selectedIssue?.review_only ?? Boolean(issueId);
}

export function useWorkspaceIssueRunPolicy(workspaceId?: string) {
  const user = useContext(UserContext);
  const linkedWorkspace = user?.workspaces.find(
    (workspace) => workspace.local_workspace_id === workspaceId
  );
  const reviewOnly = useIssueRunPolicy(
    linkedWorkspace?.project_id,
    linkedWorkspace?.issue_id
  );
  const linkUnknown = Boolean(
    workspaceId &&
      (user?.error || (!linkedWorkspace && (!user || user.isLoading)))
  );
  return { linkedWorkspace, reviewOnly: reviewOnly || linkUnknown };
}
