import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useQuery } from '@tanstack/react-query';
import { ArrowClockwiseIcon } from '@phosphor-icons/react';
import { PrimaryButton } from '@vibe/ui/components/PrimaryButton';
import {
  resourceView,
  RESOURCE_POLL_MS,
} from '@vibe/ui/lib/resourceObservation';
import {
  executionHostsApi,
  type ExecutionHost,
  type RegistrationToken,
} from '@/shared/lib/executionHostsApi';
import {
  SettingsCard,
  SettingsField,
  SettingsInput,
} from './SettingsComponents';
import { ExecutionHostQueries } from './ExecutionHostQueries';

function RegisterWorker() {
  const { t, i18n } = useTranslation('common');
  const [name, setName] = useState('');
  const [issued, setIssued] = useState<RegistrationToken | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(false);
  const valid =
    Array.from(name.trim()).length <= 80 &&
    !/[\p{Cc}\u202a-\u202e\u2066-\u2069]/u.test(name.trim());
  useEffect(() => {
    if (!issued) return;
    const timer = window.setTimeout(
      () => setIssued(null),
      Date.parse(issued.expires_at) - Date.now()
    );
    return () => window.clearTimeout(timer);
  }, [issued]);

  async function issue() {
    setBusy(true);
    setError(false);
    try {
      setIssued(await executionHostsApi.issue(name.trim()));
    } catch {
      setError(true);
    } finally {
      setBusy(false);
    }
  }

  return (
    <>
      <p className="border-l-2 border-brand pl-base text-high">
        {t('executionHosts.warning')}
      </p>
      <p>{t('executionHosts.sharing')}</p>
      <SettingsField
        label={t('executionHosts.displayName')}
        htmlFor="worker-display-name"
        error={valid ? null : t('hostPet.validation')}
        description={t('executionHosts.validity')}
      >
        <SettingsInput
          id="worker-display-name"
          value={name}
          onChange={setName}
          disabled={busy || !!issued}
          error={!valid}
        />
      </SettingsField>
      {issued ? (
        <div role="status" className="space-y-base">
          <p>
            {t('executionHosts.token', {
              time: new Date(issued.expires_at).toLocaleTimeString(
                i18n.language
              ),
            })}
          </p>
          <code className="block select-all break-all rounded-sm bg-panel p-base font-ibm-plex-mono text-high">
            {issued.token}
          </code>
          <PrimaryButton
            type="button"
            variant="tertiary"
            onClick={() => setIssued(null)}
          >
            {t('executionHosts.dismiss')}
          </PrimaryButton>
        </div>
      ) : (
        <PrimaryButton
          type="button"
          disabled={busy || !valid || !name.trim()}
          onClick={() => void issue()}
        >
          {t('executionHosts.issue')}
        </PrimaryButton>
      )}
      {error && (
        <p role="alert" className="text-error">
          {t('executionHosts.issueFailed')}
        </p>
      )}
    </>
  );
}

function RevokeWorker({
  host,
  refresh,
}: {
  host: ExecutionHost;
  refresh: () => Promise<unknown>;
}) {
  const { t } = useTranslation('common');
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(false);
  async function revoke() {
    setBusy(true);
    setError(false);
    try {
      await executionHostsApi.revoke(host.execution_host_id);
      await refresh();
    } catch {
      setError(true);
    } finally {
      setBusy(false);
    }
  }
  return confirm ? (
    <div className="space-y-base">
      <p>{t('executionHosts.confirm', { name: host.display_name })}</p>
      {error && (
        <p role="alert" className="text-error">
          {t('executionHosts.revokeFailed')}
        </p>
      )}
      <div className="flex flex-wrap gap-base">
        <PrimaryButton
          type="button"
          variant="tertiary"
          disabled={busy}
          onClick={() => setConfirm(false)}
        >
          {t('buttons.cancel')}
        </PrimaryButton>
        <PrimaryButton
          type="button"
          variant="tertiary"
          className="text-error"
          disabled={busy}
          onClick={() => void revoke()}
        >
          {t('executionHosts.revoke')}
        </PrimaryButton>
      </div>
    </div>
  ) : (
    <button
      type="button"
      className="rounded-sm text-error hover:underline focus-visible:ring-2 focus-visible:ring-brand"
      onClick={() => setConfirm(true)}
    >
      {t('executionHosts.revoke')}
    </button>
  );
}

