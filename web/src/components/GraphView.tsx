import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Loader2 } from 'lucide-react';
import type { TFunction } from 'i18next';
import { useTranslation } from 'react-i18next';
import {
  Background,
  BaseEdge,
  EdgeLabelRenderer,
  Handle,
  MarkerType,
  ReactFlow,
  getSmoothStepPath,
  type Edge,
  type EdgeProps,
  type Node,
  type NodeProps,
  type ReactFlowInstance,
  type Viewport,
} from '@xyflow/react';
import type { GraphEdgeVm, GraphNodeVm, GraphVm } from '../types';
import { agentIconClass, agentIconSrc } from '@/lib/agent-icons';
import {
  calculateCenteredViewport,
  isRuntimeTerminalNode,
  WORKFLOW_NODE_OUTCOME_HANDLE_RATIO,
  type WorkflowLayoutSpec,
  type WorkflowLayoutNodeSpec,
  runtimeEdgeId,
  runtimeGraphEdgeClassName,
  runtimeGraphEdgeDisplayLabel,
  runtimeGraphLayoutSpec,
  runtimeEdgeColor,
  WORKFLOW_FIT_MAX_ZOOM,
  type WorkflowLayout,
  type WorkflowLayoutRoute,
} from './workflowGraph';
import { useWorkflowLayout } from '@/hooks/useWorkflowLayout';
import { WorkflowLayoutStatus } from '@/components/WorkflowLayoutStatus';
import { displayStatus } from '../i18n';
import { Badge } from '@/components/ui/badge';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { EmptyState } from '@/components/PageScaffold';
import { cn } from '@/lib/utils';
import { statusBadgeClass } from '@/lib/status';
import { GraphControls } from '@/components/GraphControls';
import {
  useWorkflowGraphDirectionPreference,
  resolveWorkflowLayoutDirection,
} from '@/components/workflow-direction-preference';
import { GraphFullscreenDialog } from '@/components/GraphFullscreenDialog';
import { workflowHandlePositions, type WorkflowLayoutDirection } from '@/components/workflowGraph';

const MIN_ZOOM = 0.35;
const MAX_ZOOM = 1.4;
const ACTUAL_FIT_MAX_ZOOM = 0.82;

type GraphMode = 'readonly' | 'interactive';

/**
 * Node card density. `runtime` (default) is the status card used by execution
 * graphs. `compact` is a two-line card (name + detail) for space-constrained
 * embeds such as the workflow blueprint in the side workspace, where the
 * status card would be scaled down until unreadable.
 */
export type GraphDensity = 'runtime' | 'compact';

type WorkflowNodeData = {
  node: GraphNodeVm;
  selected: boolean;
  /** Marked by the embed as noteworthy (for example changed in the latest turn); a weaker emphasis than `selected`. */
  highlighted: boolean;
  active: boolean;
  running: boolean;
  mode: GraphMode;
  direction: WorkflowLayoutDirection;
  compact: boolean;
  layoutNode: WorkflowLayoutNodeSpec;
  stageTitle?: string;
  currentLabel: string;
  runningLabel: string;
  retryPendingLabel: string;
  retryPending: boolean;
  displayStatusValue: string | null;
  displayTone: string;
  displayIcon: string;
  statusLabel: string;
  artifactLabel: string;
  attachmentLabel: string;
  iconKey?: string | null;
};

interface GraphViewProps {
  graph: GraphVm;
  selectedNodeId?: string | null;
  /** Nodes the embed marks as noteworthy; unlike `selectedNodeId` it is a set, with a weaker emphasis. */
  highlightedNodeIds?: ReadonlySet<string>;
  activeNodeId?: string | null;
  onNodeSelect?: (node: GraphNodeVm) => void;
  onEdgeSelect?: (edge: GraphEdgeVm) => void;
  onNodeOpenDetail?: (node: GraphNodeVm) => void;
  onNodeOpenSession?: (node: GraphNodeVm) => void;
  onNodeOpenLog?: (node: GraphNodeVm) => void;
  onNodeRetry?: (node: GraphNodeVm) => void | Promise<void>;
  onNodeContextMenuStart?: (node: GraphNodeVm) => number | void;
  variant?: 'grid' | 'workflow' | 'actual';
  /** Set on the nested fullscreen instance to avoid recursive fullscreen buttons. */
  allowFullscreen?: boolean;
  /** Node card density; defaults to the runtime status card. */
  density?: GraphDensity;
  /**
   * Fraction of the viewport kept empty around the fitted graph on each side.
   * Defaults to the surface's own margin; embeds that already sit inside a
   * padded container pass a smaller one so the graph is not scaled down twice.
   */
  fitPadding?: number;
}

const nodeTypes = {
  workflowNode: memo(WorkflowNode),
  workflowGroup: memo(WorkflowGroup),
};

