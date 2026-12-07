import { useState } from "react";
import { createRoot } from "react-dom/client";
import i18next from "i18next";
import { initReactI18next } from "react-i18next";
import english from "../../packages/web-core/src/i18n/locales/en.json";
import { ModelSelectorContainer } from "../../packages/web-core/src/shared/components/ModelSelectorContainer";
import { applyIssueRunPolicy } from "../../packages/web-core/src/shared/lib/issueRunPolicy";
import { useExecutorConfig } from "../../packages/web-core/src/shared/hooks/useExecutorConfig";
import {
  BaseCodingAgent,
  PermissionPolicy,
  type ExecutorConfig,
} from "../../shared/types";

function Composer() {
  const [reviewOnly, setReviewOnly] = useState(false);
  const [scratch, setScratch] = useState<ExecutorConfig | null>(() =>
    JSON.parse(localStorage.getItem("review-config") ?? "null"),
  );
  const { executorConfig, effectiveExecutor, setExecutor, setOverrides } = useExecutorConfig({
    profiles: {
      CODEX: {
        DEFAULT: {
          CODEX: { append_prompt: null, plan: false, execution_mode: "code" },
        },
      },
      CLAUDE_CODE: {
        DEFAULT: {
          CLAUDE_CODE: { append_prompt: null },
        },
      },
    } as never,
    lastUsedConfig: {
      executor: BaseCodingAgent.CODEX,
      permission_policy: PermissionPolicy.SUPERVISED,
    },
    scratchConfig: scratch,
    onPersist: (config) => {
      const saved = JSON.parse(JSON.stringify(config));
      localStorage.setItem("review-config", JSON.stringify(saved));
      setScratch(saved);
    },
  });
  const effectiveConfig = applyIssueRunPolicy(executorConfig, reviewOnly);
  const [submitted, setSubmitted] = useState<ExecutorConfig | null>(null);
  return (
    <>
      <button onClick={() => setReviewOnly(!reviewOnly)}>Toggle Issue policy</button>
      <button onClick={() => setExecutor(BaseCodingAgent.CLAUDE_CODE)}>Switch to Claude Code</button>
      <ModelSelectorContainer
        reviewOnly={reviewOnly}
        agent={effectiveExecutor}
        workspaceId={undefined}
        onAdvancedSettings={() => {}}
        presets={["DEFAULT"]}
        selectedPreset="DEFAULT"
        onPresetSelect={() => {}}
        onOverrideChange={setOverrides}
        executorConfig={effectiveConfig}
        presetOptions={null}
      />
      <output id="config">{JSON.stringify(executorConfig)}</output>
      <button onClick={() => setSubmitted(effectiveConfig)}>Submit</button>
      <output id="submitted">{JSON.stringify(submitted)}</output>
    </>
  );
}
function App() {
  const [key, setKey] = useState(0);
  return (
    <>
      <button onClick={() => setKey(key + 1)}>Remount composer</button>
      <Composer key={key} />
    </>
  );
}
void i18next.use(initReactI18next).init({
  lng: "en",
  resources: { en: english.translations },
}).then(() => createRoot(document.getElementById("root")!).render(<App />));
