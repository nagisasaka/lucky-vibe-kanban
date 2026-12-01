import { useProjectViewStore } from "../../../packages/web-core/src/features/kanban/model/projectViewStore";
import i18n from "i18next";
import { initReactI18next } from "react-i18next";
import { History } from "./History";
import { createRoot } from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { HotkeysProvider } from "react-hotkeys-hook";
import { IntegrationPanel } from "../../../packages/web-core/src/features/kanban/ui/IntegrationPanel";
import "../../../packages/web-core/src/app/styles/new/index.css";
import enCatalog from "../../../packages/web-core/src/i18n/locales/en.json";

const common = enCatalog.translations.common;
i18n
  .use(initReactI18next)
  .init({ lng: "en", resources: { en: { common } }, defaultNS: "common" });
createRoot(document.getElementById("root")!).render(
  <QueryClientProvider
    client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
  >
    <HotkeysProvider>
      {location.search.includes("history") ? (
        <History />
      ) : (
        <>
          <button
            onClick={() =>
              useProjectViewStore.getState().setIntegrationProject("project")
            }
          >
            Integrate / Auto Merge
          </button>
          <IntegrationPanel focusedRunId={null} onClearFocus={() => {}} />
        </>
      )}
    </HotkeysProvider>
  </QueryClientProvider>,
);
