import { toMarkdown } from 'mdast-util-to-markdown';
import { $generateNodesFromMdast, type PhrasingContent } from '@lexical/mdast';
import { $createLinkNode } from '@lexical/link';
import { $createTextNode, $isParagraphNode } from 'lexical';
import { formatFileSize } from '../lib/formatFileSize';
import { useCallback } from 'react';
import { useQuery } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import { SerializedLexicalNode, Spread } from 'lexical';
import { Download, File, HelpCircle, X } from 'lucide-react';
import { useWorkspaceAttachment } from './useWorkspaceAttachment';
import {
  createDecoratorNode,
  type DecoratorNodeConfig,
} from './create-decorator-node';

const ATTACHMENT_URL_STALE_TIME = 4 * 60 * 1000;

type AttachmentType = 'file' | 'thumbnail';

interface AttachmentUrlResult {
  url: string | null;
}

export interface CreateAttachmentNodeOptions {
  fetchAttachmentUrl?: (
    attachmentId: string,
    type: AttachmentType
  ) => Promise<string>;
}

export interface AttachmentData {
  src: string;
  label: string;
  title?: string | null;
  children?: PhrasingContent[];
}

export type SerializedAttachmentNode = Spread<
  {
    src: string;
    label: string;
  },
  SerializedLexicalNode
>;

function truncatePath(path: string, maxLength = 24): string {
  const filename = path.split('/').pop() || path;
  if (filename.length <= maxLength) return filename;
  return filename.slice(0, maxLength - 3) + '...';
}

function inferFormat(
  label: string,
  explicitFormat?: string | null
): string | null {
  if (explicitFormat) {
    return explicitFormat.toUpperCase();
  }

  const extension = label.split('.').pop()?.trim();
  if (!extension || extension === label) {
    return null;
  }

  return extension.toUpperCase();
}

function useAttachmentFileUrl(
  attachmentId: string | null,
  fetchAttachmentUrl: CreateAttachmentNodeOptions['fetchAttachmentUrl']
): AttachmentUrlResult {
  const query = useQuery({
    queryKey: ['attachment-url', attachmentId, 'file'],
    queryFn: () =>
      fetchAttachmentUrl
        ? fetchAttachmentUrl(attachmentId as string, 'file')
        : Promise.reject(new Error('Cloud attachment is unavailable')),
    enabled: !!attachmentId && !!fetchAttachmentUrl,
    staleTime: ATTACHMENT_URL_STALE_TIME,
  });

  return {
    url: query.data ?? null,
  };
}

function labelMarkup(nodes: PhrasingContent[]): React.ReactNode {
  return nodes.map((node, index) => {
    if (node.type === 'text') return node.value;
    if (node.type === 'inlineCode')
      return <code key={index}>{node.value}</code>;
    if (node.type === 'image') return node.alt;
    if ('children' in node) {
      const Tag =
        node.type === 'strong'
          ? 'strong'
          : node.type === 'emphasis'
            ? 'em'
            : node.type === 'delete'
              ? 'del'
              : 'span';
      return <Tag key={index}>{labelMarkup(node.children)}</Tag>;
    }
    return null;
  });
}