const edgeTypes = {
  runtimeEdge: memo(RuntimeEdge),
};

export function GraphView({ graph, selectedNodeId, highlightedNodeIds, activeNodeId, onNodeSelect, onEdgeSelect, onNodeOpenDetail, onNodeOpenSession, onNodeOpenLog, onNodeRetry, onNodeContextMenuStart, variant = 'grid', allowFullscreen = true, density = 'runtime', fitPadding }: GraphViewProps) {
  const { t } = useTranslation();
  const mode: GraphMode = variant === 'actual' ? 'interactive' : 'readonly';
  const { preference: directionPreference, setPreference: setDirectionPreference } = useWorkflowGraphDirectionPreference();
  // Locked preferences seed the direction immediately so a vertical graph never
  // pays a wasted horizontal first layout; `auto` resolves once the container
  // is measured.
  const [layoutDirection, setLayoutDirection] = useState<WorkflowLayoutDirection>(() =>
    directionPreference === 'vertical' ? 'DOWN' : directionPreference === 'horizontal' ? 'RIGHT' : 'RIGHT');
  const layoutDirectionRef = useRef<WorkflowLayoutDirection>(layoutDirection);
  const [fullscreen, setFullscreen] = useState(false);
  const [menu, setMenu] = useState<{ x: number; y: number; node: GraphNodeVm } | null>(null);
  const [retryPendingKeys, setRetryPendingKeys] = useState<ReadonlySet<string>>(() => new Set());
  const [containerElement, setContainerElementState] = useState<HTMLDivElement | null>(null);
  // The ref callback runs synchronously at commit time, before layout effects:
  // measuring here lets the very first render resolve the `auto` direction
  // from the real container aspect, so a tall canvas never pays a wasted
  // horizontal first ELK layout plus a refit (the seeding contract).
  const setContainerElement = useCallback((element: HTMLDivElement | null) => {
    setContainerElementState(element);
    if (element) {
      setViewportSize((current) => {
        const next = { width: Math.round(element.clientWidth), height: Math.round(element.clientHeight) };
        return current.width === next.width && current.height === next.height ? current : next;
      });
    }
  }, []);
  const contextMenuTimerRef = useRef<number | null>(null);
  const [viewportSize, setViewportSize] = useState({ width: 0, height: 0 });
  const [viewport, setViewport] = useState<Viewport>({ x: 0, y: 0, zoom: 1 });
  const [flowInstance, setFlowInstance] = useState<ReactFlowInstance<Node<WorkflowNodeData>, Edge> | null>(null);
  useEffect(() => {
    const next = resolveWorkflowLayoutDirection(directionPreference, viewportSize.width, viewportSize.height, layoutDirectionRef.current);
    if (next !== layoutDirectionRef.current) {
      layoutDirectionRef.current = next;
      setLayoutDirection(next);
    }
  }, [directionPreference, viewportSize.width, viewportSize.height]);
  const compact = density === 'compact';
  const layoutSpec = useMemo(
    () => runtimeGraphLayoutSpec(graph, (value) => displayStatus(t, value), layoutDirection, compact),
    [compact, graph, layoutDirection, t],
  );
  const layoutState = useWorkflowLayout(layoutSpec);
  const graphLayout = layoutState.layout;
  // The rendered direction follows the finished layout, never the pending
  // target: a flip must not swap handles and anchors while node positions
  // still come from the previous direction's layout (WorkflowEditor contract).
  const renderDirection = graphLayout?.direction ?? layoutDirection;
  const { nodes, edges } = useMemo(() => createLayoutedGraph(graph, layoutSpec, graphLayout, selectedNodeId, highlightedNodeIds, activeNodeId, mode, renderDirection, t, retryPendingKeys, compact), [activeNodeId, compact, graph, graphLayout, layoutSpec, highlightedNodeIds, mode, renderDirection, retryPendingKeys, selectedNodeId, t]);
  const fitViewOptions = useMemo(() => ({ padding: fitPadding ?? (variant === 'workflow' ? 0.2 : 0.22), maxZoom: variant === 'workflow' ? WORKFLOW_FIT_MAX_ZOOM : ACTUAL_FIT_MAX_ZOOM }), [fitPadding, variant]);
  // `actual` anchors the entry side of the graph: left for a RIGHT flow, top for a DOWN flow.
  const viewportHorizontalAnchor = variant === 'actual' ? (renderDirection === 'DOWN' ? 0.5 : 0.40) : 0.5;
  const viewportVerticalAnchor = variant === 'actual' ? (renderDirection === 'DOWN' ? 0.32 : 0.5) : 0.5;
  const graphBounds = graphLayout?.bounds ?? null;
  const centeredViewport = useMemo(() => {
    if (viewportSize.width === 0 || viewportSize.height === 0 || !graphBounds) return null;
    return calculateCenteredViewport(graphBounds, viewportSize, fitViewOptions.padding, fitViewOptions.maxZoom, viewportHorizontalAnchor, viewportVerticalAnchor);
  }, [fitViewOptions.maxZoom, fitViewOptions.padding, graphBounds, viewportHorizontalAnchor, viewportSize.height, viewportSize.width, viewportVerticalAnchor]);

  useEffect(() => {
    if (!containerElement) return undefined;
    const updateSize = (width: number, height: number) => {
      const next = { width: Math.round(width), height: Math.round(height) };
      setViewportSize((current) => (current.width === next.width && current.height === next.height ? current : next));
    };
    updateSize(containerElement.clientWidth, containerElement.clientHeight);
    const observer = new ResizeObserver(([entry]) => {
      if (!entry) return;
      updateSize(entry.contentRect.width, entry.contentRect.height);
    });
    observer.observe(containerElement);
    return () => observer.disconnect();
  }, [containerElement]);

  useEffect(() => {
    if (centeredViewport) setViewport(centeredViewport);
  }, [centeredViewport, graphLayout]);

  useEffect(() => {
    if (!menu) return undefined;
    const close = () => setMenu(null);
    window.addEventListener('click', close);
    window.addEventListener('keydown', close);
    return () => {
      window.removeEventListener('click', close);
      window.removeEventListener('keydown', close);
    };
  }, [menu]);

  useEffect(() => () => {
    if (contextMenuTimerRef.current) window.clearTimeout(contextMenuTimerRef.current);
  }, []);

  const handleNodeClick = useCallback((_: React.MouseEvent, node: Node<WorkflowNodeData>) => {
    if (!isWorkflowNode(node)) return;
    if (mode === 'interactive' && onNodeOpenDetail) {
      onNodeOpenDetail(node.data.node);
      return;
    }
    onNodeSelect?.(node.data.node);
  }, [mode, onNodeOpenDetail, onNodeSelect]);

  const handleNodeDoubleClick = useCallback((_: React.MouseEvent, node: Node<WorkflowNodeData>) => {
    if (!isWorkflowNode(node)) return;
    onNodeOpenDetail?.(node.data.node);
  }, [onNodeOpenDetail]);

  const handleNodeContextMenu = useCallback((event: React.MouseEvent, node: Node<WorkflowNodeData>) => {
    if (mode !== 'interactive' || !isWorkflowNode(node)) return;
    event.preventDefault();
    if (contextMenuTimerRef.current) window.clearTimeout(contextMenuTimerRef.current);
    const nextMenu = { x: event.clientX, y: event.clientY, node: node.data.node };
    const delay = onNodeContextMenuStart?.(node.data.node);
    if (delay === undefined) onNodeSelect?.(node.data.node);
    setMenu(null);
    if (delay && delay > 0) {
      contextMenuTimerRef.current = window.setTimeout(() => {
        setMenu(nextMenu);
        contextMenuTimerRef.current = null;
      }, delay);
      return;
    }
    setMenu(nextMenu);
  }, [mode, onNodeContextMenuStart, onNodeSelect]);

  const handleNodeRetry = useCallback((node: GraphNodeVm) => {
    if (!node.retryable || !node.roundId || !node.nodeId || !node.attemptId || !onNodeRetry) return;
    setMenu(null);
    const key = graphNodeRetryPendingKey(node);
    setRetryPendingKeys((current) => {
      if (current.has(key)) return current;
      const next = new Set(current);
      next.add(key);
      return next;
    });
    void Promise.resolve(onNodeRetry(node)).catch(() => {}).finally(() => {
      setRetryPendingKeys((current) => {
        if (!current.has(key)) return current;
        const next = new Set(current);
        next.delete(key);
        return next;
      });
    });
  }, [onNodeRetry]);

  if (graph.nodes.length === 0) {
    return <EmptyState>{t('graph.emptyGraph')}</EmptyState>;
  }

  const caption = (
    <div className={cn('pointer-events-none rounded-full border bg-card/85 px-3 py-1 font-mono text-[10px] uppercase tracking-[0.18em] text-muted-foreground shadow-sm backdrop-blur', compact ? 'ml-4 mt-3 shrink-0 self-start' : 'absolute left-4 top-4')}>
      {mode === 'interactive' ? t('graph.executionGraph') : t('graph.workflowBlueprint')}
    </div>
  );
  return (
    <div className={cn('relative flex min-w-0 flex-col overflow-hidden rounded-xl border bg-muted/15', variant === 'workflow' && allowFullscreen ? 'h-[360px]' : 'h-full min-h-0')}>
      {compact && caption}
      <div ref={setContainerElement} className="relative min-h-0 flex-1">
        <ReactFlow
          nodes={nodes}
          edges={edges}
          nodeTypes={nodeTypes}
          edgeTypes={edgeTypes}
          viewport={viewport}
          onViewportChange={setViewport}
          minZoom={Math.min(MIN_ZOOM, centeredViewport?.zoom ?? MIN_ZOOM)}
          maxZoom={MAX_ZOOM}
          nodesDraggable={false}
          nodesConnectable={false}
          elementsSelectable={mode === 'interactive'}
          panOnDrag
          zoomOnScroll
          zoomOnPinch
          preventScrolling
          proOptions={{ hideAttribution: true }}
          onEdgeClick={onEdgeSelect ? (_, edge) => {
            const route = edge.data?.definition as GraphEdgeVm | undefined;
            if (route) onEdgeSelect(route);
          } : undefined}
          onNodeClick={handleNodeClick}
          onNodeDoubleClick={handleNodeDoubleClick}
          onNodeContextMenu={handleNodeContextMenu}
          onInit={setFlowInstance}
          className="workflow-graph"
        >
          <Background color="var(--border)" gap={28} size={1} />
          <GraphControls
            disabled={!flowInstance}
            onZoomIn={() => { void flowInstance?.zoomIn(); }}
            onZoomOut={() => { void flowInstance?.zoomOut(); }}
            onFitView={() => { if (centeredViewport) setViewport(centeredViewport); }}
            direction={{ preference: directionPreference, onChange: setDirectionPreference }}
            onFullscreen={allowFullscreen ? () => setFullscreen(true) : undefined}
            fullscreenActive={fullscreen}
          />
        </ReactFlow>
      </div>
      {allowFullscreen ? (
        <GraphFullscreenDialog open={fullscreen} onOpenChange={setFullscreen} title={mode === 'interactive' ? t('graph.executionGraph') : t('graph.workflowBlueprint')}>
          <GraphView
            graph={graph}
            selectedNodeId={selectedNodeId}
            activeNodeId={activeNodeId}
            onNodeSelect={onNodeSelect}
            onEdgeSelect={onEdgeSelect ? edge => { setFullscreen(false); onEdgeSelect(edge); } : undefined}
            onNodeOpenDetail={(node) => { setFullscreen(false); onNodeOpenDetail?.(node); }}
            onNodeOpenSession={(node) => { setFullscreen(false); onNodeOpenSession?.(node); }}
            onNodeOpenLog={(node) => { setFullscreen(false); onNodeOpenLog?.(node); }}
            onNodeRetry={onNodeRetry}
            onNodeContextMenuStart={onNodeContextMenuStart}
            variant={variant}
            allowFullscreen={false}
            density={density}
            fitPadding={fitPadding}
          />
        </GraphFullscreenDialog>
      ) : null}
      <WorkflowLayoutStatus state={layoutState} />
      {!compact && caption}
      {menu ? (
        <div
          role="menu"
          className="fixed z-50 min-w-36 rounded-md border bg-popover p-1 text-sm text-popover-foreground shadow-md"
          style={{ left: menu.x, top: menu.y }}
          onClick={(event) => event.stopPropagation()}
        >
          <GraphMenuItem onClick={() => onNodeOpenDetail?.(menu.node)}>{t('graph.viewNodeDetail')}</GraphMenuItem>
          <GraphMenuItem disabled={!onNodeOpenLog} onClick={() => onNodeOpenLog?.(menu.node)}>{t('graph.viewLog')}</GraphMenuItem>
          <GraphMenuItem disabled={!menu.node.attemptId} onClick={() => onNodeOpenSession?.(menu.node)}>{t('graph.viewSession')}</GraphMenuItem>
          <GraphMenuItem onClick={() => navigator.clipboard?.writeText(menu.node.nodeId ?? menu.node.id)}>{t('graph.copyNodeId')}</GraphMenuItem>
          {menu.node.retryable && onNodeRetry ? (
            <GraphMenuItem
              disabled={retryPendingKeys.has(graphNodeRetryPendingKey(menu.node))}
              onClick={() => handleNodeRetry(menu.node)}
            >
              {t(menu.node.status === 'completed' ? 'graph.rerunFailedNode' : 'graph.retryCurrentNode')}
            </GraphMenuItem>
          ) : null}
          {onNodeRetry ? menu.node.attempts?.filter((attempt) => attempt.retryable && attempt.attemptId !== menu.node.attemptId).map((attempt) => (
            <GraphMenuItem
              key={attempt.attemptId}
              disabled={retryPendingKeys.has(graphNodeRetryPendingKey({ ...menu.node, attemptId: attempt.attemptId }))}
              onClick={() => handleNodeRetry({
                ...menu.node,
                attemptId: attempt.attemptId,
                status: attempt.status,
                outcome: attempt.outcome,
                runtimeDisplay: attempt.runtimeDisplay,
                current: attempt.current,
                retryable: attempt.retryable,
              })}
            >
              {t('graph.rerunFailedAttempt', { attempt: attempt.attemptId })}
            </GraphMenuItem>
          )) : null}
        </div>
      ) : null}
    </div>
  );
}