function Observation({ host }: { host: ExecutionHost }) {
  const { t, i18n } = useTranslation('common');
  const view = resourceView(host.observation, false, 'snapshot');
  if (view.timestamp === 'unknown')
    return <p className="text-low">{t('executionHosts.unobserved')}</p>;
  const bytes = (value: number | null) =>
    value === null
      ? '—'
      : value === 0
        ? '0 B'
        : `${new Intl.NumberFormat(i18n.language, { maximumFractionDigits: 1 }).format(value / (value >= 2 ** 30 ? 2 ** 30 : 2 ** 20))} ${value >= 2 ** 30 ? 'GiB' : 'MiB'}`;
  const unlimited = t('executionHosts.unlimited');
  const metrics = [
    [
      'CPU',
      `${view.cpu === null ? '—' : Math.floor(view.cpu) + '%'} · ${t('executionHosts.cores', { value: view.cpuCount ?? '—' })}`,
    ],
    ['RAM', `${bytes(view.memory.used)} / ${bytes(view.memory.total)}`],
    ['Swap', `${bytes(view.swap.used)} / ${bytes(view.swap.total)}`],
    [
      t('executionHosts.disk'),
      `${bytes(view.availableBytes)} / ${bytes(view.disk.total)}`,
    ],
    [
      t('executionHosts.cpuLimit'),
      view.cpuLimit === 'unlimited' ? unlimited : (view.cpuLimit ?? '—'),
    ],
    [
      t('executionHosts.memoryLimit'),
      view.memoryLimit === 'unlimited' ? unlimited : bytes(view.memoryLimit),
    ],
  ];
  return (
    <div className="space-y-half rounded-sm bg-secondary p-base">
      <p className="text-low">
        {t(
          host.past || !host.online
            ? 'executionHosts.past'
            : 'utilityPanel.observed',
          { time: new Date(view.timestamp).toLocaleString(i18n.language) }
        )}
      </p>
      <dl className="grid gap-x-double gap-y-half sm:grid-cols-2">
        {metrics.map(([label, value]) => (
          <div
            key={label}
            className="flex flex-wrap justify-between gap-x-base"
          >
            <dt className="text-low">{label}</dt>
            <dd className="tabular-nums text-high">{value}</dd>
          </div>
        ))}
      </dl>
    </div>
  );
}

function HostList({ close }: { close: () => void }) {
  const [register, setRegister] = useState(false);
  const { t } = useTranslation('common');
  const { data, isFetching, isError, refetch } = useQuery({
    queryKey: ['execution-hosts'],
    queryFn: executionHostsApi.list,
    retry: false,
    gcTime: 0,
    refetchInterval: RESOURCE_POLL_MS,
  });
  return (
    <div className="min-w-0 space-y-double text-sm">
      <div className="flex flex-wrap items-center gap-base">
        <PrimaryButton
          type="button"
          variant="tertiary"
          disabled={isFetching}
          actionIcon={isFetching ? 'spinner' : ArrowClockwiseIcon}
          onClick={() => void refetch()}
        >
          {t('executionHosts.refresh')}
        </PrimaryButton>
        {data?.can_manage && !isError && (
          <PrimaryButton
            type="button"
            variant="secondary"
            aria-expanded={register}
            onClick={() => setRegister(!register)}
          >
            {t('executionHosts.register')}
          </PrimaryButton>
        )}
        <PrimaryButton type="button" variant="tertiary" onClick={close}>
          {t('buttons.close')}
        </PrimaryButton>
      </div>
      {isError ? (
        <p role="alert" className="text-error">
          {t('executionHosts.listFailed')}
        </p>
      ) : (
        data && (
          <>
            {data.can_manage && register && <RegisterWorker />}
            {data.hosts.map((host) => (
              <article
                className="min-w-0 space-y-base border-t pt-double [overflow-wrap:anywhere]"
                key={host.execution_host_id}
                aria-label={host.display_name}
              >
                <header className="flex flex-wrap items-center justify-between gap-base">
                  <h4 className="font-semibold text-high">
                    {host.display_name}
                  </h4>
                  <span className={host.online ? 'text-success' : 'text-low'}>
                    {t(
                      host.revoked_at
                        ? 'executionHosts.revoked'
                        : host.online
                          ? 'utilityPanel.responding'
                          : 'executionHosts.offline'
                    )}
                  </span>
                </header>
                <p>
                  {[
                    host.hostname ?? '—',
                    host.os ?? '—',
                    host.arch ?? '—',
                    host.version ?? '—',
                  ].join(' · ')}
                </p>
                <div className="space-y-half text-xs text-low">
                  <p>
                    {t('executionHosts.id')}{' '}
                    <code>{host.execution_host_id}</code>
                  </p>
                  {host.fingerprint && (
                    <p>
                      {t('executionHosts.fingerprint')}{' '}
                      <code>{host.fingerprint}</code>
                    </p>
                  )}
                </div>
                {host.incompatibility && (
                  <p className="text-error">{host.incompatibility}</p>
                )}
                <Observation host={host} />
                {host.online && (
                  <ExecutionHostQueries
                    id={host.execution_host_id}
                    canReadUsage={data.can_read_usage}
                  />
                )}
                {data.can_manage &&
                  host.execution_host_id !== 'main' &&
                  !host.revoked_at && (
                    <RevokeWorker host={host} refresh={refetch} />
                  )}
              </article>
            ))}
          </>
        )
      )}
    </div>
  );
}

export function ExecutionHostSettings() {
  const { t } = useTranslation('common');
  const [open, setOpen] = useState(false);
  return (
    <SettingsCard
      title={t('executionHosts.title')}
      description={t('executionHosts.scope')}
    >
      {open ? (
        <HostList close={() => setOpen(false)} />
      ) : (
        <PrimaryButton
          type="button"
          variant="secondary"
          onClick={() => setOpen(true)}
        >
          {t('executionHosts.show')}
        </PrimaryButton>
      )}
    </SettingsCard>
  );
}
