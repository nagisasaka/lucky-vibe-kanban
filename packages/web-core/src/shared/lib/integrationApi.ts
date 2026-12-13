import type {
  CreateIntegrationRequest,
  SteerAgentRunRequest,
  RunState,
  IntegrationRun,
  IntegrationSelection,
  ParallelContextPage,
  Repo,
  WorkspaceActivity,
} from 'shared/types';
import { handleApiResponse } from '@/shared/lib/api';
import { makeLocalApiRequest } from '@/shared/lib/localApiTransport';

async function request<T>(path: string, init?: RequestInit): Promise<T> {
  return handleApiResponse<T>(
    await makeLocalApiRequest(path, {
      ...init,
      headers: { 'Content-Type': 'application/json', ...init?.headers },
    })
  );
}

export const integrationApi = {
  inspect: (id: string) =>
    request<Record<string, unknown>>(`/api/integrations/${id}/inspect`),
  steer: (agent: string, body: SteerAgentRunRequest) =>
    request<RunState>(`/api/agent-runs/${agent}/steer`, {
      method: 'POST',
      body: JSON.stringify(body),
    }),
  get: (id: string) => request<IntegrationRun>(`/api/integrations/${id}`),
  repositories: (projectId: string) =>
    request<Repo[]>(
      `/api/integrations/repositories?project_id=${encodeURIComponent(projectId)}`
    ),
  list: (projectId: string) =>
    request<IntegrationRun[]>(
      `/api/integrations?project_id=${encodeURIComponent(projectId)}`
    ),
  create: (body: CreateIntegrationRequest) =>
    request<IntegrationRun>('/api/integrations', {
      method: 'POST',
      body: JSON.stringify(body),
    }),
  cancel: (id: string) =>
    request<IntegrationRun>(`/api/integrations/${id}/cancel`, {
      method: 'POST',
    }),
  recover: (id: string) =>
    request<IntegrationRun>(`/api/integrations/${id}/recover`, {
      method: 'POST',
    }),
  activities: async (repositoryId: string): Promise<WorkspaceActivity[]> => {
    const activities: WorkspaceActivity[] = [];
    let after: string | null = null;
    do {
      const page: ParallelContextPage = await request(
        `/api/repos/${repositoryId}/parallel-context?limit=100${after ? `&after_workspace=${after}` : ''}`
      );
      activities.push(...page.activities);
      after = page.next_workspace;
    } while (after);
    return activities;
  },
};

export function integrationCanRecover(status: string): boolean {
  return ['recovery_required', 'post_processing'].includes(status);
}

export function integrationCanCancel(
  status: string,
  publicationIntent = false
): boolean {
  return (
    !publicationIntent && ['queued', 'integrating', 'blocked'].includes(status)
  );
}

export function integrationDoneLabel(
  status: string,
  published: boolean,
  doneResult: string | null,
  t: (key: string) => string
): string {
  if (doneResult === 'not changed: source HEAD changed')
    return t('common:integrationPanel.doneHeadChanged');
  if (doneResult === 'not changed: source Run active')
    return t('common:integrationPanel.doneRunActive');
  if (doneResult === 'not changed: source HEAD changed and Run active')
    return t('common:integrationPanel.doneBoth');
  if (doneResult === 'done') return t('common:integrationPanel.doneApplied');
  if (doneResult === 'not changed: Card reserved by another Auto-merge')
    return t('common:integrationPanel.doneReserved');
  if (doneResult === 'not changed: Card or destination column is unavailable')
    return t('common:integrationPanel.doneUnavailable');
  if (doneResult) return doneResult;
  if (!published && ['cancelled', 'blocked', 'failed'].includes(status))
    return t('common:integrationPanel.doneNotApplied');
  if (status === 'recovery_required')
    return t('common:integrationPanel.doneReconciling');
  return t('common:integrationPanel.donePending');
}

export function integrationStatusLabel(
  status: string,
  t: (key: string) => string
): string {
  const labels: Record<string, string> = {
    queued: t('common:integrationPanel.status.queued'),
    integrating: t('common:integrationPanel.status.integrating'),
    blocked: t('common:integrationPanel.status.blocked'),
    validating: t('common:integrationPanel.status.validating'),
    publishing: t('common:integrationPanel.status.publishing'),
    post_processing: t('common:integrationPanel.status.post_processing'),
    succeeded: t('common:integrationPanel.status.succeeded'),
    cancelled: t('common:integrationPanel.status.cancelled'),
    cancelling: t('common:integrationPanel.status.cancelling'),
    failed: t('common:integrationPanel.status.failed'),
    recovery_required: t('common:integrationPanel.status.recovery_required'),
  };
  return Object.hasOwn(labels, status)
    ? labels[status]
    : t('common:integrationPanel.unknownStatus');
}

export function integrationWikiLabel(
  payload: IntegrationRun['payload'],
  t: (key: string) => string
): string {
  if (!payload.wiki_enabled) return t('common:integrationPanel.wikiDisabled');
  const request = payload.publication_request;
  if (!payload.published) return t('common:integrationPanel.notPublished');
  if (!request?.wiki_commit)
    return t('common:integrationPanel.wikiUnconfirmed');
  return t(
    request.wiki_commit === request.code_commit
      ? 'common:integrationPanel.wikiNoChange'
      : 'common:integrationPanel.wikiIncluded'
  );
}

// An explicit null means Wiki maintenance started but its pre-Wiki commit
// could not be confirmed. Only ordinary sources use the observed HEAD.
export function integrationSelectionCommit(activity: WorkspaceActivity) {
  return activity.integration_code_commit === undefined
    ? activity.observed_head_oid
    : activity.integration_code_commit;
}

export function integrationSelectionIsCurrent(
  selected: IntegrationSelection[],
  activities: WorkspaceActivity[],
  targetBranch?: string
): boolean {
  return (
    selected.length > 0 &&
    selected.every(
      (s) =>
        !!s.expected_commit &&
        activities.some(
          (a) =>
            (!targetBranch || a.target_branch === targetBranch) &&
            a.current_issue_id === s.card_id &&
            a.workspace_id === s.workspace_id &&
            integrationSelectionCommit(a) === s.expected_commit
        )
    )
  );
}
