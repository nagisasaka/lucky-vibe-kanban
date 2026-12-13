import { ExecutionMode, type ExecutorConfig } from 'shared/types';

export const GOAL_OBJECTIVE_MAX_CHARS = 4000;

export interface GoalPromptError {
  code: 'goal_objective_too_long';
  count: number;
  maximum: number;
}

export function goalPromptError(
  prompt: string,
  config: ExecutorConfig
): GoalPromptError | null {
  if (
    config.executor !== 'CODEX' ||
    config.execution_mode !== ExecutionMode.goal ||
    prompt.trimStart().startsWith('/')
  )
    return null;
  const count = Array.from(prompt).length;
  if (count > GOAL_OBJECTIVE_MAX_CHARS) {
    return {
      code: 'goal_objective_too_long',
      count,
      maximum: GOAL_OBJECTIVE_MAX_CHARS,
    };
  }
  return null;
}
