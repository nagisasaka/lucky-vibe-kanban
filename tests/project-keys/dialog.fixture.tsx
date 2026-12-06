import React from "react";
import { AuthContext } from "../../packages/web-core/src/shared/hooks/auth/useAuth";
import { KanbanCardContent } from "@vibe/ui/components/KanbanCardContent";
import { createRoot } from "react-dom/client";
import NiceModal from "@ebay/nice-modal-react";
import { HotkeysProvider } from "react-hotkeys-hook";
import i18n from "i18next";
import { initReactI18next } from "react-i18next";
import { CreateRemoteProjectDialog } from "../../packages/web-core/src/shared/dialogs/kanban/CreateRemoteProjectDialog";
import jaCatalog from "../../packages/web-core/src/i18n/locales/ja.json";

const projects = jaCatalog.translations.projects;
const common = jaCatalog.translations.common;

void i18n.use(initReactI18next).init({
  lng: "ja",
  resources: { ja: { projects, common } },
  initImmediate: false,
});
createRoot(document.getElementById("root")!).render(
  <AuthContext.Provider value={{ isLoaded: true, isSignedIn: true, userId: "local" }}>
  <HotkeysProvider>
    <NiceModal.Provider>
      <KanbanCardContent
        displayId="LVK-161"
        title="New key issue"
        priority={null}
        tags={[]}
        assignees={[]}
      />
      <button
        onClick={() =>
          void CreateRemoteProjectDialog.show()
        }
      >
        Open
      </button>
    </NiceModal.Provider>
  </HotkeysProvider>
  </AuthContext.Provider>,
);
