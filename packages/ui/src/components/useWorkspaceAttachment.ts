import { useQuery } from '@tanstack/react-query';
import {
  workspaceAttachmentQueryKey,
  useWorkspaceId,
  useSessionId,
  useLocalAttachments,
} from './WorkspaceContext';

interface AttachmentMetadata {
  exists: boolean;
  file_name?: string | null;
  size_bytes?: bigint | null;
  format?: string | null;
  proxy_url?: string | null;
}

export function useWorkspaceAttachment(src: string) {
  const workspaceId = useWorkspaceId();
  const sessionId = useSessionId();
  const localAttachment = useLocalAttachments().find(
    (attachment) => attachment.path === src
  );
  const isWorkspaceAttachment = src.startsWith('.lvk/attachments/');
  const query = useQuery({
    queryKey: [...workspaceAttachmentQueryKey, workspaceId, sessionId, src],
    queryFn: async ({ signal }): Promise<AttachmentMetadata> => {
      if (!workspaceId || !sessionId) return { exists: false };
      const params = new URLSearchParams({ path: src, session_id: sessionId });
      const response = await fetch(
        `/api/workspaces/${workspaceId}/attachments/metadata?${params}`,
        { cache: 'no-store', signal }
      );
      if ([401, 403, 404, 410].includes(response.status)) {
        return { exists: false };
      }
      if (!response.ok)
        throw new Error('Attachment metadata could not be loaded');
      const { data } = await response.json();
      return data ?? { exists: false };
    },
    enabled: isWorkspaceAttachment && !!workspaceId && !!sessionId,
    staleTime: 0,
  });

  const metadata = query.isError
    ? { exists: false }
    : (query.data ??
      (localAttachment && {
        exists: true,
        file_name: localAttachment.file_name,
        size_bytes: BigInt(localAttachment.size_bytes),
        format: localAttachment.format,
        proxy_url: localAttachment.proxy_url,
      }));

  return {
    localAttachment,
    metadata,
    isLoading: query.isLoading && !localAttachment,
    unavailable:
      isWorkspaceAttachment &&
      (metadata?.exists === false ||
        (!localAttachment && (!workspaceId || !sessionId))),
  };
}
