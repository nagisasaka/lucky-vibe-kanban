import { useId } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import { Button } from '@vibe/ui/components/Button';
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from '@vibe/ui/components/Dialog';
import { SettingsCard, SettingsField } from './SettingsComponents';
import {
  useSettingsHost,
  useSettingsMachineClient,
} from './SettingsHostContext';

const MODEL = 'IBM Granite Embedding 97M Multilingual R2';

export function VectorSearchSettingsSection() {
  const { t, i18n } = useTranslation('settings');
  const client = useSettingsMachineClient();
  const { canEdit } = useSettingsHost();
  const cache = useQueryClient();
  const modelId = useId();
  const queryKey = [
    ...(client?.queryScopeKey ?? ['machine', 'none']),
    'vector-search-status',
  ];
  const query = useQuery({
    queryKey,
    enabled: !!client,
    queryFn: () => client!.getVectorSearchStatus(),
    retry: false,
    refetchInterval: ({ state }) =>
      state.data?.state === 'indexing' ||
      state.data?.state === 'initializing' ||
      state.data?.state === 'regenerating'
        ? 3000
        : 15000,
  });
  const regenerate = useMutation({
    mutationFn: () => client!.regenerateVectorSearch(),
    onSettled: () => cache.invalidateQueries({ queryKey }),
  });

  const status = query.isError ? undefined : query.data;
  const initializationFailed = status?.error === 'initialization_failed';
  const disabled =
    !client ||
    !canEdit ||
    !status ||
    initializationFailed ||
    status.state === 'initializing' ||
    status.state === 'regenerating' ||
    regenerate.isPending;

  const formatCount = new Intl.NumberFormat(i18n.resolvedLanguage);
  const progressText = status
    ? t('vectorSearch.count', {
        indexed: formatCount.format(status.indexedIssues),
        total: formatCount.format(status.totalIssues),
      })
    : undefined;
  const stateLabels = {
    initializing: t('vectorSearch.state.initializing'),
    indexing: t('vectorSearch.state.indexing'),
    ready: t('vectorSearch.state.ready'),
    error: t('vectorSearch.state.error'),
    regenerating: t('vectorSearch.state.regenerating'),
  };
  return (
    <SettingsCard title={t('vectorSearch.index')}>
      <SettingsField label={t('vectorSearch.model')} htmlFor={modelId}>
        <select
          id={modelId}
          disabled
          className="w-full rounded-sm border border-border bg-secondary p-base text-xs text-normal sm:text-sm"
        >
          <option>{MODEL}</option>
        </select>
      </SettingsField>
      {status ? (
        <div className="space-y-2">
          <p className="text-sm font-medium text-normal">{progressText}</p>
          <progress
            className="block h-2 w-full accent-brand"
            aria-label={t('vectorSearch.progress')}
            aria-valuetext={progressText}
            max={Math.max(1, status.totalIssues)}
            value={status.indexedIssues}
          />
          <p
            role={status.error || status.state === 'error' ? 'alert' : 'status'}
            className={
              status.error || status.state === 'error'
                ? 'text-sm text-error'
                : 'text-sm text-low'
            }
          >
            {regenerate.isPending
              ? stateLabels.regenerating
              : initializationFailed
                ? t('vectorSearch.initializationError')
                : status.state === 'ready' && status.totalIssues === 0
                  ? t('vectorSearch.empty')
                  : stateLabels[status.state]}
          </p>
        </div>
      ) : query.isError || !client ? (
        <p role="alert" className="text-sm text-error">
          {t('vectorSearch.loadError')}
        </p>
      ) : (
        <p role="status" className="text-sm text-low">
          {t('vectorSearch.loading')}
        </p>
      )}
      <Dialog>
        <DialogTrigger asChild>
          <Button type="button" variant="secondary" disabled={disabled}>
            {t('vectorSearch.regenerate')}
          </Button>
        </DialogTrigger>
        <DialogContent
          hideCloseButton
          overlayClassName="z-[10000]"
          className="z-[10001] w-[calc(100%-2rem)] space-y-base p-base md:p-double"
        >
          <DialogHeader>
            <DialogTitle>{t('vectorSearch.confirmTitle')}</DialogTitle>
            <DialogDescription>
              {t('vectorSearch.confirmMessage')}
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <DialogClose asChild>
              <Button type="button" variant="outline">
                {t('buttons.cancel', { ns: 'common' })}
              </Button>
            </DialogClose>
            <DialogClose asChild>
              <Button
                type="button"
                variant="destructive"
                disabled={disabled}
                onClick={() => regenerate.mutate()}
              >
                {t('vectorSearch.regenerate')}
              </Button>
            </DialogClose>
          </DialogFooter>
        </DialogContent>
      </Dialog>
      {regenerate.isError && (
        <p role="alert" className="text-sm text-error">
          {t('vectorSearch.regenerateError')}
        </p>
      )}
    </SettingsCard>
  );
}
