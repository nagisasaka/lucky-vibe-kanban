import { useWebPushLocale } from '@/shared/components/web-push/useWebPushLocale';
import { ReactNode, useCallback, useEffect, useMemo } from 'react';
import type { LoginStatus } from 'shared/types';
import { configApi } from '@/shared/lib/api';
import { updateLanguageFromConfig } from '@/i18n/config';
import { useUserSystemController } from '@/shared/hooks/useUserSystemController';
import { UserSystemContext } from '@/shared/hooks/useUserSystem';
import { currentLocalUserId } from '@/shared/lib/localIdentity';

interface UserSystemProviderProps {
  children: ReactNode;
}

export function UserSystemProvider({ children }: UserSystemProviderProps) {
  const loadConfig = useCallback(() => configApi.getConfig(null), []);
  const saveConfig = useCallback(
    (config: Parameters<typeof configApi.saveConfig>[0]) =>
      configApi.saveConfig(config, null),
    []
  );

  const { value } = useUserSystemController({
    queryKey: ['user-system', 'local'],
    load: loadConfig,
    save: saveConfig,
  });
  useWebPushLocale(Boolean(value.config));

  const localLoginStatus = useMemo<LoginStatus>(
    () => ({
      status: 'loggedin',
      profile: {
        user_id: currentLocalUserId(),
        username: 'local',
        email: 'local@vibe-kanban.local',
        providers: [
          {
            provider: 'local',
            username: 'local',
            display_name: 'Local User',
            email: 'local@vibe-kanban.local',
            avatar_url: null,
          },
        ],
      },
    }),
    []
  );
  const contextValue = useMemo(
    () => ({
      ...value,
      skipOnboarding: true,
      system: { ...value.system, loginStatus: localLoginStatus },
      loginStatus: localLoginStatus,
    }),
    [localLoginStatus, value]
  );

  // Sync language with i18n when config changes
  useEffect(() => {
    if (value.config?.language) {
      updateLanguageFromConfig(value.config.language);
    }
  }, [value.config?.language]);

  return (
    <UserSystemContext.Provider value={contextValue}>
      {children}
    </UserSystemContext.Provider>
  );
}
