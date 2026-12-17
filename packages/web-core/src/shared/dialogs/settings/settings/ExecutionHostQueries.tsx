import { useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { PrimaryButton } from '@vibe/ui/components/PrimaryButton';
import { quotaView } from '@vibe/ui/lib/codexQuota';
import { claudeQuotaView } from '@/shared/lib/claudeQuotaView';
import {
  executionHostsApi,
  type AgentStatus,
  type Engine,
  type HostQuery,
  type QueryFailure,
} from '@/shared/lib/executionHostsApi';
import type { ModelInfo } from 'shared/types';

const providers: Engine[] = ['codex', 'claude_code'];

// Each button owns its pending state and last answer. In particular a slow or
// unsupported quota request never blocks or overwrites another answer.
function Probe<T extends object>({
  id,
  input,
  label,
  children,
}: {
  id: string;
  input: HostQuery;
  label: string;
  children: (result: T) => ReactNode;
}) {
  const { t } = useTranslation('common');
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<T | { status: QueryFailure } | null>(
    null
  );
  async function read() {
    setBusy(true);
    setResult(null);
    try {
      const value = await executionHostsApi.query<T>(id, input);
      if (!value || typeof value !== 'object')
        throw new Error('No query result');
      setResult(value);
    } catch {
      setResult({ status: 'unavailable' });
    } finally {
      setBusy(false);
    }
  }
  return (
    <div className="min-w-0 space-y-half">
      <PrimaryButton
        type="button"
        variant="tertiary"
        disabled={busy}
        actionIcon={busy ? 'spinner' : undefined}
        onClick={() => void read()}
      >
        {label}
      </PrimaryButton>
      <div aria-live="polite">
        {result &&
          ('status' in result
            ? t(`executionHosts.query.${result.status}`)
            : children(result))}
      </div>
    </div>
  );
}

function Quota({ data, engine }: { data: unknown; engine: Engine }) {
  const { t } = useTranslation('common');
  const now = Date.now();
  const view =
    engine === 'codex'
      ? quotaView(data, false, now)
      : claudeQuotaView(data, false, now);
  const rows =
    'rows' in view
      ? view.rows.map((row) => ({
          name: row.name || row.id,
          windows: row.windows,
        }))
      : view.windows.map((window) => ({
          name: window.label || window.key,
          windows: [window],
        }));
  if (view.status === 'unsupported')
    return t('executionHosts.query.unsupported');
  if (
    view.status === 'error' ||
    view.status === 'stale' ||
    !rows.some((row) => row.windows.length)
  )
    return t(`utilityPanel.quotaStatus.${view.status}`);
  return (
    <div className="space-y-half">
      <p className="text-low">{t('utilityPanel.quotaRemaining')}</p>
      {rows.map(({ name, windows }, index) => (
        <p key={index}>
          {name}{' '}
          {windows
            .map((w) =>
              w.remaining === null ? '—' : `${Math.floor(w.remaining)}%`
            )
            .join(' / ')}
        </p>
      ))}
    </div>
  );
}

export function ExecutionHostQueries({
  id,
  canReadUsage,
}: {
  id: string;
  canReadUsage: boolean;
}) {
  const { t } = useTranslation('common');
  const engines = {
    codex: t('environment.codex'),
    claude_code: t('environment.claude') + ' Code',
  };
  return (
    <details className="space-y-base">
      <summary className="cursor-pointer rounded-sm font-medium text-brand focus-visible:ring-2 focus-visible:ring-brand">
        {t('executionHosts.inspect')}
      </summary>
      <Probe<AgentStatus>
        id={id}
        label={t('executionHosts.check')}
        input={{ kind: 'status' }}
      >
        {(result) =>
          providers.map((engine) => {
            const agent = result[engine];
            const state =
              agent?.installed === false
                ? 'not_installed'
                : typeof agent?.authentication === 'string'
                  ? agent.authentication
                  : 'unavailable';
            return (
              <p key={engine}>
                {engines[engine]}{' '}
                {agent?.installed &&
                  (typeof agent.version === 'string'
                    ? agent.version
                    : '—')}{' '}
                · {t(`executionHosts.query.${state}`)}
              </p>
            );
          })
        }
      </Probe>
      {providers.map((engine) => (
        <div key={engine} className="grid min-w-0 gap-base sm:grid-cols-2">
          <Probe<{ models: ModelInfo[] }>
            id={id}
            label={t('executionHosts.models', { name: engines[engine] })}
            input={{ kind: 'models', engine }}
          >
            {({ models }) =>
              !Array.isArray(models) ? (
                t('executionHosts.query.unavailable')
              ) : models.length ? (
                <ul className="space-y-half">
                  {models.map(
                    (model) =>
                      typeof model?.id === 'string' && (
                        <li key={model.id}>
                          <span className="font-medium">
                            {(typeof model.name === 'string' && model.name) ||
                              model.id}
                          </span>
                          {typeof model.name === 'string' &&
                            model.name &&
                            model.name !== model.id &&
                            ` (${model.id})`}
                          <p className="text-low">
                            {Array.isArray(model.reasoning_options) &&
                              model.reasoning_options
                                .map((option) =>
                                  typeof option?.label === 'string'
                                    ? option.label
                                    : option?.id
                                )
                                .filter((value) => typeof value === 'string')
                                .join(', ')}
                          </p>
                        </li>
                      )
                  )}
                </ul>
              ) : (
                t('table.empty')
              )
            }
          </Probe>
          {canReadUsage && (
            <Probe<{ result: object }>
              id={id}
              label={t('executionHosts.quota', { name: engines[engine] })}
              input={{ kind: 'usage', engine }}
            >
              {(data) => <Quota data={data} engine={engine} />}
            </Probe>
          )}
        </div>
      ))}
    </details>
  );
}
