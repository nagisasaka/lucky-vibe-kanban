import type {
  AgentEventEnvelope,
  AgentEventPayload,
  RunState,
} from 'shared/types';
import { describe, expect, it } from 'vitest';
import {
  deriveCanonicalAgentRunActionPolicy,
  findLatestUnresolvedCanonicalControl,
  findNotifiedPendingControl,
} from './canonicalAgentActions';

const state: RunState = {
  state_schema_version: 1,
  reducer_version: 1,
  session_id: 'session',
  agent_run_id: 'run',
  turn_id: 'turn',
  status: 'running',
  projection_status: 'current',
  last_run_attempt_id: 'attempt',
  last_run_attempt_number: 1,
  last_event_sequence: 0,
  last_event_id: null,
  provider_session: null,
  terminal_output: null,
  last_error: null,
  unknown_event_count: 0,
  updated_at: '2026-08-14T00:00:00Z',
};

function event(
  sequence: number,
  payload: AgentEventPayload
): AgentEventEnvelope {
  return {
    schema_version: 1,
    payload_version: 1,
    event_id: `event-${sequence}`,
    session_id: 'session',
    agent_run_id: 'run',
    turn_id: 'turn',
    run_attempt_id: 'attempt',
    run_attempt_number: 1,
    sequence,
    correlation_id: 'correlation',
    timestamp: '2026-08-14T00:00:00Z',
    native_refs: [],
    payload,
  };
}

describe('deriveCanonicalAgentRunActionPolicy', () => {
  it('keeps emergency cancel open but other degraded controls fail closed', () => {
    expect(deriveCanonicalAgentRunActionPolicy(null, []).cancel.reason).toBe(
      'state_unavailable'
    );
    const degraded = deriveCanonicalAgentRunActionPolicy(
      { ...state, projection_status: 'projection_degraded' },
      []
    );
    expect(degraded.cancel.allowed).toBe(true);
    expect(degraded.submit_input.reason).toBe('projection_degraded');
    expect(degraded.resolve_approval.reason).toBe('projection_degraded');
  });

  it('allows degraded cancel for awaiting input and blocks it after success', () => {
    expect(
      deriveCanonicalAgentRunActionPolicy(
        {
          ...state,
          status: 'awaiting_input',
          projection_status: 'projection_degraded',
        },
        []
      ).cancel.allowed
    ).toBe(true);
    expect(
      deriveCanonicalAgentRunActionPolicy(
        {
          ...state,
          status: 'succeeded',
          projection_status: 'projection_degraded',
        },
        []
      ).cancel.reason
    ).toBe('runtime_terminal');
  });

  it('allows cancel only for active non-terminal states', () => {
    expect(deriveCanonicalAgentRunActionPolicy(state, []).cancel.allowed).toBe(
      true
    );
    expect(
      deriveCanonicalAgentRunActionPolicy({ ...state, status: 'cancelled' }, [])
        .cancel.reason
    ).toBe('runtime_terminal');
  });

  it('addresses an unresolved approval by its canonical control id', () => {
    const request = event(1, {
      type: 'approval_requested',
      data: {
        approval_id: 'approval-1',
        tool_call_id: 'tool-1',
        tool_name: 'Write',
      },
    });
    const policy = deriveCanonicalAgentRunActionPolicy(
      { ...state, status: 'awaiting_approval' },
      [request]
    );

    expect(policy.resolve_approval).toMatchObject({
      allowed: true,
      controlId: 'approval-1',
    });
  });

  it('can select the notified input without selecting a newer pending input', () => {
    const first = event(1, {
      type: 'input_requested',
      data: { input_id: 'first', prompt: 'First' },
    });
    const second = event(2, {
      type: 'input_requested',
      data: { input_id: 'second', prompt: 'Second' },
    });
    const resolved = event(3, {
      type: 'input_resolved',
      data: { input_id: 'first' },
    });
    const requested = [first, second];
    expect(
      findLatestUnresolvedCanonicalControl(requested, 'input')?.controlId
    ).toBe('second');
    expect(
      findLatestUnresolvedCanonicalControl(requested, 'input', 'first')
        ?.controlId
    ).toBe('first');
    expect(
      findLatestUnresolvedCanonicalControl(
        [...requested, resolved],
        'input',
        'first'
      )
    ).toBeNull();
  });

  it('finds each pending notification when an approval takes the composer', () => {
    const approvalState = { ...state, status: 'awaiting_approval' } as const;
    const events = [
      event(1, {
        type: 'input_requested',
        data: {
          input_id: 'question',
          prompt: 'Choose a port',
          provider_metadata: { params: { isBlocking: false } },
        },
      }),
      event(2, {
        type: 'approval_requested',
        data: { approval_id: 'approval', tool_name: 'Write' },
      }),
    ];
    const policy = deriveCanonicalAgentRunActionPolicy(approvalState, events);
    expect(policy.submit_input.allowed).toBe(false);
    expect(policy.resolve_approval.allowed).toBe(true);
    const fromQuestionLink = deriveCanonicalAgentRunActionPolicy(
      approvalState,
      events,
      'question'
    );
    expect(fromQuestionLink.submit_input).toMatchObject({
      allowed: true,
      controlId: 'question',
    });
    expect(fromQuestionLink.resolve_approval.allowed).toBe(true);
    expect(
      deriveCanonicalAgentRunActionPolicy(approvalState, events, 'unknown')
        .submit_input.allowed
    ).toBe(false);
    const scope = { runId: 'run', attemptId: 'attempt' };
    const question = {
      ...scope,
      kind: 'input',
      referenceId: 'question',
    } as const;
    expect(
      findNotifiedPendingControl(approvalState, events, question)
    ).toMatchObject({
      controlId: 'question',
      prompt: 'Choose a port',
    });
    expect(
      findNotifiedPendingControl(approvalState, events, {
        ...scope,
        kind: 'approval',
        referenceId: 'approval',
      })?.controlId
    ).toBe('approval');
    expect(
      findNotifiedPendingControl(
        { ...approvalState, status: 'succeeded' },
        events,
        question
      )
    ).toBeNull();
    const resolved = event(3, {
      type: 'input_resolved',
      data: { input_id: 'question' },
    });
    expect(
      findNotifiedPendingControl(approvalState, [...events, resolved], question)
    ).toBeNull();
  });

  it('keeps resolved controls closed across duplicate and late events', () => {
    const request = event(1, {
      type: 'approval_requested',
      data: { approval_id: 'approval-1', tool_name: 'Write' },
    });
    const resolved = event(2, {
      type: 'approval_resolved',
      data: { approval_id: 'approval-1', approved: true },
    });
    const lateDuplicate = event(3, request.payload);

    expect(
      findLatestUnresolvedCanonicalControl(
        [request, request, resolved, lateDuplicate],
        'approval'
      )
    ).toBeNull();
    expect(
      deriveCanonicalAgentRunActionPolicy(
        { ...state, status: 'awaiting_approval' },
        [request, resolved]
      ).resolve_approval.reason
    ).toBe('approval_not_requested');
  });

  it('finds the latest unresolved input and closes it when resolved', () => {
    const first = event(1, {
      type: 'input_requested',
      data: { input_id: 'input-1', prompt: 'First?' },
    });
    const second = event(2, {
      type: 'input_requested',
      data: { input_id: 'input-2', prompt: 'Second?' },
    });
    const resolved = event(3, {
      type: 'input_resolved',
      data: { input_id: 'input-2', answered: true },
    });

    expect(
      deriveCanonicalAgentRunActionPolicy(
        { ...state, status: 'awaiting_input' },
        [first, second]
      ).submit_input.controlId
    ).toBe('input-2');
    expect(
      findLatestUnresolvedCanonicalControl([first, second, resolved], 'input')
    ).toMatchObject({ controlId: 'input-1', prompt: 'First?' });
  });
});

