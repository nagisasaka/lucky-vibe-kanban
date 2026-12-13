import { useContext, useState, useMemo, useCallback, ReactNode } from 'react';
import { createHmrContext } from '@/shared/lib/hmrContext';
import type { PatchTypeWithKey } from '@/shared/hooks/useConversationHistory/types';
import {
  AgentRunSessionProvider,
  useAgentRunSession,
  type AgentRunSessionContextValue,
} from '@/features/agent-runtime';

// ---------------------------------------------------------------------------
// Entries context — changes on every streaming update
// ---------------------------------------------------------------------------

interface EntriesContextType {
  entries: PatchTypeWithKey[];
  setEntries: (entries: PatchTypeWithKey[]) => void;
  reset: () => void;
}

interface EntriesActionsContextType {
  setEntries: (entries: PatchTypeWithKey[]) => void;
  reset: () => void;
}

const EntriesContext = createHmrContext<EntriesContextType | null>(
  'EntriesContext',
  null
);

const EntriesActionsContext =
  createHmrContext<EntriesActionsContextType | null>(
    'EntriesActionsContext',
    null
  );

// ---------------------------------------------------------------------------
// Provider — nested contexts, single component
// ---------------------------------------------------------------------------

interface EntriesProviderProps {
  children: ReactNode;
  sessionId?: string;
}

export const EntriesProvider = ({
  children,
  sessionId,
}: EntriesProviderProps) => {
  const [entries, setEntriesState] = useState<PatchTypeWithKey[]>([]);
  const setEntries = useCallback((newEntries: PatchTypeWithKey[]) => {
    setEntriesState(newEntries);
  }, []);

  const reset = useCallback(() => {
    setEntriesState([]);
  }, []);

  const entriesValue = useMemo(
    () => ({ entries, setEntries, reset }),
    [entries, setEntries, reset]
  );

  const entriesActionsValue = useMemo(
    () => ({ setEntries, reset }),
    [setEntries, reset]
  );

  return (
    <AgentRunSessionProvider sessionId={sessionId}>
      <EntriesActionsContext.Provider value={entriesActionsValue}>
        <EntriesContext.Provider value={entriesValue}>
          {children}
        </EntriesContext.Provider>
      </EntriesActionsContext.Provider>
    </AgentRunSessionProvider>
  );
};

// ---------------------------------------------------------------------------
// Hooks
// ---------------------------------------------------------------------------

export const useEntries = (): EntriesContextType => {
  const context = useContext(EntriesContext);
  if (!context) {
    throw new Error('useEntries must be used within an EntriesProvider');
  }
  return context;
};

export const useEntriesActions = (): EntriesActionsContextType => {
  const context = useContext(EntriesActionsContext);
  if (!context) {
    throw new Error('useEntriesActions must be used within an EntriesProvider');
  }
  return context;
};

/** Session-scoped canonical AgentRun projection for chat consumers. */
export const useCanonicalAgentSession = (): AgentRunSessionContextValue =>
  useAgentRunSession();
