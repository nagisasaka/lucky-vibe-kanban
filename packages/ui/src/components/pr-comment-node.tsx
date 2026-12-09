import { useCallback } from 'react';
import { SerializedLexicalNode, Spread } from 'lexical';
import { PrCommentCard } from './pr-comment-card';
import {
  createDecoratorNode,
  type DecoratorNodeConfig,
  type GeneratedDecoratorNode,
} from './create-decorator-node';

/**
 * Normalized comment data stored in the node.
 * Uses string IDs (bigint converted) and consistent field names.
 */
export interface NormalizedComment {
  id: string;
  comment_type: 'general' | 'review';
  author: string;
  body: string;
  created_at: string;
  url?: string | null;
  // Review-specific (optional)
  path?: string;
  line?: number | null;
  diff_hunk?: string | null;
}

export type SerializedPrCommentNode = Spread<
  NormalizedComment,
  SerializedLexicalNode
>;

export function PrCommentMarkdownCard({
  data,
  onDoubleClickEdit,
}: {
  data: NormalizedComment;
  onDoubleClickEdit?: (event: React.MouseEvent) => void;
}): JSX.Element {
  const handleClick = useCallback(
    (event: React.MouseEvent) => {
      event.preventDefault();
      event.stopPropagation();
      // Open URL in new tab if available
      if (data.url && /^https:\/\//i.test(data.url)) {
        window.open(data.url, '_blank', 'noopener,noreferrer');
      }
    },
    [data.url]
  );

  return (
    <PrCommentCard
      author={data.author}
      body={data.body}
      createdAt={data.created_at}
      url={data.url && /^https:\/\//i.test(data.url) ? data.url : undefined}
      commentType={data.comment_type}
      path={data.path}
      line={data.line}
      diffHunk={data.diff_hunk}
      variant="full"
      onClick={handleClick}
      onDoubleClick={onDoubleClickEdit}
    />
  );
}

const config: DecoratorNodeConfig<NormalizedComment> = {
  type: 'github-comment',
  inline: false,
  source: (data) => '```gh-comment\n' + JSON.stringify(data) + '\n```',
  component: PrCommentMarkdownCard,
  exportDOM: (data) => {
    const span = document.createElement('span');
    span.setAttribute('data-pr-comment-id', data.id);
    span.textContent = `PR comment by @${data.author}: ${data.body}`;
    return span;
  },
};

const result = createDecoratorNode(config);

export const PrCommentNode = result.Node;
export type PrCommentNodeInstance = GeneratedDecoratorNode<NormalizedComment>;
export const $createPrCommentNode = result.createNode;
export const $isPrCommentNode = result.isNode;
export function parsePrComment(source: string): NormalizedComment | undefined {
  try {
    const value: NormalizedComment = JSON.parse(source);
    if (
      value &&
      typeof value.id === 'string' &&
      (value.comment_type === 'general' || value.comment_type === 'review') &&
      typeof value.author === 'string' &&
      typeof value.body === 'string' &&
      typeof value.created_at === 'string' &&
      (value.path == null || typeof value.path === 'string') &&
      (value.line == null || typeof value.line === 'number') &&
      (value.url == null || typeof value.url === 'string') &&
      (value.diff_hunk == null || typeof value.diff_hunk === 'string')
    )
      return value;
  } catch {
    // An invalid payload is ordinary fenced code.
  }
}
