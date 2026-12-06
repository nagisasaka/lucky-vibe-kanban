import { createRoot } from "react-dom/client";
import { useIssueRunPolicy } from "../../packages/web-core/src/shared/hooks/useIssueRunPolicy";
import { applyIssueRunPolicy } from "../../packages/web-core/src/shared/lib/issueRunPolicy";
import { BaseCodingAgent, ExecutionMode } from "../../shared/types";

function Composer({ title, issueId }: { title: string; issueId?: string }) {
  const { reviewOnly, issueRunPolicyPending, issueRunPolicyUnavailable } =
    useIssueRunPolicy(issueId ? "project" : undefined, issueId);
  const config = applyIssueRunPolicy(
    { executor: BaseCodingAgent.CODEX, execution_mode: ExecutionMode.code },
    reviewOnly,
  );
  return (
    <section aria-label={title}>
      <output aria-label="Mode">{config?.execution_mode}</output>
      <output aria-label="Issue policy">
        {issueRunPolicyUnavailable
          ? "Unavailable"
          : issueRunPolicyPending
            ? "Pending"
            : "Ready"}
      </output>
      <button disabled={issueRunPolicyPending}>Send</button>
      <button disabled={issueRunPolicyPending}>Queue</button>
      <button>Steer</button>
    </section>
  );
}

createRoot(document.getElementById("root")!).render(
  <>
    <Composer title="Existing Session" issueId="review" />
    <Composer title="Normal Issue" issueId="normal" />
    <Composer title="Orphan Workspace" />
  </>,
);
