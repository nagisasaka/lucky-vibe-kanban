import { useContext } from 'react';
import { createHmrContext } from '@/shared/lib/hmrContext';
import type {
  BuildInfo,
  Config,
  UpdateConfig,
  Environment,
  BaseAgentCapability,
  LoginStatus,
} from 'shared/types';
import type { ExecutorProfile } from 'shared/types';

export interface UserSystemState {
  appVersion: string | null;
  buildInfo?: BuildInfo | null;
  config: Config | null;
  environment: Environment | null;
  profiles: Record<string, ExecutorProfile> | null;
  capabilities: Record<string, BaseAgentCapability[]> | null;
  loginStatus: LoginStatus | null;
}

export interface UserSystemContextType {
  // Full system state
  system: UserSystemState;
  skipOnboarding?: boolean;

  // Hot path - config helpers (most frequently used)
  appVersion: string | null;
  buildInfo?: BuildInfo | null;
  config: Config | null;
  revision: string | undefined;
  updateAndSaveConfig: (
    updates: Partial<Config>,
    onError?: (message: string, conflict: boolean) => void
  ) => Promise<boolean>;
  saveConfig: (
    request: UpdateConfig,
    onError: (message: string, conflict: boolean) => void
  ) => Promise<boolean>;

  // System data access
  environment: Environment | null;
  profiles: Record<string, ExecutorProfile> | null;
  capabilities: Record<string, BaseAgentCapability[]> | null;
  loginStatus: LoginStatus | null;
  setEnvironment: (env: Environment | null) => void;
  setProfiles: (profiles: Record<string, ExecutorProfile> | null) => void;
  setCapabilities: (caps: Record<string, BaseAgentCapability[]> | null) => void;

  // Reload system data
  reloadSystem: () => Promise<boolean>;

  // State
  loading: boolean;
}

export const UserSystemContext = createHmrContext<
  UserSystemContextType | undefined
>('UserSystemContext', undefined);

export function useUserSystem() {
  const context = useContext(UserSystemContext);
  if (context === undefined) {
    throw new Error('useUserSystem must be used within a UserSystemProvider');
  }
  return context;
}
