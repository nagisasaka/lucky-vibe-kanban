import type { ExecutionProcessRunReason } from 'shared/types';

export const shouldShowInLogs = (
  runReason: ExecutionProcessRunReason
): boolean => {
  return runReason !== 'devserver';
};
