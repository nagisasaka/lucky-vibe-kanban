import type {
  AgentEventCursor,
  AgentHostStatus,
  AgentRunHistoryPage,
  AgentRunSummary,
  AgentGoalStatus,
  CancelAgentRunRequest,
  ResolveAgentRunApprovalRequest,
  RetryAgentRunRequest,
  RunAttemptMode,
  RunState,
  SubmitAgentRunInputRequest,
  SteerAgentRunRequest,
  UpdateAgentRunGoalRequest,
} from 'shared/types';
import { handleApiResponse } from './api';
import { makeLocalApiRequest } from './localApiTransport';

export type ResponseTarget = Pick<
  SubmitAgentRunInputRequest,
  'event_id' | 'retry_of'
>;

function cursorParams(cursor: AgentEventCursor | null | undefined): string {
  if (!cursor) return '';
  const params = new URLSearchParams();
  params.set('after_attempt_number', String(cursor.run_attempt_number));
  params.set('after_sequence', String(cursor.sequence));
  return `?${params.toString()}`;
}

function controlIdentity(operation: string, targetId: string) {
  const commandId = crypto.randomUUID();
  return {
    command_id: commandId,
    idempotency_key: `web:${operation}:${targetId}:${commandId}`,
    correlation_id: crypto.randomUUID(),
    created_at: new Date().toISOString(),
  };
}

async function postControl<TBody>(
  agentRunId: string,
  operation: string,
  body: TBody
): Promise<RunState> {
  return handleApiResponse<RunState>(
    await makeLocalApiRequest(`/api/agent-runs/${agentRunId}/${operation}`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    })
  );
}

export const agentRunsApi = {
  async pendingQuestions(sessionId: string) {
    return handleApiResponse<import('shared/types').PendingAgentQuestion[]>(
      await makeLocalApiRequest(`/api/sessions/${sessionId}/questions`)
    );
  },
  async answerQuestion(
    sessionId: string,
    questionId: string,
    answer: string,
    retryOf?: string | null
  ) {
    return handleApiResponse<unknown>(
      await makeLocalApiRequest(`/api/sessions/${sessionId}/questions/answer`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          request_id: crypto.randomUUID(),
          question_id: questionId,
          answer,
          retry_of: retryOf ?? null,
        }),
      })
    );
  },
  async listForSession(sessionId: string): Promise<AgentRunSummary[]> {
    return handleApiResponse<AgentRunSummary[]>(
      await makeLocalApiRequest(`/api/agent-runs/session/${sessionId}`)
    );
  },

  async getState(agentRunId: string): Promise<RunState> {
    return handleApiResponse<RunState>(
      await makeLocalApiRequest(`/api/agent-runs/${agentRunId}`)
    );
  },

  async getHistory(
    agentRunId: string,
    cursor?: AgentEventCursor | null,
    limit = 500
  ): Promise<AgentRunHistoryPage> {
    const suffix = cursorParams(cursor);
    const separator = suffix ? '&' : '?';
    return handleApiResponse<AgentRunHistoryPage>(
      await makeLocalApiRequest(
        `/api/agent-runs/${agentRunId}/events${suffix}${separator}limit=${Math.min(1000, Math.max(1, limit))}`
      )
    );
  },

  async hostStatus(agentRunId: string): Promise<AgentHostStatus> {
    return handleApiResponse<AgentHostStatus>(
      await makeLocalApiRequest(`/api/agent-runs/${agentRunId}/host`)
    );
  },

  async cancel(
    agentRunId: string,
    reason: string,
    target: Pick<CancelAgentRunRequest, 'run_attempt_id' | 'force'>
  ): Promise<RunState> {
    const request: CancelAgentRunRequest = {
      ...controlIdentity('cancel', agentRunId),
      ...target,
      reason,
    };
    return postControl(agentRunId, 'cancel', request);
  },

  async interruptTurn(agentRunId: string): Promise<RunState> {
    return postControl(
      agentRunId,
      'interrupt',
      controlIdentity('interrupt', agentRunId)
    );
  },

  async steer(agentRunId: string, content: string): Promise<RunState> {
    const request: SteerAgentRunRequest = {
      ...controlIdentity('steer', agentRunId),
      content,
    };
    return postControl(agentRunId, 'steer', request);
  },

  async updateGoal(
    agentRunId: string,
    update: { objective?: string; status?: AgentGoalStatus }
  ): Promise<RunState> {
    const request: UpdateAgentRunGoalRequest = {
      ...controlIdentity('goal', agentRunId),
      ...update,
    };
    return postControl(agentRunId, 'goal', request);
  },

  async clearGoal(agentRunId: string): Promise<RunState> {
    return handleApiResponse<RunState>(
      await makeLocalApiRequest(`/api/agent-runs/${agentRunId}/goal`, {
        method: 'DELETE',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(controlIdentity('goal-clear', agentRunId)),
      })
    );
  },

  async responseStatus(agentRunId: string, eventId: string) {
    return handleApiResponse<{
      delivery_status: 'undelivered' | 'unconfirmed' | 'unavailable' | null;
      retry_of?: string | null;
    }>(
      await makeLocalApiRequest(
        `/api/agent-runs/${agentRunId}/responses/${eventId}`
      )
    );
  },

  async submitInput(
    agentRunId: string,
    inputId: string,
    target: ResponseTarget,
    content: string
  ): Promise<RunState> {
    const request: SubmitAgentRunInputRequest = {
      ...controlIdentity('input', `${agentRunId}:${inputId}`),
      ...target,
      input_id: inputId,
      content,
    };
    return postControl(agentRunId, 'input', request);
  },

  async resolveApproval(
    agentRunId: string,
    approvalId: string,
    target: ResponseTarget,
    approved: boolean,
    reason?: string
  ): Promise<RunState> {
    const request: ResolveAgentRunApprovalRequest = {
      ...controlIdentity('approval', `${agentRunId}:${approvalId}`),
      ...target,
      approval_id: approvalId,
      approved,
      ...(reason ? { reason } : {}),
    };
    return postControl(agentRunId, 'approval', request);
  },

  async retry(
    agentRunId: string,
    runAttemptId: string,
    mode: RunAttemptMode
  ): Promise<RunState> {
    const request: RetryAgentRunRequest = {
      ...controlIdentity('retry', `${agentRunId}:${runAttemptId}`),
      run_attempt_id: runAttemptId,
      mode,
    };
    return postControl(agentRunId, 'retry', request);
  },
};