type WorkflowGroupData = { label: string; width: number; height: number };

function createLayoutedGraph(graph: GraphVm, spec: WorkflowLayoutSpec, layout: WorkflowLayout | null, selectedNodeId: string | null | undefined, highlightedNodeIds: ReadonlySet<string> | undefined, activeNodeId: string | null | undefined, mode: GraphMode, direction: WorkflowLayoutDirection, t: TFunction, retryPendingKeys: ReadonlySet<string>, compact = false) {
  const layoutNodes = new Map(spec.nodes.map(node => [node.id, node]));
  const fixedParallel = !compact && graph.nodes.some(n => n.nodeType === 'parallel-group');
  const badgeEdges = compact || fixedParallel ? new Set(spec.edges.filter(edge => edge.labelSize).map(edge => edge.id)) : null;
  const runningNodes = new Set(graph.nodes.filter((node) =>
    (node.current || matchesNodeId(node, activeNodeId)) && node.runtimeDisplay?.tone === 'running',
  ).map((node) => node.id));
  const groups: Node<WorkflowGroupData>[] = [...(layout?.groups ?? [])].map(([id, rect]) => ({
    id: `group:${id}`,
    type: 'workflowGroup',
    position: { x: rect.x, y: rect.y },
    data: { label: id, width: rect.width, height: rect.height },
    zIndex: -1,
    draggable: false,
    selectable: false,
    focusable: false,
  }));
  const nodes: Node<WorkflowNodeData>[] = graph.nodes.map((node) => {
    const rect = layout?.nodes.get(node.id);
    const displayStatusValue = node.runtimeDisplay?.code ?? null;
    const displayTone = node.runtimeDisplay?.tone ?? 'neutral';
    const displayIcon = node.runtimeDisplay?.icon ?? 'dot';
    const active = matchesNodeId(node, activeNodeId) || node.current;
    const running = runningNodes.has(node.id);
    return {
      id: node.id,
      type: 'workflowNode',
      position: rect ? { x: rect.x, y: rect.y } : { x: 0, y: 0 },
      // A node added after the last finished layout appears once its position is known.
      hidden: !rect,
      data: {
        node: node.nodeType === 'start' ? { ...node, label: t('workflowEditor.nodeLabels.start') }
          : node.id === '$end' ? { ...node, label: t('workflowEditor.nodeLabels.end') }
          : node.id === '$new-round' ? { ...node, label: t('status.new-round') }
          : node.nodeType === 'parallel-join' ? { ...node, label: t('forge.preview.parallelJoin', { id: node.label }) }
          : node,
        selected: selectedNodeId === node.id || selectedNodeId === node.nodeId,
        highlighted: Boolean(highlightedNodeIds?.has(node.id) || (node.nodeId && highlightedNodeIds?.has(node.nodeId))),
        active,
        running,
        mode,
        direction,
        compact,
        layoutNode: layoutNodes.get(node.id)!,
        stageTitle: fixedParallel && node.nodeType === 'worker' && !node.outerNodeId ? node.nodeId ?? node.id : undefined,
        currentLabel: t('graph.current'),
        runningLabel: displayStatus(t, 'running'),
        retryPendingLabel: t(node.status === 'completed' || node.attempts?.some((attempt) => (
          attempt.status === 'completed' && retryPendingKeys.has(graphNodeRetryPendingKey({ ...node, attemptId: attempt.attemptId }))
        )) ? 'graph.rerunFailedNode' : 'graph.retryCurrentNode'),
        retryPending: Boolean(node.roundId && node.attemptId) && (
          retryPendingKeys.has(graphNodeRetryPendingKey(node))
          || node.attempts?.some((attempt) => retryPendingKeys.has(graphNodeRetryPendingKey({ ...node, attemptId: attempt.attemptId })))
        ) === true,
        displayStatusValue,
        displayTone,
        displayIcon,
        statusLabel: displayStatus(t, displayStatusValue),
        artifactLabel: t('common.artifacts'),
        attachmentLabel: t('common.attachments'),
        iconKey: node.iconKey,
      },
      draggable: false,
      selectable: mode === 'interactive',
    };
  });

  const edges: Edge[] = graph.edges.map((edge, index) => {
    const id = runtimeEdgeId(edge, index);
    const activeEdge = runningNodes.has(edge.to);
    const color = runtimeEdgeColor(edge, activeEdge);
    const branch = (edge.label?.toLowerCase() ?? '') !== 'success';
    const showLabel = !badgeEdges || badgeEdges.has(id) || (fixedParallel && (edge.blockedReason || (edge.traversalCount ?? 0) > 1));
    const label = showLabel ? runtimeGraphEdgeDisplayLabel(edge, (value) => displayStatus(t, value)) : undefined;
    const edgeClassName = runtimeGraphEdgeClassName(activeEdge, branch);
    return {
      id,
      source: edge.from,
      ...(compact && layoutNodes.get(edge.from)?.sourceHandles === 'split' ? { sourceHandle: edge.label.toLowerCase() === 'failure' ? 'failure' : 'success' } : {}),
      target: edge.to,
      label,
      type: 'runtimeEdge',
      markerEnd: { type: MarkerType.ArrowClosed, width: 18, height: 18, color },
      style: { stroke: color, strokeWidth: activeEdge ? 2.4 : 1.8 },
      className: edgeClassName,
      data: {
        definition: edge.definitionSource ? edge : undefined,
        color,
        label,
        route: layout?.edges.get(id),
        edgeClassName,
      },
    };
  });

  return { nodes: [...groups, ...nodes] as Node<WorkflowNodeData>[], edges };
}

