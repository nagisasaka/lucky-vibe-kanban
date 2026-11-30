import {
  startTransition,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { useTranslation } from 'react-i18next';
import type { IssueSummary, ProjectStatus } from 'shared/remote-types';
import { PrimaryButton } from '@vibe/ui/components/PrimaryButton';
import { useKanbanGraph } from '../model/useKanbanGraph';
import { exploreIssue } from '../model/graphExploration';
import { graphTerms, prepareGraphTerms } from '../model/graphTerms';
import { GraphCanvas } from './GraphCanvas';

interface KanbanGraphProps {
  projectId: string;
  userId: string | null;
  issues: ReadonlyMap<string, IssueSummary>;
  filteredIssues: IssueSummary[];
  filterReady: boolean;
  bypassFilters: boolean;
  filtersActive: boolean;
  statuses: ProjectStatus[];
  selection: string | null;
  selectionOnly: boolean;
  title?: string;
  issueId: string | null;
  entryKey: string;
  onOpenIssue: (id: string) => void;
  onClearIssue: () => void;
  onScopeChange: (all: boolean) => void;
  onPopulationChange: (ids: ReadonlySet<string> | undefined) => void;
}

const UUID = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;

export function KanbanGraph({
  projectId,
  userId,
  issues,
  filteredIssues,
  filterReady,
  bypassFilters,
  filtersActive,
  statuses,
  selection,
  selectionOnly,
  title,
  issueId,
  entryKey,
  onOpenIssue,
  onClearIssue,
  onScopeChange,
  onPopulationChange,
}: KanbanGraphProps) {
  const { t, i18n } = useTranslation('common');
  const [manualThreshold, setManualThreshold] = useState<number>();
  const [intent, setIntent] = useState<{ issueId: string | null }>();
  const navigationFrame = useRef<number>();
  const cancelNavigation = useCallback(() => {
    if (navigationFrame.current !== undefined) {
      window.cancelAnimationFrame(navigationFrame.current);
      navigationFrame.current = undefined;
    }
  }, []);
  const cancelIntent = useCallback(() => {
    cancelNavigation();
    setIntent(undefined);
  }, [cancelNavigation]);
  useEffect(() => {
    window.addEventListener('popstate', cancelIntent);
    return () => {
      window.removeEventListener('popstate', cancelIntent);
      cancelNavigation();
    };
  }, [cancelIntent, cancelNavigation]);
  const previousIssue = useRef(issueId);
  useLayoutEffect(() => {
    if (previousIssue.current && !issueId) cancelIntent();
    previousIssue.current = issueId;
  }, [issueId, cancelIntent]);
  const focusThenNavigate = (id: string, navigate: () => void) => {
    cancelNavigation();
    if (id === issueId) {
      setIntent(undefined);
      return;
    }
    setIntent({ issueId: id });
    // Let the graph paint its new focus before rendering the full detail pane.
    navigationFrame.current = window.requestAnimationFrame(() => {
      navigationFrame.current = window.requestAnimationFrame(() => {
        navigationFrame.current = undefined;
        startTransition(navigate);
      });
    });
  };
  const changeScope = (all: boolean) => {
    cancelNavigation();
    setIntent(undefined);
    onScopeChange(all);
  };
  const focusId = intent ? intent.issueId : issueId;
  const filtersPaused = intent ? selectionOnly : bypassFilters;
  useEffect(() => {
    if (!intent) return;
    if (intent.issueId === issueId) {
      setIntent(undefined);
      return;
    }
    const timeout = window.setTimeout(cancelIntent, 1500);
    return () => window.clearTimeout(timeout);
  }, [issueId, intent, cancelIntent]);
  const { snapshot, result, checking, loading, failed, regenerate } =
    useKanbanGraph(projectId, userId);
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
  const statusById = useMemo(
    () => new Map(statuses.map((status) => [status.id, status])),
    [statuses]
  );
  const layout = result?.layout;
  const nodes = useMemo(
    () =>
      layout?.nodes.flatMap((node) => {
        const issue = currentIds.has(node.id) ? issues.get(node.id) : undefined;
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
      }) ?? [],
    [layout, currentIds, issues, statusById, t]
  );
  const issueLabels = useMemo(
    () =>
      new Map(nodes.map((node) => [node.id, `${node.simpleId} ${node.title}`])),
    [nodes]
  );
  const selectedSet = useMemo(() => {
    if (selection === null) return null;
    return new Set(
      selection
        .split(',')
        .map((id) => id.trim().toLowerCase())
        .filter(Boolean)
    );
  }, [selection]);
  const selectedPlaced = useMemo(
    () =>
      new Set(
        nodes.filter((node) => selectedSet?.has(node.id)).map((node) => node.id)
      ),
    [nodes, selectedSet]
  );
  const exploration = useMemo(
    () =>
      focusId && layout
        ? exploreIssue(layout.exploration, focusId, threshold, currentIds)
        : undefined,
    [focusId, layout, threshold, currentIds]
  );
  const pairs = useMemo(
    () => new Set(filteredIssues.map((issue) => issue.id)),
    [filteredIssues]
  );
  const baseVisible = useMemo(
    () =>
      new Set(
        nodes
          .filter(({ id }) =>
            selectionOnly ? selectedPlaced.has(id) : pairs.has(id)
          )
          .map(({ id }) => id)
      ),
    [nodes, pairs, selectionOnly, selectedPlaced]
  );
  const visible = useMemo(
    () =>
      !filterReady
        ? new Set<string>()
        : exploration
          ? new Set(
              nodes
                .filter(
                  ({ id }) =>
                    (filtersPaused || pairs.has(id)) &&
                    (exploration.direct.has(id) || exploration.semantic.has(id))
                )
                .map(({ id }) => id)
            )
          : baseVisible,
    [baseVisible, nodes, filterReady, filtersPaused, pairs, exploration]
  );
  const edges = useMemo(
    () =>
      layout?.edges.flatMap((edge) => {
        if (!edge.origins) return [edge];
        const origins = edge.origins.filter(
          ({ source, target }) =>
            currentIds.has(source) && currentIds.has(target)
        );
        return origins.length ? [{ ...edge, origins }] : [];
      }) ?? [],
    [layout, currentIds]
  );

  const locale = i18n.resolvedLanguage || i18n.language;
  const termInput = useMemo(
    () =>
      [...currentIds].flatMap((id): [string, string][] => {
        const issue = issues.get(id);
        return issue ? [[id, issue.title]] : [];
      }),
    [currentIds, issues]
  );
  const [termCache, setTermCache] = useState<{
    source: typeof termInput;
    locale: string;
    index: ReturnType<typeof prepareGraphTerms>;
  }>();
  useEffect(() => {
    const timer = window.setTimeout(
      () =>
        setTermCache({
          source: termInput,
          locale,
          index: prepareGraphTerms(termInput, locale),
        }),
      0
    );
    return () => window.clearTimeout(timer);
  }, [termInput, locale]);
  const terms = useMemo(
    () =>
      termCache?.source === termInput &&
      termCache.locale === locale &&
      (focusId || selectionOnly)
        ? graphTerms(termCache.index, visible)
        : [],
    [termCache, termInput, locale, focusId, selectionOnly, visible]
  );

  const total = snapshot?.issue_ids.length ?? 0;
  const registered = snapshot?.registered_issue_count ?? 0;
  const valid =
    layout?.indexedIds.filter((id) => currentIds.has(id)).length ?? 0;
  const stale = result && snapshot && result.revision !== snapshot.revision;
  const focus =
    focusId && currentIds.has(focusId) ? issues.get(focusId) : undefined;
  const viewportScope = JSON.stringify([projectId, userId]);
  const invalidCount = selectedSet
    ? [...selectedSet].filter((id) => !UUID.test(id) || !selectedPlaced.has(id))
        .length
    : 0;
  const heading = focus
    ? t('kanbanGraph.focusHeading', {
        id: focus.simple_id,
        count: visible.size,
      })
    : selectedSet && selectionOnly
      ? title || t('kanbanGraph.selectionHeading', { count: visible.size })
      : undefined;

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-half px-base pb-base sm:px-double">
      <div className="flex flex-wrap items-center gap-x-base gap-y-half">
        <PrimaryButton
          variant="tertiary"
          disabled={checking || loading}
          onClick={regenerate}
          value={t(failed ? 'kanbanGraph.retry' : 'kanbanGraph.regenerate')}
        />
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
            onChange={(event) => setManualThreshold(event.target.valueAsNumber)}
            aria-valuetext={threshold.toFixed(3)}
          />
          <output className="tabular-nums">{threshold.toFixed(3)}</output>
        </label>
        {selectedSet && (
          <div
            role="group"
            aria-label={t('kanbanGraph.selectionScope')}
            className="flex gap-2 text-sm"
          >
            <button
              type="button"
              aria-pressed={selectionOnly}
              onClick={() => changeScope(false)}
              className="rounded-sm border border-border px-2 aria-pressed:bg-secondary"
            >
              {t('kanbanGraph.selectedCount', { count: selectedPlaced.size })}
            </button>
            <button
              type="button"
              aria-pressed={!selectionOnly}
              onClick={() => changeScope(true)}
              className="rounded-sm border border-border px-2 aria-pressed:bg-secondary"
            >
              {t('kanbanGraph.wholeGraph')}
            </button>
          </div>
        )}
      </div>
      <div className="min-w-0 text-sm leading-5">
        {heading || (selectedSet && title) ? (
          <h3 className="truncate font-medium" title={heading || title}>
            {heading || title}
          </h3>
        ) : (
          <span aria-hidden>&nbsp;</span>
        )}
      </div>
      <div
        className="flex min-w-0 gap-x-base overflow-x-auto whitespace-nowrap text-xs text-low [scrollbar-width:none] [&>span]:shrink-0"
        tabIndex={0}
        aria-live="polite"
      >
        {snapshot && (
          <span>{t('kanbanGraph.counts', { shown: visible.size, total })}</span>
        )}
        {filtersPaused && <span>{t('kanbanGraph.filtersPaused')}</span>}
        {result && selectedSet && invalidCount > 0 && (
          <span>
            {t('kanbanGraph.selectionUnavailable', { count: invalidCount })}
          </span>
        )}
        {exploration && <span>{t('kanbanGraph.focusLegend')}</span>}
        {terms.length > 0 && (
          <span>{t('kanbanGraph.features', { terms: terms.join(' · ') })}</span>
        )}
        <span>{t('kanbanGraph.population')}</span>
        {snapshot && (
          <span>
            {t('kanbanGraph.registrationCounts', {
              issues: registered,
              chunks: snapshot.registered_chunk_count,
              remaining: total - registered,
            })}
          </span>
        )}
        {result && (
          <span>
            {t(
              stale
                ? 'kanbanGraph.previousLayoutCounts'
                : 'kanbanGraph.layoutCounts',
              { valid, placed: nodes.length, unplaced: total - nodes.length }
            )}
          </span>
        )}
        {failed && (
          <span className="text-error">{t('kanbanGraph.failed')}</span>
        )}
        {checking && <span>{t('kanbanGraph.checking')}</span>}
        {loading && <span>{t('kanbanGraph.loading')}</span>}
        {stale && <span>{t('kanbanGraph.stale')}</span>}
        {snapshot && snapshot.index_state !== 'ready' && (
          <span>
            {t(
              snapshot.index_state === 'error'
                ? 'kanbanGraph.indexError'
                : 'kanbanGraph.indexing'
            )}
          </span>
        )}
      </div>
      <div className="relative flex min-h-36 flex-1 flex-col">
        {layout && (
          <GraphCanvas
            key={entryKey}
            timeline={layout.timeline}
            nodes={nodes}
            edges={edges}
            visible={visible}
            threshold={threshold}
            issueLabels={issueLabels}
            onOpenIssue={(id) => focusThenNavigate(id, () => onOpenIssue(id))}
            viewportScope={viewportScope}
            entryKey={entryKey}
            initialReady={filterReady}
            selectionOnly={selectionOnly}
            filterResults={
              filtersActive && !selectionOnly ? baseVisible : undefined
            }
            direct={exploration?.direct}
            semantic={exploration?.semantic}
            focusId={focusId}
            onBackground={() => {
              if (focusId || navigationFrame.current !== undefined) {
                const opening = navigationFrame.current !== undefined;
                cancelNavigation();
                if (issueId || (!opening && focusId)) {
                  setIntent({ issueId: null });
                  startTransition(onClearIssue);
                } else {
                  setIntent(undefined);
                }
              } else if (selectionOnly) changeScope(true);
            }}
          />
        )}
        {!visible.size && !checking && !loading && !failed && (
          <p className="pointer-events-none absolute inset-0 grid place-items-center text-sm text-low">
            {t(
              !filterReady
                ? 'kanbanGraph.waitingFilter'
                : !total
                  ? 'kanbanGraph.noIssues'
                  : !layout?.nodes.length
                    ? 'kanbanGraph.noPlacement'
                    : 'kanbanGraph.noMatches'
            )}
          </p>
        )}
      </div>
    </div>
  );
}
