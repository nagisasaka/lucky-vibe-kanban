import type { ExecutionProcess, ExecutionProcessStatus } from 'shared/types';

export type ExecutionProcessRuntimeStatus = `${ExecutionProcessStatus}`;

export type ExecutionProcessRuntimeTone =
  | 'active'
  | 'danger'
  | 'neutral'
  | 'success'
  | 'warning';

export interface ExecutionProcessRuntimeDisplay {
  status: ExecutionProcessRuntimeStatus;
  label: string;
  tone: ExecutionProcessRuntimeTone;
  source: 'process_status';
  error: null;
  errorLabel: string | null;
}

const RUNTIME_DISPLAY: Record<
  ExecutionProcessRuntimeStatus,
  Pick<ExecutionProcessRuntimeDisplay, 'tone'>
> = {
  running: { tone: 'active' },
  completed: { tone: 'success' },
  failed: { tone: 'danger' },
  killed: { tone: 'neutral' },
};

export function getExecutionProcessLifecycle(
  process: ExecutionProcess
): ExecutionProcessRuntimeStatus {
  return process.status;
}

export function isExecutionProcessActive(process: ExecutionProcess): boolean {
  switch (getExecutionProcessLifecycle(process)) {
    case 'running':
      return true;
    case 'completed':
    case 'failed':
    case 'killed':
      return false;
  }
}

// Historical actions are stored verbatim and may have no typed payload.
export function getRecordedScript(
  process: Pick<ExecutionProcess, 'executor_action'>
) {
  const action = process.executor_action?.typ;
  return action?.type === 'ScriptRequest' ? action : null;
}

export function isChatBlockingScriptActive(process: ExecutionProcess): boolean {
  return (
    getRecordedScript(process) !== null &&
    (process.run_reason === 'setupscript' ||
      process.run_reason === 'archivescript' ||
      process.run_reason === 'integrationvalidation') &&
    isExecutionProcessActive(process)
  );
}

export function isExecutionProcessFailedLike(
  process: ExecutionProcess
): boolean {
  switch (getExecutionProcessLifecycle(process)) {
    case 'failed':
    case 'killed':
      return true;
    case 'running':
    case 'completed':
      return false;
  }
}

export function isExecutionProcessCompleted(
  process: ExecutionProcess
): boolean {
  return getExecutionProcessLifecycle(process) === 'completed';
}

export function getExecutionProcessRuntimeDisplay(
  process: ExecutionProcess
): ExecutionProcessRuntimeDisplay {
  const status = getExecutionProcessLifecycle(process);
  const display = RUNTIME_DISPLAY[status];

  return {
    status,
    label: status,
    tone: display.tone,
    source: 'process_status',
    error: null,
    errorLabel: null,
  };
}
