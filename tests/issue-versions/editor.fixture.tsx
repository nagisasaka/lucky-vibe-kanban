// Production version controller and Lexical editor; only HTTP is mocked by the runner.
import { useContext, useState } from "react";
import { createRoot } from "react-dom/client";
import i18n from "i18next";
import { initReactI18next } from "react-i18next";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { IssueVersionEditor } from "../../packages/web-core/src/pages/kanban/IssueVersionEditor";
import { DesignNotePanel } from "../../packages/web-core/src/features/design-notes/ui/DesignNotePanel";
import { MarkdownPreview } from "../../packages/web-core/src/shared/components/MarkdownPreview";
import WYSIWYGEditor from "../../packages/web-core/src/shared/components/WYSIWYGEditor";
import { ThemeProviderContext } from "../../packages/web-core/src/shared/hooks/useTheme";
import enCatalog from "../../packages/web-core/src/i18n/locales/en.json";

const common = enCatalog.translations.common;

i18n
  .use(initReactI18next)
  .init({ lng: "en", resources: { en: { common } }, initImmediate: false });
const client = new QueryClient({
  defaultOptions: { queries: { retry: false } },
});
function Fixture() {
  const [revision, setRevision] = useState("1");
  const [current, setCurrent] = useState<string | null | undefined>(undefined);
  const [mermaid, setMermaid] = useState(false);
  const [editing, setEditing] = useState(false);
  const [resolvedTheme, setTheme] = useState<"light" | "dark">("light");
  const theme = useContext(ThemeProviderContext);
  Object.assign(window, { observeRevision: setRevision, setMermaid });
  return (
    <QueryClientProvider client={client}>
      <ThemeProviderContext.Provider value={{ ...theme, resolvedTheme }}>
        <main className="bg-primary text-normal p-base">
          <output id="current-description">{current}</output>
          {mermaid && (
            <>
              <button onClick={() => setEditing(!editing)}>
                Toggle Issue editing
              </button>
              <button
                onClick={() =>
                  setTheme(resolvedTheme === "light" ? "dark" : "light")
                }
              >
                Toggle theme
              </button>
            </>
          )}
          <section aria-label="Issue description">
            <IssueVersionEditor
              key={String(mermaid)}
              issueId="issue"
              projectId="project"
              observedIssueRevision={revision}
              onCurrentDescription={setCurrent}
              editorProps={{
                value: "",
                disabled: mermaid && !editing,
                plainText: !mermaid,
                hideActions: !mermaid,
              }}
            />
          </section>
          {mermaid && (
            <>
              <DesignNotePanel projectId="project" />
              <section aria-label="Wiki">
                <MarkdownPreview
                  content={current ?? ""}
                  theme={resolvedTheme}
                />
              </section>
              <section aria-label="Default editor">
                <WYSIWYGEditor value={current ?? ""} disabled />
              </section>
            </>
          )}
        </main>
      </ThemeProviderContext.Provider>
    </QueryClientProvider>
  );
}
createRoot(document.getElementById("root")!).render(<Fixture />);
