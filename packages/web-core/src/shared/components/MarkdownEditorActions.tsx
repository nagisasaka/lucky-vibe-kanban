import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useLexicalComposerContext } from '@lexical/react/LexicalComposerContext';
import { $createCodeNode } from '@lexical/code';
import { $isLinkNode, $toggleLink } from '@lexical/link';
import { INSERT_CHECK_LIST_COMMAND } from '@lexical/list';
import { $createHeadingNode, $createQuoteNode } from '@lexical/rich-text';
import { $setBlocksType } from '@lexical/selection';
import {
  $deleteTableColumnAtSelection,
  $deleteTableRowAtSelection,
  $findCellNode,
  $findTableNode,
  $insertTableColumnAtSelection,
  $insertTableRowAtSelection,
  $setTableRowIsHeader,
  $isTableSelection,
  INSERT_TABLE_COMMAND,
} from '@lexical/table';
import {
  $caretFromPoint,
  $createParagraphNode,
  $findMatchingParent,
  $getChildCaret,
  $getRoot,
  $getSelection,
  $isElementNode,
  $isParagraphNode,
  $isRangeSelection,
  $isRootNode,
  $normalizeCaret,
  $setSelection,
  COMMAND_PRIORITY_LOW,
  HISTORY_PUSH_TAG,
  KEY_DOWN_COMMAND,
  REDO_COMMAND,
  type ElementNode,
  type RangeSelection,
} from 'lexical';
import { ArrowClockwise, ListChecks, LinkSimple } from '@phosphor-icons/react';
import { isScopedExternalMarkdownUrl } from '@vibe/ui/lib/markdownLinks';
import { ToolbarButton } from '@vibe/ui/components/StaticToolbarPlugin';

const blockTypes = {
  paragraph: $createParagraphNode,
  heading1: () => $createHeadingNode('h1'),
  heading2: () => $createHeadingNode('h2'),
  heading3: () => $createHeadingNode('h3'),
  quote: $createQuoteNode,
  codeBlock: () => $createCodeNode(),
};

const tableActions = {
  rowAfter: () => $insertTableRowAtSelection()?.getFirstChild()?.selectStart(),
  columnAfter: () => $insertTableColumnAtSelection()?.selectStart(),
  deleteRow: () => {
    const selection = $getSelection();
    if (!$isRangeSelection(selection)) return;
    const table = $findTableNode(selection.anchor.getNode());
    $deleteTableRowAtSelection();
    // In GFM the first remaining row is the header.
    if (table?.isAttached() && table.getChildrenSize() > 0) {
      $setTableRowIsHeader(table, 0, true);
    }
  },
  deleteColumn: $deleteTableColumnAtSelection,
};

const selectClass =
  'max-w-full rounded-sm border border-border bg-primary text-xs text-high';
const buttonClass =
  'rounded-sm p-half text-low hover:bg-panel/50 disabled:opacity-50';

function $selectedLink(selection: RangeSelection) {
  const node = selection.anchor.getNode();
  const link = $isLinkNode(node) ? node : node.getParent();
  return $isLinkNode(link) ? link : null;
}

function $isSelectionInTable(selection: RangeSelection): boolean {
  return !!(
    $findCellNode(selection.anchor.getNode()) ||
    $findCellNode(selection.focus.getNode())
  );
}

function $selectAfterBlockAtEnd(selection: RangeSelection) {
  if (!selection.isCollapsed()) return;
  const block = $findMatchingParent(selection.anchor.getNode(), (node) =>
    $isRootNode(node.getParent())
  );
  if (!$isElementNode(block) || $isParagraphNode(block)) return;
  const caret = $normalizeCaret($caretFromPoint(selection.anchor, 'previous'));
  const end = $normalizeCaret($getChildCaret(block, 'previous'));
  if (end.isSamePointCaret(caret)) {
    // Dispatch from the document boundary so the table command does not split
    // the block and leave an empty heading, list, quote, or code block.
    const offset = block.getIndexWithinParent() + 1;
    $getRoot().select(offset, offset);
  }
}

