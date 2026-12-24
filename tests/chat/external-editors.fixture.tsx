import { GeneralSettingsSection } from "../../packages/web-core/src/shared/dialogs/settings/settings/GeneralSettingsSection";
import { SettingsDirtyProvider } from "../../packages/web-core/src/shared/dialogs/settings/settings/SettingsDirtyContext";
import React, { useState } from "react";
import { createRoot } from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import NiceModal from "@ebay/nice-modal-react";
import { HotkeysProvider } from "react-hotkeys-hook";
import i18n from "i18next";
import { initReactI18next } from "react-i18next";
import { ExternalEditorSettings } from "../../packages/web-core/src/shared/components/ExternalEditorSettings";
import { EditorSelectionDialog } from "../../packages/web-core/src/shared/dialogs/command-bar/EditorSelectionDialog";
import { UserSystemContext } from "../../packages/web-core/src/shared/hooks/useUserSystem";
import { useUserSystemController } from "../../packages/web-core/src/shared/hooks/useUserSystemController";
import type { UpdateConfig, UserSystemInfo } from "../../shared/types";
import enCatalog from "../../packages/web-core/src/i18n/locales/en.json";
import jaCatalog from "../../packages/web-core/src/i18n/locales/ja.json";

const enCommon = enCatalog.translations.common;
const enSettings = enCatalog.translations.settings;
const common = jaCatalog.translations.common;
const settings = jaCatalog.translations.settings;

const api = window as any;
api.saved = {
  editor: {
    entries: [
      {
        name: "VS Code",
        uri_template:
          "vscode://vscode-remote/ssh-remote+<lvk_hostname><lvk_workspace_dir>",
      },
    ],
  },
  git_branch_prefix: "keep",
  theme: "SYSTEM",
  language: "ja",
  executor_profile: { executor: "CLAUDE_CODE", variant: null },
};
api.saveCount = 0;
api.requests = [];
api.resolve = async (kind: string, id: string, request: any) => {
  api.requests.push({ kind, id, request });
  await new Promise((resolve) => setTimeout(resolve, 80));
  if (id === "missing" || api.failWorkspace)
    throw new Error(
      "Editor directory is unavailable; no worktree will be created",
    );
  return {
    entries: api.saved.editor.entries.map((entry: any) => {
      const unavailable =
        entry.uri_template.includes("<lvk_file_path>") && !request.file_path;
      return {
        name: entry.name,
        url: unavailable
          ? null
          : entry.uri_template
              .replaceAll("<lvk_workspace_dir>", "/workspace/repo")
              .replaceAll("<lvk_file_path>", "/workspace/repo/file.txt"),
        unavailable_reason: unavailable
          ? "This template requires a file; select a file to use it"
          : null,
      };
    }),
  };
};
void i18n.use(initReactI18next).init({
  lng: "ja",
  resources: {
    ja: { settings, common },
    en: { settings: enSettings, common: enCommon },
  },
  initImmediate: false,
});
api.__setUiLanguage = (locale: string) => i18n.changeLanguage(locale);
const load = async () =>
  ({
    config: structuredClone(api.saved),
    revision: String(api.saveCount),
  }) as UserSystemInfo;
const save = async ({ config, expected_revision }: UpdateConfig) => {
  if (expected_revision !== String(api.saveCount)) throw new Error("Stale");
  if (api.rejectSave) throw new Error("Invalid URI template (fixture)");
  api.saved = structuredClone(config);
  api.saveCount++;
  return { config, revision: String(api.saveCount) };
};
const queryKey = ["user-system", "fixture"];

function Fixture() {
  const { value } = useUserSystemController({ queryKey, load, save });
  const [message, setMessage] = useState("");
  const [draft, setDraft] = useState(api.saved.editor);
  const [general, setGeneral] = useState(false);
  if (!value.config) return <p>Loading</p>;
  return (
    <UserSystemContext.Provider value={value}>
      <NiceModal.Provider>
        <main className="mx-auto max-w-3xl space-y-base bg-primary p-base text-normal">
          <h1>外部エディター連携</h1>
          {general ? (
            <SettingsDirtyProvider>
              <GeneralSettingsSection />
            </SettingsDirtyProvider>
          ) : (
            <ExternalEditorSettings
              value={draft}
              onChange={setDraft}
            />
          )}
          <button onClick={() => setGeneral(!general)}>General settings</button>
          <button
            onClick={async () => {
              await value.updateAndSaveConfig({ editor: draft });
              setMessage("Saved");
            }}
          >
            Save
          </button>
          <button onClick={() => value.reloadSystem()}>Reload</button>
          <button
            onClick={() =>
              EditorSelectionDialog.show({ selectedAttemptId: "workspace" })
            }
          >
            Workspace menu
          </button>
          <button
            onClick={() =>
              EditorSelectionDialog.show({
                selectedAttemptId: "workspace",
                repoId: "repo",
                filePath: "file.txt",
              })
            }
          >
            File menu
          </button>
          <button
            onClick={() =>
              EditorSelectionDialog.show({
                selectedAttemptId: "workspace",
                repoId: "repo",
              })
            }
          >
            Worktree repo menu
          </button>
          <button
            onClick={() => EditorSelectionDialog.show({ repoId: "repo" })}
          >
            Original repo menu
          </button>
          <button
            onClick={() =>
              EditorSelectionDialog.show({ selectedAttemptId: "missing" })
            }
          >
            Missing menu
          </button>
          <p role="status">{message}</p>
        </main>
      </NiceModal.Provider>
    </UserSystemContext.Provider>
  );
}
createRoot(document.getElementById("root")!).render(
  <QueryClientProvider client={new QueryClient()}>
    <HotkeysProvider>
      <Fixture />
    </HotkeysProvider>
  </QueryClientProvider>,
);
