import {
  useCallback,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type KeyboardEvent,
} from 'react';
import { flushSync } from 'react-dom';
import {
  Background,
  ControlButton,
  Controls,
  ReactFlow,
  ReactFlowProvider,
  ViewportPortal,
  useStore,
  useStoreApi,
  type Node,
  type NodeProps,
  type ReactFlowInstance,
  type XYPosition,
  type Viewport,
} from '@xyflow/react';
import {
  ArrowRightIcon,
  CrosshairIcon,
  HouseIcon,
  XIcon,
} from '@phosphor-icons/react';
import { useTranslation } from 'react-i18next';
import '@xyflow/react/dist/style.css';

import { StatusDot } from '@vibe/ui/components/StatusDot';
import { isMobileViewport } from '@/shared/hooks/useIsMobile';
import { useTheme } from '@/shared/hooks/useTheme';
import { colorThemeAttribute } from '@/shared/lib/theme';
import {
  GRAPH_NODE_HEIGHT,
  GRAPH_NODE_WIDTH,
  LINEAGE_COLUMN_WIDTH,
  type GraphLayout,
  type GraphEdge,
} from '../model/types';
import {
  GRAPH_DATE_AXIS_HEIGHT,
  GRAPH_MIN_ZOOM,
  fitGraphResultsViewport,
  graphTransitionAnchor,
  initialGraphViewport,
  keepGraphCardVisible,
  moveGraphAnchor,
  projectDateColumns,
  rebaseDateViewport,
} from '../model/graphDisplay';
import { isOutgoingBlame } from '../model/codeEdgeStyle';
import './GraphCanvas.css';

export type GraphCanvasNode = {
  id: string;
  x: number;
  y: number;
  title: string;
  simpleId: string;
  statusName: string;
  statusColor: string;
};

export type GraphCameraAction = {
  fromEntryKey: string;
  kind: 'enter-relation' | 'background-release';
  anchorId?: string;
};

type GraphCanvasProps = {
  visible: ReadonlySet<string>;
  viewportScope: string;
  entryKey: string;
  initialReady: boolean;
  firstSelection: boolean;
  hasRelationAnchor: boolean;
  cameraAction?: GraphCameraAction;
  filterResults?: ReadonlySet<string>;
  focusId: string | null;
  reference?: { id: string };
  onBackground: () => void;
  timeline?: GraphLayout['timeline'];
  nodes: readonly GraphCanvasNode[];
  edges: readonly GraphEdge[];
  issueLabels: ReadonlyMap<string, string>;
  onOpenIssue: (id: string) => void;
  onPromoteFocus?: () => void;
};

type IssueNode = Node<
  {
    issue: GraphCanvasNode;
    active: boolean;
    focused: boolean;
    highlightFocus: boolean;
    lastFocus: boolean;
    referenced: boolean;
    onOpenIssue: GraphCanvasProps['onOpenIssue'];
    onPromoteFocus?: GraphCanvasProps['onPromoteFocus'];
  },
  'issue'
>;

type SavedViewport = {
  viewport: Viewport;
  dates: [number, number][];
};

const viewports = new Map<string, SavedViewport>();
const viewportStorageKey = 'kanban-graph-viewports-v5';

function readViewport(key: string) {
  if (viewports.has(key)) return viewports.get(key);
  try {
    const saved: SavedViewport | undefined = JSON.parse(
      sessionStorage.getItem(viewportStorageKey) ?? '{}'
    )[key];
    const viewport = saved?.viewport;
    return saved &&
      viewport &&
      Array.isArray(saved.dates) &&
      Number.isFinite(viewport.x) &&
      Number.isFinite(viewport.y) &&
      viewport.zoom >= GRAPH_MIN_ZOOM &&
      viewport.zoom <= MAX_ZOOM
      ? saved
      : undefined;
  } catch {
    return undefined;
  }
}

function saveViewport(key: string, viewport: SavedViewport) {
  viewports.delete(key);
  viewports.set(key, viewport);
  if (viewports.size > 40) viewports.delete(viewports.keys().next().value!);
}

function persistViewports() {
  try {
    const previous = JSON.parse(
      sessionStorage.getItem(viewportStorageKey) ?? '{}'
    );
    const entries = new Map<string, SavedViewport>(Object.entries(previous));
    for (const [key, viewport] of viewports) {
      entries.delete(key);
      entries.set(key, viewport);
    }
    sessionStorage.setItem(
      viewportStorageKey,
      JSON.stringify(Object.fromEntries([...entries].slice(-40)))
    );
  } catch {
    // The in-memory viewport remains available if browser storage is unavailable.
  }
}
const MAX_ZOOM = 2.5;
const EDGE_KIND_LABEL = {
  parent: 'kanbanGraph.canvas.parent',
  related: 'kanbanGraph.canvas.related',
  blocking: 'kanbanGraph.canvas.blocking',
  has_duplicate: 'kanbanGraph.canvas.duplicate',
  code: 'kanbanGraph.canvas.code',
} as const satisfies Record<GraphEdge['kind'], string>;

function restoreViewport(
  saved: SavedViewport | undefined,
  columns: ReadonlyMap<number, number>,
  width: number
) {
  return saved
    ? rebaseDateViewport(saved.viewport, new Map(saved.dates), columns, width)
    : undefined;
}

