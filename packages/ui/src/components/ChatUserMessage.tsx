import type { ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { PencilSimpleIcon } from '@phosphor-icons/react';
import { ChatEntryContainer } from './ChatEntryContainer';
import { Tooltip } from './Tooltip';

export interface ChatUserMessageRenderProps {
  content: string;
  workspaceId?: string;
}

interface ChatUserMessageProps {
  content: string;
  expanded?: boolean;
  onToggle?: () => void;
  className?: string;
  workspaceId?: string;
  onEdit?: () => void;
  isGreyed?: boolean;
  renderMarkdown: (props: ChatUserMessageRenderProps) => ReactNode;
}

export function ChatUserMessage({
  content,
  expanded = true,
  onToggle,
  className,
  workspaceId,
  onEdit,
  isGreyed,
  renderMarkdown,
}: ChatUserMessageProps) {
  const { t } = useTranslation('tasks');

  const headerActions =
    !isGreyed && onEdit ? (
      <div className="flex items-center gap-1">
        <Tooltip content={t('conversation.actions.edit')}>
          <button
            type="button"
            onClick={(e) => {
              e.stopPropagation();
              onEdit();
            }}
            className="p-1 rounded hover:bg-muted text-low hover:text-normal transition-colors"
            aria-label={t('conversation.actions.edit')}
          >
            <PencilSimpleIcon className="size-icon-xs" />
          </button>
        </Tooltip>
      </div>
    ) : undefined;

  return (
    <ChatEntryContainer
      variant="user"
      title={t('conversation.you')}
      expanded={expanded}
      onToggle={onToggle}
      className={className}
      isGreyed={isGreyed}
      headerRight={headerActions}
    >
      {renderMarkdown({ content, workspaceId })}
    </ChatEntryContainer>
  );
}
