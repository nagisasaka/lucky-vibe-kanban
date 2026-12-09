import { createRoot } from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MarkdownPreview } from "../../packages/web-core/src/shared/components/MarkdownPreview";
import { LexicalExtensionComposer } from "@lexical/react/LexicalExtensionComposer";
import { defineExtension } from "lexical";
import { buildEditorFromExtensions } from "@lexical/extension";
import { editorExtension } from "../markdown/editor-extension.fixture";
import { $serializeMarkdown } from "../../packages/ui/src/components/markdown-editor-extension";
import { ContentEditable } from "@lexical/react/LexicalContentEditable";
import { LexicalErrorBoundary } from "@lexical/react/LexicalErrorBoundary";
import { RichTextPlugin } from "@lexical/react/LexicalRichTextPlugin";
import {
  SessionContext,
  WorkspaceContext,
} from "../../packages/ui/src/components/WorkspaceContext";
const history = editorExtension();
const draftEditor = editorExtension(false);
const editor = buildEditorFromExtensions(history.extension);
(window as any).parseAttachments = (markdown: string) => {
  editor.update(() => history.$load(markdown), {
    discrete: true,
  });
  return editor.getEditorState().read(() => ({
    markdown: $serializeMarkdown(),
    state: editor.getEditorState().toJSON(),
  }), { editor });
};

const root = createRoot(
  document.body.appendChild(document.createElement("div")),
);
const client = new QueryClient();

(window as any).renderAttachments = (markdown: string, draft: boolean) => {
  const markdownEditor = draft ? draftEditor : history;
  const extension = defineExtension({
    name: 'attachment-display',
    editable: draft,
    dependencies: [markdownEditor.extension],
    $initialEditorState: () => markdownEditor.$load(markdown),
  });
  root.render(
    <QueryClientProvider client={client}>
      <WorkspaceContext.Provider value={draft ? undefined : "workspace-id"}>
        <SessionContext.Provider value={draft ? undefined : "session-id"}>
          {draft ? (
          <LexicalExtensionComposer
            key={draft ? "draft" : "history"}
            extension={extension}
            contentEditable={null}
          >
            <RichTextPlugin
              contentEditable={
                <ContentEditable aria-label="Attachment editor" />
              }
              placeholder={null}
              ErrorBoundary={LexicalErrorBoundary}
            />
          </LexicalExtensionComposer>
          ) : <MarkdownPreview scoped content={markdown} theme="light" />}
        </SessionContext.Provider>
      </WorkspaceContext.Provider>
    </QueryClientProvider>,
  );
};
