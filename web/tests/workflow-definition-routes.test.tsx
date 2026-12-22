/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import '@/i18n';
import { DefinitionGraph } from '@/pages/WorkflowPage';
import type { GraphEdgeVm, GraphVm } from '@/types';

vi.mock('@/components/GraphView', () => ({ GraphView: ({ graph, onEdgeSelect }: { graph: GraphVm; onEdgeSelect: (edge: GraphEdgeVm) => void }) => (
  <>{graph.edges.map(e => <button key={e.from} data-edge={e.from} onClick={() => onEdgeSelect(e)}>{e.from}</button>)}</>
) }));

it('resolves a drawn group exit to its own condition and the configured restart entry', async () => {
  const host = document.createElement('div'); document.body.append(host);
  const root = createRoot(host);
  const graph: GraphVm = { nodes: [], groups: [], edges: [
    { from: '$join:checks', to: '$new-round', label: 'failure', definitionSource: 'checks' },
    { from: 'report', to: 'checks', label: 'failure', definitionSource: 'report' },
  ] };
  const definition = JSON.stringify({version:'0.1',id:'order',entry:'checks',control:{max_attempts:2},nodes:[
    {id:'checks',type:'parallel-group',branches:[{id:'q',stages:['quantity']},{id:'d',stages:['date']}],maxParallel:2},
    {id:'report',type:'worker',success_condition:{path:'result.ready',equals:true}},
  ],edges:[{from:'checks',to:'$new-round',on:'failure',new_round_entry:'$entry'}, {from:'report',to:'checks',on:'failure'}]});
  const detail = () => host.querySelector('[data-workflow-route-detail]')?.textContent;
  try {
    await act(async () => root.render(<DefinitionGraph graph={graph} definition={definition} />));
    await act(async () => host.querySelector<HTMLButtonElement>('[data-edge="$join:checks"]')!.click());
    expect(detail()).toContain('checks'); expect(detail()).not.toContain('$join'); expect(detail()).toContain('汇合');
    await act(async () => host.querySelector<HTMLButtonElement>('[data-edge="report"]')!.click());
    expect(detail()).toContain('quantity / date'); expect(detail()).toContain('result.ready');
  } finally { await act(async () => root.unmount()); host.remove(); }
});
