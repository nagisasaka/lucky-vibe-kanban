import {
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
} from 'react';
import {
  Background,
  ControlButton,
  Controls,
  ReactFlow,
  ViewportPortal,
  getNodesBounds,
  getViewportForBounds,
  useStore,
  type Node,
  type NodeProps,
  type ReactFlowInstance,
  type XYPosition,
} from '@xyflow/react';
import { ArrowRightIcon, ArrowsOutIcon, XIcon } from '@phosphor-icons/react';
import { useTranslation } from 'react-i18next';
import '@xyflow/react/dist/style.css';

import { StatusDot } from '@vibe/ui/components/StatusDot';
import { useTheme } from '@/shared/hooks/useTheme';
import { colorThemeAttribute } from '@/shared/lib/theme';
import {
  GRAPH_NODE_HEIGHT,
  GRAPH_NODE_WIDTH,
  LINEAGE_COLUMN_WIDTH,
  type GraphLayout,
  type GraphEdge,
  type GraphMode,
} from '../model/types';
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
  mode: GraphMode;
  rawPoints?: boolean;
  timeline?: GraphLayout['timeline'];
  nodes: readonly GraphCanvasNode[];
  edges: readonly GraphEdge[];
  issueLabels: ReadonlyMap<string, string>;
  onOpenIssue: (id: string) => void;
};

type IssueNode = Node<
  {
    issue: GraphCanvasNode;
    rawPoint: boolean;
    onOpenIssue: GraphCanvasProps['onOpenIssue'];
  },
  'issue'
>;

const RAW_POINT_SIZE = 10;
// Convert UMAP units to canvas units before React Flow's uniform viewport fit.
const RAW_POINT_SCALE = 64;
const FIT_PADDING = 0.16;
const FIT_MAX_ZOOM = 1.2;
const MIN_ZOOM = 0.01;
const MAX_ZOOM = 2.5;
const EDGE_KIND_LABEL = {
  parent: 'kanbanGraph.canvas.parent',
  related: 'kanbanGraph.canvas.related',
  blocking: 'kanbanGraph.canvas.blocking',
  has_duplicate: 'kanbanGraph.canvas.duplicate',
  similarity: 'kanbanGraph.canvas.similarity',
} as const satisfies Record<GraphEdge['kind'], string>;

function IssueCard({
  data: { issue, onOpenIssue, rawPoint },
}: NodeProps<IssueNode>) {
  const label = `${issue.simpleId} ${issue.title} (${issue.statusName})`;
  if (rawPoint) {
    return (
      <button
        type="button"
        onClick={() => onOpenIssue(issue.id)}
        title={label}
        aria-label={label}
        className="nopan pointer-events-auto block h-full w-full rounded-full bg-brand hover:ring-2 hover:ring-brand focus-visible:ring-2 focus-visible:ring-brand"
      />
    );
  }
  return (
    <button
      type="button"
      onClick={() => onOpenIssue(issue.id)}
      title={label}
      className="nopan pointer-events-auto relative flex h-full w-full flex-col justify-center gap-0.5 rounded-sm border border-border bg-primary px-2 text-left text-high shadow-sm hover:border-brand focus-visible:z-10 focus-visible:outline focus-visible:outline-2 focus-visible:outline-brand"
    >
      <span className="flex w-full items-center gap-1.5 text-xs leading-tight text-low">
        <span className="shrink-0">{issue.simpleId}</span>
        {issue.statusColor && <StatusDot color={issue.statusColor} />}
        <span className="truncate">{issue.statusName}</span>
      </span>
      <span className="w-full truncate text-sm font-medium leading-tight">
        {issue.title}
      </span>
    </button>
  );
}

