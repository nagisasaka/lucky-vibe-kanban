import { useLayoutEffect, useState } from 'react';
import { createPortal } from 'react-dom';
import { useLexicalComposerContext } from '@lexical/react/LexicalComposerContext';
import { CodeNode } from '@lexical/code';
import { $nodesOfType, setDOMUnmanaged, type NodeKey } from 'lexical';
import { MermaidDiagram } from './MermaidDiagram';

type Preview = { chart: string; host: HTMLDivElement };

// Leave the CodeNode and its source children under Lexical's control.
export function LexicalMermaidPreview({ theme }: { theme: 'light' | 'dark' }) {
  const [editor] = useLexicalComposerContext();
  const [previews, setPreviews] = useState(new Map<NodeKey, Preview>());

  useLayoutEffect(() => {
    let mounted = new Map<NodeKey, Preview>();
    const refresh = () => {
      const next = new Map<NodeKey, Preview>();
      editor.getEditorState().read(() => {
        for (const node of $nodesOfType(CodeNode)) {
          if (node.getLanguage() !== 'mermaid') continue;
          const key = node.getKey();
          const element = editor.getElementByKey(key);
          if (!element) continue;

          const previous = mounted.get(key);
          const chart = node.getTextContent();
          if (previous?.host.parentElement === element) {
            next.set(
              key,
              previous.chart === chart ? previous : { ...previous, chart }
            );
            continue;
          }
          const host = element.ownerDocument.createElement('div');
          host.dataset.mermaidPreview = '';
          setDOMUnmanaged(host, { captureSelection: true });
          element.appendChild(host);
          next.set(key, { chart, host });
        }
      });
      for (const [key, { host }] of mounted) {
        if (next.get(key)?.host !== host) host.remove();
      }
      if (
        next.size !== mounted.size ||
        [...next].some(([key, preview]) => mounted.get(key) !== preview)
      ) {
        mounted = next;
        setPreviews(next);
      }
    };
    const unregister = editor.registerUpdateListener(
      ({ dirtyElements, dirtyLeaves }) => {
        if (dirtyElements.size || dirtyLeaves.size) refresh();
      }
    );
    refresh();
    return () => {
      unregister();
      for (const { host } of mounted.values()) host.remove();
    };
  }, [editor]);

  return [...previews].map(([key, { host, chart }]) =>
    createPortal(<MermaidDiagram chart={chart} theme={theme} />, host, key)
  );
}
