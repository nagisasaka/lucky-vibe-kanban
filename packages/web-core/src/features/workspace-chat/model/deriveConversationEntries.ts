import { NormalizedEntry, PatchType } from 'shared/types';

import { getRecordedScript } from '@/shared/lib/executionProcessRuntime';
import { nextActionPatch } from '@/shared/hooks/useConversationHistory/constants';
import type { PatchTypeWithKey } from '@/shared/hooks/useConversationHistory/types';
import {
  deriveConversationTurns,
  type ConversationScriptTurn,
} from './deriveConversationTurns';

export interface DerivedConversationEntriesResult {
  readonly entries: PatchTypeWithKey[];
  readonly hasRunningProcess: boolean;
  readonly hasSetupScriptRun: boolean;
}

interface DeriveConversationEntriesParams {
  readonly source: import('@/shared/hooks/useConversationHistory/types').ConversationTimelineSource;
  readonly scriptOutputCache: Map<string, { count: number; output: string }>;
}

function patchWithKey(
  patch: PatchType,
  executionProcessId: string,
  index: number | 'user' | 'script'
): PatchTypeWithKey {
  return {
    ...patch,
    patchKey: `${executionProcessId}:${index}`,
    executionProcessId,
  };
}

function appendScriptTurnEntries(
  turn: ConversationScriptTurn,
  turnEntries: PatchTypeWithKey[],
  scriptOutputCache: Map<string, { count: number; output: string }>
) {
  for (const process of turn.processes) {
    const processId = process.process.executionProcess.id;
    const entryCount = process.process.rawEntries.length;
    const cachedOutput = scriptOutputCache.get(processId);
    const output =
      cachedOutput && cachedOutput.count === entryCount
        ? cachedOutput.output
        : process.process.rawEntries.map((entry) => entry.content).join('\n');

    scriptOutputCache.set(processId, {
      count: entryCount,
      output,
    });

    const scriptAction = getRecordedScript(process.process.executionProcess);
    if (!scriptAction) {
      continue;
    }

    const toolNormalizedEntry: NormalizedEntry = {
      entry_type: {
        type: 'tool_use',
        tool_name: process.toolName,
        action_type: {
          action: 'command_run',
          command: scriptAction.script,
          result: {
            output,
            exit_status: process.exitStatus,
          },
          category: 'other',
        },
        status: process.toolStatus,
      },
      content: process.toolName,
      timestamp: null,
    };

    turnEntries.push(
      patchWithKey(
        { type: 'NORMALIZED_ENTRY', content: toolNormalizedEntry },
        processId,
        'script'
      )
    );

    if (
      process.shouldEmitInitialPromptAfterSetup &&
      process.initialPromptAfterSetup
    ) {
      turnEntries.push(
        patchWithKey(
          {
            type: 'NORMALIZED_ENTRY',
            content: {
              entry_type: { type: 'user_message' },
              content: process.initialPromptAfterSetup,
              timestamp: null,
            },
          },
          processId,
          'user'
        )
      );
    }
  }
}

// This stage serializes already-derived turn meaning into visible conversation entries.

export function deriveConversationEntries({
  source,
  scriptOutputCache,
}: DeriveConversationEntriesParams): DerivedConversationEntriesResult {
  const conversationTurns = deriveConversationTurns(source);

  // A recorded Cleanup Script still has logs, but cannot affect current actions.
  const currentTurns = conversationTurns.turns.filter(
    (turn) => turn.kind !== 'legacy_cleanup'
  );
  const hasSetupScriptRun = currentTurns.some(
    (turn) => turn.kind === 'setup_script'
  );
  const hasRunningProcess =
    source.canonical.isRunning ||
    currentTurns.some((turn) =>
      turn.processes.some(({ process }) => process.isRunning)
    );

  const setupEntries: PatchTypeWithKey[] = [];
  const trailingScriptEntries: PatchTypeWithKey[] = [];
  for (const turn of conversationTurns.turns) {
    const target =
      turn.kind === 'setup_script' || turn.kind === 'tool_install_script'
        ? setupEntries
        : trailingScriptEntries;
    appendScriptTurnEntries(turn, target, scriptOutputCache);
  }

  const entries = [
    ...setupEntries,
    ...source.canonical.entries,
    ...trailingScriptEntries,
  ];
  const hasPendingApproval = source.canonical.entries.some(
    (entry) =>
      entry.type === 'NORMALIZED_ENTRY' &&
      entry.content.entry_type.type === 'tool_use' &&
      entry.content.entry_type.status.status === 'pending_approval'
  );
  if (!hasRunningProcess && !hasPendingApproval) {
    entries.push(
      nextActionPatch(
        currentTurns
          .at(-1)
          ?.processes.some(({ process }) => process.failedOrKilled) ?? false,
        currentTurns.length,
        false,
        undefined
      )
    );
  }

  return {
    entries,
    hasRunningProcess,
    hasSetupScriptRun,
  };
}
