import i18n from "i18next";
import { initReactI18next } from "react-i18next";
import { createRoot } from "react-dom/client";
import { useState } from "react";
import { SpeechSynthesisSettingsSection } from "../../../packages/web-core/src/shared/dialogs/settings/settings/SpeechSynthesisSettingsSection";
import { RunSpeechProvider } from "../../../packages/web-core/src/features/kanban/ui/RunSpeechProvider";
import { RunSpeechToggle } from "../../../packages/web-core/src/features/kanban/ui/RunSpeechToggle";
import "../../../packages/web-core/src/app/styles/new/index.css";
import enCatalog from "../../../packages/web-core/src/i18n/locales/en.json";
import jaCatalog from "../../../packages/web-core/src/i18n/locales/ja.json";

const en = enCatalog.translations.settings;
const common = enCatalog.translations.common;
const ja = jaCatalog.translations.settings;
i18n.use(initReactI18next).init({
  lng: new URLSearchParams(location.search).get("lang") ?? "en",
  resources: { en: { settings: en, common }, ja: { settings: ja, common } },
  defaultNS: "settings",
});
function Fixture() {
  const [settings, setSettings] = useState(true);
  return (
    <RunSpeechProvider projectId="fixture">
    <main className="p-double max-w-3xl">
      <RunSpeechToggle />
      <button onClick={() => setSettings(!settings)}>Toggle settings</button>
      {settings && <SpeechSynthesisSettingsSection />}
    </main>
    </RunSpeechProvider>
  );
}
createRoot(document.getElementById("root")!).render(<Fixture />);
