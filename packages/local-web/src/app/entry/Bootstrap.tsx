import React, { lazy, Suspense } from 'react';
import ReactDOM from 'react-dom/client';
import { ClickToComponent } from 'click-to-react-component';
import { QueryClientProvider } from '@tanstack/react-query';
import { AppErrorBoundary } from './AppErrorBoundary';
import i18n from '@/i18n';
import '@/app/styles/new/index.css';
import { ServerAccessGate } from '@web/app/auth/ServerAccessGate';
import { installAccessFetch } from '@web/app/auth/serverAccess';
import '@/shared/types/modals';
import { queryClient } from '@/shared/lib/queryClient';

const App = lazy(() => import('@web/app/entry/App'));

installAccessFetch();

ReactDOM.createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    <QueryClientProvider client={queryClient}>
      <AppErrorBoundary>
        <ClickToComponent />
        <ServerAccessGate>
          <Suspense
            fallback={
              <div className="flex h-screen items-center justify-center bg-primary text-low">
                {i18n.t('common:states.loading')}
              </div>
            }
          >
            <App />
          </Suspense>
        </ServerAccessGate>
      </AppErrorBoundary>
    </QueryClientProvider>
  </React.StrictMode>
);
