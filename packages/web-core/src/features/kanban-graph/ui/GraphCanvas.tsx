import {
  useCallback,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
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
import { ArrowRightIcon, HouseIcon, XIcon } from '@phosphor-icons/react';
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
  initialGraphViewport,
  keepGraphNeighborhoodVisible,
  projectDateColumns,
  rebaseDateViewport,
} from '../model/graphDisplay';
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

type GraphCanvasProps = {
  visible: ReadonlySet<string>;
  threshold: number;
  viewportScope: string;
  entryKey: string;
  initialReady: boolean;
  selectionOnly: boolean;
  filterResults?: ReadonlySet<string>;
  focusId: string | null;
  direct?: ReadonlySet<string>;
  semantic?: ReadonlySet<string>;
  onBackground: () => void;
  timeline?: GraphLayout['timeline'];
  nodes: readonly GraphCanvasNode[];
  edges: readonly GraphEdge[];
  issueLabels: ReadonlyMap<string, string>;
  onOpenIssue: (id: string) => void;
};

type IssueNode = Node<
  {
    issue: GraphCanvasNode;
    active: boolean;
    focused: boolean;
    reason?: string;
    onOpenIssue: GraphCanvasProps['onOpenIssue'];
  },
  'issue'
>;

type SavedViewport = {
  viewport: Viewport;
  dates: [number, number][];
};

const viewports = new Map<string, SavedViewport>();
const viewportStorageKey = 'kanban-graph-viewports-v4';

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
  similarity: 'kanbanGraph.canvas.similarity',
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

function IssueCard({
  data: { issue, onOpenIssue, active, focused, reason },
}: NodeProps<IssueNode>) {
  const label = [
    `${issue.simpleId} ${issue.title} (${issue.statusName})`,
    reason,
  ]
    .filter(Boolean)
    .join(' · ');
  return (
    <button
      type="button"
      disabled={!active}
      aria-hidden={!active || undefined}
      aria-pressed={focused}
      aria-label={label}
      onClick={() => onOpenIssue(issue.id)}
      title={label}
      className={`nopan relative flex h-full w-full flex-col justify-center gap-0.5 rounded-sm border bg-primary px-2 text-left text-high shadow-sm transition-opacity duration-300 motion-reduce:transition-none hover:border-brand focus-visible:z-10 focus-visible:outline focus-visible:outline-2 focus-visible:outline-brand ${active ? 'pointer-events-auto opacity-100' : 'pointer-events-none opacity-0'} ${focused ? 'border-brand' : 'border-border'}`}
    >
      <span className="flex w-full items-center gap-1.5 text-xs leading-tight text-low">
        <span className="shrink-0">{issue.simpleId}</span>
        {issue.statusColor && <StatusDot color={issue.statusColor} />}
        <span className="truncate">{issue.statusName}</span>
      </span>
      <span className="line-clamp-3 w-full text-sm font-medium leading-tight">
        {issue.title}
      </span>
    </button>
  );
}

const nodeTypes = { issue: IssueCard };
const cardDimensions = { width: GRAPH_NODE_WIDTH, height: GRAPH_NODE_HEIGHT };
const cardHandles: NonNullable<IssueNode['handles']> = [];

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

