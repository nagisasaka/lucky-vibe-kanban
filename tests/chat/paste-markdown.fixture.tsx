import React from "react";
import { createRoot } from "react-dom/client";
import { LexicalExtensionComposer } from "@lexical/react/LexicalExtensionComposer";
import { editorExtension } from "../markdown/editor-extension.fixture";
import { RichTextPlugin } from "@lexical/react/LexicalRichTextPlugin";
import { ContentEditable } from "@lexical/react/LexicalContentEditable";
import { LexicalErrorBoundary } from "@lexical/react/LexicalErrorBoundary";
import { PasteMarkdownPlugin } from "../../packages/ui/src/components/PasteMarkdownPlugin";

const markdown = editorExtension();
createRoot(document.getElementById("root")!).render(
  <LexicalExtensionComposer extension={markdown.extension} contentEditable={null}>
    <RichTextPlugin
      contentEditable={<ContentEditable aria-label="Editor" />}
      placeholder={null}
      ErrorBoundary={LexicalErrorBoundary}
    />
    <PasteMarkdownPlugin $parse={markdown.$parse} />
  </LexicalExtensionComposer>,
);
