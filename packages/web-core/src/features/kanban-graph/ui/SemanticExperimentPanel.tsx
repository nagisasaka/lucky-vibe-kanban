import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import {
  DEFAULT_SEMANTIC_PARAMETERS,
  MAX_SEMANTIC_MIN_DIST,
  MIN_SEMANTIC_NEIGHBORS,
  type SemanticParameters,
} from '../model/types';

interface Props {
  parameters: SemanticParameters;
  applied?: SemanticParameters;
  count?: number;
  loading: boolean;
  failed: boolean;
  showRaw: boolean;
  onShowRaw: (value: boolean) => void;
  onApply: (parameters: SemanticParameters) => void;
}

const control =
  'rounded-sm border border-border bg-primary px-2 py-1 text-high';

export function SemanticExperimentPanel({
  parameters,
  applied,
  count,
  loading,
  failed,
  showRaw,
  onShowRaw,
  onApply,
}: Props) {
  const { t } = useTranslation('common');
  const [draft, setDraft] = useState<{ nNeighbors: string; minDist: string }>();
  const maxNeighbors = (count ?? 0) - 1;
  const values = draft ?? {
    nNeighbors: String(applied?.nNeighbors ?? parameters.nNeighbors),
    minDist: String(parameters.minDist),
  };
  const nNeighbors = Number(values.nNeighbors);
  const minDist = Number(values.minDist);
  const valid =
    values.nNeighbors !== '' &&
    Number.isInteger(nNeighbors) &&
    nNeighbors >= MIN_SEMANTIC_NEIGHBORS &&
    nNeighbors <= maxNeighbors &&
    values.minDist !== '' &&
    Number.isFinite(minDist) &&
    minDist >= 0 &&
    minDist <= MAX_SEMANTIC_MIN_DIST;
  const disabled = loading || maxNeighbors < MIN_SEMANTIC_NEIGHBORS;

  return (
    <details className="w-fit max-w-full rounded-sm border border-border px-2 py-1 text-xs text-normal">
      <summary className="cursor-pointer">
        {t('kanbanGraph.experiment.title')}
      </summary>
      <form
        className="mt-2 flex flex-wrap items-center gap-2"
        onSubmit={(event) => {
          event.preventDefault();
          if (!disabled && valid) {
            setDraft(undefined);
            onApply({ nNeighbors, minDist });
          }
        }}
      >
        <label className="flex items-center gap-1">
          {t('kanbanGraph.experiment.view')}
          <select
            className={control}
            value={showRaw ? 'raw' : 'cards'}
            disabled={!applied}
            onChange={(event) => onShowRaw(event.target.value === 'raw')}
          >
            <option value="cards">{t('kanbanGraph.experiment.cards')}</option>
            <option value="raw">{t('kanbanGraph.experiment.points')}</option>
          </select>
        </label>
        <label className="flex items-center gap-1">
          nNeighbors
          <input
            className={`w-20 ${control}`}
            type="number"
            min={MIN_SEMANTIC_NEIGHBORS}
            max={Math.max(MIN_SEMANTIC_NEIGHBORS, maxNeighbors)}
            step={1}
            value={values.nNeighbors}
            disabled={disabled}
            onChange={(event) =>
              setDraft({ ...values, nNeighbors: event.target.value })
            }
          />
        </label>
        <label className="flex items-center gap-1">
          minDist
          <input
            className={`w-20 ${control}`}
            type="number"
            min={0}
            max={MAX_SEMANTIC_MIN_DIST}
            step={0.01}
            value={values.minDist}
            disabled={disabled}
            onChange={(event) =>
              setDraft({ ...values, minDist: event.target.value })
            }
          />
        </label>
        <button
          type="submit"
          disabled={disabled || !valid}
          className={`${control} disabled:opacity-50`}
        >
          {t('kanbanGraph.experiment.apply')}
        </button>
        <button
          type="button"
          disabled={loading || (!applied && !failed)}
          className={`${control} disabled:opacity-50`}
          onClick={() => {
            setDraft(undefined);
            onApply(DEFAULT_SEMANTIC_PARAMETERS);
          }}
        >
          {t('kanbanGraph.experiment.reset')}
        </button>
      </form>
      <p className="mt-1 text-low" role="status">
        {loading
          ? t('kanbanGraph.loading')
          : applied
            ? t('kanbanGraph.experiment.applied', { ...applied, maxNeighbors })
            : failed
              ? t('kanbanGraph.failed')
              : t('kanbanGraph.experiment.insufficient')}
      </p>
    </details>
  );
}
