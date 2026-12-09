import { useTranslation } from 'react-i18next';
import { type ReactNode, type RefObject } from 'react';
import { FORMAT_TEXT_COMMAND, UNDO_COMMAND, type LexicalEditor } from 'lexical';
import {
  INSERT_UNORDERED_LIST_COMMAND,
  INSERT_ORDERED_LIST_COMMAND,
} from '@lexical/list';
import {
  TextB,
  TextItalic,
  TextStrikethrough,
  Code,
  ListBullets,
  ListNumbers,
  ArrowCounterClockwise,
  type Icon,
  CheckIcon,
} from '@phosphor-icons/react';
import { cn } from '../lib/cn';

interface ToolbarButtonProps {
  onClick: () => void;
  icon: Icon;
  label: string;
  active?: boolean;
  disabled?: boolean;
}

export function ToolbarButton({
  onClick,
  icon: Icon,
  label,
  active,
  disabled,
}: ToolbarButtonProps) {
  return (
    <button
      type="button"
      onMouseDown={(e) => e.preventDefault()}
      onClick={onClick}
      aria-label={label}
      title={label}
      disabled={disabled}
      className={cn(
        'p-half rounded-sm transition-colors disabled:opacity-50',
        active
          ? 'text-normal bg-panel'
          : 'text-low hover:text-normal hover:bg-panel/50'
      )}
    >
      <Icon className="size-icon-sm" weight="bold" />
    </button>
  );
}

interface StaticToolbarPluginProps {
  editorRef: RefObject<LexicalEditor>;
  saveStatus?: 'idle' | 'saved';
  extraActions?: ReactNode;
  /** Called when a formatting button is clicked while the editor is read-only.
   *  The parent should switch to edit mode; the command will be dispatched after. */
  onRequestEdit?: () => void;
  /** Whether the editor is currently in read-only / preview mode */
  readOnly?: boolean;
}

export function StaticToolbarPlugin({
  editorRef,
  saveStatus,
  extraActions,
  onRequestEdit,
  readOnly,
}: StaticToolbarPluginProps) {
  const { t } = useTranslation('common');

  /** Dispatch a command, switching to edit mode first if needed */
  const dispatch = (fn: (editor: LexicalEditor) => void) => {
    if (readOnly) {
      onRequestEdit?.();
      // Dispatch after a tick so the editor becomes editable first
      requestAnimationFrame(() => {
        const editor = editorRef.current;
        if (!editor?.isEditable()) return;
        editor.focus();
        fn(editor);
      });
    } else if (editorRef.current) {
      fn(editorRef.current);
    }
  };

  return (
    <div className="flex items-center gap-half mt-half px-base py-half border-t border-border/50">
      {/* Undo button */}
      <ToolbarButton
        onClick={() =>
          dispatch((editor) => editor.dispatchCommand(UNDO_COMMAND, undefined))
        }
        icon={ArrowCounterClockwise}
        label={t('editorToolbar.undo')}
      />

      {/* Separator */}
      <div className="w-px h-4 bg-border mx-half" />

      {/* Text formatting buttons */}
      <ToolbarButton
        onClick={() =>
          dispatch((editor) =>
            editor.dispatchCommand(FORMAT_TEXT_COMMAND, 'bold')
          )
        }
        icon={TextB}
        label={t('editorToolbar.bold')}
      />
      <ToolbarButton
        onClick={() =>
          dispatch((editor) =>
            editor.dispatchCommand(FORMAT_TEXT_COMMAND, 'italic')
          )
        }
        icon={TextItalic}
        label={t('editorToolbar.italic')}
      />
      <ToolbarButton
        onClick={() =>
          dispatch((editor) =>
            editor.dispatchCommand(FORMAT_TEXT_COMMAND, 'strikethrough')
          )
        }
        icon={TextStrikethrough}
        label={t('editorToolbar.strikethrough')}
      />
      <ToolbarButton
        onClick={() =>
          dispatch((editor) =>
            editor.dispatchCommand(FORMAT_TEXT_COMMAND, 'code')
          )
        }
        icon={Code}
        label={t('editorToolbar.inlineCode')}
      />

      {/* Separator */}
      <div className="w-px h-4 bg-border mx-half" />

      {/* List buttons */}
      <ToolbarButton
        onClick={() =>
          dispatch((editor) =>
            editor.dispatchCommand(INSERT_UNORDERED_LIST_COMMAND, undefined)
          )
        }
        icon={ListBullets}
        label={t('editorToolbar.bulletList')}
      />
      <ToolbarButton
        onClick={() =>
          dispatch((editor) =>
            editor.dispatchCommand(INSERT_ORDERED_LIST_COMMAND, undefined)
          )
        }
        icon={ListNumbers}
        label={t('editorToolbar.numberedList')}
      />

      {extraActions && (
        <>
          <div className="w-px h-4 bg-border mx-half" />
          <div className="flex items-center gap-half">{extraActions}</div>
        </>
      )}

      {/* Save Status Indicator */}
      {saveStatus && (
        <div
          className={cn(
            'ml-auto mr-base flex items-center transition-opacity duration-300',
            saveStatus === 'idle' ? 'opacity-0' : 'opacity-100'
          )}
        >
          <CheckIcon className="size-icon-sm text-success" weight="bold" />
        </div>
      )}
    </div>
  );
}
