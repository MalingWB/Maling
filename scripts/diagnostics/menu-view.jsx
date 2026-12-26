import { useMemo, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { useAgentCommands } from '@/hooks/useAgentCommands';
import { useSlashCommandController } from '@/hooks/useSlashCommandController';
import { SlashCommandMenu } from '@/components/conversation/SlashCommandMenu';
import { buildSlashCatalog } from '@/lib/slash-command';

function Composer({ scope }) {
  const [input, setInput] = useState('');
  const text = useRef(null);
  const agent = useAgentCommands('fixture-empty', scope, null, 'fixture');
  const groups = useMemo(() => buildSlashCatalog('Agent', [], agent.commands), [agent.commands]);
  const menu = useSlashCommandController({
    input, groups, agentCommands: agent, contextKey: agent.catalogKey,
    onInputChange: setInput, textareaRef: text,
  });
  return <SlashCommandMenu variant="inline" open={menu.isOpen} groups={menu.filteredGroups}
    activeIndex={menu.activeIndex} onActiveIndexChange={menu.setActiveIndex}
    onDismiss={menu.dismiss} onSelect={menu.selectByIndex}>
    <textarea data-loaded={agent.commands.length} value={input} ref={text}
      onKeyDown={menu.onKeyDown} onChange={event => (menu.onUserInput ?? setInput)(event.target.value)} />
  </SlashCommandMenu>;
}

const root = createRoot(document.querySelector('main'));
const frame = () => new Promise(resolve => requestAnimationFrame(resolve));
const p95 = values => values.toSorted((a, b) => a - b)[Math.ceil(values.length * .95) - 1];
let generation = 0;
window.measureMenu = async (size, rounds = 20) => {
  if (![100, 500, 1000].includes(size) || !Number.isInteger(rounds) || rounds < 1 || rounds > 100)
    throw new Error('Unexpected benchmark dimensions');
  const skills = Array.from({length: size}, (_, i) => ({ name: 'skill-' + i, description: 'Synthetic' }))
    .sort((a,b) => a.name < b.name ? -1 : 1).slice(0,512);
  const acp = [{ name: 'canary', description: 'Synthetic' }];
  const commands = acp.concat(skills).slice(0, 512);
  const rows = '[data-slash-group=agent] [data-slash-index]';
  const samples = [];
  for (let i = 0; i < rounds; i++) {
    const scope = '/fixture/' + ++generation;
    let reads = 0;
    window.readFixture = async (agentType, cwd, projectId, includeSkills = true) => {
      if (cwd !== scope) throw new Error('Stale read');
      reads++;
      return { agentType, projectId: 'fixture', acpCommands: acp, updatedAt: '2026-01-01',
        commands, skillCommands: includeSkills ? skills : [] };
    };
    root.render(<Composer key={scope} scope={scope} />);
    let input;
    const mounted = performance.now();
    do {
      await frame();
      input = document.querySelector('textarea');
      if (performance.now() - mounted > 5000) throw new Error('Initial catalog unavailable');
    } while (!reads || !Number(input?.dataset.loaded));
    if (document.querySelector(rows)) throw new Error('Previous menu still visible');
    input.focus();
    const start = performance.now();
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set.call(input, '/');
    input.dispatchEvent(new InputEvent('input', { bubbles: true, data: '/', inputType: 'insertText' }));
    let first, complete;
    do {
      await frame();
      const items = document.querySelectorAll(rows);
      if (items[0]?.offsetHeight && items[0].textContent.includes('/canary')) {
        first ??= performance.now() - start;
        if (items.length === commands.length && items[items.length - 1].textContent.includes('/skill-')) {
          complete = performance.now() - start;
          break;
        }
      }
    } while (performance.now() - start < 4000);
    if (!complete) throw new Error('Incomplete menu');
    if (reads !== (__VARIANT__ === 'baseline' ? 1 : 2)) throw new Error('Unexpected read count: ' + reads);
    samples.push({first, complete});
  }
  return { build: __VARIANT__, size, rounds, rows: commands.length,
    interactiveP95: p95(samples.map(s => s.first)), completeP95: p95(samples.map(s => s.complete)) };
};
