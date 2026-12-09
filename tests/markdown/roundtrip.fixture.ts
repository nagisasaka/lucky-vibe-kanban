import { buildEditorFromExtensions } from '@lexical/extension';
import { $createParagraphNode, $createTextNode, $getRoot } from 'lexical';
import { editorExtension } from './editor-extension.fixture';
import { $serializeMarkdown } from '../../packages/ui/src/components/markdown-editor-extension';

export function roundTrip(source: string, edit = false): string {
  const markdown = editorExtension();
  const editor = buildEditorFromExtensions(markdown.extension);
  try {
    editor.update(() => {
      markdown.$load(source);
      if (edit) $getRoot().append($createParagraphNode().append($createTextNode('Edited elsewhere.')));
    }, { discrete: true });
    return editor.getEditorState().read($serializeMarkdown, { editor });
  } finally {
    editor.dispose();
  }
}