const nodeTypes = { issue: IssueCard };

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
  const first = Math.max(0, Math.floor(-x / step));
  const end = Math.min(
    timeline.columns.length,
    Math.max(0, Math.ceil((width - x) / step) + 1)
  );

  return (
    <div className="pointer-events-none absolute inset-x-0 top-0 z-[5] h-6 overflow-hidden border-b border-border bg-primary text-xs tabular-nums text-normal">
      {timeline.columns.slice(first, end).map((column, offset) => {
        const label = column.time === null ? '—' : format.format(column.time);
        return (
          <div
            key={column.x}
            title={label}
            className="pointer-events-auto absolute inset-y-0 border-l border-border"
            style={{
              left:
                x +
                (column.x - (LINEAGE_COLUMN_WIDTH - GRAPH_NODE_WIDTH) / 2) *
                  zoom,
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

export function GraphCanvas({
  mode,
  rawPoints = false,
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
  const fitted = useRef(false);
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

  const flowNodes = useMemo<IssueNode[]>(
    () =>
      nodes.map((issue) => ({
        id: issue.id,
        type: 'issue',
        position: rawPoints
          ? {
              x: issue.x * RAW_POINT_SCALE - RAW_POINT_SIZE / 2,
              y: issue.y * RAW_POINT_SCALE - RAW_POINT_SIZE / 2,
            }
          : { x: issue.x, y: issue.y },
        width: rawPoints ? RAW_POINT_SIZE : GRAPH_NODE_WIDTH,
        height: rawPoints ? RAW_POINT_SIZE : GRAPH_NODE_HEIGHT,
        data: { issue, onOpenIssue, rawPoint: rawPoints },
      })),
    [nodes, onOpenIssue, rawPoints]
  );
  const fitAll = useCallback(() => {
    const width = surface.current?.clientWidth ?? 0;
    const height = surface.current?.clientHeight ?? 0;
    if (!flow.current || !width || !height || flowNodes.length === 0) return;

    // React Flow's fitView uses measured DOM nodes. The full layout has
    // known card dimensions, including cards culled outside the viewport.
    const bounds = getNodesBounds(flowNodes);
    const viewport = getViewportForBounds(
      bounds,
      width,
      height,
      MIN_ZOOM,
      FIT_MAX_ZOOM,
      FIT_PADDING
    );
    void flow.current.setViewport(viewport);
    fitted.current = true;
  }, [flowNodes]);

  useEffect(() => {
    if (ready && !fitted.current) fitAll();
  }, [ready, fitAll]);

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
          path: relationshipPath(source, target, offset),
          inferred,
          directed,
          description,
          label,
          endpoints,
          distance,
          origins,
        };
      })
    );
  }, [nodes, edges, issueLabels, distanceNumber, t]);
  const selected = relationships.find(({ id }) => id === selectedId);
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
            tabIndex={0}
            aria-label={description}
            aria-pressed={selectedId === id}
            aria-description={t('kanbanGraph.canvas.edgeKeyboard')}
            className={`react-flow__edge nopan${inferred ? ' graph-similarity' : ''}${selectedId === id ? ' selected' : ''}`}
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
    [relationships, arrowId, selectedId, t]
  );

  function handleKeyboard(event: KeyboardEvent<HTMLDivElement>) {
    if (event.target !== event.currentTarget || !flow.current) return;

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
        fitAll();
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
      {mode === 'lineage' && (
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
      )}
      <div ref={surface} className="relative min-h-0 flex-1 bg-secondary">
        <ReactFlow<IssueNode>
          nodes={flowNodes}
          nodeTypes={nodeTypes}
          onInit={(instance) => {
            flow.current = instance;
            setReady(true);
          }}
          onKeyDown={handleKeyboard}
          onPaneClick={() => setSelectedId(null)}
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
          minZoom={MIN_ZOOM}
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
          {timeline && timeline.columns.length > 0 && (
            <LineageDateAxis
              timeline={timeline}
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
              title={t('kanbanGraph.canvas.fit')}
              aria-label={t('kanbanGraph.canvas.fit')}
              onClick={fitAll}
              disabled={flowNodes.length === 0}
            >
              <ArrowsOutIcon />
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
