import { useCallback, useEffect, useRef, useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import { useHostId } from '@/shared/providers/HostIdProvider';
import { attachmentsApi } from '@/shared/lib/api';
import type { LocalAttachmentMetadata } from '@vibe/ui/components/WorkspaceContext';
import {
  buildWorkspaceAttachmentMarkdown,
  issueAttachmentsQueryKey,
  isPreviewImageMimeType,
  toLocalAttachmentMetadata,
  workspaceAttachmentOriginalUrl,
} from '@/shared/lib/workspaceAttachments';

export function useSessionAttachments(
  workspaceId: string | undefined,
  sessionId: string | undefined,
  onInsertMarkdown: (markdown: string) => void
) {
  const hostId = useHostId();
  const client = useQueryClient();
  const scope = JSON.stringify([hostId, workspaceId, sessionId]);
  const currentScope = useRef(scope);
  currentScope.current = scope;
  const activeUpload = useRef<{ scope: string } | null>(null);
  const previewUrls = useRef(new Set<string>());
  const [isUploading, setIsUploading] = useState(false);
  const [uploadFailed, setUploadFailed] = useState(false);
  const [localAttachments, setLocalAttachments] = useState<
    LocalAttachmentMetadata[]
  >([]);

  const releasePreviews = useCallback(() => {
    for (const url of previewUrls.current) URL.revokeObjectURL(url);
    previewUrls.current.clear();
  }, []);

  useEffect(() => {
    setLocalAttachments([]);
    setIsUploading(false);
    setUploadFailed(false);
    return () => {
      activeUpload.current = null;
      releasePreviews();
    };
  }, [scope, releasePreviews]);

  const uploadFiles = useCallback(
    async (files: File[]) => {
      if (
        !workspaceId ||
        !files.length ||
        activeUpload.current?.scope === scope
      )
        return;
      const upload = { scope };
      activeUpload.current = upload;
      const isCurrent = () =>
        activeUpload.current === upload && currentScope.current === scope;
      setIsUploading(true);
      setUploadFailed(false);

      const previews: LocalAttachmentMetadata[] = [];
      const markdown: string[] = [];
      try {
        for (const file of files) {
          if (!isCurrent()) return;
          try {
            const attachment = await attachmentsApi.uploadForWorkspace(
              workspaceId,
              file,
              sessionId,
              hostId
            );
            if (attachment.issue_id) {
              void client.invalidateQueries({
                queryKey: issueAttachmentsQueryKey(attachment.issue_id),
              });
            }
            if (!isCurrent()) return;
            let previewUrl = null;
            if (sessionId) {
              previewUrl = workspaceAttachmentOriginalUrl(
                workspaceId,
                sessionId,
                attachment.file_path
              );
            } else if (isPreviewImageMimeType(attachment.mime_type)) {
              previewUrl = URL.createObjectURL(
                file.slice(0, file.size, attachment.mime_type)
              );
              previewUrls.current.add(previewUrl);
            }
            previews.push(toLocalAttachmentMetadata(attachment, previewUrl));
            markdown.push(buildWorkspaceAttachmentMarkdown(attachment));
          } catch (error) {
            if (isCurrent()) setUploadFailed(true);
            console.error(
              'Failed to save and place workspace attachment:',
              error
            );
          }
        }

        if (markdown.length > 0) {
          setLocalAttachments((previous) => [...previous, ...previews]);
          onInsertMarkdown(markdown.join('\n\n'));
        }
      } finally {
        if (isCurrent()) {
          activeUpload.current = null;
          setIsUploading(false);
        }
      }
    },
    [workspaceId, sessionId, onInsertMarkdown, hostId, scope, client]
  );

  const clearUploadedAttachments = useCallback(() => {
    releasePreviews();
    setLocalAttachments([]);
    setUploadFailed(false);
  }, [releasePreviews]);
  const uploadInProgress = useCallback(
    () => activeUpload.current?.scope === scope,
    [scope]
  );

  return {
    uploadFiles,
    uploadInProgress,
    isUploading,
    uploadFailed,
    localAttachments,
    clearUploadedAttachments,
  };
}