function WorkflowGroup({ data }: NodeProps<Node<WorkflowGroupData>>) {
  return (
    <div data-theme-role="workflow-group" className="pointer-events-none rounded-2xl border border-dashed border-muted-foreground/60 bg-muted/75" style={{ width: data.width, height: data.height }}>
      <span className="ml-3 mt-2 inline-block max-w-[calc(100%-1.5rem)] truncate rounded-md bg-muted-foreground/12 px-2 py-0.5 font-mono text-[11px] font-medium text-foreground/80">{data.label}</span>
    </div>
  );
}

function RuntimeEdge({ sourceX, sourceY, targetX, targetY, sourcePosition, targetPosition, markerEnd, style, data }: EdgeProps) {
  const route = data?.route as WorkflowLayoutRoute | undefined;
  const color = typeof data?.color === 'string' ? data.color : style?.stroke;
  const label = typeof data?.label === 'string' ? data.label : null;
  const edgeClassName = typeof data?.edgeClassName === 'string' ? data.edgeClassName : null;
  const [smoothPath, smoothLabelX, smoothLabelY] = getSmoothStepPath({ sourceX, sourceY, sourcePosition, targetX, targetY, targetPosition });
  const path = route?.path ?? smoothPath;
  const labelX = route?.labelX ?? smoothLabelX;
  const labelY = route?.labelY ?? smoothLabelY;
  return (
    <>
      <BaseEdge path={path} markerEnd={markerEnd} style={style} className={cn('workflow-edge-flow', edgeClassName)} />
      {label ? (
        <EdgeLabelRenderer>
          <span
            className="workflow-edge-label pointer-events-none absolute z-20 rounded-full border bg-background px-2 py-0.5 font-mono text-[11px] font-semibold shadow-sm"
            style={{ color, transform: `translate(-50%, -50%) translate(${labelX}px, ${labelY}px)` }}
          >
            {label}
          </span>
        </EdgeLabelRenderer>
      ) : null}
    </>
  );
}

