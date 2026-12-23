import { describe, expect, it } from 'vitest';
import ELK from 'elkjs/lib/elk.bundled.js';
import { layoutWorkflowGraph, runtimeEdgeId, runtimeGraphLayoutSpec, workflowLayoutKey } from '@/components/workflowGraph';
import type { GraphVm } from '@/types';

// Same wire shape/order as a fixed-group round: definitions, passive markers and branch headers.
const node = (id: string, nodeType: string, sequence?: number): GraphVm['nodes'][number] => ({
  id, label: id, nodeType, sequence, current: false, artifactCount: 0, attachmentCount: 0,
  runtimeDisplay: { code: 'pending', tone: 'neutral', icon: 'dot', resumable: false, terminal: false, blockingError: false },
});
const edge = (from: string, to: string, label = 'success', definitionSource?: string) => ({ from, to, label, definitionSource });
const graph: GraphVm = {
  nodes: [node('checks', 'parallel-group', 1), node('prepare', 'worker'), node('quantity', 'worker'), node('date', 'worker'), node('report', 'worker', 2),
    node('$end', 'end'), node('$start', 'start'), node('$join', 'parallel-join'), node('$q', 'parallel-branch'), node('$d', 'parallel-branch')],
  edges: [edge('$join', '$end', 'failure', 'checks'), edge('quantity', 'prepare', 'failure', 'quantity'), edge('report', 'report', 'failure', 'report'),
    edge('$join', 'report', 'success', 'checks'), edge('report', '$end', 'success', 'report'), edge('$start', 'checks'),
    edge('checks', '$q'), edge('$q', 'prepare'), edge('prepare', 'quantity'), edge('quantity', '$join'), edge('checks', '$d'), edge('$d', 'date'), edge('date', '$join')], groups: [],
};
const elk = new ELK();
const identity = (s: string) => s;

describe('fixed parallel round layout', () => {
  it.each(['RIGHT', 'DOWN'] as const)('keeps every successful hop forward and both real failure routes in %s', async direction => {
    const spec = runtimeGraphLayoutSpec(graph, identity, direction);
    const { nodes, edges } = await layoutWorkflowGraph(spec, elk);
    const boxes = [...nodes].map(([id, rect]) => ({ id, ...rect }));
    for (const route of spec.edges) {
      const path = edges.get(route.id)!;
      const target = nodes.get(route.to)!;
      const last = path.points.at(-1)!;
      expect(direction === 'RIGHT' ? last.x : last.y, `entry port for ${route.id}`).toBeCloseTo(direction === 'RIGHT' ? target.x : target.y);
      if (route.labelSize) {
        const { width, height } = route.labelSize;
        boxes.push({ id: route.id, x: path.labelX - width / 2, y: path.labelY - height / 2, width, height });
      }
      for (const [i, b] of path.points.slice(1).entries()) {
        const a = path.points[i];
        for (const [id, n] of nodes) {
          if (id === route.from || id === route.to) continue;
          const crosses = Math.min(a.x, b.x) < n.x + n.width && Math.max(a.x, b.x) > n.x
            && Math.min(a.y, b.y) < n.y + n.height && Math.max(a.y, b.y) > n.y;
          expect(crosses, `${route.id} crosses ${id}`).toBe(false);
        }
      }
    }
    for (const [i, a] of boxes.entries()) for (const b of boxes.slice(i + 1)) {
      expect(a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height,
        `${a.id} overlaps ${b.id}`).toBe(false);
    }
    for (const [i, e] of graph.edges.entries()) {
      expect(edges.has(runtimeEdgeId(e, i)), `${e.from} → ${e.to}`).toBe(true);
      if (e.label !== 'success') continue;
      const from = nodes.get(e.from)!, to = nodes.get(e.to)!;
      const gap = direction === 'RIGHT' ? to.x - from.x - from.width : to.y - from.y - from.height;
      expect(gap, `${e.from} → ${e.to}`).toBeGreaterThan(0);
    }
    const rank = (id: string) => direction === 'RIGHT' ? nodes.get(id)!.x : nodes.get(id)!.y;
    expect(rank('$q'), 'both branch headers start together').toBeCloseTo(rank('$d'));
    expect(rank('prepare'), 'both branch entries are ready after the fork').toBeCloseTo(rank('date'));
    const cross = (id: string) => direction === 'RIGHT' ? nodes.get(id)!.y : nodes.get(id)!.x;
    // The two branch lanes must not cross over midway through the group.
    expect(Math.sign(cross('$q') - cross('$d'))).toBe(Math.sign(cross('prepare') - cross('date')));
  });
  it.each(['RIGHT', 'DOWN'] as const)('routes an explicit group re-entry to the fork rather than ranking it as a forward step in %s', async direction => {
    const reentry = {...graph, edges: graph.edges.map(e => e.from === 'report' && e.label === 'failure' ? {...e, to: 'checks'} : e)};
    const spec = runtimeGraphLayoutSpec(reentry, identity, direction);
    const layout = await layoutWorkflowGraph(spec, elk);
    const retry = spec.edges.find(e => e.from === 'report' && e.outcome === 'failure')!;
    expect(retry.to).toBe('checks');
    const route = layout.edges.get(retry.id)!;
    const axis = direction === 'RIGHT' ? 'x' : 'y';
    expect(route.points[0][axis]).toBeGreaterThan(route.points.at(-1)![axis]);
    for (const e of spec.edges.filter(e => e.outcome === 'success')) {
      expect(layout.nodes.get(e.to)![axis], e.id).toBeGreaterThan(layout.nodes.get(e.from)![axis]);
    }
  });
  it('reserves badges for declared routes while keeping structural links quiet', () => {
    const extended = { ...graph, nodes: [...graph.nodes, { ...node('inner', 'dynamic-worker'), outerNodeId: 'dynamic' }],
      edges: [...graph.edges, edge('report', 'inner')] };
    const spec = runtimeGraphLayoutSpec(extended, identity);
    expect(spec.edges.filter(e => e.labelSize).map(e => e.id)).toEqual(extended.edges.flatMap((e, i) =>
      e.definitionSource || e.to === 'inner' ? [runtimeEdgeId(e, i)] : []));
  });
  it('does not change the layout request when execution order, attempts or outcomes change', () => {
    const next: GraphVm = {...graph, nodes: [...graph.nodes].reverse().map((n, i) => ({...n, sequence: i, attemptCount: 2, outcome: 'failure'})),
      edges: graph.edges.map(e => ({...e, traversalCount: 2}))};
    expect(workflowLayoutKey(runtimeGraphLayoutSpec(next, identity))).toBe(workflowLayoutKey(runtimeGraphLayoutSpec(graph, identity)));
  });
});
