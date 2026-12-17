import { useTranslation } from 'react-i18next';
import type { AgentHostStatus } from 'shared/types';

export function AgentHostNotice({
  host,
  busy,
  onForce,
}: {
  host: AgentHostStatus;
  busy: boolean;
  onForce: (attempt: string) => void;
}) {
  const { t, i18n } = useTranslation('tasks');
  if (!host.connection_failed && !host.cancelling_since) return null;
  return (
    <div className="mb-base flex flex-wrap items-center justify-between gap-base rounded-md border border-border bg-primary p-base text-sm text-normal">
      <div role="status" className="min-w-0 flex-1 basis-48">
        {host.connection_failed && (
          <p className="text-error">{t('sessionRuntime.hostDisconnected')}</p>
        )}
        {host.cancelling_since && (
          <p>
            {t('sessionRuntime.cancellingSince', {
              time: new Date(host.cancelling_since).toLocaleTimeString(
                i18n.resolvedLanguage || i18n.language
              ),
            })}
          </p>
        )}
        {host.cancellation_stalled && (
          <p className="font-medium text-high">
            {t('sessionRuntime.cancellationStalled')}
          </p>
        )}
      </div>
      {host.force_allowed && (
        <button
          type="button"
          className="rounded-sm border border-error px-base py-half text-error hover:bg-secondary disabled:opacity-50"
          disabled={busy}
          onClick={() => onForce(host.run_attempt_id)}
        >
          {t('sessionRuntime.forceStopHost')}
        </button>
      )}
    </div>
  );
}
