import { createMarkdownEditorExtension } from '../../packages/ui/src/components/markdown-editor-extension';
import { createImageNode } from '../../packages/ui/src/components/image-node';
import { createAttachmentNode } from '../../packages/ui/src/components/attachment-node';
import { $replaceMarkdown } from '../../packages/ui/src/components/MarkdownSyncPlugin';

export function editorExtension(acceptPastedImages = true) {
  const markdown = createMarkdownEditorExtension({
    image: createImageNode({ acceptPastedImages, openImagePreview: () => {} }),
    attachment: createAttachmentNode({}),
    plainText: false,
  });
  return {
    ...markdown,
    $load(source: string) {
      $replaceMarkdown(markdown.$parse(source));
    },
  };
}