function graphSurfaceArea(element: HTMLElement, occlusion: Element | null) {
  const { left, top, right, bottom, width, height } =
    element.getBoundingClientRect();
  // The mobile overlay covers the graph while open. Keep the underlying
  // camera in the full canvas so it is usable as soon as the overlay closes.
  const sidebar = isMobileViewport()
    ? undefined
    : occlusion?.getBoundingClientRect();
  const overlap =
    sidebar &&
    sidebar.right > left &&
    sidebar.left < right &&
    sidebar.top < bottom &&
    sidebar.bottom > top &&
    sidebar.width > 0;
  return {
    left,
    top,
    width: overlap ? Math.max(0, sidebar.left - left) : width,
    height,
  };
}

function graphOcclusion(element: HTMLElement) {
  return (
    element
      .closest('[data-kanban-graph-region]')
      ?.querySelector('[data-kanban-graph-occlusion]') ?? null
  );
}

function PromoteFocusButton({ onPromote }: { onPromote: () => void }) {
  const { t } = useTranslation('common');
  const zoom = useStore((state) => state.transform[2]);
  const label = t('kanbanGraph.canvas.promoteFocus');
  return (
    <button
      type="button"
      aria-label={label}
      title={label}
      className="nodrag nopan pointer-events-auto absolute left-full top-0 z-20 grid size-7 touch-manipulation place-items-center rounded-full border border-border bg-primary text-high shadow-sm hover:bg-secondary focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-brand"
      style={{ transform: `translate(-50%, -50%) scale(${1 / zoom})` }}
      onPointerDown={(event) => event.stopPropagation()}
      onDoubleClick={(event) => event.stopPropagation()}
      onClick={(event) => {
        event.stopPropagation();
        if (event.detail === 0) {
          event.currentTarget.parentElement
            ?.querySelector<HTMLButtonElement>('.graph-issue-card')
            ?.focus({ preventScroll: true });
        }
        onPromote();
      }}
    >
      <CrosshairIcon size={16} aria-hidden />
    </button>
  );
}

function IssueCard({
  data: {
    issue,
    onOpenIssue,
    onPromoteFocus,
    active,
    focused,
    highlightFocus,
    lastFocus,
    referenced,
  },
}: NodeProps<IssueNode>) {
  const label = `${issue.simpleId} ${issue.title} (${issue.statusName})`;
  return (
    <>
      <button
        type="button"
        disabled={!active}
        aria-hidden={!active || undefined}
        aria-pressed={focused}
        data-graph-focus-fill={highlightFocus || undefined}
        data-graph-last-focus={lastFocus || undefined}
        data-graph-reference={referenced || undefined}
        aria-label={label}
        onClick={() => onOpenIssue(issue.id)}
        title={label}
        className={`graph-issue-card nopan relative flex h-full w-full flex-col justify-center gap-0.5 rounded-sm border bg-primary px-2 text-left shadow-sm transition-opacity duration-300 motion-reduce:transition-none hover:border-brand focus-visible:z-10 focus-visible:outline focus-visible:outline-2 focus-visible:outline-brand ${highlightFocus ? 'text-on-brand dark:text-high' : 'text-high'} ${active ? 'pointer-events-auto opacity-100' : 'pointer-events-none opacity-0'} ${focused || referenced ? 'border-brand' : 'border-border'} ${referenced ? 'ring-2 ring-brand' : ''}`}
      >
        <span
          className={`flex w-full items-center gap-1.5 text-xs leading-tight ${highlightFocus ? 'text-on-brand dark:text-low' : 'text-low'}`}
        >
          <span className="shrink-0">{issue.simpleId}</span>
          {issue.statusColor && <StatusDot color={issue.statusColor} />}
          <span className="truncate">{issue.statusName}</span>
        </span>
        <span className="line-clamp-3 w-full text-sm font-medium leading-tight">
          {issue.title}
        </span>
      </button>
      {onPromoteFocus && <PromoteFocusButton onPromote={onPromoteFocus} />}
    </>
  );
}

const nodeTypes = { issue: IssueCard };
const cardDimensions = { width: GRAPH_NODE_WIDTH, height: GRAPH_NODE_HEIGHT };
const cardHandles: NonNullable<IssueNode['handles']> = [];

function currentCardPosition(
  position: XYPosition,
  button: HTMLButtonElement | null
): XYPosition {
  const transform = button ? getComputedStyle(button).transform : 'none';
  if (transform === 'none') return position;
  const { m41, m42 } = new DOMMatrixReadOnly(transform);
  return { x: position.x + m41, y: position.y + m42 };
}

function cardCenter(position: XYPosition) {
  return {
    x: position.x + GRAPH_NODE_WIDTH / 2,
    y: position.y + GRAPH_NODE_HEIGHT / 2,
  };
}

function cardBoundary(center: XYPosition, toward: XYPosition) {
  const x = toward.x - center.x;
  const y = toward.y - center.y;
  const length = Math.max(
    Math.abs(x) / (GRAPH_NODE_WIDTH / 2),
    Math.abs(y) / (GRAPH_NODE_HEIGHT / 2)
  );
  return length === 0
    ? center
    : { x: center.x + x / length, y: center.y + y / length };
}

function relationshipPath(
  source: XYPosition,
  target: XYPosition,
  offset: number
) {
  const start = cardCenter(source);
  const end = cardCenter(target);
  const x = end.x - start.x;
  const y = end.y - start.y;
  const length = Math.hypot(x, y) || 1;
  const middle = {
    x: (start.x + end.x) / 2 - (y / length) * offset,
    y: (start.y + end.y) / 2 + (x / length) * offset,
  };
  const from = cardBoundary(start, middle);
  const to = cardBoundary(end, middle);
  return `M${from.x},${from.y} Q${middle.x},${middle.y} ${to.x},${to.y}`;
}

