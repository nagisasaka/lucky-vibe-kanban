import { ExecutionMode, type ExecutorConfig } from 'shared/types';

export function applyIssueRunPolicy(
  config: ExecutorConfig | null,
  reviewOnly: boolean
): ExecutorConfig | null {
  if (!config || !reviewOnly) return config;

  return {
    ...config,
    execution_mode: ExecutionMode.review,
    goal_token_budget: undefined,
    goal_max_concurrent_agents: undefined,
  };
}
