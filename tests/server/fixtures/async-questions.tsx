import { useState } from "react";
import { createRoot } from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { AsyncAgentQuestions } from "@/features/agent-runtime/ui/AsyncAgentQuestions";
import { useSessionAsyncQuestions } from "@/features/workspace-chat/model/hooks/useSessionAsyncQuestions";

function Harness({ notified }: { notified?: string }) {
  const [progress, setProgress] = useState(0);
  const [session, setSession] = useState("a");
  const { pendingAsyncQuestions, answerQuestion } =
    useSessionAsyncQuestions(session);
  return (
    <section aria-label="Async question regression">
      <label>
        Normal message
        <textarea />
      </label>
      <button onClick={() => setProgress(progress + 1)}>Continue work</button>
      <output aria-label="Work progress">{progress}</output>
      <button onClick={() => setSession(session === "a" ? "b" : "a")}>
        Switch session
      </button>
      <AsyncAgentQuestions
        key={session}
        scope={`regression:${session}`}
        questions={pendingAsyncQuestions ?? []}
        notifiedQuestionIds={notified ? [notified] : []}
        disabled={false}
        onAnswer={answerQuestion}
      />
    </section>
  );
}

export function mount(notified?: string) {
  const host = document.createElement("div");
  host.className = "new-design";
  host.style.cssText =
    "position:fixed;inset:40px;z-index:99999;background:white;padding:24px;overflow:auto";
  document.body.append(host);
  const root = createRoot(host);
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  root.render(
    <QueryClientProvider client={client}>
      <Harness notified={notified} />
    </QueryClientProvider>,
  );
  return () => {
    root.unmount();
    host.remove();
  };
}
