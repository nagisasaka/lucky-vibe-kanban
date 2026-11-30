import { useLayoutEffect, useMemo, useRef } from 'react';
import { useTranslation } from 'react-i18next';
import type { IssueSummary, ProjectStatus } from 'shared/remote-types';
import { PrimaryButton } from '@vibe/ui/components/PrimaryButton';
import { useKanbanGraph } from '../model/useKanbanGraph';
import {
  captureGraphRelations,
  type GraphConsultationCapture,
} from '../model/graphConsultation';
import { codeEdgeStyle } from '../model/codeEdgeStyle';
import { exploreIssue } from '../model/graphExploration';
import type { GraphEdge } from '../model/types';
import { GraphCanvas } from './GraphCanvas';

interface KanbanGraphProps {
  projectId: string;
  userId: string | null;
  issues: ReadonlyMap<string, IssueSummary>;
  filteredIssues: IssueSummary[];
  filterReady: boolean;
  filtersActive: boolean;
  filterTitle?: string;
  statuses: ProjectStatus[];
  selection: string | null;
  selectionOnly: boolean;
  relationAnchor: string | null;
  explicitScope: boolean;
  title?: string;
  issueId: string | null;
  entryKey: string;
  cameraAction?: {
    fromEntryKey: string;
    kind: 'enter-relation' | 'background-release';
    anchorId?: string;
  };
  onOpenDetails: () => void;
  onSelectIssue: (
    id: string,
    options: { anchor?: string; normalize?: boolean }
  ) => void;
  onClearIssue: () => void;
  onClearSelection: () => void;
  onScopeChange: (all: boolean) => void;
  reference?: { id: string };
  onOpenConsultation: () => void;
  consultationConditions: Record<string, string>;
  onConsultationContextChange: (
    capture: GraphConsultationCapture | undefined
  ) => void;
  onPopulationChange: (ids: ReadonlySet<string> | undefined) => void;
}

const UUID = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;
const noCodeEdges: readonly GraphEdge[] = [];

