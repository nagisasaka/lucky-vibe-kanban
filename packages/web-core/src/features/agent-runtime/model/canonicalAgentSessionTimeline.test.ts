import { describe, expect, it } from 'vitest';
import type { AgentRunSummary, RunState } from 'shared/types';
import {
  emptyCanonicalAgentTimeline,
  mergeAgentLiveEvent,
  mergeCanonicalAgentTimeline,
} from './canonicalAgentTimeline';
import { projectCanonicalAgentConversation } from './canonicalAgentConversation';
import {
  buildCanonicalAgentSessionTimeline,
  latestTokenUsage,
} from './canonicalAgentSessionTimeline';

const state = (
  status: RunState['status'],
  projection_status: RunState['projection_status'] = 'current'
) =>
  ({
    state_schema_version: 1,
    reducer_version: 1,
    session_id: 'session-1',
    agent_run_id: 'run',
    turn_id: 'turn',
    status,
    projection_status,
    last_run_attempt_id: null,
    last_run_attempt_number: 1,
    last_event_sequence: 0n,
    last_event_id: null,
    provider_session: null,
    terminal_output: null,
    last_error: null,
    unknown_event_count: 0n,
    updated_at: '2026-08-13T00:00:00Z',
  }) as RunState;

const summary = (
  id: string,
  created_at: string,
  status: RunState['status']
): AgentRunSummary => ({
  agent_run_id: id,
  session_id: 'session-1',
  turn_id: `turn-${id}`,
  state: { ...state(status), agent_run_id: id },
  created_at,
  updated_at: created_at,
});

describe('buildCanonicalAgentSessionTimeline', () => {
  it('deduplicates and orders runs while selecting the latest active run', () => {
    const projection = buildCanonicalAgentSessionTimeline('session-1', [
      summary('run-2', '2026-08-13T00:02:00Z', 'running'),
      summary('run-1', '2026-08-13T00:01:00Z', 'succeeded'),
      summary('run-2', '2026-08-13T00:02:00Z', 'running'),
    ]);

    expect(projection.runs.map((run) => run.summary.agent_run_id)).toEqual([
      'run-1',
      'run-2',
    ]);
    expect(projection.activeRun?.summary.agent_run_id).toBe('run-2');
    expect(projection.isRunning).toBe(true);
    expect(projection.isTerminal).toBe(false);
  });

  it('ignores another session and exposes degraded state', () => {
    const other = {
      ...summary('other', '2026-08-13T00:01:00Z', 'failed'),
      session_id: 'other',
    };
    const degraded = {
      ...summary('run-1', '2026-08-13T00:02:00Z', 'succeeded'),
      state: {
        ...state('succeeded', 'projection_degraded'),
        agent_run_id: 'run-1',
      },
    };
    const projection = buildCanonicalAgentSessionTimeline('session-1', [
      other,
      degraded,
    ]);

    expect(projection.runs).toHaveLength(1);
    expect(projection.isTerminal).toBe(true);
    expect(projection.projectionDegraded).toBe(true);
  });
});

describe('latestTokenUsage', () => {
  it('uses the latest attempt snapshot without creating conversation entries', () => {
    const run = summary('run', '2026-08-13T00:00:00Z', 'running');
    run.state.last_run_attempt_id = 'attempt';
    const initial = mergeCanonicalAgentTimeline(
      emptyCanonicalAgentTimeline(),
      [],
      run.state
    );
    const session = (timeline = initial, runs = [run]) =>
      buildCanonicalAgentSessionTimeline(
        'session-1',
        runs,
        new Map([['run', timeline]])
      );
    const observation = (sequence: bigint, context?: bigint) => ({
      schema_version: 1,
      event_id: 'usage-' + sequence,
      session_id: run.session_id,
      agent_run_id: run.agent_run_id,
      turn_id: run.turn_id,
      run_attempt_id: 'attempt',
      run_attempt_number: 1,
      timestamp: run.created_at,
      native_sequence: sequence,
      payload: {
        type: 'token_usage_snapshot' as const,
        data: {
          input_tokens: 1000n + sequence,
          output_tokens: 200n,
          cached_input_tokens: 500n,
          context_tokens: context,
          model_context_window: 100n,
        },
      },
    });
    const observed = mergeAgentLiveEvent(initial, observation(1n, 75n));
    const compacted = mergeAgentLiveEvent(observed, observation(2n, 10n));
    expect(latestTokenUsage(session(observed))).toEqual({
      total_tokens: 75,
      model_context_window: 100,
      cumulative_tokens: 1201,
    });
    expect(latestTokenUsage(session(compacted))).toEqual({
      total_tokens: 10,
      model_context_window: 100,
      cumulative_tokens: 1202,
    });
    expect(projectCanonicalAgentConversation(session(compacted))).toEqual(
      projectCanonicalAgentConversation(session())
    );
    const missing = mergeAgentLiveEvent(compacted, observation(3n));
    expect(latestTokenUsage(session(missing))).toEqual({
      total_tokens: 0,
      model_context_window: 0,
      cumulative_tokens: 1203,
    });

    const retry = {
      ...run,
      state: {
        ...run.state,
        last_run_attempt_number: 2,
        last_run_attempt_id: 'retry',
      },
    };
    expect(latestTokenUsage(session(compacted, [retry]))).toBeNull();
    const next = summary('next', '2026-08-13T00:02:00Z', 'running');
    expect(latestTokenUsage(session(compacted, [run, next]))).toBeNull();
    expect(latestTokenUsage(null)).toBeNull();
  });
});