export function AttachmentMarkdownCard({
  data,
  options = {},
  onDoubleClickEdit,
  labelContent,
  onRemove,
}: {
  data: AttachmentData;
  labelContent?: React.ReactNode;
  options?: CreateAttachmentNodeOptions;
  onDoubleClickEdit?: (event: React.MouseEvent) => void;
  onRemove?: (event: React.MouseEvent) => void;
}): JSX.Element {
  const { t, i18n } = useTranslation('common');
  const { src, label } = data;

  const isWorkspaceAttachment = src.startsWith('.lvk/attachments/');
  const isPendingAttachment = src.startsWith('pending-attachment://');
  const isAttachment = isPendingAttachment || src.startsWith('attachment://');
  const attachmentId =
    !isPendingAttachment && isAttachment
      ? src.replace('attachment://', '')
      : null;

  const { url: attachmentUrl } = useAttachmentFileUrl(
    isAttachment && !isPendingAttachment ? attachmentId : null,
    options.fetchAttachmentUrl
  );

  const { metadata, unavailable } = useWorkspaceAttachment(src);

  const resolvedUrl =
    metadata?.proxy_url ?? (isAttachment ? attachmentUrl : null);
  const displayName = truncatePath(
    metadata?.file_name || label || src || t('kanban.previewFile')
  );
  const format = inferFormat(
    label || metadata?.file_name || src,
    metadata?.format
  );
  const sizeText = formatFileSize(
    metadata?.size_bytes,
    i18n.resolvedLanguage ?? i18n.language
  );
  const metadataLine =
    unavailable || (isAttachment && !resolvedUrl)
      ? t('kanban.attachments.unavailable')
      : metadata?.exists
        ? [format, sizeText].filter(Boolean).join(' · ')
        : null;

  const openUrl = useCallback(
    async (event: React.MouseEvent) => {
      event.preventDefault();
      event.stopPropagation();

      let nextUrl = resolvedUrl;
      if (!nextUrl && attachmentId && options.fetchAttachmentUrl) {
        nextUrl = await options.fetchAttachmentUrl(attachmentId, 'file');
      }

      if (!nextUrl) return;
      window.open(nextUrl, '_blank', 'noopener,noreferrer');
    },
    [attachmentId, resolvedUrl, options]
  );

  const handleDownload = useCallback(
    (event: React.MouseEvent) => {
      openUrl(event).catch((error) => {
        console.error('Failed to open attachment:', error);
      });
    },
    [openUrl]
  );

  const icon =
    isWorkspaceAttachment || isAttachment ? (
      <File className="w-5 h-5 text-muted-foreground" />
    ) : (
      <HelpCircle className="w-5 h-5 text-muted-foreground" />
    );

  return (
    <span
      className="group relative inline-flex items-center gap-1.5 pl-1.5 pr-5 py-1 ml-0.5 mr-0.5 bg-muted rounded border cursor-pointer border-border hover:border-muted-foreground transition-colors align-bottom"
      onClick={(event) => {
        openUrl(event).catch((error) => {
          console.error('Failed to open attachment:', error);
        });
      }}
      onDoubleClick={onDoubleClickEdit}
      role="button"
      tabIndex={0}
    >
      <span className="w-10 h-10 flex items-center justify-center bg-muted rounded flex-shrink-0">
        {icon}
      </span>
      <span className="flex flex-col min-w-0">
        <span className="markdown-resource-label text-xs text-muted-foreground truncate max-w-[120px]">
          {displayName === label
            ? (labelContent ??
              (data.children && labelMarkup(data.children)) ??
              displayName)
            : displayName}
        </span>
        {metadataLine && (
          <span className="text-[10px] text-muted-foreground/70 truncate max-w-[120px]">
            {metadataLine}
          </span>
        )}
      </span>
      {onRemove && (
        <button
          onClick={onRemove}
          className="absolute top-1 right-1 w-4 h-4 rounded-full bg-foreground/70 hover:bg-destructive flex items-center justify-center opacity-0 group-hover:opacity-100 transition-opacity"
          aria-label={t('kanban.removeImage')}
          type="button"
        >
          <X className="w-2.5 h-2.5 text-background" />
        </button>
      )}
      {resolvedUrl && (
        <button
          onClick={handleDownload}
          className={
            onRemove
              ? 'absolute top-1 right-6 w-4 h-4 rounded-full bg-foreground/70 hover:bg-foreground flex items-center justify-center opacity-0 group-hover:opacity-100 transition-opacity'
              : 'absolute top-1 right-1 w-4 h-4 rounded-full bg-foreground/70 hover:bg-foreground flex items-center justify-center opacity-0 group-hover:opacity-100 transition-opacity'
          }
          aria-label={t('kanban.downloadAttachment')}
          type="button"
        >
          <Download className="w-2.5 h-2.5 text-background" />
        </button>
      )}
    </span>
  );
}

export function attachmentMdast(data: AttachmentData) {
  return {
    type: 'link' as const,
    url: data.src,
    title: data.title,
    children: data.children ?? [{ type: 'text' as const, value: data.label }],
  };
}

function attachmentMarkdown(data: AttachmentData) {
  return toMarkdown({
    type: 'root',
    children: [
      {
        type: 'paragraph',
        children: [attachmentMdast({ ...data, children: undefined })],
      },
    ],
  }).trimEnd();
}

export function createAttachmentNode(options: CreateAttachmentNodeOptions) {
  const config: DecoratorNodeConfig<AttachmentData> = {
    type: 'attachment',
    source: attachmentMarkdown,
    $edit: (data) => {
      if (!data.children) return $createTextNode(attachmentMarkdown(data));
      const [paragraph] = $generateNodesFromMdast({
        type: 'root',
        children: [{ type: 'paragraph', children: data.children }],
      });
      const link = $createLinkNode(data.src, { title: data.title });
      return link.append(
        ...($isParagraphNode(paragraph)
          ? paragraph.getChildren()
          : [$createTextNode(data.label)])
      );
    },
    component: (props) => (
      <AttachmentMarkdownCard {...props} options={options} />
    ),
    domStyle: {
      display: 'inline-block',
      paddingLeft: '2px',
      paddingRight: '2px',
      verticalAlign: 'bottom',
    },
    keyboardSelectable: false,
    exportDOM: (data) => {
      const link = document.createElement('a');
      link.setAttribute('href', data.src);
      link.textContent = data.label;
      return link;
    },
  };

  const result = createDecoratorNode(config);

  return {
    AttachmentNode: result.Node,
    $createAttachmentNode: result.createNode,
    $isAttachmentNode: result.isNode,
  };
}
