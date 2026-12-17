import { useQuery } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import { agentRunsApi, type ResponseTarget } from '@/shared/lib/agentRunApi';
import { useMemo } from 'react';
import type { AskUserQuestionItem } from 'shared/types';
import {
  deriveCanonicalAgentRunActionPolicy,
  nativeInputQuestions,
  findLatestUnresolvedCanonicalControl,
} from '@/features/agent-runtime';
import { readPushTarget } from '@/shared/components/web-push/pushTarget';
import { useCanonicalAgentSession } from '../contexts/EntriesContext';

type PendingRequest =
  | {
      kind: 'approval';
      agentRunId: string;
      approvalId: string;
      controlId: string;
      eventId: string;
      toolName: string;
      operation: string;
      arguments: unknown;
    }
  | {
      kind: 'input';
      agentRunId: string;
      inputId: string;
      controlId: string;
      eventId: string;
      prompt: string;
      questions: AskUserQuestionItem[];
    };

export type WorkspacePendingApproval = PendingRequest & {
  target: ResponseTarget;
  notice: string | null;
  confirmResponse: () => boolean;
};

/**
 * Single source of truth for "the pending approval a user must act on in this
 * session right now". Pin the canonical event before checking its delivery receipt.
 *
 * Consumed by both the composer footer (SessionChatBoxContainer) and the mobile
 * approval banner, so the detection/field-extraction logic lives in one place.
 */
export function useWorkspacePendingApproval(): WorkspacePendingApproval | null {
  const { timeline } = useCanonicalAgentSession();
  const search = window.location.search;

  const pending = useMemo<PendingRequest | null>(() => {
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
    const selectedInputId =
      selected?.kind === 'input'
        ? deriveCanonicalAgentRunActionPolicy(
            state,
            events,
            selected.referenceId
          ).submit_input.controlId
        : null;

    if (policy.resolve_approval.allowed && selectedInputId === null) {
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
        if (!requested) return null;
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
          eventId: requested.event_id,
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

    const inputId = selectedInputId ?? policy.submit_input.controlId;
    if (inputId !== null) {
      const requested = events.findLast(
        (event) =>
          event.payload.type === 'input_requested' &&
          event.payload.data.input_id === inputId
      );
      if (requested?.payload.type === 'input_requested') {
        const { prompt, provider_metadata } = requested.payload.data;
        return {
          kind: 'input',
          agentRunId,
          eventId: requested.event_id,
          inputId,
          controlId: inputId,
          prompt,
          questions: nativeInputQuestions(provider_metadata) ?? [
            {
              question: prompt,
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
  const { t } = useTranslation('tasks');
  const { data } = useQuery({
    queryKey: ['response-status', pending?.agentRunId, pending?.eventId],
    enabled: !!pending,
    queryFn: () =>
      agentRunsApi.responseStatus(pending!.agentRunId, pending!.eventId),
    refetchInterval: 3000,
  });
  if (!pending || data?.delivery_status === 'unavailable') return null;
  return {
    ...pending,
    target: {
      event_id: pending.eventId,
      retry_of: data?.retry_of ?? undefined,
    },
    confirmResponse: () =>
      data?.delivery_status !== 'unconfirmed' ||
      window.confirm(
        t('approval.retryWarning') + ' ' + t('approval.confirmRetry')
      ),
    notice:
      data?.delivery_status === 'unconfirmed'
        ? t('approval.retryWarning')
        : data?.delivery_status === 'undelivered'
          ? t('approval.undelivered')
          : null,
  };
}
