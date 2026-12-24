import { useCallback, useMemo } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import type {
  BaseAgentCapability,
  Config,
  UpdateConfig,
  ConfigSnapshot,
  Environment,
  ExecutorProfile,
  UserSystemInfo,
} from 'shared/types';
import type { UserSystemContextType } from './useUserSystem';

interface UseUserSystemControllerOptions {
  queryKey: readonly unknown[];
  enabled?: boolean;
  load: () => Promise<UserSystemInfo>;
  save: (request: UpdateConfig) => Promise<ConfigSnapshot>;
  loading?: boolean;
}

export function useUserSystemController({
  queryKey,
  enabled = true,
  load,
  save,
  loading: loadingOverride,
}: UseUserSystemControllerOptions): {
  value: UserSystemContextType;
  userSystemInfo: UserSystemInfo | undefined;
  isLoading: boolean;
} {
  const queryClient = useQueryClient();

  const {
    data: userSystemInfo,
    isLoading,
    refetch,
  } = useQuery({
    queryKey,
    queryFn: load,
    enabled,
    staleTime: 5 * 60 * 1000,
  });

  const revision = userSystemInfo?.revision;
  const config = userSystemInfo?.config || null;
  const buildInfo = userSystemInfo?.build_info ?? null;
  const appVersion = userSystemInfo?.version || null;
  const environment = userSystemInfo?.environment || null;
  const loginStatus = userSystemInfo?.login_status || null;
  const profiles =
    (userSystemInfo?.executors as Record<string, ExecutorProfile> | null) ||
    null;
  const capabilities =
    (userSystemInfo?.capabilities as Record<
      string,
      BaseAgentCapability[]
    > | null) || null;
  const loading = loadingOverride ?? isLoading;

  const reloadSystem = useCallback(
    async () => (await refetch()).isSuccess,
    [refetch]
  );

  const saveConfig = useCallback<UserSystemContextType['saveConfig']>(
    async (request, onError) => {
      try {
        const saved = await save(request);
        await queryClient.cancelQueries({ queryKey });
        queryClient.setQueryData<UserSystemInfo>(queryKey, (old) =>
          old ? { ...old, ...saved } : old
        );
        return true;
      } catch (err) {
        const conflict =
          err instanceof Error && 'status' in err && err.status === 409;
        onError(err instanceof Error ? err.message : String(err), conflict);
        return false;
      }
    },
    [queryClient, queryKey, save]
  );

  const updateAndSaveConfig = useCallback(
    async (
      updates: Partial<Config>,
      onError?: (message: string, conflict: boolean) => void
    ): Promise<boolean> => {
      if (!config || !revision) return false;
      const ok = await saveConfig(
        { config: { ...config, ...updates }, expected_revision: revision },
        (message, conflict) => onError?.(message, conflict)
      );
      if (!ok) await reloadSystem();
      return ok;
    },
    [config, revision, saveConfig, reloadSystem]
  );

  const setEnvironment = useCallback(
    (env: Environment | null) => {
      queryClient.setQueryData<UserSystemInfo>(queryKey, (old) => {
        if (!old || !env) return old;
        return { ...old, environment: env };
      });
    },
    [queryClient, queryKey]
  );

  const setProfiles = useCallback(
    (newProfiles: Record<string, ExecutorProfile> | null) => {
      queryClient.setQueryData<UserSystemInfo>(queryKey, (old) => {
        if (!old || !newProfiles) return old;
        return {
          ...old,
          executors: newProfiles as unknown as UserSystemInfo['executors'],
        };
      });
    },
    [queryClient, queryKey]
  );

  const setCapabilities = useCallback(
    (newCapabilities: Record<string, BaseAgentCapability[]> | null) => {
      queryClient.setQueryData<UserSystemInfo>(queryKey, (old) => {
        if (!old || !newCapabilities) return old;
        return { ...old, capabilities: newCapabilities };
      });
    },
    [queryClient, queryKey]
  );

  const value = useMemo<UserSystemContextType>(
    () => ({
      system: {
        appVersion,
        buildInfo,
        config,
        environment,
        profiles,
        capabilities,
        loginStatus,
      },
      appVersion,
      buildInfo,
      config,
      environment,
      profiles,
      capabilities,
      loginStatus,
      revision,
      saveConfig,
      updateAndSaveConfig,
      setEnvironment,
      setProfiles,
      setCapabilities,
      reloadSystem,
      loading,
    }),
    [
      appVersion,
      buildInfo,
      capabilities,
      config,
      environment,
      loading,
      loginStatus,
      profiles,
      reloadSystem,
      saveConfig,
      setCapabilities,
      setEnvironment,
      setProfiles,
      updateAndSaveConfig,
      revision,
    ]
  );

  return {
    value,
    userSystemInfo,
    isLoading,
  };
}