export function MarkdownEditorActions() {
  const [editor] = useLexicalComposerContext();
  const { t } = useTranslation('common');
  const lastSelection = useRef<RangeSelection | null>(null);
  const tableControl = useRef<HTMLSelectElement>(null);
  const [inCell, setInCell] = useState(false);
  const [inTable, setInTable] = useState(false);
  const [canSetLink, setCanSetLink] = useState(false);
  const [linkDraft, setLinkDraft] = useState<{
    url: string;
    existing: boolean;
  } | null>(null);
  const [invalidUrl, setInvalidUrl] = useState(false);
  const linkInput = useRef<HTMLInputElement>(null);
  const editingLink = linkDraft !== null;
  useEffect(() => {
    if (editingLink) linkInput.current?.focus();
  }, [editingLink]);

  useEffect(() => {
    const unregister = editor.registerUpdateListener(({ editorState }) => {
      editorState.read(() => {
        const selection = $getSelection();
        if (selection === null) return; // toolbar focus can clear the DOM selection
        if (!$isRangeSelection(selection)) {
          lastSelection.current = null;
          setInCell(false);
          setInTable($isTableSelection(selection));
          setCanSetLink(false);
          return;
        }
        lastSelection.current = selection.clone();
        setInTable($isSelectionInTable(selection));
        const cell = $findCellNode(selection.anchor.getNode());
        setInCell(
          cell !== null && cell.is($findCellNode(selection.focus.getNode()))
        );
        setCanSetLink(
          !selection.isCollapsed() || $selectedLink(selection) !== null
        );
      });
    });
    const unregisterContextKey = editor.registerCommand(
      KEY_DOWN_COMMAND,
      (event) => {
        if (
          !(
            event.key === 'ContextMenu' ||
            (event.shiftKey && event.key === 'F10')
          )
        )
          return false;
        const selection = $getSelection();
        if (
          !$isRangeSelection(selection) ||
          !$findCellNode(selection.anchor.getNode())
        )
          return false;
        event.preventDefault();
        tableControl.current?.focus();
        return true;
      },
      COMMAND_PRIORITY_LOW
    );

    return () => {
      unregister();
      unregisterContextKey();
    };
  }, [editor]);

  function apply(action: (selection: RangeSelection) => void) {
    if (!editor.isEditable()) return;
    editor.update(
      () => {
        const current = $getSelection();
        if (current !== null && !$isRangeSelection(current)) return;
        const selection =
          current ?? lastSelection.current?.clone() ?? $getRoot().selectEnd();
        if (!$isRangeSelection(selection)) return;
        if (selection !== current) $setSelection(selection);
        action(selection);
      },
      { tag: HISTORY_PUSH_TAG }
    );
  }

  function applyBlockStyle(action: (selection: RangeSelection) => void) {
    apply((selection) => {
      if (!$isSelectionInTable(selection)) action(selection);
    });
  }

  function openLinkEditor() {
    const selection = lastSelection.current;
    if (!selection) return;
    const url = editor
      .getEditorState()
      .read(() => $selectedLink(selection)?.getURL());
    setInvalidUrl(false);
    setLinkDraft({ url: url ?? '', existing: url !== undefined });
  }

  function saveLink(url: string | null) {
    apply(() => $toggleLink(url));
    setLinkDraft(null);
  }

  return (
    <div className="flex min-w-0 flex-wrap items-center gap-half">
      <ToolbarButton
        label={t('editorToolbar.redo')}
        onClick={() => editor.dispatchCommand(REDO_COMMAND, undefined)}
        icon={ArrowClockwise}
      />
      <ToolbarButton
        label={t('editorToolbar.checklist')}
        disabled={inTable}
        onClick={() =>
          applyBlockStyle(() =>
            editor.dispatchCommand(INSERT_CHECK_LIST_COMMAND, undefined)
          )
        }
        icon={ListChecks}
      />
      <select
        aria-label={t('editorToolbar.textStyle')}
        disabled={inTable}
        className={selectClass}
        value=""
        onChange={(event) => {
          const type = event.target.value as keyof typeof blockTypes;
          applyBlockStyle((selection) =>
            $setBlocksType<ElementNode>(selection, blockTypes[type])
          );
        }}
      >
        <option value="" disabled>
          {t('editorToolbar.textStyle')}
        </option>
        <option value="paragraph">{t('editorToolbar.paragraph')}</option>
        <option value="heading1">{t('editorToolbar.heading1')}</option>
        <option value="heading2">{t('editorToolbar.heading2')}</option>
        <option value="heading3">{t('editorToolbar.heading3')}</option>
        <option value="quote">{t('editorToolbar.quote')}</option>
        <option value="codeBlock">{t('editorToolbar.codeBlock')}</option>
      </select>
      <select
        aria-label={t('editorToolbar.table')}
        ref={tableControl}
        className={selectClass}
        value=""
        title={inCell ? t('editorToolbar.tableKeyboard') : undefined}
        onChange={(event) => {
          const action = event.target.value;
          apply((selection) => {
            const cell = $findCellNode(selection.anchor.getNode());
            if (action === 'insert') {
              if (!cell) {
                $selectAfterBlockAtEnd(selection);
                editor.dispatchCommand(INSERT_TABLE_COMMAND, {
                  rows: '2',
                  columns: '2',
                  includeHeaders: { rows: true, columns: false },
                });
              }
            } else if (cell?.is($findCellNode(selection.focus.getNode()))) {
              tableActions[action as keyof typeof tableActions]();
            }
          });
        }}
      >
        <option value="" disabled>
          {t('editorToolbar.table')}
        </option>
        <option value="insert" disabled={inCell}>
          {t('editorToolbar.insertTable')}
        </option>
        <optgroup label={t('editorToolbar.table')} disabled={!inCell}>
          <option value="rowAfter">{t('editorToolbar.rowAfter')}</option>
          <option value="columnAfter">{t('editorToolbar.columnAfter')}</option>
          <option value="deleteRow">{t('editorToolbar.deleteRow')}</option>
          <option value="deleteColumn">
            {t('editorToolbar.deleteColumn')}
          </option>
        </optgroup>
      </select>
      <ToolbarButton
        label={t('editorToolbar.link')}
        onClick={openLinkEditor}
        disabled={!canSetLink}
        icon={LinkSimple}
      />
      {linkDraft && (
        <div className="flex flex-wrap items-center gap-half basis-full">
          <input
            type="text"
            aria-label={t('editorToolbar.linkUrl')}
            aria-invalid={invalidUrl}
            className="min-w-0 flex-1 rounded-sm border border-border bg-primary px-half text-high"
            value={linkDraft.url}
            onChange={(event) => {
              setLinkDraft({ ...linkDraft, url: event.target.value });
              setInvalidUrl(false);
            }}
            onKeyDown={(event) => {
              if (event.key === 'Escape') {
                event.stopPropagation();
                setLinkDraft(null);
                editor.focus();
              }
              if (event.key === 'Enter') {
                event.preventDefault();
                event.stopPropagation();
                submitLink();
              }
            }}
            ref={linkInput}
          />
          <button type="button" className={buttonClass} onClick={submitLink}>
            {t('editorToolbar.applyLink')}
          </button>
          {linkDraft.existing && (
            <button
              type="button"
              className={buttonClass}
              onClick={() => saveLink(null)}
            >
              {t('editorToolbar.removeLink')}
            </button>
          )}
          {invalidUrl && (
            <span role="alert" className="text-error">
              {t('editorToolbar.invalidLink')}
            </span>
          )}
        </div>
      )}
    </div>
  );

  function submitLink() {
    const url = linkDraft?.url.trim();
    if (!url || !isScopedExternalMarkdownUrl(url) || !URL.canParse(url)) {
      setInvalidUrl(true);
      return;
    }
    saveLink(url);
  }
}