it('answers explicit native nonblocking input while running without inventing a wait state', () => {
  const request = event(1, {
    type: 'input_requested',
    data: {
      input_id: 'native-input',
      prompt: 'Color?',
      provider_metadata: { params: { isBlocking: false } },
    },
  });
  expect(
    deriveCanonicalAgentRunActionPolicy(state, [request]).submit_input.allowed
  ).toBe(true);
  expect(
    deriveCanonicalAgentRunActionPolicy({ ...state, status: 'succeeded' }, [
      request,
    ]).submit_input.allowed
  ).toBe(false);
  expect(
    deriveCanonicalAgentRunActionPolicy(state, [
      request,
      event(2, {
        type: 'input_resolved',
        data: { input_id: 'native-input', answered: true },
      }),
    ]).submit_input.allowed
  ).toBe(false);
  const unknown = event(1, {
    type: 'input_requested',
    data: { input_id: 'native-input', prompt: 'Color?' },
  });
  expect(
    deriveCanonicalAgentRunActionPolicy(state, [unknown]).submit_input.allowed
  ).toBe(false);
});

it('does not revive an unresolved control from an earlier attempt', () => {
  const old = event(1, {
    type: 'input_requested',
    data: { input_id: 'old-input', prompt: 'Old?' },
  });
  expect(
    deriveCanonicalAgentRunActionPolicy(
      {
        ...state,
        status: 'awaiting_input',
        last_run_attempt_id: 'retry',
        last_run_attempt_number: 2,
      },
      [old]
    ).submit_input.allowed
  ).toBe(false);
});