/** Group frames share the canvas but carry no runtime node. */
function isWorkflowNode(node: Node<WorkflowNodeData>) {
  return node.type === 'workflowNode' && !(node.data.node.nodeId == null && node.data.node.id.startsWith('$'));
}

function matchesNodeId(node: GraphNodeVm, id?: string | null) {
  return Boolean(id && (node.id === id || node.nodeId === id));
}

function graphNodeRetryPendingKey(node: Pick<GraphNodeVm, 'roundId' | 'nodeId' | 'id' | 'attemptId'>) {
  return `${node.roundId ?? ''}/${node.nodeId ?? node.id}/${node.attemptId ?? ''}`;
}

function WorkflowNode({ data }: NodeProps<Node<WorkflowNodeData>>) {
  const { node, selected, highlighted, active, running, mode, direction, compact, currentLabel, runningLabel, retryPendingLabel, retryPending, displayStatusValue, displayTone, displayIcon, statusLabel, artifactLabel, attachmentLabel, iconKey } = data;
  const handlePositions = workflowHandlePositions(direction);
  const terminal = isRuntimeTerminalNode(node);
  if (compact || terminal) {
    const handles = <CompactHandles spec={data.layoutNode} direction={direction} terminal={terminal} />;
    return terminal
      ? <TerminalMarker label={node.label} spec={data.layoutNode} compact={compact}>{handles}</TerminalMarker>
      : <CompactWorkflowNode node={node} selected={selected} highlighted={highlighted}>{handles}</CompactWorkflowNode>;
  }
  const title = data.stageTitle ?? node.label;
  const subtitle = data.stageTitle ? node.label : `${node.nodeId ?? node.id} · ${node.nodeType}`;
  const hasStatus = Boolean(displayStatusValue);
  const isDynamicNode = (node.nodeType ?? '').startsWith('dynamic-');
  return (
    <div
      className={cn(
        'relative flex flex-col overflow-hidden rounded-xl border border-border/65 bg-card text-card-foreground shadow-sm transition-shadow',
        isDynamicNode && 'border-accent/35 bg-accent/5',
        selected && 'border-primary/80 bg-primary/5 ring-2 ring-primary/25 shadow-[0_0_0_1px_rgba(245,158,11,0.26),0_10px_28px_rgba(245,158,11,0.12)]',
        highlighted && !selected && 'border-primary/50 bg-primary/5 ring-1 ring-primary/15',
        active && !running && !selected && 'border-border/80 bg-card shadow-sm',
        running && 'workflow-node-running border-gold-running/70 bg-gold-running/10 shadow-[0_0_0_1px_color-mix(in_srgb,var(--gold-running)_24%,transparent),0_14px_34px_color-mix(in_srgb,var(--gold-running)_16%,transparent)]',
        mode === 'interactive' && 'cursor-pointer hover:border-primary/45 hover:shadow-md',
      )}
      style={{ width: data.layoutNode.width, height: data.layoutNode.height }}
    >
      {/* Handle dots ride the success lane (the same fraction as the ELK
          ports, workflowTargetHandleRatio): mixed split/single chains keep
          node columns, straight edges, and dots on one track. Failure edges
          leave at 66% per the layout routes; the dot marks the primary lane. */}
      <Handle type="target" position={handlePositions.target} className="!size-2 !border-2 !border-card !bg-muted-foreground" style={direction === 'DOWN' ? { left: '34%' } : { top: '34%' }} />
      <Handle type="source" position={handlePositions.source} className="!size-2 !border-2 !border-card !bg-muted-foreground" style={direction === 'DOWN' ? { left: '34%' } : { top: '34%' }} />
      <div className="pointer-events-none absolute left-3 right-3 top-2 z-10 flex items-start justify-between gap-2">
        <div className="flex min-w-0 flex-wrap items-center gap-1.5">
          {iconKey ? <img src={agentIconSrc(iconKey)} alt="" className={agentIconClass(iconKey, 'size-4 shrink-0 rounded-sm')} /> : null}
          {isDynamicNode ? <Badge variant="outline" className="h-5 border-accent/35 bg-accent/10 px-1.5 text-[10px] text-accent-foreground">AI-DYNAMIC</Badge> : null}
          {node.attemptCount && node.attemptCount > 1 ? <Badge variant="outline" className="h-5 px-1.5 text-[10px]">attempt ×{node.attemptCount}</Badge> : null}
          {node.artifactCount > 0 ? <Badge variant="secondary" className="h-5 px-1.5 text-[10px]">{artifactLabel}:{node.artifactCount}</Badge> : null}
          {node.attachmentCount > 0 ? <Badge variant="secondary" className="h-5 px-1.5 text-[10px]">{attachmentLabel}:{node.attachmentCount}</Badge> : null}
        </div>
        {retryPending ? <Badge variant="outline" className="h-5 shrink-0 gap-1.5 px-1.5 text-[10px] text-primary"><Loader2 className="size-3 animate-spin" />{retryPendingLabel}</Badge> : running ? <Badge className="h-5 shrink-0 gap-1.5 bg-gold-running px-1.5 text-[10px] text-white"><span className="workflow-running-dot bg-white" />{runningLabel}</Badge> : node.current ? <Badge variant="outline" className={cn('h-5 shrink-0 px-1.5 text-[10px]', displayStatusValue ? statusBadgeClass(displayStatusValue, displayTone) : 'border-primary/35 bg-primary/10 text-primary')}>{displayStatusValue ? statusLabel : currentLabel}</Badge> : null}
      </div>
      <div className="flex min-h-0 flex-1 items-center gap-3 px-4 py-1">
        {hasStatus ? (
          <span aria-label={statusLabel} className={cn('flex size-7 shrink-0 items-center justify-center rounded-full text-sm font-semibold text-white shadow-sm', statusMarkClass(displayTone), running && 'workflow-running-mark')}>
            {statusMark(displayIcon)}
          </span>
        ) : null}
        <div className="min-w-0">
          <Tooltip>
            <TooltipTrigger asChild>
              <p className="line-clamp-2 text-sm font-medium leading-5 text-foreground">{title}</p>
            </TooltipTrigger>
            <TooltipContent className="max-w-[360px] whitespace-pre-wrap break-words" sideOffset={6}>{title}</TooltipContent>
          </Tooltip>
          <Tooltip>
            <TooltipTrigger asChild>
              <p className={cn("mt-1 truncate text-[10px] text-muted-foreground", !data.stageTitle && "font-mono uppercase tracking-[0.16em]")}>{subtitle}</p>
            </TooltipTrigger>
            <TooltipContent className="max-w-[360px] whitespace-pre-wrap break-words" sideOffset={6}>{subtitle}</TooltipContent>
          </Tooltip>
        </div>
      </div>
    </div>
  );
}