function endpointText(source: string, target: string, kind: GraphEdge['kind']) {
  const direction = kind === 'related' || kind === 'similarity' ? '↔' : '→';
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
  threshold,
  viewportScope,
  entryKey,
  initialReady,
  selectionOnly,
  filterResults,
  focusId,
  direct,
  semantic,
  onBackground,
  timeline,
  nodes,
  edges,
  issueLabels,
  onOpenIssue,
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
    baseKey: string;
    filterResults?: ReadonlySet<string>;
    dates: SavedViewport['dates'];
    display: ReturnType<typeof projectDateColumns>;
    area: ReturnType<typeof graphSurfaceArea>;
  }>();
  const origin = useRef<{
    key: string;
    saved: SavedViewport;
    filterResults?: ReadonlySet<string>;
  }>();
  const store = useStoreApi<IssueNode>();
  const cameraMotionCleanup = useRef<() => void>();
  useLayoutEffect(() => () => cameraMotionCleanup.current?.(), []);
  const [ready, setReady] = useState(false);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const arrowId = useId();
  const distanceNumber = useMemo(
    () =>
      new Intl.NumberFormat(i18n.resolvedLanguage, {
        minimumFractionDigits: 3,
        maximumFractionDigits: 3,
      }),
    [i18n.resolvedLanguage]
  );

  const baseKey = JSON.stringify([viewportScope, entryKey, selectionOnly]);
  const normalKey = selectionOnly
    ? undefined
    : JSON.stringify([viewportScope, 'normal']);
  const viewportKey = focusId
    ? JSON.stringify([baseKey, focusId, 'compact-rows'])
    : baseKey;
  const filteredResults = !selectionOnly && visible.size < nodes.length;
  const compactRows = focusId !== null || filteredResults;
  const display = useMemo(
    () =>
      projectDateColumns(timeline?.columns ?? [], nodes, visible, compactRows),
    [timeline, nodes, visible, compactRows]
  );
  const dates = useMemo(() => [...display.columnsByX], [display]);
  const remember = useCallback(
    (viewport: Viewport) => {
      const current = scene.current;
      if (!current?.dates.length) return;
      const saved = { viewport, dates: current.dates };
      saveViewport(current.key, saved);
      if (!current.focusId && normalKey) saveViewport(normalKey, saved);
    },
    [normalKey]
  );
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
        data: {
          issue,
          onOpenIssue,
          active: visible.has(issue.id),
          focused: focusId === issue.id,
          reason:
            direct?.has(issue.id) && focusId !== issue.id
              ? t('kanbanGraph.directCandidate')
              : semantic?.has(issue.id)
                ? t('kanbanGraph.semanticCandidate')
                : undefined,
        },
      })),
    [nodes, display, onOpenIssue, visible, focusId, direct, semantic, t]
  );
  const resetView = () => {
    const element = surface.current;
    if (!element) return;
    cameraMotionCleanup.current?.();
    const area = graphSurfaceArea(element, graphOcclusion(element));
    const focus = focusId ? display.byId.get(focusId) : undefined;
    const view = initialGraphViewport(display.nodes, area.width, focus);
    if (view)
      void flow.current?.setViewport(
        focus
          ? keepGraphNeighborhoodVisible(view, focus, area, display.nodes)
          : view
      );
  };

  useLayoutEffect(() => {
    const instance = flow.current;
    const element = surface.current;
    if (!ready || !initialReady || !instance || !element) return;
    const area = graphSurfaceArea(element, graphOcclusion(element));
    if (!area.width || !area.height) return;
    const previous = scene.current;
    if (!previous && !display.nodes.length) return;
    scene.current = {
      focusId,
      key: viewportKey,
      baseKey,
      filterResults,
      display,
      dates,
      area,
    };
    const current = instance.getViewport();
    const changedFocus = previous !== undefined && previous.focusId !== focusId;
    if (changedFocus) cameraMotionCleanup.current?.();
    if (changedFocus && !previous.focusId && focusId) {
      origin.current = {
        key: previous.baseKey,
        filterResults: previous.filterResults,
        saved: { viewport: current, dates: previous.dates },
      };
    }
    const restored = (saved: SavedViewport | undefined) =>
      restoreViewport(saved, display.columnsByX, area.width);
    const after = focusId ? display.byId.get(focusId) : undefined;
    const initial = () =>
      initialGraphViewport(display.nodes, area.width, after);

    const canFitResults =
      !focusId && !selectionOnly && (!previous || previous.baseKey === baseKey);
    const priorResults = changedFocus
      ? origin.current?.filterResults
      : previous?.filterResults;
    const differentResults =
      canFitResults &&
      filterResults !== priorResults &&
      (filterResults?.size !== priorResults?.size ||
        [...(filterResults ?? [])].some((id) => !priorResults?.has(id)));
    const changedResultPositions =
      canFitResults &&
      filterResults &&
      !changedFocus &&
      previous?.display !== display &&
      display.nodes.some(({ id, x, y }) => {
        const old = previous?.display.byId.get(id);
        return old?.x !== x || old?.y !== y;
      });

    let viewport: Viewport | undefined;
    if (filterResults && (differentResults || changedResultPositions)) {
      viewport = fitGraphResultsViewport(display.nodes, area);
      if (changedFocus) origin.current = undefined;
    } else if (canFitResults && !filterResults && priorResults) {
      viewport = initial();
      if (changedFocus) origin.current = undefined;
    } else if (!previous) {
      viewport =
        restored(readViewport(viewportKey)) ??
        (!focusId && normalKey
          ? restored(readViewport(normalKey))
          : undefined) ??
        initial();
    } else if (changedFocus && !focusId) {
      const saved =
        origin.current?.key === baseKey
          ? origin.current.saved
          : readViewport(baseKey);
      origin.current = undefined;
      viewport = restored(saved) ?? initial();
    } else {
      const before = focusId ? previous.display.byId.get(focusId) : undefined;
      const dx = previous.area.left - area.left;
      const dy = previous.area.top - area.top;
      const resized =
        area.width !== previous.area.width ||
        area.height !== previous.area.height;
      if (
        before &&
        after &&
        (changedFocus ||
          resized ||
          dx ||
          dy ||
          before.x !== after.x ||
          before.y !== after.y)
      ) {
        viewport = {
          ...current,
          x: current.x + (before.x - after.x) * current.zoom + dx,
          y: current.y + (before.y - after.y) * current.zoom + dy,
        };
      } else if (
        (after && changedFocus) ||
        (!previous.dates.length && dates.length)
      ) {
        viewport = restored(readViewport(viewportKey)) ?? initial();
      } else if (!focusId && previous.display !== display) {
        viewport = rebaseDateViewport(
          current,
          previous.display.columnsByX,
          display.columnsByX,
          area.width
        );
      }
    }
    if (previous?.display !== display) {
      // Projection, SVG paths and camera must use the same coordinate basis
      // before painting. The React Flow prop synchronizer runs after commit.
      store.getState().setNodes(flowNodes);
    }
    if (!viewport) return;
    if (after)
      viewport = keepGraphNeighborhoodVisible(
        viewport,
        after,
        area,
        display.nodes
      );
    if (viewport === current) return;

    const moved = (a: Viewport, b: Viewport) =>
      Math.abs(a.x - b.x) > 0.5 ||
      Math.abs(a.y - b.y) > 0.5 ||
      a.zoom !== b.zoom;
    const anchorId = focusId ?? previous?.focusId;
    const from = anchorId ? previous?.display.byId.get(anchorId) : undefined;
    const to = anchorId ? display.byId.get(anchorId) : undefined;
    const preference = window.matchMedia('(prefers-reduced-motion: reduce)');
    if (changedFocus && from && to && !preference.matches) {
      const start = {
        x:
          current.x +
          from.x * current.zoom -
          to.x * viewport.zoom +
          previous.area.left -
          area.left,
        y:
          current.y +
          from.y * current.zoom -
          to.y * viewport.zoom +
          previous.area.top -
          area.top,
        zoom: viewport.zoom,
      };
      if (moved(start, viewport)) {
        void instance.setViewport(start);
        void instance.setViewport(viewport, {
          duration: 300,
          interpolate: 'linear',
        });
        const finish = () => {
          window.clearTimeout(timeout);
          preference.removeEventListener('change', stop);
          cameraMotionCleanup.current = undefined;
        };
        const stop = () => {
          if (!preference.matches) return;
          finish();
          void instance.setViewport(viewport);
        };
        const timeout = window.setTimeout(finish, 320);
        cameraMotionCleanup.current = finish;
        preference.addEventListener('change', stop);
        return;
      }
    }

    if (changedFocus || moved(current, viewport)) {
      void instance.setViewport(viewport);
    }
    remember(viewport);
    persistViewports();
  });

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
      const resized =
        current.area.width !== area.width ||
        current.area.height !== area.height;
      current.area = area;
      const card = current.focusId
        ? current.display.byId.get(current.focusId)
        : undefined;
      if (card && (dx || dy || resized)) {
        const viewport = instance.getViewport();
        // ResizeObserver runs before paint. Flush the camera and its axis
        // together so the newly narrowed panel cannot clip the focused card
        // for a frame while React still holds the previous viewport.
        flushSync(() => {
          void instance.setViewport(
            keepGraphNeighborhoodVisible(
              { ...viewport, x: viewport.x + dx, y: viewport.y + dy },
              card,
              area,
              current.display.nodes
            )
          );
        });
      }
    });
    observer.observe(element);
    if (occlusion) observer.observe(occlusion);
    return () => observer.disconnect();
  }, []);

  const relationships = useMemo(() => {
    const nodesById = new Map(nodes.map((node) => [node.id, node]));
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
        const inferred = edge.kind === 'similarity';
        const directed = !inferred && edge.kind !== 'related';
        const label = t(EDGE_KIND_LABEL[edge.kind]);
        const endpoints = endpointText(
          source.simpleId,
          target.simpleId,
          edge.kind
        );
        const distance =
          edge.distance === undefined
            ? undefined
            : t('kanbanGraph.canvas.distance', {
                value: distanceNumber.format(edge.distance),
              });
        const origins = (edge.origins ?? []).flatMap((origin) => {
          const from = issueLabels.get(origin.source);
          const to = issueLabels.get(origin.target);
          return from && to
            ? [
                {
                  id: `${origin.source}:${origin.target}`,
                  text: endpointText(from, to, edge.kind),
                },
              ]
            : [];
        });
        const description = [label, endpoints, distance]
          .filter(Boolean)
          .join(' · ');
        const sign = edge.source < edge.target ? 1 : -1;
        const offset = (index - (group.length - 1) / 2) * 36 * sign;
        return {
          id,
          path: relationshipPath(
            display.byId.get(source.id) ?? source,
            display.byId.get(target.id) ?? target,
            offset
          ),
          inferred,
          source: edge.source,
          target: edge.target,
          edgeDistance: edge.distance,
          directed,
          description,
          label,
          endpoints,
          distance,
          origins,
        };
      })
    );
  }, [nodes, display, edges, issueLabels, distanceNumber, t]);
  const activeEdges = useMemo(
    () =>
      new Set(
        relationships.flatMap((edge) =>
          visible.has(edge.source) &&
          visible.has(edge.target) &&
          (edge.edgeDistance === undefined || edge.edgeDistance <= threshold)
            ? [edge.id]
            : []
        )
      ),
    [relationships, visible, threshold]
  );
  const selected = relationships.find(
    ({ id }) => id === selectedId && activeEdges.has(id)
  );
  const relationshipLayer = useMemo(
    () => (
      <svg className="graph-relationships" width="1" height="1">
        <defs>
          <marker
            id={arrowId}
            viewBox="0 0 12 12"
            refX="11"
            refY="6"
            markerWidth="15"
            markerHeight="15"
            orient="auto"
            markerUnits="userSpaceOnUse"
          >
            <path className="graph-relationship-arrow" d="M1 1 L11 6 L1 11 Z" />
          </marker>
        </defs>
        {relationships.map(({ id, path, description, inferred, directed }) => (
          <g
            key={id}
            data-id={id}
            role="button"
            tabIndex={activeEdges.has(id) ? 0 : -1}
            aria-hidden={!activeEdges.has(id) || undefined}
            aria-label={description}
            aria-pressed={selectedId === id}
            aria-description={t('kanbanGraph.canvas.edgeKeyboard')}
            className={`react-flow__edge nopan${activeEdges.has(id) ? '' : ' graph-hidden'}${inferred ? ' graph-similarity' : ''}${selectedId === id ? ' selected' : ''}`}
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
              markerEnd={directed ? `url(#${arrowId})` : undefined}
            />
            <path
              className="graph-relationship-hit"
              d={path}
              aria-hidden="true"
            />
          </g>
        ))}
      </svg>
    ),
    [relationships, activeEdges, arrowId, selectedId, t]
  );

  function handleKeyboard(event: KeyboardEvent<HTMLDivElement>) {
    if (event.target !== event.currentTarget || !flow.current) return;

    cameraMotionCleanup.current?.();
    const viewport = flow.current.getViewport();
    const step = 80;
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
      case 'Escape':
        setSelectedId(null);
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
          <span className="inline-flex items-center gap-1.5">
            <span
              aria-hidden
              className="w-5 border-t border-dotted border-brand"
            />
            {t('kanbanGraph.canvas.similarity')}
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
            onBackground();
          }}
          onMoveStart={(event) => {
            if (event) cameraMotionCleanup.current?.();
          }}
          onMove={(_, viewport) => remember(viewport)}
          onMoveEnd={() => persistViewports()}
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
            {selected.distance && <div>{selected.distance}</div>}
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
