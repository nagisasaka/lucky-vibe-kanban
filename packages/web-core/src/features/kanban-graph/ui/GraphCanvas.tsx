import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
} from 'react';
import {
  Background,
  BaseEdge,
  ControlButton,
  Controls,
  Handle,
  MarkerType,
  Position,
  ReactFlow,
  getNodesBounds,
  getViewportForBounds,
  type Edge,
  type EdgeProps,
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
  nodes: readonly GraphCanvasNode[];
  edges: readonly GraphEdge[];
  issueLabels: ReadonlyMap<string, string>;
  onOpenIssue: (id: string) => void;
};

type IssueNode = Node<
  {
    issue: GraphCanvasNode;
    onOpenIssue: GraphCanvasProps['onOpenIssue'];
  },
  'issue'
>;

type IssueEdge = Edge<
  {
    path: string;
    description: string;
  },
  'relationship'
>;

const FIT_PADDING = 0.16;
const FIT_MAX_ZOOM = 1.2;
const MIN_ZOOM = 0.01;
const MAX_ZOOM = 2.5;
const RECORDED_COLOR = 'hsl(var(--text-low) / 0.7)';
const EDGE_KIND_LABEL = {
  parent: 'kanbanGraph.canvas.parent',
  related: 'kanbanGraph.canvas.related',
  blocking: 'kanbanGraph.canvas.blocking',
  has_duplicate: 'kanbanGraph.canvas.duplicate',
  similarity: 'kanbanGraph.canvas.similarity',
} as const satisfies Record<GraphEdge['kind'], string>;

const DECLARED_HANDLES = [
  { type: 'source', position: Position.Right, x: GRAPH_NODE_WIDTH, y: 0 },
  { type: 'target', position: Position.Left, x: 0, y: 0 },
] satisfies NonNullable<IssueNode['handles']>;

function IssueCard({ data: { issue, onOpenIssue } }: NodeProps<IssueNode>) {
  return (
    <button
      type="button"
      onClick={() => onOpenIssue(issue.id)}
      title={`${issue.simpleId} ${issue.title} (${issue.statusName})`}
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
      <Handle
        type="target"
        position={Position.Left}
        className="invisible"
        isConnectable={false}
      />
      <Handle
        type="source"
        position={Position.Right}
        className="invisible"
        isConnectable={false}
      />
    </button>
  );
}

function RelationshipLine({ data, markerEnd }: EdgeProps<IssueEdge>) {
  if (!data) return null;

  return (
    <g>
      <title>{data.description}</title>
      <BaseEdge path={data.path} markerEnd={markerEnd} interactionWidth={12} />
    </g>
  );
}

const nodeTypes = { issue: IssueCard };
const edgeTypes = { relationship: RelationshipLine };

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

export function GraphCanvas({
  mode,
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
  const flow = useRef<ReactFlowInstance<IssueNode, IssueEdge> | null>(null);
  const surface = useRef<HTMLDivElement | null>(null);
  const fitted = useRef(false);
  const [ready, setReady] = useState(false);
  const [selectedId, setSelectedId] = useState<string | null>(null);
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
        position: { x: issue.x, y: issue.y },
        width: GRAPH_NODE_WIDTH,
        height: GRAPH_NODE_HEIGHT,
        handles: DECLARED_HANDLES,
        data: { issue, onOpenIssue },
      })),
    [nodes, onOpenIssue]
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
        const flowEdge: IssueEdge = {
          id,
          type: 'relationship',
          source: edge.source,
          target: edge.target,
          data: { path: relationshipPath(source, target, offset), description },
          ariaLabel: description,
          ariaRole: 'button',
          className: inferred ? 'graph-similarity' : undefined,
          markerEnd: directed
            ? {
                type: MarkerType.ArrowClosed,
                width: 15,
                height: 15,
              }
            : undefined,
          domAttributes: {
            onKeyDown: (event) => {
              if (event.key === 'Enter' || event.key === ' ') {
                event.preventDefault();
                setSelectedId(id);
              } else if (event.key === 'Escape') {
                setSelectedId(null);
              }
            },
          },
        };
        return { flowEdge, label, endpoints, distance, origins };
      })
    );
  }, [nodes, edges, issueLabels, distanceNumber, t]);
  const selected = relationships.find(
    ({ flowEdge }) => flowEdge.id === selectedId
  );
  const flowEdges = useMemo(
    () =>
      relationships.map(({ flowEdge }) =>
        flowEdge.id === selectedId ? { ...flowEdge, selected: true } : flowEdge
      ),
    [relationships, selectedId]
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
        <ReactFlow<IssueNode, IssueEdge>
          nodes={flowNodes}
          edges={flowEdges}
          nodeTypes={nodeTypes}
          edgeTypes={edgeTypes}
          onInit={(instance) => {
            flow.current = instance;
            setReady(true);
          }}
          onKeyDown={handleKeyboard}
          onEdgeClick={(_, edge) => setSelectedId(edge.id)}
          onPaneClick={() => setSelectedId(null)}
          aria-label={t('kanbanGraph.canvas.label')}
          aria-description={t('kanbanGraph.canvas.keyboard')}
          ariaLabelConfig={{
            'controls.ariaLabel': t('kanbanGraph.canvas.controls'),
            'controls.zoomIn.ariaLabel': t('kanbanGraph.canvas.zoomIn'),
            'controls.zoomOut.ariaLabel': t('kanbanGraph.canvas.zoomOut'),
            'node.a11yDescription.default': '',
            'edge.a11yDescription.default': t(
              'kanbanGraph.canvas.edgeKeyboard'
            ),
          }}
          tabIndex={0}
          colorMode={resolvedTheme}
          data-color-theme={colorTheme}
          className="focus-visible:outline focus-visible:-outline-offset-2 focus-visible:outline-2 focus-visible:outline-brand"
          minZoom={MIN_ZOOM}
          maxZoom={MAX_ZOOM}
          defaultMarkerColor={RECORDED_COLOR}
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