function edgeId({ source, target, kind }: GraphEdge) {
  return `${kind}:${source}:${target}`;
}

function edgePair({ source, target }: GraphEdge) {
  return source < target ? `${source}:${target}` : `${target}:${source}`;
}

function endpointText(
  source: string,
  target: string,
  direction: '→' | '↔' | '—'
) {
  return `${source} ${direction} ${target}`;
}

function LineageDateAxis({
  timeline,
  locale,
}: {
  timeline: NonNullable<GraphLayout['timeline']>;
  locale: string;
}) {
  const x = useStore((state) => state.transform[0]);
  const zoom = useStore((state) => state.transform[2]);
  const width = useStore((state) => state.width);
  const format = useMemo(
    () =>
      new Intl.DateTimeFormat(locale, {
        timeZone: timeline.timeZone,
        year: 'numeric',
        month: '2-digit',
        day: '2-digit',
      }),
    [locale, timeline.timeZone]
  );
  const step = LINEAGE_COLUMN_WIDTH * zoom;
  // Keep labels readable at overview zoom while retaining a tick per date.
  const stride = Math.max(1, Math.ceil(96 / step));
  const columnLeft = x - ((LINEAGE_COLUMN_WIDTH - GRAPH_NODE_WIDTH) / 2) * zoom;
  const first = Math.max(0, Math.floor(-columnLeft / step));
  const end = Math.min(
    timeline.columns.length,
    Math.max(0, Math.ceil((width - columnLeft) / step))
  );

  return (
    <div
      className="pointer-events-none absolute inset-x-0 top-0 z-[5] overflow-hidden border-b border-border bg-primary text-xs tabular-nums text-normal"
      style={{ height: GRAPH_DATE_AXIS_HEIGHT }}
    >
      {timeline.columns.slice(first, end).map((column, offset) => {
        const label = column.time === null ? '—' : format.format(column.time);
        return (
          <div
            key={column.day ?? 'undated'}
            title={label}
            className="pointer-events-auto absolute inset-y-0 border-l border-border"
            style={{
              left: columnLeft + column.x * zoom,
              width: step,
            }}
          >
            <time
              dateTime={column.day ?? undefined}
              className={
                (first + offset) % stride === 0
                  ? 'absolute left-1/2 top-1 -translate-x-1/2 whitespace-nowrap'
                  : 'sr-only'
              }
            >
              {label}
            </time>
          </div>
        );
      })}
    </div>
  );
}

export function GraphCanvas(props: GraphCanvasProps) {
  return (
    <ReactFlowProvider>
      <GraphCanvasContent {...props} />
    </ReactFlowProvider>
  );
}

