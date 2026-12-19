import { useWorkspaceExecutionHost } from '@/shared/hooks/useWorkspaceExecutionHost';
import type { Session } from 'shared/types';
import { useEffect, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import { PrimaryButton } from '@vibe/ui/components/PrimaryButton';
import { executionHostsApi } from '@/shared/lib/executionHostsApi';
import { workspaceFileKeys } from '@/features/workspace-files/model/workspaceFileKeys';
import { workspaceRecordKeys } from '@/shared/hooks/useWorkspaceRecord';
import { workspaceSessionKeys } from '@/shared/hooks/workspaceSessionKeys';
import { useHostId } from '@/shared/providers/HostIdProvider';
import { workspacesApi, type WorkspaceHostAction } from '@/shared/lib/api';

export function useHosts(enabled = true) {
  return useQuery({
    enabled,
    queryKey: ['execution-hosts'],
    queryFn: executionHostsApi.list,
    retry: false,
    refetchInterval: 15_000,
  });
}

export function hostAvailable(hosts: ReturnType<typeof useHosts>, id: string) {
  return (
    id === 'main' ||
    (!hosts.isError &&
      !!hosts.data?.hosts.some(
        (host) =>
          host.execution_host_id === id && !host.revoked_at && host.online
      ))
  );
}

export function ExecutionHostPicker({
  hosts,
  value,
  onChange,
  disabled,
  exclude,
}: {
  hosts: ReturnType<typeof useHosts>;
  value: string;
  onChange: (host: string) => void;
  disabled: boolean;
  exclude?: string | null;
}) {
  const { t } = useTranslation('common');
  const { data, isError } = hosts;
  const workers =
    data?.hosts.filter(
      (host) =>
        host.execution_host_id !== 'main' &&
        host.execution_host_id !== exclude &&
        !host.revoked_at
    ) ?? [];
  return (
    <label className="flex min-w-0 flex-wrap items-center gap-base text-sm text-normal">
      {t(
        exclude !== undefined
          ? 'executionHosts.destination'
          : 'executionHosts.execution'
      )}
      <select
        className="max-w-full truncate rounded-sm border border-border bg-primary px-base py-half text-high focus-visible:ring-1 focus-visible:ring-brand"
        value={value}
        disabled={disabled}
        onChange={(event) => onChange(event.target.value)}
      >
        {exclude !== undefined && (
          <option value="">{t('executionHosts.choose')}</option>
        )}
        {exclude !== 'main' && (
          <option value="main">{t('executionHosts.main')}</option>
        )}
        {workers.map((host) => (
          <option
            key={host.execution_host_id}
            value={host.execution_host_id}
            disabled={!host.online}
          >
            {host.display_name}
            {!host.online && ' · ' + t('executionHosts.offline')}
          </option>
        ))}
        {value &&
          value !== 'main' &&
          !workers.some((host) => host.execution_host_id === value) && (
            <option disabled value={value}>
              {t('executionHosts.offline')}
            </option>
          )}
      </select>
      {isError && (
        <span role="alert" className="text-error">
          {t('executionHosts.listFailed')}
        </span>
      )}
    </label>
  );
}

export function WorkspaceExecutionHost({
  workspaceId,
  onMoved,
  localCheckout,
}: {
  workspaceId: string;
  onMoved: (sessionId: string) => void;
  localCheckout: boolean;
}) {
  const { t } = useTranslation('common');
  const client = useQueryClient();
  const hostId = useHostId();
  const hosts = useHosts();
  const [destination, setDestination] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const { data, isError, refetch } = useWorkspaceExecutionHost(
    workspaceId,
    true
  );
  const lastPublication = useRef<string>();
  useEffect(() => {
    if (!data) return;
    const publication = JSON.stringify([data.generation, data.last_synced_at]);
    if (lastPublication.current && publication !== lastPublication.current) {
      void client.invalidateQueries({
        queryKey: workspaceFileKeys.all,
        predicate: (query) => query.queryKey[3] === workspaceId,
      });
      void client.invalidateQueries({
        queryKey: workspaceRecordKeys.byId(workspaceId, hostId),
      });
    }
    lastPublication.current = publication;
  }, [client, data, workspaceId, hostId]);

  if (isError || !data) {
    return isError ? (
      <p role="alert" className="text-sm text-error">
        {t('executionHosts.listFailed')}
      </p>
    ) : null;
  }
  const current = data.execution_host_id;
  const local = current === 'main';
  const exclude = data.sync_status === 'revoked' ? null : current;
  const host = hosts.data?.hosts.find(
    (item) => item.execution_host_id === current
  );
  const name = local ? t('executionHosts.main') : host?.display_name || current;
  const time = data.last_synced_at
    ? new Date(data.last_synced_at).toLocaleString()
    : t('executionHosts.never');
  const rescue =
    !local &&
    data.sync_status !== 'placement_failed' &&
    (!data.connected || data.sync_status === 'revoked');
  const moving = ['moving', 'archiving', 'syncing'].includes(data.sync_status);
  const collecting = !!data.collecting_attempt_id;
  const locked =
    busy ||
    moving ||
    ['placing', 'placement_failed'].includes(data.sync_status);
  const action = async (request: WorkspaceHostAction) => {
    if (busy) return;
    const queryKey = workspaceSessionKeys.byWorkspace(workspaceId, hostId);
    const previous = client.getQueryData<Session[]>(queryKey);
    setBusy(true);
    setError('');
    try {
      // A disconnected browser must never enqueue a cancellation or a move.
      const warnings = await workspacesApi.changeExecutionHost(
        workspaceId,
        data.generation,
        request
      );
      if (warnings?.length) window.alert(warnings.join('\n'));
      if (request.action === 'relocate') {
        setDestination('');
        // Moving creates a Session on Main. Select it instead of opening a
        // blank composer that would create an extra Session on submit.
        await client.invalidateQueries({ queryKey });
        const created = client
          .getQueryData<Session[]>(queryKey)
          ?.find(
            (session) =>
              !previous?.some((existing) => existing.id === session.id)
          );
        if (created) onMoved(created.id);
      }
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      await refetch();
      setBusy(false);
    }
  };
  const move = () => {
    if (
      !destination ||
      !window.confirm(
        t(
          rescue
            ? 'executionHosts.confirmRescue'
            : 'executionHosts.confirmMove',
          { time, name }
        )
      )
    )
      return;
    void action(
      rescue
        ? {
            action: 'relocate',
            execution_host_id: destination,
            confirm_loss: true,
          }
        : { action: 'relocate', execution_host_id: destination }
    );
  };
  return (
    <div className="min-w-0 px-base py-half text-sm text-normal">
      <details>
        <summary className="cursor-pointer break-words text-low focus-visible:ring-1 focus-visible:ring-brand">
          <span className="font-medium text-high">
            {t('executionHosts.execution')} · {name}
          </span>
          {!local && (
            <>
              {' '}
              ·{' '}
              <span className={rescue ? 'text-error' : 'text-normal'}>
                {t(
                  data.connected
                    ? 'executionHosts.online'
                    : 'executionHosts.offline'
                )}
              </span>{' '}
              · {t(`executionHosts.status.${data.sync_status}`)} ·{' '}
              {t('executionHosts.lastSync', { time })}
            </>
          )}
        </summary>
        <div className="flex max-h-48 flex-wrap items-center gap-base overflow-y-auto py-base">
          {!local && !rescue && (
            <>
              <PrimaryButton
                type="button"
                variant="secondary"
                disabled={locked || collecting}
                onClick={() => void action({ action: 'sync' })}
              >
                {t('executionHosts.sync')}
              </PrimaryButton>
              <PrimaryButton
                type="button"
                variant="tertiary"
                disabled={
                  locked || collecting || data.sync_status === 'placing'
                }
                onClick={() => void action({ action: 'refresh-base' })}
              >
                {t('executionHosts.refreshBase')}
              </PrimaryButton>
            </>
          )}
          {(!local || localCheckout) && (
            <ExecutionHostPicker
              hosts={hosts}
              value={destination}
              onChange={setDestination}
              disabled={locked}
              exclude={exclude}
            />
          )}
          {rescue && (
            <p className="w-full text-error">
              {t('executionHosts.rescueWarning', { time })}
            </p>
          )}
          <PrimaryButton
            type="button"
            variant="secondary"
            disabled={
              locked ||
              !destination ||
              !hostAvailable(hosts, destination) ||
              (rescue && !data.last_synced_at) ||
              destination === exclude ||
              (!rescue && collecting)
            }
            onClick={move}
          >
            {t('executionHosts.move')}
          </PrimaryButton>
        </div>
      </details>
      {[...new Set([data.sync_warning, data.final_sync_error])].map(
        (w) =>
          w && (
            <p
              key={w}
              role="alert"
              className="whitespace-pre-wrap break-words text-error"
            >
              {w}
            </p>
          )
      )}
      {data.collection_error ? (
        <div
          role="alert"
          className="flex flex-wrap items-center gap-base text-error"
        >
          <span className="break-words">
            {t('executionHosts.collectionFailed')} {data.collection_error}
          </span>
          {data.retry_attempt_id && !rescue && (
            <PrimaryButton
              type="button"
              variant="secondary"
              disabled={locked}
              onClick={() =>
                void action({
                  action: 'collect',
                  attempt_id: data.retry_attempt_id!,
                })
              }
            >
              {t('executionHosts.collect')}
            </PrimaryButton>
          )}
        </div>
      ) : (
        collecting && <p role="status">{t('executionHosts.collecting')}</p>
      )}
      {error && (
        <p role="alert" className="break-words text-error">
          {error}
        </p>
      )}
    </div>
  );
}
