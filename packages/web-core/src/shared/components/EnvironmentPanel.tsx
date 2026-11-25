import { SharedStorageBreakdown } from './SharedStorageBreakdown';
import { petStatus } from '@/features/pets/petStatus';
import { SidebarPet } from '@/features/pets/SidebarPet';
import { useQuery } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import { SettingsDialog } from '@/shared/dialogs/settings/SettingsDialog';
import { useHostId } from '@/shared/providers/HostIdProvider';
import { HostEnvironment } from '@/shared/lib/machineClient';
import { PencilSimpleIcon } from '@phosphor-icons/react';
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from '@vibe/ui/components/Popover';
import { resourceTone, resourceView } from '@vibe/ui/lib/resourceObservation';
import { quotaView } from '@vibe/ui/lib/codexQuota';
import { useResourceObservation } from '@/shared/hooks/useResourceObservation';
import { useCodexQuota } from '@/shared/hooks/useCodexQuota';
import { claudeQuotaView } from '@/shared/lib/claudeQuotaView';
import { readUtility } from '@/shared/lib/projectUtilitiesApi';
import { EnvironmentQuota } from './EnvironmentQuota';

export function EnvironmentPanel({
  projectId,
  hasPendingApproval = false,
}: {
  projectId?: string;
  hasPendingApproval?: boolean;
}) {
  const { t, i18n } = useTranslation('common');
  const hostId = useHostId();
  const openHostSettings = () => {
    void SettingsDialog.show({
      initialSection: 'host-pet',
      initialHostId: hostId ?? 'local',
    });
  };
  const resources = useResourceObservation();
  const environment = useQuery({
    queryKey: ['environment-info'],
    queryFn: () => readUtility<HostEnvironment>('/api/environment-info'),
    enabled: resources.visible,
    refetchInterval: resources.visible ? 15000 : false,
    retry: false,
  });
  const observed = environment.data
    ? Date.parse(environment.data.observed_at)
    : NaN;
  const environmentFresh =
    !environment.isError &&
    resources.visible &&
    Number.isFinite(observed) &&
    observed <= resources.now + 5000 &&
    resources.now - observed < 45000 &&
    resources.now - environment.dataUpdatedAt < 45000;
  const view = resourceView(
    resources.data,
    resources.unavailable,
    resources.now
  );
  const codex = useCodexQuota(resources.visible);
  const claude = useCodexQuota(resources.visible, 'claude_code');
  const cv = quotaView(codex.data, codex.unavailable, resources.now);
  const cl = claudeQuotaView(claude.data, claude.unavailable, resources.now);
  const percent = (value: number | null) =>
    value === null ? '—' : `${Math.floor(value)}%`;
  const bytes = (value: number | null) =>
    value === null
      ? '—'
      : value === 0
        ? '0 B'
        : `${new Intl.NumberFormat(i18n.language, { maximumFractionDigits: 2 }).format(value / (value >= 2 ** 30 ? 2 ** 30 : 2 ** 20))} ${value >= 2 ** 30 ? 'GiB' : 'MiB'}`;
  const time = (value: number) =>
    Number.isFinite(value)
      ? new Date(value).toLocaleString(i18n.language)
      : '—';
  const count = (value: number | null | undefined) =>
    environmentFresh &&
    typeof value === 'number' &&
    Number.isFinite(value) &&
    value >= 0
      ? new Intl.NumberFormat(i18n.language).format(value)
      : '—';
  const diskStates: Record<string, string> = {
    known: t('utilityPanel.diskStatus.known'),
    unavailable: t('utilityPanel.diskStatus.unavailable'),
    stale: t('utilityPanel.diskStatus.stale'),
    unreadableDestination: t('utilityPanel.diskStatus.unreadableDestination'),
    unknown: t('utilityPanel.diskStatus.unknown'),
  };
  const displayName =
    environment.data?.host_display_name?.trim() ||
    environment.data?.hostname ||
    '—';
  const observedPetState = petStatus(
    resources.visible,
    environment.isError,
    environmentFresh,
    environment.data?.running_sessions
  );
  const metrics = [
    { label: 'CPU', value: view.cpu, used: null, total: null },
    { label: 'RAM', value: view.ram, ...view.memory },
    { label: 'SWAP', value: view.swap.percent, ...view.swap },
    { label: 'DISK', value: view.disk.percent, ...view.disk },
  ];

  return (
    <section
      aria-label={t('environment.title')}
      className="relative border-b bg-primary text-sm text-normal"
      data-testid="environment-panel"
    >
      <div className="flex items-center gap-base px-base py-plusfifty">
        <SidebarPet
          state={
            observedPetState === 'failed'
              ? 'failed'
              : hasPendingApproval
                ? 'waving'
                : observedPetState
          }
        />
        <div className="min-w-0 flex-1 space-y-half">
          <button
            type="button"
            onClick={openHostSettings}
            className="block w-full break-words text-left text-lg font-semibold leading-snug text-high rounded-sm focus-visible:ring-2 focus-visible:ring-brand"
            title={displayName}
            data-testid="environment-hostname"
          >
            <span className="line-clamp-2 break-all">{displayName}</span>
          </button>
          <div className="flex flex-wrap items-center gap-x-base gap-y-half text-xs text-low">
            <span className="inline-flex items-center gap-half">
              <span
                aria-hidden="true"
                className={`size-1.5 rounded-full ${environmentFresh ? 'bg-success' : 'bg-panel'}`}
              />
              {t(
                environmentFresh
                  ? 'utilityPanel.responding'
                  : 'utilityPanel.unconfirmed'
              )}
            </span>
            <span
              title={t('environment.sessions')}
              data-testid="environment-sessions"
            >
              {t('utilityPanel.sessions', {
                value: count(environment.data?.running_sessions),
              })}
            </span>
          </div>
        </div>
        <button
          type="button"
          onClick={openHostSettings}
          aria-label={t('hostPet.open')}
          className="shrink-0 rounded-sm p-half text-low hover:bg-secondary hover:text-high focus-visible:ring-2 focus-visible:ring-brand"
        >
          <PencilSimpleIcon className="size-icon-sm" />
        </button>
      </div>
      <div
        className="grid grid-cols-[repeat(4,auto)] gap-half px-base pb-plusfifty"
        data-testid="environment-metrics"
      >
        {metrics.map((metric) => (
          <Popover key={metric.label}>
            <PopoverTrigger asChild>
              <button
                type="button"
                aria-label={t('utilityPanel.metricDetails', {
                  metric: metric.label,
                })}
                title={
                  metric.label === 'DISK'
                    ? diskStates[view.diskStatus]
                    : undefined
                }
                className="group min-w-0 rounded-sm py-half text-left hover:bg-secondary focus-visible:ring-2 focus-visible:ring-brand"
              >
                <span className="flex items-baseline justify-between gap-0.5 whitespace-nowrap">
                  <span className="text-xs text-low">{metric.label}</span>
                  <span
                    className={`text-xs font-medium tabular-nums ${resourceTone(metric.value)}`}
                  >
                    {percent(metric.value)}
                  </span>
                </span>
                <span
                  aria-hidden="true"
                  className="mt-half block h-0.5 overflow-hidden rounded-full bg-panel"
                >
                  {metric.value !== null && (
                    <span
                      className={`block h-full bg-current ${resourceTone(metric.value)}`}
                      style={{ width: `${metric.value}%` }}
                    />
                  )}
                </span>
              </button>
            </PopoverTrigger>
            <PopoverContent
              align="end"
              collisionPadding={8}
              className="max-w-[calc(100vw-1rem)] bg-primary text-xs text-normal"
              aria-label={t('utilityPanel.metricDetails', {
                metric: metric.label,
              })}
            >
              <h3 className="mb-base flex items-baseline justify-between font-medium text-high">
                <span>{metric.label}</span>
                <span className={resourceTone(metric.value)}>
                  {percent(metric.value)}
                </span>
              </h3>
              {metric.label === 'DISK' && (
                <p className="mb-base text-low" role="status">
                  {diskStates[view.diskStatus]}
                </p>
              )}
              {metric.label !== 'CPU' ? (
                <dl className="space-y-half">
                  <div className="flex justify-between gap-base">
                    <dt className="text-low">{t('utilityPanel.used')}</dt>
                    <dd>{bytes(metric.used)}</dd>
                  </div>
                  <div className="flex justify-between gap-base">
                    <dt className="text-low">{t('utilityPanel.total')}</dt>
                    <dd>{bytes(metric.total)}</dd>
                  </div>
                </dl>
              ) : (
                <p>
                  {t('utilityPanel.sampleDuration', {
                    value:
                      !view.stale && view.duration !== null
                        ? new Intl.NumberFormat(i18n.language).format(
                            view.duration
                          )
                        : '—',
                  })}
                </p>
              )}
              {metric.label === 'DISK' && (
                <SharedStorageBreakdown projectId={projectId} />
              )}
              <p className="mt-base text-low">
                {t(
                  metric.label === 'DISK'
                    ? 'utilityPanel.diskScope'
                    : 'utilityPanel.systemScope'
                )}
              </p>
              <p className="mt-half text-low">
                {t('utilityPanel.observed', {
                  time:
                    view.timestamp === 'unknown'
                      ? '—'
                      : time(Date.parse(view.timestamp)),
                })}
              </p>
            </PopoverContent>
          </Popover>
        ))}
      </div>
      <EnvironmentQuota
        name="Codex"
        status={cv.status}
        observed={cv.observed}
        now={resources.now}
        {...codex}
        rows={cv.rows}
      />
      <EnvironmentQuota
        name="Claude"
        reason={
          cl.reasonCode
            ? t(`utilityPanel.claudeQuotaReason.${cl.reasonCode}`)
            : cl.reason
        }
        status={cl.status}
        observed={cl.observed}
        now={resources.now}
        {...claude}
        rows={
          cl.windows.length
            ? [
                {
                  name: '',
                  windows: cl.windows,
                },
              ]
            : []
        }
      />
    </section>
  );
}