/**
 * Compact-density stage card (NODE_WIDTH × NODE_HEIGHT): the node name over one
 * detail line. `node.detail` supplies the detail when the embed has something
 * more useful to say than the node id (the workflow blueprint shows the role
 * and failure policy); otherwise it falls back to `id · type`.
 */
function CompactWorkflowNode({ node, selected, highlighted, children }: { node: GraphNodeVm; selected: boolean; highlighted: boolean; children: React.ReactNode }) {
  const title = node.label;
  const detail = node.detail?.trim() || `${node.nodeId ?? node.id} · ${node.nodeType}`;
  return (
    <div
      data-graph-density="compact"
      className={cn(
        'relative flex h-[66px] w-[220px] items-center overflow-hidden rounded-xl border border-border/65 bg-card text-card-foreground shadow-sm',
        selected && 'border-primary/80 bg-primary/5 ring-2 ring-primary/25',
        highlighted && !selected && 'border-primary/50 bg-primary/5 ring-1 ring-primary/15',
      )}
    >
      {children}
      <div className="min-w-0 flex-1 px-4">
        <Tooltip>
          <TooltipTrigger asChild>
            <p className="truncate text-sm font-medium leading-5 text-foreground">{title}</p>
          </TooltipTrigger>
          <TooltipContent className="max-w-[360px] whitespace-pre-wrap break-words" sideOffset={6}>{title}</TooltipContent>
        </Tooltip>
        <p className="truncate text-xs leading-4 text-muted-foreground">{detail}</p>
      </div>
    </div>
  );
}

