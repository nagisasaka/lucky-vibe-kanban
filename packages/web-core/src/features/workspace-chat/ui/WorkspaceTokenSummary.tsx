import { useQuery } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import type { WorkspaceTokenUsage } from 'shared/types';
import { workspacesApi } from '@/shared/lib/api';

/** Read-only, scoped to the Workspace even when the selected Session changes. */
export function WorkspaceTokenSummary({
  workspaceId,
}: {
  workspaceId: string;
}) {
  const { data, isError, isPending } = useQuery({
    queryKey: ['workspaceTokens', workspaceId],
    queryFn: () => workspacesApi.getTokens(workspaceId),
    refetchInterval: 30000,
  });
  return (
    <WorkspaceTokenSummaryView
      data={data}
      isError={isError}
      isPending={isPending}
    />
  );
}

export function WorkspaceTokenSummaryView({
  data,
  isError,
  isPending,
}: {
  data?: WorkspaceTokenUsage;
  isError: boolean;
  isPending: boolean;
}) {
  const { t } = useTranslation('common');
  const number = (value: number | bigint | null | undefined) =>
    value == null ? t('workspaceTokens.unknown') : value.toLocaleString();
  const observed =
    !isError && !isPending && data?.total_tokens != null ? data : undefined;
  const status = isError
    ? 'error'
    : isPending
      ? 'loading'
      : !observed
        ? 'unavailable'
        : observed.completeness === 'complete'
          ? 'complete'
          : 'partial';
  const cachedComplete =
    observed?.cached_input_observed_threads === observed?.thread_count;
  const difference =
    observed?.input_tokens != null &&
    observed.cached_input_tokens != null &&
    cachedComplete
      ? BigInt(observed.input_tokens) - BigInt(observed.cached_input_tokens)
      : null;
  return (
    <details
      className="px-base py-half text-xs text-low"
      data-testid="workspace-tokens"
    >
      <summary className="cursor-pointer w-fit focus-visible:outline focus-visible:outline-2">
        {t('workspaceTokens.label')}: {number(observed?.total_tokens)} |{' '}
        {t(`workspaceTokens.${status}`)}
      </summary>
      {observed && (
        <div className="py-half space-y-half">
          <p>
            {t('workspaceTokens.input')}: {number(observed.input_tokens)}（
            {t('workspaceTokens.cached')}:{' '}
            {number(observed.cached_input_tokens)}
            {!cachedComplete && <> · {t('workspaceTokens.partial')}</>}
            {difference != null && (
              <>
                {' / '}
                {t('workspaceTokens.difference')}: {number(difference)}
              </>
            )}
            ）
          </p>
          <p>
            {t('workspaceTokens.output')}: {number(observed.output_tokens)}（
            {t('workspaceTokens.reasoning')}:{' '}
            {number(observed.reasoning_tokens)}
            {(observed.reasoning_observed_threads < observed.thread_count ||
              (observed.completeness === 'partial' &&
                observed.providers.includes('codex'))) && (
              <> · {t('workspaceTokens.partial')}</>
            )}
            ）
          </p>
          {observed.updated_at && (
            <p>
              {t('workspaceTokens.updated')}: {observed.updated_at}
            </p>
          )}
        </div>
      )}
    </details>
  );
}
