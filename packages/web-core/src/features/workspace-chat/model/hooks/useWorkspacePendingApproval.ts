import { useMemo } from 'react';
import type { AskUserQuestionItem } from 'shared/types';
import {
  deriveCanonicalAgentRunActionPolicy,
  nativeInputQuestions,
  findLatestUnresolvedCanonicalControl,
} from '@/features/agent-runtime';
import { readPushTarget } from '@/shared/components/web-push/pushTarget';
import { useCanonicalAgentSession } from '../contexts/EntriesContext';

export type WorkspacePendingApproval =
  | {
      kind: 'approval';
      agentRunId: string;
      approvalId: string;
      controlId: string;
      toolName: string;
      operation: string;
      arguments: unknown;
    }
  | {
      kind: 'input';
      agentRunId: string;
      inputId: string;
      controlId: string;
      prompt: string;
      questions: AskUserQuestionItem[];
    };

/**
 * Single source of truth for "the pending approval a user must act on in this
 * session right now". Canonical AgentRun state and events are the only source
 * of lifecycle and pending-control facts.
 *
 * Consumed by both the composer footer (SessionChatBoxContainer) and the mobile
 * approval banner, so the detection/field-extraction logic lives in one place.
 */
export function useWorkspacePendingApproval(): WorkspacePendingApproval | null {
  const { timeline } = useCanonicalAgentSession();
  const search = window.location.search;

  return useMemo(() => {
    const run = timeline?.activeRun;
    if (!run) return null;

    const state = run.timeline?.state ?? run.summary.state;
    const events = (run.timeline?.events ?? []).filter(
      (event) => event.run_attempt_id === state?.last_run_attempt_id
    );
    const policy = deriveCanonicalAgentRunActionPolicy(state, events);
    const agentRunId = run.summary.agent_run_id;
    const params = new URLSearchParams(search);
    const target = readPushTarget(params.get('push_target'));
    const selected =
      target?.attemptId === state?.last_run_attempt_id &&
      params.get('agent_run_id') === agentRunId
        ? target
        : null;
    // A linked nonblocking input can be answered while an independent approval
    // is pending. The ordinary composer still shows the approval first.
    const selectedInput =
      selected?.kind === 'input' &&
      deriveCanonicalAgentRunActionPolicy(state, events, selected.referenceId)
        .submit_input.allowed
        ? findLatestUnresolvedCanonicalControl(
            events,
            'input',
            selected.referenceId
          )
        : null;

    if (policy.resolve_approval.allowed && !selectedInput) {
      const control =
        (selected?.kind === 'approval' &&
          findLatestUnresolvedCanonicalControl(
            events,
            'approval',
            selected.referenceId
          )) ||
        findLatestUnresolvedCanonicalControl(events, 'approval');
      if (control?.kind === 'approval') {
        const requested = events.findLast(
          (event) =>
            event.payload.type === 'approval_requested' &&
            event.payload.data.approval_id === control.controlId
        );
        const callId =
          requested?.payload.type === 'approval_requested'
            ? requested.payload.data.tool_call_id
            : undefined;
        const tool = events
          .slice(0, requested ? events.indexOf(requested) : 0)
          .findLast(
            (event) =>
              event.run_attempt_id === requested?.run_attempt_id &&
              event.payload.type === 'tool_call' &&
              callId != null &&
              event.payload.data.tool_call_id === callId &&
              event.payload.data.arguments != null
          );

        return {
          kind: 'approval',
          agentRunId,
          approvalId: control.controlId,
          controlId: control.controlId,
          toolName: control.toolName,
          operation:
            tool?.payload.type === 'tool_call'
              ? tool.payload.data.tool_name
              : control.toolName,
          arguments:
            tool?.payload.type === 'tool_call'
              ? tool.payload.data.arguments
              : null,
        };
      }
    }

    if (selectedInput || policy.submit_input.allowed) {
      const control =
        selectedInput ?? findLatestUnresolvedCanonicalControl(events, 'input');
      if (control?.kind === 'input') {
        const requested = events.findLast(
          (event) =>
            event.payload.type === 'input_requested' &&
            event.payload.data.input_id === control.controlId
        );
        const questions =
          requested?.payload.type === 'input_requested'
            ? nativeInputQuestions(requested.payload.data.provider_metadata)
            : null;
        return {
          kind: 'input',
          agentRunId,
          inputId: control.controlId,
          controlId: control.controlId,
          prompt: control.prompt,
          questions: questions ?? [
            {
              question: control.prompt,
              header: 'Agent input',
              options: [],
              multiSelect: false,
            },
          ],
        };
      }
    }

    return null;
  }, [timeline, search]);
}
