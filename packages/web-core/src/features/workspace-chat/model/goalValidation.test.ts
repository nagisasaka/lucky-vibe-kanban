import { describe, expect, it } from 'vitest';
import {
  ExecutionMode,
  BaseCodingAgent,
  type ExecutorConfig,
} from 'shared/types';
import { goalPromptError } from './goalValidation';
describe('Goal objective validation', () => {
  const config = {
    executor: BaseCodingAgent.CODEX,
    execution_mode: ExecutionMode.goal,
  } as ExecutorConfig;
  it('counts only objective characters at the 4000 Unicode character limit', () => {
    expect(
      goalPromptError('😀'.repeat(4000), {
        ...config,
        goal_max_concurrent_agents: 65535,
      })
    ).toBeNull();
    expect(goalPromptError('あ'.repeat(4001), config)).toEqual({
      code: 'goal_objective_too_long',
      count: 4001,
      maximum: 4000,
    });
  });
  it('does not limit ordinary code, planning, other providers or resume commands', () => {
    for (const execution_mode of [ExecutionMode.code, ExecutionMode.plan]) {
      expect(
        goalPromptError('a'.repeat(5000), { ...config, execution_mode })
      ).toBeNull();
    }
    expect(
      goalPromptError('a'.repeat(5000), {
        ...config,
        executor: BaseCodingAgent.CLAUDE_CODE,
      })
    ).toBeNull();
    expect(goalPromptError('/goal resume', config)).toBeNull();
  });
});
