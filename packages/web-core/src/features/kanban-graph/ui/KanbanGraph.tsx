import { cn } from '@/shared/lib/utils';
import { useLayoutEffect, useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import type { IssueSummary, ProjectStatus } from 'shared/remote-types';
import { ButtonGroup } from '@vibe/ui/components/IconButtonGroup';
import { PrimaryButton } from '@vibe/ui/components/PrimaryButton';
import { useKanbanGraph } from '../model/useKanbanGraph';
import {
  DEFAULT_SEMANTIC_PARAMETERS,
  type GraphMode,
  type SemanticParameters,
} from '../model/types';
import { GraphCanvas } from './GraphCanvas';
import { SemanticExperimentPanel } from './SemanticExperimentPanel';

const MODES = ['semantic', 'lineage'] as const;

interface KanbanGraphProps {
  projectId: string;
  userId: string | null;
  issues: ReadonlyMap<string, IssueSummary>;
  filteredIssues: IssueSummary[];
  filterReady: boolean;
  statuses: ProjectStatus[];
  onOpenIssue: (id: string) => void;
  onPopulationChange: (ids: ReadonlySet<string> | undefined) => void;
}

export function KanbanGraph({
  projectId,
  userId,
  issues,
  filteredIssues,
  filterReady,
  statuses,
  onOpenIssue,
  onPopulationChange,
}: KanbanGraphProps) {
  const { t, i18n } = useTranslation('common');
  const [mode, setMode] = useState<GraphMode>('semantic');
  const [manualThreshold, setManualThreshold] = useState<number>();
  const [parameters, setParameters] = useState(DEFAULT_SEMANTIC_PARAMETERS);
  const [showRaw, setShowRaw] = useState(false);
  const experiment = import.meta.env.DEV && mode === 'semantic';
  const { snapshot, result, checking, loading, failed, regenerate } =
    useKanbanGraph(
      projectId,
      userId,
      mode,
      experiment ? parameters : undefined
    );
  const projection = experiment ? result?.layout.projection : undefined;
  const rawPoints = showRaw && projection !== undefined;
  const layoutNodes = rawPoints ? projection.points : result?.layout.nodes;
  const applyParameters = (next: SemanticParameters) => {
    if (
      next.nNeighbors === parameters.nNeighbors &&
      next.minDist === parameters.minDist
    ) {
      regenerate();
    } else {
      setParameters(next);
    }
  };
  const threshold = manualThreshold ?? result?.defaultThreshold ?? 0;

  const currentIds = useMemo(
    () => new Set(snapshot?.issue_ids),
    [snapshot?.issue_ids]
  );
  const hasSnapshot = snapshot !== undefined;
  useLayoutEffect(() => {
    onPopulationChange(hasSnapshot ? currentIds : undefined);
    return () => onPopulationChange(undefined);
  }, [currentIds, hasSnapshot, onPopulationChange]);
  const filteredIds = useMemo(
    () => new Set(filteredIssues.map((issue) => issue.id)),
    [filteredIssues]
  );
  const statusById = useMemo(
    () => new Map(statuses.map((status) => [status.id, status])),
    [statuses]
  );
  const issueLabels = useMemo(() => {
    const labels = new Map<string, string>();
    for (const id of currentIds) {
      const issue = issues.get(id);
      if (issue) labels.set(id, `${issue.simple_id} ${issue.title}`);
    }
    return labels;
  }, [currentIds, issues]);

  const nodes = useMemo(
    () =>
      filterReady
        ? (layoutNodes?.flatMap((node) => {
            if (!currentIds.has(node.id) || !filteredIds.has(node.id))
              return [];
            const issue = issues.get(node.id);
            if (!issue) return [];
            const status = statusById.get(issue.status_id);
            return [
              {
                ...node,
                title: issue.title,
                simpleId: issue.simple_id,
                statusName: status?.name ?? t('kanbanGraph.unknownStatus'),
                statusColor: status?.color ?? '',
              },
            ];
          }) ?? [])
        : [],
    [filterReady, layoutNodes, currentIds, filteredIds, issues, statusById, t]
  );
  const edges = useMemo(() => {
    const visible = new Set(nodes.map(({ id }) => id));
    return (
      result?.layout.edges.flatMap((edge) => {
        if (!visible.has(edge.source) || !visible.has(edge.target)) return [];
        if (edge.distance !== undefined && edge.distance > threshold) return [];
        if (!edge.origins) return [edge];
        const origins = edge.origins.filter(
          ({ source, target }) =>
            currentIds.has(source) && currentIds.has(target)
        );
        return origins.length ? [{ ...edge, origins }] : [];
      }) ?? []
    );
  }, [nodes, result, threshold, currentIds]);

  const total = snapshot?.issue_ids.length ?? 0;
  const validLayoutVectors =
    result?.layout.indexedIds.filter((id) => currentIds.has(id)).length ?? 0;
  const placed =
    result?.layout.nodes.filter(({ id }) => currentIds.has(id)).length ?? 0;
  const stale = result && snapshot && result.revision !== snapshot.revision;

  let message: string | undefined;
  if (failed) message = t('kanbanGraph.failed');
  else if (checking) message = t('kanbanGraph.checking');
  else if (loading) message = t('kanbanGraph.loading');
  else if (stale) message = t('kanbanGraph.stale');
  const indexMessage =
    snapshot?.index_state === 'error'
      ? t('kanbanGraph.indexError')
      : snapshot && snapshot.index_state !== 'ready'
        ? t('kanbanGraph.indexing')
        : undefined;

  const empty = !filterReady
    ? t('kanbanGraph.waitingFilter')
    : total === 0
      ? t('kanbanGraph.noIssues')
      : placed === 0
        ? t('kanbanGraph.noPlacement')
        : t('kanbanGraph.noMatches');

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-half px-base pb-base sm:px-double">
      <div className="flex flex-wrap items-center gap-x-base gap-y-half">
        <div role="group" aria-label={t('kanbanGraph.mode')}>
          <ButtonGroup>
            {MODES.map((value) => (
              <button
                key={value}
                type="button"
                aria-pressed={mode === value}
                className={cn(
                  'px-base py-half text-sm focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-brand',
                  mode === value
                    ? 'bg-panel text-high'
                    : 'text-low hover:text-normal'
                )}
                onClick={() => setMode(value)}
              >
                {value === 'semantic'
                  ? t('kanbanGraph.semantic')
                  : t('kanbanGraph.lineage')}
              </button>
            ))}
          </ButtonGroup>
        </div>
        <PrimaryButton
          variant="tertiary"
          disabled={checking || loading}
          onClick={regenerate}
          value={t(failed ? 'kanbanGraph.retry' : 'kanbanGraph.regenerate')}
        />
        {mode === 'lineage' && (
          <label className="flex flex-wrap items-center gap-half text-sm text-normal">
            <span>{t('kanbanGraph.distanceThreshold')}</span>
            <input
              className="w-28 accent-brand"
              type="range"
              min={0}
              max={2}
              step={0.001}
              value={threshold}
              disabled={!result}
              onChange={(event) =>
                setManualThreshold(event.target.valueAsNumber)
              }
              aria-valuetext={threshold.toFixed(3)}
            />
            <output className="w-12 text-right tabular-nums">
              {new Intl.NumberFormat(i18n.language, {
                minimumFractionDigits: 3,
                maximumFractionDigits: 3,
              }).format(threshold)}
            </output>
          </label>
        )}
      </div>
      {experiment && (
        <SemanticExperimentPanel
          parameters={parameters}
          applied={projection?.applied}
          count={result?.layout.indexedIds.length}
          loading={checking || loading}
          failed={failed}
          showRaw={showRaw}
          onShowRaw={setShowRaw}
          onApply={applyParameters}
        />
      )}
      <div
        className="flex flex-wrap items-baseline gap-x-base text-xs text-low"
        aria-live="polite"
      >
        {snapshot && (
          <span>
            {t('kanbanGraph.counts', {
              shown: nodes.length,
              total,
            })}
          </span>
        )}
        <span>{t('kanbanGraph.population')}</span>
        {snapshot && (
          <span>
            {t('kanbanGraph.registrationCounts', {
              issues: snapshot.registered_issue_count,
              chunks: snapshot.registered_chunk_count,
              remaining: total - snapshot.registered_issue_count,
            })}
          </span>
        )}
        {result && (
          <span>
            {t(
              stale
                ? 'kanbanGraph.previousLayoutCounts'
                : 'kanbanGraph.layoutCounts',
              {
                valid: validLayoutVectors,
                placed,
                unplaced: total - placed,
              }
            )}
          </span>
        )}
        {message && (
          <span className={failed ? 'text-error' : undefined}>{message}</span>
        )}
        {indexMessage && <span>{indexMessage}</span>}
        {!message && mode === 'semantic' && result && (
          <span>{t('kanbanGraph.semanticHint')}</span>
        )}
      </div>
      <div className="relative flex min-h-36 flex-1 flex-col">
        {result && (
          <GraphCanvas
            key={
              projection
                ? `${mode}:${rawPoints}:${projection.applied.nNeighbors}:${projection.applied.minDist}`
                : mode
            }
            mode={mode}
            rawPoints={rawPoints}
            timeline={result.layout.timeline}
            nodes={nodes}
            edges={edges}
            issueLabels={issueLabels}
            onOpenIssue={onOpenIssue}
          />
        )}
        {nodes.length === 0 && (
          <div
            className={cn(
              'pointer-events-none grid flex-1 place-items-center p-base text-center text-sm text-low',
              result
                ? 'absolute inset-0'
                : 'rounded-sm border border-border bg-secondary'
            )}
          >
            {!checking && !failed && !loading && <p>{empty}</p>}
          </div>
        )}
      </div>
    </div>
  );
}