export function KanbanGraph({
  projectId,
  userId,
  issues,
  filteredIssues,
  filterReady,
  filtersActive,
  filterTitle,
  statuses,
  selection,
  selectionOnly,
  relationAnchor,
  explicitScope,
  title,
  issueId,
  entryKey,
  cameraAction,
  onOpenDetails,
  onSelectIssue,
  onClearIssue,
  onClearSelection,
  onScopeChange,
  onPopulationChange,
  consultationConditions,
  onConsultationContextChange,
  reference,
  onOpenConsultation,
}: KanbanGraphProps) {
  const { t } = useTranslation('common');
  const { snapshot, result, checking, loading, failed, denied, regenerate } =
    useKanbanGraph(projectId, userId);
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
  const placed = useMemo(() => new Set(nodes.map(({ id }) => id)), [nodes]);
  const selectedSet = useMemo(
    () =>
      selection === null
        ? null
        : new Set(
            selection
              .split(',')
              .map((id) => id.trim().toLowerCase())
              .filter(Boolean)
          ),
    [selection]
  );
  const code = useMemo<readonly GraphEdge[]>(() => {
    if (!snapshot?.code_history) return noCodeEdges;
    return snapshot.code_history.edges.map(({ source, target, evidence }) => {
      return {
        kind: 'code',
        source,
        target,
        codeStyle: codeEdgeStyle({ source, target, evidence }),
        codeEvidence: evidence,
        codeReasons: evidence.map((item) => {
          const path = { path: item.path, repository: item.repository_id };
          switch (item.kind) {
            case 'blame':
              return t('kanbanGraph.codeBlame', {
                ...path,
                source: issues.get(item.source)?.simple_id,
                target: issues.get(item.target)?.simple_id,
                lines: item.lines,
                targetLines: item.target_lines,
              });
            case 'overlap':
              return t('kanbanGraph.codeOverlap', {
                ...path,
                lines: item.lines,
                sourceLines: item.source_lines,
                targetLines: item.target_lines,
              });
            case 'path':
              return t('kanbanGraph.codePath', {
                ...path,
                score: item.score.toFixed(3),
              });
          }
        }),
      };
    });
  }, [snapshot?.code_history, issues, t]);
  const legacy =
    issueId && !explicitScope && selectedSet === null && !filtersActive
      ? issueId
      : null;
  const anchor = relationAnchor ?? legacy;
  const frozen = useRef(
    new Map<
      string,
      {
        code: readonly GraphEdge[];
        related?: ReadonlySet<string>;
        history: { state: string; revision: string };
      }
    >()
  );
  const filtered = !selectionOnly && !relationAnchor && filtersActive;
  const firstSelection = !!relationAnchor || selectionOnly || filtered;
  const collectionKey = JSON.stringify([
    entryKey,
    relationAnchor,
    selectionOnly,
    filtered,
    filterTitle,
  ]);
  const previous = frozen.current.get(collectionKey);
  const activeCode = firstSelection ? (previous?.code ?? code) : code;
  const historyState = snapshot?.code_history?.state ?? 'unavailable';
  const historyRevision = snapshot?.code_history?.revision ?? '';
  const activeHistory =
    firstSelection && previous
      ? previous.history
      : { state: historyState, revision: historyRevision };
  const related = useMemo(
    () =>
      previous?.related ??
      (anchor && layout
        ? exploreIssue(layout.exploration, activeCode, anchor, placed)
        : undefined),
    [previous, anchor, layout, activeCode, placed]
  );
  useLayoutEffect(() => {
    if (!firstSelection || !layout || !filterReady || previous) return;
    frozen.current.set(collectionKey, {
      code: activeCode,
      related,
      history: { state: historyState, revision: historyRevision },
    });
    if (frozen.current.size > 40) {
      const oldest = frozen.current.keys().next().value;
      if (oldest !== undefined) frozen.current.delete(oldest);
    }
  }, [
    firstSelection,
    layout,
    filterReady,
    previous,
    collectionKey,
    activeCode,
    related,
    historyState,
    historyRevision,
  ]);
  const matches = useMemo(
    () => new Set(filteredIssues.map(({ id }) => id)),
    [filteredIssues]
  );
  const visible = useMemo(() => {
    if (filtered && !filterReady) return new Set<string>();
    const subset = relationAnchor
      ? related
      : selectionOnly
        ? selectedSet
        : filtered
          ? matches
          : null;
    return subset
      ? new Set([...placed].filter((id) => subset.has(id)))
      : placed;
  }, [
    filtered,
    filterReady,
    relationAnchor,
    related,
    selectionOnly,
    selectedSet,
    matches,
    placed,
  ]);
  const detail = issueId && visible.has(issueId) ? issueId : null;
  const pendingLegacy = useRef<string | null>(null);
  useLayoutEffect(() => {
    if (
      !legacy ||
      !layout ||
      !issues.has(legacy) ||
      !placed.has(legacy) ||
      pendingLegacy.current === legacy
    )
      return;
    pendingLegacy.current = legacy;
    onSelectIssue(legacy, {
      anchor: related && related.size > 1 ? legacy : undefined,
      normalize: true,
    });
  }, [legacy, layout, issues, placed, related, onSelectIssue]);
  useLayoutEffect(() => {
    if (!issueId) return;
    if (denied) {
      onClearIssue();
      return;
    }
    if (!layout || !filterReady || detail || legacy) return;
    // Snapshot membership is authoritative for access. A board refresh or a
    // replacement layout can still be preparing a card that remains eligible.
    if (
      currentIds.has(issueId) &&
      (!issues.has(issueId) || result?.revision !== snapshot?.revision)
    )
      return;
    onClearIssue();
  }, [
    issueId,
    denied,
    layout,
    filterReady,
    detail,
    legacy,
    currentIds,
    issues,
    result?.revision,
    snapshot?.revision,
    onClearIssue,
  ]);
  const select = (id: string) => {
    onOpenDetails();
    if (id === issueId) return;
    const neighborhood =
      !firstSelection && layout
        ? exploreIssue(layout.exploration, code, id, placed)
        : undefined;
    onSelectIssue(id, {
      anchor: neighborhood && neighborhood.size > 1 ? id : undefined,
    });
  };
  const edges = useMemo(() => {
    const explicit =
      layout?.edges.flatMap((edge) => {
        if (!placed.has(edge.source) || !placed.has(edge.target)) return [];
        if (!edge.origins) return [edge];
        const origins = edge.origins.filter(
          ({ source, target }) =>
            currentIds.has(source) && currentIds.has(target)
        );
        return origins.length ? [{ ...edge, origins }] : [];
      }) ?? [];
    if (!firstSelection) return explicit;
    return [
      ...explicit,
      ...activeCode.filter(
        ({ source, target }) => visible.has(source) && visible.has(target)
      ),
    ];
  }, [layout, placed, currentIds, firstSelection, activeCode, visible]);
  const issueLabels = useMemo(
    () =>
      new Map(nodes.map((node) => [node.id, `${node.simpleId} ${node.title}`])),
    [nodes]
  );
  const total = snapshot?.issue_ids.length ?? 0;
  const selectedPlaced = selectedSet
    ? [...selectedSet].filter((id) => placed.has(id)).length
    : 0;
  const notPlaced = selectedSet
    ? [...selectedSet].filter((id) => currentIds.has(id) && !placed.has(id))
        .length
    : 0;
  const invalidCount = selectedSet
    ? [...selectedSet].filter((id) => !UUID.test(id) || !currentIds.has(id))
        .length
    : 0;
  const heading = relationAnchor
    ? t('kanbanGraph.focusHeading', {
        id: currentIds.has(relationAnchor)
          ? issues.get(relationAnchor)?.simple_id
          : '—',
        count: visible.size,
      })
    : selectionOnly
      ? title || t('kanbanGraph.selectionHeading', { count: visible.size })
      : filtered
        ? t('kanbanGraph.filterHeading', {
            label: filterTitle || t('kanbanGraph.filterLabel'),
            count: visible.size,
          })
        : undefined;

  const { state: codeHistoryState, revision: codeHistoryRevision } =
    activeHistory;
  useLayoutEffect(() => {
    if (
      !snapshot ||
      !result?.input ||
      (!firstSelection && result.revision !== snapshot.revision) ||
      (filtered && !filterReady)
    ) {
      onConsultationContextChange(undefined);
      return;
    }
    const selected = relationAnchor
      ? null
      : selectionOnly
        ? selectedSet
        : filtered
          ? matches
          : null;
    const target = selected
      ? new Set([...selected].filter((id) => currentIds.has(id)))
      : firstSelection
        ? visible
        : currentIds;
    const consultationHeading = relationAnchor
      ? t('kanbanGraph.canvas.consultation.neighborhood', {
          id: issues.get(relationAnchor)?.simple_id ?? '—',
        })
      : selectionOnly
        ? title || t('kanbanGraph.canvas.consultation.selected')
        : filtered
          ? filterTitle || t('kanbanGraph.filterLabel')
          : t('kanbanGraph.canvas.consultation.population');
    onConsultationContextChange({
      issue_ids: [...target].sort(),
      origin: relationAnchor
        ? 'relationships'
        : selectionOnly
          ? 'ai-selection'
          : filtered
            ? 'filters'
            : 'population',
      heading: consultationHeading,
      anchor:
        relationAnchor && target.has(relationAnchor) ? relationAnchor : null,
      focus: detail,
      conditions: detail
        ? {
            ...consultationConditions,
            focusLabel: issues.get(detail)?.simple_id ?? detail,
          }
        : consultationConditions,
      relationships: captureGraphRelations(result.input, activeCode, target),
      graph_revision: result.revision,
      code_history_state: codeHistoryState,
      code_history_revision: codeHistoryRevision,
    });
    return () => onConsultationContextChange(undefined);
  }, [
    snapshot,
    result,
    firstSelection,
    filtered,
    filterReady,
    visible,
    currentIds,
    relationAnchor,
    selectionOnly,
    selectedSet,
    matches,
    title,
    filterTitle,
    t,
    detail,
    consultationConditions,
    activeCode,
    codeHistoryState,
    codeHistoryRevision,
    onConsultationContextChange,
    issues,
  ]);

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-half px-base pb-base sm:px-double">
      <div className="flex flex-wrap items-center gap-x-base gap-y-half">
        <PrimaryButton
          variant="tertiary"
          disabled={checking || loading}
          onClick={regenerate}
          value={t(
            (failed && !snapshot) || snapshot?.code_history?.state === 'failed'
              ? 'kanbanGraph.retry'
              : 'kanbanGraph.regenerate'
          )}
        />
        <PrimaryButton
          variant="tertiary"
          onClick={onOpenConsultation}
          value={t('kanbanGraph.canvas.consultation.conversation')}
        />
        {selectedSet && (
          <div
            role="group"
            aria-label={t('kanbanGraph.selectionScope')}
            className="flex gap-2 text-sm"
          >
            <button
              type="button"
              aria-pressed={selectionOnly}
              onClick={() => onScopeChange(false)}
              className="rounded-sm border border-border px-2 aria-pressed:bg-secondary"
            >
              {t('kanbanGraph.selectedCount', { count: selectedPlaced })}
            </button>
            <button
              type="button"
              aria-pressed={!firstSelection}
              onClick={() => onScopeChange(true)}
              className="rounded-sm border border-border px-2 aria-pressed:bg-secondary"
            >
              {t('kanbanGraph.wholeGraph')}
            </button>
          </div>
        )}
      </div>
      <div className="min-w-0 text-sm leading-5">
        {heading ? (
          <h3 className="truncate font-medium" title={heading}>
            {heading}
          </h3>
        ) : (
          <span aria-hidden>&nbsp;</span>
        )}
      </div>
      <div
        className="flex h-5 min-w-0 shrink-0 items-center gap-x-base overflow-x-auto whitespace-nowrap text-xs leading-5 text-low [scrollbar-width:none] [&>span]:shrink-0"
        tabIndex={0}
        aria-live="polite"
      >
        {failed && (
          <span className="text-error">
            {t(snapshot ? 'kanbanGraph.updateFailed' : 'kanbanGraph.failed')}
          </span>
        )}
        {snapshot && (
          <span>{t('kanbanGraph.counts', { shown: visible.size, total })}</span>
        )}
        {result && selectionOnly && invalidCount > 0 && (
          <span>
            {t('kanbanGraph.selectionUnavailable', { count: invalidCount })}
          </span>
        )}
        {selectionOnly && notPlaced > 0 && (
          <span>
            {t('kanbanGraph.selectionUnplaced', { count: notPlaced })}
          </span>
        )}
        <span>{t('kanbanGraph.population')}</span>
        {snapshot?.code_history && (
          <span>
            {t(`kanbanGraph.codeState.${snapshot.code_history.state}`, {
              count: snapshot.code_history.edges.length,
            })}
          </span>
        )}
        {snapshot?.code_history?.coverage && (
          <span>
            {t('kanbanGraph.codeCoverage', {
              complete: snapshot.code_history.coverage.observed_issues,
              noChanges: snapshot.code_history.coverage.issues_without_changes,
              partial: snapshot.code_history.coverage.partial_issues,
              unavailable: snapshot.code_history.coverage.unavailable_issues,
            })}
          </span>
        )}
        {checking && <span>{t('kanbanGraph.checking')}</span>}
        {loading && <span>{t('kanbanGraph.loading')}</span>}
      </div>
      <div className="relative flex min-h-36 flex-1 flex-col">
        {layout && (
          <GraphCanvas
            timeline={layout.timeline}
            nodes={nodes}
            edges={edges}
            visible={visible}
            issueLabels={issueLabels}
            onOpenIssue={select}
            viewportScope={JSON.stringify([projectId, userId])}
            entryKey={entryKey}
            initialReady={relationAnchor || selectionOnly ? true : filterReady}
            firstSelection={firstSelection}
            filterResults={filtered ? visible : undefined}
            focusId={detail}
            reference={reference}
            cameraAction={cameraAction}
            onBackground={
              firstSelection
                ? onClearSelection
                : detail
                  ? onClearIssue
                  : () => {}
            }
          />
        )}
        {!visible.size && !checking && !loading && !failed && (
          <p className="pointer-events-none absolute inset-0 grid place-items-center text-sm text-low">
            {t(
              !filterReady && filtered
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
