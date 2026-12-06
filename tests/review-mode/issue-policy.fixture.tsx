import { useState } from "react";
import { createRoot } from "react-dom/client";
import i18next from "i18next";
import { initReactI18next } from "react-i18next";
import english from "../../packages/web-core/src/i18n/locales/en.json";
import { SessionChatBox } from "../../packages/ui/src/components/SessionChatBox";
import { UserProvider } from "../../packages/web-core/src/shared/providers/remote/UserProvider";
import { useWorkspaceIssueRunPolicy } from "../../packages/web-core/src/shared/hooks/useIssueRunPolicy";
import { applyIssueRunPolicy } from "../../packages/web-core/src/shared/lib/issueRunPolicy";
import { deriveRuntimeActionPolicy } from "../../packages/web-core/src/shared/lib/runtimeActionPolicy";
import { BaseCodingAgent, ExecutionMode } from "../../shared/types";

function Composer({
  workspaceId,
  running = false,
}: {
  workspaceId: string;
  running?: boolean;
}) {
  const { reviewOnly } = useWorkspaceIssueRunPolicy(workspaceId);
  const config = applyIssueRunPolicy(
    { executor: BaseCodingAgent.CODEX, execution_mode: ExecutionMode.code },
    reviewOnly,
  );
  const [action, setAction] = useState("");
  const policy = deriveRuntimeActionPolicy({
    hasContent: true,
    hasWorkspace: true,
    hasSession: true,
    hasExecutor: Boolean(config),
    isNewSessionMode: false,
    hasPriorAgentRun: true,
    isAgentRunActive: running,
    isAgentRunCancelling: false,
    isLatestAgentRunTerminal: !running,
    isStandaloneScriptActive: false,
    canCancelAgentRun: running,
    canResolveApproval: false,
    canSubmitInput: false,
    isSending: false,
    isStopping: false,
    isQueueLoading: false,
    isQueued: false,
    hasPendingApproval: false,
    hasPendingQuestion: false,
    isApprovalTimedOut: false,
  });

  return (
    <section aria-label={workspaceId}>
      <output aria-label="Action">{action}</output>
      <SessionChatBox
        status={running ? "running" : "idle"}
        editor={{ value: "Saved CODE draft", onChange: () => {} }}
        renderEditor={({ value }) => <div>{value}</div>}
        session={{ sessions: [], onSelectSession: () => {} }}
        actionPolicy={policy}
        modelSelector={
          <output aria-label="Mode">{config?.execution_mode}</output>
        }
        actions={{
          onSend: () => setAction(`send:${config?.execution_mode}`),
          onQueue: () => setAction(`queue:${config?.execution_mode}`),
          onSteer: () => setAction("steered"),
          onCancelQueue: () => {},
          onStop: () => setAction("stopped"),
        }}
      />
    </section>
  );
}

void i18next
  .use(initReactI18next)
  .init({
    lng: "en",
    resources: { en: english.translations },
  })
  .then(() => {
    createRoot(document.getElementById("root")!).render(
      <UserProvider>
        <Composer workspaceId="Existing Session" running />
        <Composer workspaceId="Normal Issue" />
        <Composer workspaceId="Orphan Workspace" />
      </UserProvider>,
    );
  });
