import type { AttachmentResponse } from 'shared/types';
import type { LocalAttachmentMetadata } from '@vibe/ui/components/WorkspaceContext';

export function issueAttachmentsQueryKey(issueId: string, projectId?: string) {
  return [
    'issue-attachments',
    issueId,
    ...(projectId ? [projectId] : []),
  ] as const;
}

function escapeMarkdownLabel(value: string): string {
  return value.replace(/[[\]\\]/g, '\\$&');
}

// Match the formats the original endpoint serves inline.
const previewImageMimeTypes = new Set([
  'image/png',
  'image/jpeg',
  'image/gif',
  'image/webp',
  'image/bmp',
  'image/x-icon',
  'image/tiff',
]);

export function isPreviewImageMimeType(
  mimeType?: string | null
): mimeType is string {
  return mimeType != null && previewImageMimeTypes.has(mimeType);
}

export function buildWorkspaceAttachmentMarkdown(attachment: {
  original_name: string;
  file_path: string;
  mime_type?: string | null;
}): string {
  const label = escapeMarkdownLabel(attachment.original_name);
  const link = `[${label}](${attachment.file_path})`;
  return isPreviewImageMimeType(attachment.mime_type) ? `!${link}` : link;
}

export function toLocalAttachmentMetadata(
  attachment: AttachmentResponse,
  previewUrl: string | null
): LocalAttachmentMetadata {
  return {
    path: attachment.file_path,
    proxy_url: previewUrl,
    file_name: attachment.original_name,
    size_bytes: Number(attachment.size_bytes),
    format: attachment.mime_type?.split('/')[1] ?? 'bin',
    mime_type: attachment.mime_type ?? 'application/octet-stream',
  };
}

export function workspaceAttachmentOriginalUrl(
  workspaceId: string,
  sessionId: string,
  filePath: string
): string {
  const fileName = filePath.split('/').at(-1) ?? '';
  const query = new URLSearchParams({ session_id: sessionId });
  return `/api/workspaces/${workspaceId}/attachments/file/${encodeURIComponent(fileName)}?${query}`;
}