function GraphCanvasContent({
  visible,
  viewportScope,
  entryKey,
  initialReady,
  firstSelection,
  hasRelationAnchor,
  cameraAction,
  filterResults,
  focusId,
  reference,
  onBackground,
  timeline,
  nodes,
  edges,
  issueLabels,
  onOpenIssue,
  onPromoteFocus,
}: GraphCanvasProps) {
  const { t, i18n } = useTranslation('common');
  const { resolvedTheme, colorThemes } = useTheme();
  // React Flow adds its own light/dark class. Apply the active palette on
  // that element too, since the app's theme variables are class-scoped.
  const colorTheme = colorThemeAttribute(
    resolvedTheme,
    colorThemes.light,
    colorThemes.dark
  );
  const flow = useRef<ReactFlowInstance<IssueNode> | null>(null);
  const surface = useRef<HTMLDivElement | null>(null);
  const scene = useRef<{
    focusId: string | null;
    key: string;
    entryKey: string;
    firstSelection: boolean;
    fitRelationOnOpen: boolean;
    filterResults?: ReadonlySet<string>;
    dates: SavedViewport['dates'];
    display: ReturnType<typeof projectDateColumns>;
    area: ReturnType<typeof graphSurfaceArea>;
  }>();
  const relationFitFrame = useRef<number>();
  const store = useStoreApi<IssueNode>();
  const motions = useRef<Animation[]>([]);
  const cancelMotion = useCallback(() => {
    for (const motion of motions.current) motion.cancel();
    motions.current = [];
  }, []);
  useLayoutEffect(() => {
    const preference = window.matchMedia('(prefers-reduced-motion: reduce)');
    const change = () => {
      if (preference.matches) cancelMotion();
    };
    preference.addEventListener('change', change);
    return () => {
      preference.removeEventListener('change', change);
      cancelMotion();
    };
  }, [cancelMotion]);
  const [ready, setReady] = useState(false);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [releasedFocus, setReleasedFocus] = useState<{
    scope: string;
    entry: string;
    id: string;
  }>();
  const lastFocusId =
    !firstSelection &&
    !focusId &&
    cameraAction?.kind === 'background-release' &&
    releasedFocus?.scope === viewportScope &&
    releasedFocus.entry === cameraAction.fromEntryKey
      ? releasedFocus.id
      : undefined;
  const arrowId = useId();
  const codeArrowId = `${arrowId}-code`;
  const outgoingArrowId = `${arrowId}-outgoing`;
  const normalKey = JSON.stringify([viewportScope, 'normal']);
  const viewportKey = JSON.stringify([viewportScope, entryKey]);
  const display = useMemo(
    () =>
      projectDateColumns(
        timeline?.columns ?? [],
        nodes,
        visible,
        firstSelection
      ),
    [timeline, nodes, visible, firstSelection]
  );
  const dates = useMemo(() => [...display.columnsByX], [display]);
  const remember = useCallback(
    (viewport: Viewport) => {
      const current = scene.current;
      if (!current || current.fitRelationOnOpen) return;
      const saved = { viewport, dates: current.dates };
      saveViewport(current.key, saved);
      if (!current.firstSelection) saveViewport(normalKey, saved);
    },
    [normalKey]
  );
  const cancelRelationFit = useCallback(() => {
    if (relationFitFrame.current !== undefined) {
      cancelAnimationFrame(relationFitFrame.current);
      relationFitFrame.current = undefined;
    }
    if (scene.current) scene.current.fitRelationOnOpen = false;
  }, []);
  useLayoutEffect(() => cancelRelationFit, [cancelRelationFit]);
  const pointer = useRef<{ x: number; y: number; moved: boolean } | null>(null);
  const flowNodes = useMemo<IssueNode[]>(
    () =>
      nodes.map((issue) => ({
        id: issue.id,
        type: 'issue',
        position: display.byId.get(issue.id) ?? issue,
        ...cardDimensions,
        // Fixed-size cards draw relationships in a separate SVG layer.
        // Supplying their measurements and empty handle list lets React Flow
        // keep culling when a neighborhood replaces the projected positions.
        measured: cardDimensions,
        handles: cardHandles,
        zIndex: onPromoteFocus && focusId === issue.id ? 1 : undefined,
        data: {
          issue,
          onOpenIssue,
          onPromoteFocus: focusId === issue.id ? onPromoteFocus : undefined,
          active: visible.has(issue.id),
          focused: focusId === issue.id,
          highlightFocus: firstSelection && focusId === issue.id,
          lastFocus: lastFocusId === issue.id,
          referenced: reference?.id === issue.id,
        },
      })),
    [
      nodes,
      display,
      onOpenIssue,
      onPromoteFocus,
      visible,
      focusId,
      firstSelection,
      lastFocusId,
      reference,
    ]
  );
  function animateRelationFit(
    instance: ReactFlowInstance<IssueNode>,
    fitted: Viewport
  ) {
    const from = instance.getViewport();
    const started = performance.now();
    const preference = window.matchMedia('(prefers-reduced-motion: reduce)');
    const animateFit = (now: number) => {
      relationFitFrame.current = undefined;
      if (scene.current?.key !== viewportKey) return;
      const progress = preference.matches
        ? 1
        : Math.min(1, (now - started) / 300);
      const ease = 1 - (1 - progress) ** 3;
      const position = (start: number, end: number) =>
        start + (end - start) * ease;
      const viewport =
        progress === 1
          ? fitted
          : {
              x: position(from.x, fitted.x),
              y: position(from.y, fitted.y),
              zoom: position(from.zoom, fitted.zoom),
            };
      if (progress < 1)
        relationFitFrame.current = requestAnimationFrame(animateFit);
      void instance.setViewport(viewport);
      if (progress === 1) {
        remember(fitted);
        persistViewports();
      }
    };
    if (preference.matches) animateFit(started);
    else relationFitFrame.current = requestAnimationFrame(animateFit);
  }

  const resetView = () => {
    const element = surface.current;
    if (!element) return;
    cancelRelationFit();
    cancelMotion();
    const area = graphSurfaceArea(element, graphOcclusion(element));
    if (hasRelationAnchor && flow.current) {
      const fitted = fitGraphResultsViewport(display.nodes, area);
      if (fitted) animateRelationFit(flow.current, fitted);
      return;
    }
    const focus = focusId ? display.byId.get(focusId) : undefined;
    const view = initialGraphViewport(display.nodes, area.width, focus);
    if (view)
      void flow.current?.setViewport(
        focus ? keepGraphCardVisible(view, focus, area) : view
      );
  };

  useLayoutEffect(() => {
    const instance = flow.current;
    const element = surface.current;
    if (!ready || !initialReady || !instance || !element) return;
    const area = graphSurfaceArea(element, graphOcclusion(element));
    if (!area.width || !area.height) return;
    const previous = scene.current;
    if (!previous && !display.nodes.length && !firstSelection) return;
    const current = instance.getViewport();
    const changedEntry = previous?.key !== viewportKey;
    const saved = changedEntry ? readViewport(viewportKey) : undefined;
    if (previous && changedEntry) {
      if (!previous.fitRelationOnOpen)
        saveViewport(previous.key, {
          viewport: current,
          dates: previous.dates,
        });
      cancelRelationFit();
    }
    const action =
      changedEntry &&
      previous &&
      !saved &&
      cameraAction?.fromEntryKey === previous.entryKey
        ? cameraAction
        : undefined;
    const fitRelationOnOpen = changedEntry
      ? action?.kind === 'enter-relation'
      : (previous?.fitRelationOnOpen ?? false);
    scene.current = {
      focusId,
      key: viewportKey,
      entryKey,
      firstSelection,
      fitRelationOnOpen,
      filterResults,
      display,
      dates,
      area,
    };
    const after = focusId ? display.byId.get(focusId) : undefined;
    const initial = () =>
      initialGraphViewport(display.nodes, area.width, after);
    const fallback =
      !firstSelection && !focusId && !previous
        ? readViewport(normalKey)
        : undefined;
    const priorResults = previous?.filterResults;
    const differentResults =
      filterResults !== priorResults &&
      (filterResults?.size !== priorResults?.size ||
        [...(filterResults ?? [])].some((id) => !priorResults?.has(id)));
    const changedResultPositions =
      filterResults &&
      previous?.display !== display &&
      display.nodes.some(({ id, x, y }) => {
        const old = previous?.display.byId.get(id);
        return old?.x !== x || old?.y !== y;
      });

    let viewport: Viewport | undefined;
    if (fitRelationOnOpen) {
      if (relationFitFrame.current === undefined) {
        let measured: ReturnType<typeof graphSurfaceArea> | undefined;
        const fitWhenPaneSettles = () => {
          relationFitFrame.current = undefined;
          const target = scene.current;
          if (!target?.fitRelationOnOpen || target.key !== viewportKey) return;
          // The split can finish resizing a frame after its opening marker
          // clears. Require a stable visible rectangle before fitting.
          const area = graphSurfaceArea(element, graphOcclusion(element));
          const stable =
            measured &&
            measured.left === area.left &&
            measured.top === area.top &&
            measured.width === area.width &&
            measured.height === area.height;
          measured = area;
          if (!stable || element.closest('[data-graph-opening]')) {
            relationFitFrame.current =
              requestAnimationFrame(fitWhenPaneSettles);
            return;
          }
          const fitted = fitGraphResultsViewport(target.display.nodes, area);
          target.fitRelationOnOpen = false;
          target.area = area;
          if (!fitted) return;
          cancelMotion();
          animateRelationFit(instance, fitted);
        };
        relationFitFrame.current = requestAnimationFrame(fitWhenPaneSettles);
      }
    }
    if (saved) {
      viewport = restoreViewport(saved, display.columnsByX, area.width);
    } else if (action && previous) {
      const from = graphTransitionAnchor(
        previous.display.nodes,
        display.byId,
        current,
        previous.area,
        action.anchorId ?? previous.focusId
      );
      viewport = from
        ? moveGraphAnchor(
            current,
            previous.area,
            area,
            currentCardPosition(
              from,
              element.querySelector<HTMLButtonElement>(
                `.react-flow__node[data-id="${CSS.escape(from.id)}"] > .graph-issue-card`
              )
            ),
            display.byId.get(from.id)!
          )
        : current;
    } else if (fitRelationOnOpen || relationFitFrame.current !== undefined) {
      // A pending or running entry fit owns the camera.
    } else if (filterResults && (differentResults || changedResultPositions)) {
      viewport = fitGraphResultsViewport(display.nodes, area);
    } else if (!filterResults && priorResults && !firstSelection) {
      viewport = initial();
    } else if (changedEntry) {
      viewport =
        restoreViewport(fallback, display.columnsByX, area.width) ?? initial();
      if (viewport && after)
        viewport = keepGraphCardVisible(viewport, after, area);
    } else if (!filterResults && previous && previous.display !== display) {
      viewport = rebaseDateViewport(
        current,
        previous.display.columnsByX,
        display.columnsByX,
        area.width
      );
    }

    if (
      relationFitFrame.current === undefined &&
      previous &&
      after &&
      !changedEntry &&
      (area.width < previous.area.width || area.height < previous.area.height)
    ) {
      viewport = keepGraphCardVisible(viewport ?? current, after, area);
    }
    const animate =
      previous &&
      previous.display !== display &&
      !saved &&
      (action ||
        differentResults ||
        previous.firstSelection !== firstSelection) &&
      !window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    if (animate) {
      const nextViewport = viewport ?? current;
      const from = new Map<string, XYPosition>();
      const buttons = new Map<string, HTMLButtonElement>();
      for (const button of element.querySelectorAll<HTMLButtonElement>(
        '.react-flow__node[data-id] > .graph-issue-card'
      )) {
        const id = button.parentElement?.dataset.id;
        if (!id) continue;
        const node = previous.display.byId.get(id);
        if (node) {
          const delta = moveGraphAnchor(
            current,
            previous.area,
            area,
            currentCardPosition(node, button),
            { x: 0, y: 0 },
            nextViewport.zoom
          );
          from.set(id, {
            x: (delta.x - nextViewport.x) / nextViewport.zoom,
            y: (delta.y - nextViewport.y) / nextViewport.zoom,
          });
        }
        buttons.set(id, button);
      }
      cancelMotion();
      const timing = { duration: 300, easing: 'ease-out' };
      for (const [id, old] of from) {
        const next = display.byId.get(id) ?? nodesById.get(id);
        const button = buttons.get(id);
        if (next && button && (next.x !== old.x || next.y !== old.y)) {
          motions.current.push(
            button.animate(
              [
                {
                  transform: `translate(${old.x - next.x}px, ${old.y - next.y}px)`,
                },
                { transform: 'translate(0px, 0px)' },
              ],
              timing
            )
          );
        }
      }
      for (const group of element.querySelectorAll<SVGGElement>(
        '.graph-relationships g[data-id]:not(.graph-hidden)'
      )) {
        const next = relationshipPositions.get(group.dataset.id ?? '');
        if (!next) continue;
        const start = from.get(next.source);
        const end = from.get(next.target);
        if (!start || !end) continue;
        const startPath = relationshipPath(start, end, next.offset);
        if (startPath === next.path) continue;
        for (const path of group.querySelectorAll('path')) {
          motions.current.push(
            path.animate(
              [{ d: `path("${startPath}")` }, { d: `path("${next.path}")` }],
              timing
            )
          );
        }
      }
    } else if (changedEntry) {
      cancelMotion();
    }
    if (previous?.display !== display) {
      // Positions, SVG and camera use the same projection before painting.
      store.getState().setNodes(flowNodes);
    }
    if (viewport && viewport !== current) {
      void instance.setViewport(viewport);
      remember(viewport);
    } else if (changedEntry) {
      remember(current);
    }
    if (changedEntry) persistViewports();
  });

  // An answer link highlights and reveals a card without selecting it or
  // creating another graph entry.
  useLayoutEffect(() => {
    if (!reference || !visible.has(reference.id)) return;
    const instance = flow.current;
    const current = scene.current;
    const card = current?.display.byId.get(reference.id);
    if (
      !instance ||
      !current ||
      !card ||
      relationFitFrame.current !== undefined
    )
      return;
    const viewport = instance.getViewport();
    const next = keepGraphCardVisible(viewport, card, current.area);
    if (next.x !== viewport.x || next.y !== viewport.y) {
      void instance.setViewport(next);
    }
  }, [reference, visible]);

  useLayoutEffect(() => {
    const element = surface.current;
    if (!element) return;
    const occlusion = graphOcclusion(element);
    // The split and utility overlay can resize outside the graph's React commit.
    const observer = new ResizeObserver(() => {
      const current = scene.current;
      const instance = flow.current;
      if (!current || !instance) return;
      const area = graphSurfaceArea(element, occlusion);
      const dx = current.area.left - area.left;
      const dy = current.area.top - area.top;
      const narrowed =
        area.width < current.area.width || area.height < current.area.height;
      current.area = area;
      const card = current.focusId
        ? current.display.byId.get(current.focusId)
        : undefined;
      if (
        card &&
        relationFitFrame.current === undefined &&
        (dx || dy || narrowed)
      ) {
        const viewport = instance.getViewport();
        // ResizeObserver runs before paint. Flush the camera and its axis
        // together so the newly narrowed panel cannot clip the focused card
        // for a frame while React still holds the previous viewport.
        flushSync(() => {
          void instance.setViewport(
            keepGraphCardVisible(
              { ...viewport, x: viewport.x + dx, y: viewport.y + dy },
              card,
              area
            )
          );
        });
      }
    });
    observer.observe(element);
    if (occlusion) observer.observe(occlusion);
    return () => observer.disconnect();
  }, []);

  const nodesById = useMemo(
    () => new Map(nodes.map((node) => [node.id, node])),
    [nodes]
  );
  const relationships = useMemo(() => {
    const groups = new Map<string, GraphEdge[]>();
    for (const edge of edges) {
      if (!nodesById.has(edge.source) || !nodesById.has(edge.target)) continue;
      const pair = edgePair(edge);
      const group = groups.get(pair);
      if (group) {
        group.push(edge);
      } else {
        groups.set(pair, [edge]);
      }
    }

    return Array.from(groups.values()).flatMap((group) =>
      group.map((edge, index) => {
        const source = nodesById.get(edge.source)!;
        const target = nodesById.get(edge.target)!;
        const id = edgeId(edge);
        const codeStyle = edge.codeStyle;
        const arrowStart = codeStyle?.arrowStart ?? false;
        const arrowEnd =
          codeStyle?.arrowEnd ??
          (edge.kind !== 'related' && edge.kind !== 'code');
        const markerId = codeStyle ? codeArrowId : arrowId;
        const label = codeStyle
          ? `${t(EDGE_KIND_LABEL.code)} · ${t(`kanbanGraph.canvas.codeEvidence.${codeStyle.kind}`)}`
          : t(EDGE_KIND_LABEL[edge.kind]);
        const direction =
          arrowStart === arrowEnd
            ? arrowStart || !codeStyle
              ? '↔'
              : '—'
            : '→';
        const reversed = arrowStart && !arrowEnd;
        const endpoints = endpointText(
          reversed ? target.simpleId : source.simpleId,
          reversed ? source.simpleId : target.simpleId,
          direction
        );
        const origins = (edge.origins ?? []).flatMap((origin) => {
          const from = issueLabels.get(origin.source);
          const to = issueLabels.get(origin.target);
          return from && to
            ? [
                {
                  id: `${origin.source}:${origin.target}`,
                  text: endpointText(from, to, arrowEnd ? '→' : '↔'),
                },
              ]
            : [];
        });
        const description = `${label} · ${endpoints}`;
        const sign = edge.source < edge.target ? 1 : -1;
        const offset = (index - (group.length - 1) / 2) * 36 * sign;
        return {
          id,
          path: relationshipPath(
            display.byId.get(source.id) ?? source,
            display.byId.get(target.id) ?? target,
            offset
          ),
          codeStyle,
          source: edge.source,
          target: edge.target,
          offset,
          markerStart: arrowStart ? `url(#${markerId})` : undefined,
          markerEnd: arrowEnd ? `url(#${markerId})` : undefined,
          description,
          label,
          endpoints,
          reasons: edge.codeReasons ?? [],
          origins,
        };
      })
    );
  }, [nodesById, display, edges, issueLabels, arrowId, codeArrowId, t]);
  const relationshipPositions = useMemo(
    () => new Map(relationships.map((edge) => [edge.id, edge])),
    [relationships]
  );
  const activeEdges = useMemo(
    () =>
      new Set(
        relationships.flatMap((edge) =>
          visible.has(edge.source) && visible.has(edge.target) ? [edge.id] : []
        )
      ),
    [relationships, visible]
  );
  const selected = relationships.find(
    ({ id }) => id === selectedId && activeEdges.has(id)
  );
  const relationshipLayer = useMemo(
    () => (
      <svg className="graph-relationships" width="1" height="1">
        <defs>
          {[
            { id: arrowId, className: 'graph-relationship-arrow' },
            { id: codeArrowId, className: 'graph-code-arrow' },
            {
              id: outgoingArrowId,
              className: 'graph-code-arrow graph-code-outgoing',
            },
          ].map(({ id, className }) => (
            <marker
              key={id}
              id={id}
              viewBox="0 0 12 12"
              refX="11"
              refY="6"
              markerWidth="15"
              markerHeight="15"
              orient={id === arrowId ? 'auto' : 'auto-start-reverse'}
              markerUnits="userSpaceOnUse"
            >
              <path className={className} d="M1 1 L11 6 L1 11 Z" />
            </marker>
          ))}
        </defs>
        {relationships.map((edge) => {
          const { id, path, description, codeStyle, markerStart, markerEnd } =
            edge;
          const outgoing = isOutgoingBlame(edge, codeStyle, focusId);
          const accentMarker = `url(#${outgoingArrowId})`;
          return (
            <g
              key={id}
              data-id={id}
              role="button"
              tabIndex={activeEdges.has(id) ? 0 : -1}
              aria-hidden={!activeEdges.has(id) || undefined}
              aria-label={description}
              aria-pressed={selectedId === id}
              aria-description={t('kanbanGraph.canvas.edgeKeyboard')}
              style={
                codeStyle?.baseWidth === undefined
                  ? undefined
                  : ({
                      '--graph-code-width': `${codeStyle.baseWidth}px`,
                    } as CSSProperties)
              }
              className={`react-flow__edge nopan${activeEdges.has(id) ? '' : ' graph-hidden'}${codeStyle ? ` graph-code graph-code-${codeStyle.kind}` : ''}${outgoing ? ' graph-code-outgoing' : ''}${selectedId === id ? ' selected' : ''}`}
              onClick={() => setSelectedId(id)}
              onKeyDown={(event) => {
                if (event.key === 'Enter' || event.key === ' ') {
                  event.preventDefault();
                  setSelectedId(id);
                } else if (event.key === 'Escape') {
                  setSelectedId(null);
                }
              }}
            >
              <title>{description}</title>
              <path
                className="react-flow__edge-path"
                d={path}
                markerStart={
                  outgoing && markerStart ? accentMarker : markerStart
                }
                markerEnd={outgoing && markerEnd ? accentMarker : markerEnd}
              />
              <path
                className="graph-relationship-hit"
                d={path}
                aria-hidden="true"
              />
            </g>
          );
        })}
      </svg>
    ),
    [
      relationships,
      activeEdges,
      arrowId,
      codeArrowId,
      outgoingArrowId,
      focusId,
      selectedId,
      t,
    ]
  );

  function handleKeyboard(event: KeyboardEvent<HTMLDivElement>) {
    if (event.target !== event.currentTarget || !flow.current) return;

    if (event.key === 'Escape') {
      setSelectedId(null);
      event.preventDefault();
      return;
    }
    const viewport = flow.current.getViewport();
    const step = 80;
    if (
      [
        'ArrowLeft',
        'ArrowRight',
        'ArrowUp',
        'ArrowDown',
        '+',
        '=',
        '-',
        'Home',
      ].includes(event.key)
    ) {
      cancelRelationFit();
      cancelMotion();
    }
    switch (event.key) {
      case 'ArrowLeft':
        void flow.current.setViewport({ ...viewport, x: viewport.x + step });
        break;
      case 'ArrowRight':
        void flow.current.setViewport({ ...viewport, x: viewport.x - step });
        break;
      case 'ArrowUp':
        void flow.current.setViewport({ ...viewport, y: viewport.y + step });
        break;
      case 'ArrowDown':
        void flow.current.setViewport({ ...viewport, y: viewport.y - step });
        break;
      case '+':
      case '=':
        void flow.current.zoomIn();
        break;
      case '-':
        void flow.current.zoomOut();
        break;
      case 'Home':
        resetView();
        break;
      default:
        return;
    }
    event.preventDefault();
  }

  return (
    <div className="kanban-graph flex min-h-48 min-w-0 flex-1 flex-col overflow-hidden rounded-sm border border-border">
      <div className="flex flex-wrap items-center justify-between gap-x-base gap-y-half border-b border-border bg-primary px-base py-half text-xs text-low">
        <div className="flex flex-wrap items-center gap-x-base gap-y-1">
          <span className="inline-flex items-center gap-1.5">
            <span aria-hidden className="w-5 border-t border-low" />
            {t('kanbanGraph.canvas.explicit')}
          </span>
          <span
            className="inline-flex items-center gap-1.5"
            title={t('kanbanGraph.canvas.codeFocusLegend')}
          >
            <svg aria-hidden="true" width="20" height="10" viewBox="0 0 20 10">
              <path
                className="graph-code-blame react-flow__edge-path"
                d="M1 1 H8"
              />
              <path
                className="graph-code-blame graph-code-outgoing react-flow__edge-path"
                d="M12 1 H19"
              />
              <path
                className="graph-code-overlap react-flow__edge-path"
                d="M1 5 H19"
              />
              <path
                className="graph-code-path react-flow__edge-path"
                d="M1 9 H19"
              />
            </svg>
            {t('kanbanGraph.canvas.code')}
            <span className="sr-only">
              {t('kanbanGraph.canvas.codeFocusLegend')}
            </span>
          </span>
        </div>
        <span className="inline-flex items-center gap-1.5">
          {t('kanbanGraph.canvas.older')}
          <ArrowRightIcon aria-hidden />
          {t('kanbanGraph.canvas.newer')}
        </span>
      </div>
      <div
        ref={surface}
        className="relative min-h-0 flex-1 bg-secondary"
        onPointerDownCapture={(event) => {
          pointer.current = {
            x: event.clientX,
            y: event.clientY,
            moved: false,
          };
        }}
        onPointerMoveCapture={(event) => {
          const start = pointer.current;
          if (
            start &&
            Math.hypot(event.clientX - start.x, event.clientY - start.y) > 5
          )
            start.moved = true;
        }}
      >
        <ReactFlow<IssueNode>
          nodes={flowNodes}
          nodeTypes={nodeTypes}
          onInit={(instance) => {
            flow.current = instance;
            setReady(true);
          }}
          onKeyDown={handleKeyboard}
          onPaneClick={() => {
            if (pointer.current?.moved) return;
            setSelectedId(null);
            if (firstSelection && focusId)
              setReleasedFocus({
                scope: viewportScope,
                entry: entryKey,
                id: focusId,
              });
            onBackground();
          }}
          onMoveStart={(event) => {
            if (event) {
              cancelRelationFit();
              cancelMotion();
            }
          }}
          onMove={(_, viewport) => {
            if (relationFitFrame.current === undefined) remember(viewport);
          }}
          onMoveEnd={() => {
            if (relationFitFrame.current === undefined) persistViewports();
          }}
          aria-label={t('kanbanGraph.canvas.label')}
          aria-description={t('kanbanGraph.canvas.keyboard')}
          ariaLabelConfig={{
            'controls.ariaLabel': t('kanbanGraph.canvas.controls'),
            'controls.zoomIn.ariaLabel': t('kanbanGraph.canvas.zoomIn'),
            'controls.zoomOut.ariaLabel': t('kanbanGraph.canvas.zoomOut'),
            'node.a11yDescription.default': '',
          }}
          tabIndex={0}
          colorMode={resolvedTheme}
          data-color-theme={colorTheme}
          className="focus-visible:outline focus-visible:-outline-offset-2 focus-visible:outline-2 focus-visible:outline-brand"
          minZoom={GRAPH_MIN_ZOOM}
          maxZoom={MAX_ZOOM}
          onlyRenderVisibleElements
          nodesDraggable={false}
          nodesConnectable={false}
          nodesFocusable={false}
          elementsSelectable={false}
          edgesReconnectable={false}
          deleteKeyCode={null}
          selectionKeyCode={null}
          zoomOnDoubleClick={false}
          proOptions={{ hideAttribution: true }}
        >
          {/* The viewport transforms the entire static edge layer. SVG clipping
              avoids recomputing each edge's visibility on every pointer move. */}
          {relationships.length > 0 && (
            <ViewportPortal>{relationshipLayer}</ViewportPortal>
          )}
          {timeline && display.columns.length > 0 && (
            <LineageDateAxis
              timeline={{ ...timeline, columns: display.columns }}
              locale={i18n.resolvedLanguage || i18n.language}
            />
          )}
          <Background color="hsl(var(--text-low) / 0.22)" gap={20} size={1} />
          <Controls
            showInteractive={false}
            showFitView={false}
            onZoomIn={cancelRelationFit}
            onZoomOut={cancelRelationFit}
            orientation="horizontal"
          >
            <ControlButton
              title={t('kanbanGraph.canvas.initialView')}
              aria-label={t('kanbanGraph.canvas.initialView')}
              onClick={resetView}
              disabled={visible.size === 0}
            >
              <HouseIcon />
            </ControlButton>
          </Controls>
        </ReactFlow>
        {selected && (
          <div
            className="absolute bottom-12 end-2 z-10 max-h-[60%] w-[min(23rem,calc(100%-1rem))] overflow-auto rounded-sm border border-border bg-primary p-base text-sm text-normal shadow-md sm:bottom-2"
            role="region"
            aria-label={selected.label}
          >
            <div className="flex items-start justify-between gap-base">
              <div className="min-w-0 break-words">
                <div className="font-medium text-high">{selected.label}</div>
                <div>{selected.endpoints}</div>
                {isOutgoingBlame(selected, selected.codeStyle, focusId) && (
                  <div>{t('kanbanGraph.canvas.codeFromOpenIssue')}</div>
                )}
              </div>
              <button
                type="button"
                aria-label={t('buttons.close')}
                onClick={() => setSelectedId(null)}
                className="rounded-sm p-half text-low hover:bg-secondary hover:text-high focus-visible:outline focus-visible:outline-brand"
              >
                <XIcon className="size-icon-sm" />
              </button>
            </div>
            {selected.reasons.length > 0 && (
              <ul className="mt-half list-none border-t border-border pt-half text-xs">
                {selected.reasons.map((reason, index) => (
                  <li key={index} className="break-words">
                    {reason}
                  </li>
                ))}
              </ul>
            )}
            {selected.origins.length > 0 && (
              <div className="mt-half border-t border-border pt-half text-xs">
                <div className="text-low">
                  {t('kanbanGraph.canvas.recordedOn')}
                </div>
                <ul className="list-none">
                  {selected.origins.map((origin) => (
                    <li key={origin.id} className="break-words">
                      {origin.text}
                    </li>
                  ))}
                </ul>
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
}
