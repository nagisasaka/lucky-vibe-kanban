import { Outlet, createRootRoute } from '@tanstack/react-router';
import { I18nextProvider } from 'react-i18next';
import { ThemeMode } from 'shared/types';
import i18n from '@/i18n';
import { useUserSystem } from '@/shared/hooks/useUserSystem';
import { ThemeProvider } from '@web/app/providers/ThemeProvider';
import { useWebPushPet } from '@/shared/components/web-push/useWebPushPet';
import { useUiPreferencesScratch } from '@/shared/hooks/useUiPreferencesScratch';
import { UserProvider } from '@/shared/providers/remote/UserProvider';

function RootRouteComponent() {
  const { config } = useUserSystem();

  const { isLoading, isConnected, scratchData } = useUiPreferencesScratch();
  useWebPushPet(isConnected && !isLoading, scratchData?.pet_preferences);

  return (
    <I18nextProvider i18n={i18n}>
      <ThemeProvider
        initialTheme={config?.theme || ThemeMode.SYSTEM}
        initialLightColorTheme={config?.light_color_theme}
        initialDarkColorTheme={config?.dark_color_theme}
      >
        <UserProvider>
          <Outlet />
        </UserProvider>
      </ThemeProvider>
    </I18nextProvider>
  );
}

export const Route = createRootRoute({
  component: RootRouteComponent,
});
