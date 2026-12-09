import { useLayoutEffect, useRef, type MutableRefObject } from 'react';
import { useLexicalComposerContext } from '@lexical/react/LexicalComposerContext';
import {
  $addUpdateTag,
  $createParagraphNode,
  $getRoot,
  SKIP_DOM_SELECTION_TAG,
  type EditorState,
  type LexicalNode,
  type LexicalEditor,
} from 'lexical';
import { $getPlainText } from '../lib/plainTextEditor';
import {
  $isMarkdownBlockDecorator,
  $serializeMarkdown,
} from './markdown-editor-extension';

type Props = {
  value: string;
  plainText?: boolean;
  $load: (value: string) => void;
  onChange?: (markdown: string) => void;
  onError?: (error: unknown) => void;
  submitValueRef?: MutableRefObject<(() => boolean) | undefined>;
  editable: boolean;
};

const SYNC_TAG = 'markdown-sync';

export function $replaceMarkdown(nodes: LexicalNode[]) {
  const root = $getRoot();
  root.clear();
  // Keep a text position at document edges and between inert blocks.
  nodes.forEach((node, index) => {
    if (
      $isMarkdownBlockDecorator(node) &&
      (index === 0 || $isMarkdownBlockDecorator(nodes[index - 1]))
    ) {
      root.append($createParagraphNode());
    }
    root.append(node);
  });
  if (nodes.length === 0 || $isMarkdownBlockDecorator(nodes.at(-1))) {
    root.append($createParagraphNode());
  }
}

export function MarkdownSyncPlugin({
  value,
  plainText = false,
  $load,
  onChange,
  onError,
  submitValueRef,
  editable,
}: Props) {
  const [editor] = useLexicalComposerContext();
  const baseline = useRef<{
    editor: LexicalEditor;
    source: string;
    normalized: string;
    published: string;
  }>();
  const failedLoad = useRef(false);

  useLayoutEffect(() => {
    editor.setEditable(editable);
  }, [editor, editable]);

  useLayoutEffect(() => {
    const current = baseline.current;
    if (
      !failedLoad.current &&
      current?.editor === editor &&
      current.published === value
    )
      return;
    editor.update(
      () => {
        const previousNodes = $getRoot().getChildren();
        try {
          $load(value);
          const normalized = plainText ? $getPlainText() : $serializeMarkdown();
          baseline.current = {
            editor,
            source: value,
            normalized,
            published: value,
          };
          failedLoad.current = false;
          onError?.(undefined);
          if (editor.getRootElement()?.contains(document.activeElement)) {
            const selection = $getRoot().getLastChild()?.selectEnd();
            if (plainText) selection?.setFormat(0);
          } else {
            $addUpdateTag(SKIP_DOM_SELECTION_TAG);
          }
        } catch (error) {
          $replaceMarkdown(previousNodes);
          failedLoad.current = true;
          onError?.(error);
        }
      },
      { tag: SYNC_TAG, discrete: true }
    );
  }, [editor, value, $load, plainText, onError]);

  useLayoutEffect(() => {
    const publish = (state: EditorState) => {
      const current = baseline.current;
      if (current?.editor !== editor || failedLoad.current) return false;
      try {
        const normalized = state.read(
          () => (plainText ? $getPlainText() : $serializeMarkdown()),
          { editor }
        );
        const markdown =
          normalized === current.normalized ? current.source : normalized;
        if (markdown !== current.published) {
          current.published = markdown;
          onChange?.(markdown);
        }
        onError?.(undefined);
        return true;
      } catch (error) {
        onError?.(error);
        return false;
      }
    };
    if (submitValueRef)
      submitValueRef.current = () => publish(editor.getEditorState());
    const unregister = editor.registerUpdateListener(
      ({ editorState, tags, dirtyLeaves, dirtyElements }) => {
        if (
          editable &&
          onChange &&
          !tags.has(SYNC_TAG) &&
          (dirtyLeaves.size || dirtyElements.size)
        ) {
          publish(editorState);
        }
      }
    );
    return () => {
      unregister();
      if (submitValueRef) submitValueRef.current = undefined;
    };
  }, [editor, editable, onChange, onError, plainText, submitValueRef]);

  return null;
}
