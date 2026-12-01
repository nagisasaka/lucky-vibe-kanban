import { createRoot } from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { LexicalComposer } from "@lexical/react/LexicalComposer";
import { ContentEditable } from "@lexical/react/LexicalContentEditable";
import { LexicalErrorBoundary } from "@lexical/react/LexicalErrorBoundary";
import { RichTextPlugin } from "@lexical/react/LexicalRichTextPlugin";
import {
  SessionContext,
  WorkspaceContext,
} from "../../packages/ui/src/components/WorkspaceContext";
import { createEditor } from "lexical";
import {
  $convertFromMarkdownString,
  $convertToMarkdownString,
} from "@lexical/markdown";
import { createAttachmentNode } from "../../packages/ui/src/components/attachment-node";
import { createImageNode } from "../../packages/ui/src/components/image-node";

const attachment = createAttachmentNode({});
const image = createImageNode({ openImagePreview: () => {} });
const transformers = [
  image.IMAGE_TRANSFORMER,
  attachment.ATTACHMENT_TRANSFORMER,
];
const editor = createEditor({
  namespace: "lvk-attachments",
  nodes: [attachment.AttachmentNode, image.ImageNode],
  onError: (error) => {
    throw error;
  },
});
(window as any).parseAttachments = (markdown: string) => {
  editor.update(() => $convertFromMarkdownString(markdown, transformers), {
    discrete: true,
  });
  return editor.getEditorState().read(() => ({
    markdown: $convertToMarkdownString(transformers),
    state: editor.getEditorState().toJSON(),
  }));
};

const draftImage = createImageNode({
  acceptPastedImages: false,
  openImagePreview: () => {},
});
const root = createRoot(
  document.body.appendChild(document.createElement("div")),
);
const client = new QueryClient();

(window as any).renderAttachments = (markdown: string, draft: boolean) => {
  root.render(
    <QueryClientProvider client={client}>
      <WorkspaceContext.Provider value={draft ? undefined : "workspace-id"}>
        <SessionContext.Provider value={draft ? undefined : "session-id"}>
          <LexicalComposer
            key={draft ? "draft" : "history"}
            initialConfig={{
              namespace: "attachment-display",
              nodes: [
                attachment.AttachmentNode,
                draft ? draftImage.ImageNode : image.ImageNode,
              ],
              editable: draft,
              editorState: () => {
                if (markdown)
                  $convertFromMarkdownString(markdown, transformers);
              },
              onError: (error) => {
                throw error;
              },
            }}
          >
            <RichTextPlugin
              contentEditable={
                <ContentEditable aria-label="Attachment editor" />
              }
              placeholder={null}
              ErrorBoundary={LexicalErrorBoundary}
            />
          </LexicalComposer>
        </SessionContext.Provider>
      </WorkspaceContext.Provider>
    </QueryClientProvider>,
  );
};
