import { useEffect, useRef } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { getIssueDetail } from '@/shared/lib/remoteApi';

export const issueDetailKey = (issueId: string) =>
  ['issue-detail', issueId] as const;

export function useIssueDetail(
  issueId: string | null | undefined,
  revision?: string
) {
  const client = useQueryClient();
  const observed = useRef({ issueId, revision });
  useEffect(() => {
    const previous = observed.current;
    observed.current = { issueId, revision };
    if (
      issueId &&
      revision !== undefined &&
      previous.issueId === issueId &&
      previous.revision !== revision
    ) {
      void client.invalidateQueries({
        queryKey: issueDetailKey(issueId),
        exact: true,
      });
    }
  }, [client, issueId, revision]);
  // Keep the last successful body on background failures. A changing summary
  // revision must never tear down the version editor and discard dirty drafts.
  return useQuery({
    queryKey: issueDetailKey(issueId ?? ''),
    queryFn: ({ signal }) => getIssueDetail(issueId!, signal),
    enabled: Boolean(issueId),
  });
}