function CompactHandles({ spec, direction, terminal }: { spec: WorkflowLayoutNodeSpec; direction: WorkflowLayoutDirection; terminal: boolean }) {
  const positions = workflowHandlePositions(direction);
  const offset = (outcome: 'success' | 'failure') => ({ [direction === 'DOWN' ? 'left' : 'top']: `${100 * WORKFLOW_NODE_OUTCOME_HANDLE_RATIO[outcome]}%` });
  const className = terminal ? 'opacity-0' : '!size-2 !border-2 !border-card !bg-muted-foreground';
  return <>
    <Handle type="target" position={spec.pinBelow ? positions.source : positions.target} isConnectable={false} className={className} style={offset('success')} />
    {spec.sourceHandles !== 'none' && <Handle type="source" id={spec.sourceHandles === 'split' ? 'success' : undefined} position={positions.source} isConnectable={false} className={className} style={offset('success')} />}
    {spec.sourceHandles === 'split' && <Handle type="source" id="failure" position={positions.source} isConnectable={false} className={className} style={offset('failure')} />}
  </>;
}

/** Start/end markers and fork/join controls share a compact marker shape. */
function TerminalMarker({ label, spec, compact, children }: { label: string; spec: WorkflowLayoutNodeSpec; compact: boolean; children: React.ReactNode }) {
  return (
    <div
      data-graph-density={compact ? 'compact' : undefined}
      className="relative flex items-center justify-center overflow-hidden rounded-full border border-border/65 bg-muted/40 px-4 shadow-sm"
      style={{ width: spec.width, height: spec.height }}
    >
      {children}
      <Tooltip>
        <TooltipTrigger asChild><span className="truncate text-xs text-muted-foreground">{label}</span></TooltipTrigger>
        <TooltipContent>{label}</TooltipContent>
      </Tooltip>
    </div>
  );
}

function statusMark(icon: string | null | undefined) {
  if (icon === 'pause') return 'Ⅱ';
  if (icon === 'check') return '✓';
  if (icon === 'error') return '!';
  if (icon === 'dot') return '•';
  return '';
}

function statusMarkClass(tone: string) {
  return cn(
    tone === 'success' && 'bg-gold-success',
    tone === 'running' && 'bg-gold-running',
    tone === 'warning' && 'bg-gold-warning',
    tone === 'danger' && 'bg-gold-danger',
    tone === 'neutral' && 'bg-muted-foreground',
  );
}

function GraphMenuItem({ children, disabled = false, onClick }: { children: React.ReactNode; disabled?: boolean; onClick?: () => void }) {
  return (
    <button
      type="button"
      className="flex w-full items-center rounded-sm px-2 py-1.5 text-left outline-hidden hover:bg-accent hover:text-accent-foreground disabled:pointer-events-none disabled:opacity-50"
      disabled={disabled}
      onClick={() => onClick?.()}
    >
      {children}
    </button>
  );
}
