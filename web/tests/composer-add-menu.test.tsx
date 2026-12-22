/** @vitest-environment jsdom */
import { act, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ComposerAddMenu } from '@/components/conversation/ComposerAddMenu';
import { ComposerRoleChip } from '@/components/conversation/ComposerRoleChip';
import type { ComposerConnectionBinding, ConnectionLabel } from '@/components/conversation/ComposerConnectionMenu';
import { useComposerConnectionContext } from '@/components/conversation/ComposerConnectionContext';
import { ComposerContextArea } from '@/components/shared/ComposerContextArea';
import { TooltipProvider } from '@/components/ui/tooltip';
import { useSlashCommandController } from '@/hooks/useSlashCommandController';
import { changeCandidate, useConnectionCandidates } from '@/lib/connection-candidates';
import { inlineSkill } from '@/lib/inline-skill';
import { createServerConnection, listTerminalSessions, openRemoteTerminal, subscribeTerminalEvents, listServerConnections, listWorkspaceDirectory, searchWorkspaceFiles } from '@/api';
import type { ServerConnectionVm } from '@/types';
import type { SlashCatalogItem } from '@/lib/slash-command';

vi.mock('react-i18next', () => ({ useTranslation: () => ({ t: (key: string, args?: { name?: string }) => args?.name ? `${key}: ${args.name}` : key }) }));
vi.mock('@/api', () => ({ listTerminalSessions: vi.fn(), openRemoteTerminal: vi.fn(), subscribeTerminalEvents: vi.fn(), createServerConnection: vi.fn(), listServerConnections: vi.fn(), listWorkspaceDirectory: vi.fn(), searchWorkspaceFiles: vi.fn() }));
let root: Root;
const textareaRef: { current: HTMLTextAreaElement | null } = { current: null };
const server = { id: 'connection-a', name: 'Remote', host: 'server', port: 22, username: 'ops', env: 'prod',
  keyPath: 'private-key-path', authMethod: 'publicKey', jumpRef: null } as ServerConnectionVm;
const origin = { projectId: 'project', taskId: 'task', runId: 'run' };
const live = { sessionId: 'ssh', status: 'Connected', kind: 'remote',
  conversation: { projectId: 'project', connection: server } } as const;
const role: SlashCatalogItem = { id: 'reviewer', name: 'review', kind: 'role', description: '质量审查' };
const skill: SlashCatalogItem = { id: 'build', name: 'build', kind: 'skill', description: 'Build artifacts' };
const onChoose = vi.fn();
const onFile = vi.fn();
const onManage = vi.fn();
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  root = createRoot(document.body.appendChild(document.createElement('div')));
  textareaRef.current = document.body.appendChild(document.createElement('textarea'));
  vi.mocked(listServerConnections).mockResolvedValue([server]);
  vi.mocked(subscribeTerminalEvents).mockResolvedValue(vi.fn());
  vi.mocked(listTerminalSessions).mockResolvedValue([live, { ...live, sessionId: 'other', origin }]);
});
afterEach(async () => { await act(async () => root.unmount()); document.body.replaceChildren(); vi.useRealTimers(); vi.clearAllMocks(); vi.unstubAllGlobals(); });
async function render(binding: ComposerConnectionBinding = { kind: 'draft', projectId: 'project', selected: null, onSelect: vi.fn() }, docked = false) {
  await act(async () => root.render(<TooltipProvider><ComposerAddMenu docked={docked} textareaRef={textareaRef} disabled={false} root={{ projectId: 'project', workspacePath: null }}
    groups={[{ id: 'roles', heading: '', items: [role] }, { id: 'skills', heading: '', items: [skill] }]}
    onChoose={onChoose} onFile={onFile} onManage={onManage} connection={binding} /></TooltipProvider>));
}
function find(text: string) { return [...document.querySelectorAll<HTMLElement>('[role^="menuitem"]')].find(el => el.textContent?.includes(text))!; }
async function key(el: HTMLElement, key: string) { await act(async () => { el.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true })); }); }
async function open(sub: string) {
  await key(document.querySelector('button')!, 'ArrowDown');
  expect(listServerConnections).not.toHaveBeenCalled();
  expect(listWorkspaceDirectory).not.toHaveBeenCalled();
  await key(find(sub), 'ArrowRight');
}
async function search(value: string) {
  const input = document.querySelector<HTMLInputElement>('input[type="search"]')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  return input;
}
it.each([false, true])('uses the correct space for each submenu (docked=%s)', async docked => {
  vi.mocked(listWorkspaceDirectory).mockResolvedValue([]);
  for (const sub of ['acp.mentionRoles', 'acp.addWorkspaceFile', 'acp.addSkill', 'connections.reference.attach']) {
    await render(undefined, docked);
    await key(document.querySelector('button')!, 'ArrowDown');
    await key(find(sub), 'ArrowRight');
    const menu = document.querySelector<HTMLElement>('[data-slot="dropdown-menu-sub-content-positioner"]')!;
    expect(menu.dataset.align).toBe(docked ? 'end' : 'start');
    expect(Boolean(menu.style.getPropertyValue('--composer-submenu-room'))).toBe(!docked);
    await key(document.activeElement as HTMLElement, 'Escape');
  }
});
it('omits the attach action when a run can only remove existing connections', async () => {
  await render({ kind: 'run', origin, connections: [], onRemove: vi.fn() }, true);
  await key(document.querySelector('button')!, 'ArrowDown');
  expect(find('acp.addSkill')).toBeDefined();
  expect(find('connections.reference.attach')).toBeUndefined();
  expect(listServerConnections).not.toHaveBeenCalled();
});
it('updates open connection choices and jump labels after local writes and remote invalidation', async () => {
  const gateway = { ...server, id: 'gateway', name: 'Old gateway' };
  const target = { ...server, jumpRef: gateway.id, jumpLabel: gateway.name };
  const refreshed = { ...target, name: 'Refreshed remote' };
  vi.mocked(listServerConnections).mockResolvedValueOnce([gateway, target]).mockResolvedValueOnce([refreshed]);
  function JumpLabel() {
    const connections = useConnectionCandidates(true, false);
    return <output>{connections.find(row => row.id === target.id)?.jumpLabel}</output>;
  }
  const peer = new BroadcastChannel('maling:connections');
  try {
    await act(async () => root.render(<TooltipProvider>
      <ComposerAddMenu groups={[]} root={null} disabled={false} textareaRef={textareaRef}
        onChoose={onChoose} onFile={onFile} connection={{ kind: 'draft', projectId: 'project', selected: null, onSelect: vi.fn() }} />
      <JumpLabel />
    </TooltipProvider>));
    await open('connections.reference.attach');
    expect(find(gateway.name)).toBeDefined();
    expect(document.querySelector('output')?.textContent).toBe(gateway.name);

    await act(async () => changeCandidate(gateway.id, { ...gateway, name: 'Renamed gateway' }));
    expect(find(gateway.name)).toBeUndefined();
    expect(find('Renamed gateway')).toBeDefined();
    expect(document.querySelector('output')?.textContent).toBe('Renamed gateway');
    expect(listServerConnections).toHaveBeenCalledTimes(1);

    await act(async () => {
      peer.postMessage('changed');
      await vi.waitFor(() => expect(listServerConnections).toHaveBeenCalledTimes(2));
    });
    expect(find('Renamed gateway')).toBeUndefined();
    expect(find(refreshed.name)).toBeDefined();
  } finally {
    peer.close();
  }
});
it('does not reclaim focus when a pointer dismisses the menu outside', async () => {
  await render();
  const trigger = document.querySelector('button')!;
  const outside = document.body.appendChild(document.createElement('textarea'));
  await key(trigger, 'ArrowDown');
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)); });
  await act(async () => {
    outside.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 0 }));
    outside.focus();
    outside.dispatchEvent(new MouseEvent('pointerup', { bubbles: true, button: 0 }));
    outside.click();
  });
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)); });
  expect(trigger.getAttribute('aria-expanded')).toBe('false');
  expect(document.activeElement).toBe(outside);
});
it('returns keyboard focus to the trigger after Escape', async () => {
  await render();
  const trigger = document.querySelector('button')!;
  await key(trigger, 'ArrowDown');
  await key(document.activeElement as HTMLElement, 'Escape');
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)); });
  expect(trigger.getAttribute('aria-expanded')).toBe('false');
  expect(document.activeElement).toBe(trigger);
});
it.each([false, true])('hides unavailable categories even with management links (docked=%s)', async docked => {
  const renderMenu = async (items: SlashCatalogItem[]) => act(async () => root.render(
    <TooltipProvider><ComposerAddMenu groups={[{ id: 'skills', heading: '', items: items.filter(item => item.kind === 'skill') }]}
      docked={docked} disabled={false} root={{ projectId: 'p', workspacePath: null }}
      textareaRef={textareaRef} onChoose={onChoose} onManage={onManage} onFile={onFile} /></TooltipProvider>,
  ));
  await renderMenu([]);
  await key(document.querySelector('button')!, 'ArrowDown');
  expect(find('acp.addWorkspaceFile')).toBeDefined();
  expect(find('acp.mentionRoles')).toBeUndefined();
  expect(find('acp.addSkill')).toBeUndefined();
  const native = { ...skill, id: 'compact', name: 'compact', kind: 'command' as const };
  await renderMenu([native]);
  expect(find('acp.addSkill')).toBeUndefined();
  await renderMenu([native, skill]);
  await key(find('acp.addSkill'), 'ArrowRight');
  expect(find(native.name)).toBeUndefined();
  expect(find(skill.name)).toBeDefined();
  expect(find('acp.manageSkills')).toBeDefined();
  await renderMenu([]);
  expect(find('acp.addSkill')).toBeUndefined();
  expect(find(skill.name)).toBeUndefined();
});
it('shows the same wand on the Skill menu and its search results', async () => {
  await render();
  await open('acp.addSkill');
  expect(find('acp.addSkill').querySelector('.lucide-wand-sparkles')).not.toBeNull();
  await search('build');
  expect(find(skill.name).querySelector('.lucide-wand-sparkles')).not.toBeNull();
  expect(find(skill.name).textContent).toContain(skill.description);
});
it('shows the entire role snapshot in the scrollable composer tooltip', async () => {
  const content = '完整角色正文\n'.repeat(100);
  await act(async () => root.render(<TooltipProvider>
    <ComposerRoleChip role={{ profileId: 'test', name: 'Test', content }} onReplace={vi.fn()} onRemove={vi.fn()} />
  </TooltipProvider>));
  await act(async () => document.querySelector<HTMLButtonElement>('[data-composer-role] button:not([aria-label])')!.focus());
  expect(document.querySelector('[role="tooltip"]')?.textContent).toBe(content);
  expect(document.querySelector('[data-slash-role-tooltip]')?.classList.contains('overflow-y-auto')).toBe(true);
});
it('uses the leading role icon for removal and keeps replacement on the name', async () => {
  const onReplace = vi.fn();
  const onRemove = vi.fn();
  const show = async (disabled: boolean) => act(async () => root.render(<TooltipProvider>
    <ComposerRoleChip role={{ profileId: 'test', name: 'Test', content: 'Test' }}
      disabled={disabled} onReplace={onReplace} onRemove={onRemove} />
  </TooltipProvider>));
  await show(false);
  const [remove, replace] = document.querySelectorAll<HTMLButtonElement>('[data-composer-role] button');
  expect(remove.getAttribute('aria-label')).toBe('common.remove: Test');
  expect(remove.querySelector('img')).not.toBeNull();
  expect(remove.querySelector('.lucide-x')).not.toBeNull();
  expect(replace.textContent).toBe('Test');
  await act(async () => remove.click());
  expect(onRemove).toHaveBeenCalledTimes(1);
  expect(onReplace).not.toHaveBeenCalled();
  await show(true);
  await act(async () => { remove.click(); replace.click(); });
  expect(onRemove).toHaveBeenCalledTimes(1);
  expect(onReplace).not.toHaveBeenCalled();
});
it('opens the role search directly from the existing role chip', async () => {
  const picker = { current: null as { open: () => void } | null };
  await act(async () => root.render(<TooltipProvider><ComposerAddMenu groups={[{ id: 'roles', heading: '', items: [role] }]}
    root={null} disabled={false} textareaRef={textareaRef} rolePickerRef={picker} onChoose={onChoose} onFile={onFile}/>
    <ComposerRoleChip role={{profileId:'test', name:'Test', content:'Test'}} onReplace={() => picker.current!.open()} onRemove={vi.fn()}/>
  </TooltipProvider>));
  expect(document.querySelector('[data-composer-role] img')?.getAttribute('src')).toMatch(/\/logo\.svg$/);
  await act(async () => document.querySelector<HTMLButtonElement>('[data-composer-role] button:not([aria-label])')!.click());
  expect(document.querySelector('[role=menu] [type=search]')).not.toBeNull();
  expect(find(role.name).querySelector('img')).toBeNull();
  expect(document.querySelector('[data-role-avatar]')).toBeNull();
  await key(await search('审查'), 'Enter');
  expect(onChoose).toHaveBeenCalledExactlyOnceWith(role);
});
it.each([false, true])('inserts one skill immediately per menu opening at the caret (docked=%s)', async docked => {
  const plan = { ...skill, name: 'test-plan', id: 'test-plan' };
  const groups = [{ id: 'skills' as const, heading: '', items: [skill, plan] }];
  function Draft() {
    const [input, setInput] = useState('beforeafter');
    const slash = useSlashCommandController({ input, groups, textareaRef, onInputChange: setInput });
    return <>
      <textarea ref={textareaRef} value={input} onChange={event => setInput(event.target.value)} />
      <ComposerAddMenu groups={groups} root={null} docked={docked} disabled={false} textareaRef={textareaRef}
        onChoose={item => slash.selectCatalogItem(item, input)} onFile={onFile} />
    </>;
  }
  await act(async () => root.render(<TooltipProvider><Draft /></TooltipProvider>));
  const textarea = textareaRef.current!;
  textarea.setSelectionRange(6, 6);
  const checkInserted = (prefix: string) => {
    expect(textarea.value).toBe(`${prefix}after`);
    expect(document.querySelector('[role=menu]')).toBeNull();
    expect(document.activeElement).toBe(textarea);
    expect([textarea.selectionStart, textarea.selectionEnd]).toEqual([prefix.length, prefix.length]);
  };
  await open('acp.addSkill');
  await act(async () => find(plan.name).click());
  const first = `before${inlineSkill(plan.name)}`;
  checkInserted(first);
  await open('acp.addSkill');
  expect(find('common.confirm')).toBeUndefined();
  expect(find(skill.name).getAttribute('role')).toBe('menuitem');
  await key(await search(skill.name), 'Enter');
  checkInserted(first + inlineSkill(skill.name));
});
it.each([['acp.mentionRoles', 'workflowEditor.manageProfiles', 'profiles'], ['acp.addSkill', 'acp.manageSkills', 'skills']])(
  'keeps %s management outside the filtered scroll area', async (sub, label, tab) => {
    await render(); await open(sub);
    expect(document.activeElement).toBe(document.querySelector('input[type="search"]'));
    await search('missing');
    const action = find(label);
    expect(action).toBeDefined();
    const list = action.closest('[role="menu"]')!.querySelector('.overflow-y-auto')!;
    expect(list.contains(find('common.noResults'))).toBe(true);
    expect(list.contains(action)).toBe(false);
    await key(document.querySelector('input[type="search"]')!, 'ArrowDown');
    expect(document.activeElement).toBe(action);
    await act(async () => action.click());
    expect(onManage).toHaveBeenCalledExactlyOnceWith({ kind: 'contexts', tab });
  },
);
async function openCreate(binding: ComposerConnectionBinding, available: ServerConnectionVm[] = []) {
  vi.mocked(listServerConnections).mockResolvedValue(available);
  await render(binding);
  await open('connections.reference.attach');
  expect(find('acp.mentionRoles').textContent).toBe('acp.mentionRoles');
  expect(find('acp.addSkill').textContent).toBe('acp.addSkill');
  if (!available.length) expect(find('connections.management.empty')).toBeDefined();
  await search('missing');
  await act(async () => find('connections.management.create').click());
  expect(document.querySelector('[role="dialog"]')).not.toBeNull();
  expect(document.querySelector('[data-connection-form-fields]')!.contains(document.querySelector('#connection-host'))).toBe(true);
  expect(document.querySelector('[data-connection-form-fields]')!.contains(dialogButton('connections.dialog.save'))).toBe(false);
  expect(onManage).not.toHaveBeenCalled();
  expect(listServerConnections).toHaveBeenCalledTimes(1);
}
function dialogButton(label: string) {
  return [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button, [role="alertdialog"] button')]
    .find(el => el.textContent === label)!;
}
async function fillConnection() {
  await act(async () => {
    for (const [id, value] of [['connection-name', 'Example'], ['connection-host', 'example.invalid'], ['connection-username', 'demo']]) {
      const el = document.getElementById(id)!;
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(el, value);
      el.dispatchEvent(new Event('input', { bubbles: true }));
    }
  });
}
it('cancels inline creation without changing the current draft selection', async () => {
  const onSelect = vi.fn();
  await openCreate({ kind: 'draft', projectId: 'project', selected: { id: 'previous', name: 'Previous' }, onSelect });
  expect(dialogButton('connections.dialog.save').disabled).toBe(true);
  await act(async () => dialogButton('connections.dialog.cancel').click());
  expect(document.querySelector('[role="dialog"]')).toBeNull();
  expect(onSelect).not.toHaveBeenCalled();
  expect(createServerConnection).not.toHaveBeenCalled();
});
it('keeps failed input and offers the saved draft connection without selecting it', async () => {
  const onSelect = vi.fn();
  vi.mocked(createServerConnection).mockRejectedValueOnce(new Error()).mockResolvedValueOnce(server);
  const previous = { ...server, id: 'previous', name: 'Existing selection' };
  await openCreate({ kind: 'draft', projectId: 'project', selected: previous, onSelect }, [previous]); await fillConnection();
  await act(async () => dialogButton('connections.dialog.save').click());
  expect(document.querySelector('[role=alert]')).not.toBeNull();
  expect((document.querySelector('#connection-name') as HTMLInputElement).value).toBe('Example');
  expect(onSelect).not.toHaveBeenCalled();
  await act(async () => dialogButton('connections.dialog.save').click());
  expect(createServerConnection).toHaveBeenLastCalledWith(expect.objectContaining({ name: 'Example', host: 'example.invalid', username: 'demo', port: 22, secret: null }));
  expect(onSelect).not.toHaveBeenCalled();
  expect(document.querySelector('[role=dialog]')).toBeNull();
  expect(document.querySelector('[role=status]')?.textContent).toContain(`acp.connectionSaved: ${server.name}`);
  expect(document.querySelector('[data-composer-saved-list]')?.contains(find(server.name))).toBe(true);
  expect((document.querySelector('input[type=search]') as HTMLInputElement).value).toBe('');
  expect(document.querySelector('[role=menuitemcheckbox]')).toBe(find(server.name));
  expect(find(previous.name).getAttribute('aria-checked')).toBe('true');
  expect(listServerConnections).toHaveBeenCalledTimes(1);
  expect(find(server.name).getAttribute('aria-checked')).toBe('false');
  await act(async () => find(server.name).click());
  expect(onSelect).toHaveBeenCalledExactlyOnceWith({ id: server.id, name: server.name });
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)); });
  expect(document.activeElement).toBe(textareaRef.current);
});
it('blocks duplicate saves and attaches to a run only after explicit selection', async () => {
  const attach = vi.fn().mockResolvedValue(undefined);
  let finish!: (value: ServerConnectionVm) => void;
  vi.mocked(createServerConnection).mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
  await openCreate({ kind: 'run', origin, connections: [], onAttach: attach }); await fillConnection();
  const save = dialogButton('connections.dialog.save');
  await act(async () => { save.click(); save.click(); });
  expect(save.disabled).toBe(true);
  await act(async () => finish(server));
  expect(attach).not.toHaveBeenCalled();
  expect(find(server.name).getAttribute('aria-checked')).toBe('false');
  await act(async () => find(server.name).click());
  expect(attach).toHaveBeenCalledExactlyOnceWith(server.id);
  expect(createServerConnection).toHaveBeenCalledTimes(1);
  expect(document.querySelector('[role=alertdialog]')).toBeNull();
});
it('notifies the composer of a saved connection independently of the closed menu', async () => {
  const onSaved = vi.fn();
  const onSelect = vi.fn();
  vi.mocked(createServerConnection).mockResolvedValueOnce(server);
  await act(async () => root.render(<TooltipProvider><ComposerAddMenu textareaRef={textareaRef} groups={[]} root={null}
    disabled={false} onChoose={onChoose} onFile={onFile} onConnectionSaved={onSaved}
    connection={{ kind: 'draft', projectId: 'project', selected: null, onSelect }} /></TooltipProvider>));
  await open('connections.reference.attach');
  await act(async () => find('connections.management.create').click());
  await fillConnection();
  await act(async () => dialogButton('connections.dialog.save').click());
  await key(document.activeElement as HTMLElement, 'Escape');
  expect(document.querySelector('[role=menu]')).toBeNull();
  expect(onSaved).toHaveBeenCalledExactlyOnceWith({ id: server.id, name: server.name });
  expect(onSelect).not.toHaveBeenCalled();
});
it('replaces the visible save receipt with a removable named chip only after selection', async () => {
  function Draft() {
    const [selected, onSelect] = useState<ConnectionLabel | null>(null);
    const binding = { kind: 'draft', projectId: 'project', selected, onSelect } as const;
    const context = useComposerConnectionContext('project', binding, false);
    return <><ComposerAddMenu textareaRef={textareaRef} groups={[]} root={null} disabled={false} onChoose={onChoose} onFile={onFile}
      connection={binding} onConnectionSaved={context.onSaved} />
      <ComposerContextArea connectionContext={context.content} attachments={[]} onRemoveAttachment={vi.fn()} onPreviewAttachment={vi.fn()} /></>;
  }
  vi.mocked(createServerConnection).mockResolvedValueOnce(server);
  await act(async () => root.render(<TooltipProvider><Draft /></TooltipProvider>));
  await open('connections.reference.attach');
  await act(async () => find('connections.management.create').click());
  await fillConnection();
  await act(async () => dialogButton('connections.dialog.save').click());
  await key(document.activeElement as HTMLElement, 'Escape');
  const area = () => document.querySelector('[data-composer-context-area]');
  expect(area()?.querySelector('[role=status]')?.textContent).toContain(server.name);
  expect(area()?.querySelector('[data-composer-connection-chip]')).toBeNull();
  const addMenuTrigger = document.querySelector<HTMLButtonElement>('button[aria-label="acp.addMenu"]')!;
  await act(async () => {
    await vi.waitFor(() => {
      expect(addMenuTrigger.getAttribute('aria-expanded')).toBe('false');
      expect(document.activeElement).toBe(addMenuTrigger);
    });
  });
  await key(addMenuTrigger, 'ArrowDown');
  const connectionEntry = find('connections.reference.attach');
  expect(connectionEntry).toBeDefined();
  expect(connectionEntry.querySelector('.lucide-plug')).not.toBeNull();
  await key(connectionEntry, 'ArrowRight');
  await act(async () => find(server.name).click());
  expect(area()?.querySelector('[role=status]')).toBeNull();
  const chip = area()?.querySelector('[data-composer-connection-chip]')!;
  expect(chip.querySelector('.lucide-plug')).not.toBeNull();
  expect(chip.textContent).toBe(server.name);
  await act(async () => {
    await vi.waitFor(() => expect(document.activeElement).toBe(textareaRef.current));
  });
  await act(async () => chip.querySelector('button')!.click());
  expect(area()).toBeNull();
});
it.each([['acp.mentionRoles', '审查', role], ['acp.addSkill', 'ARTIFACT', skill]] as const)(
  'filters %s by description and selects the matching identity with Enter', async (sub, query, expected) => {
    vi.useFakeTimers({ toFake: ['requestAnimationFrame', 'cancelAnimationFrame'] });
    await render(); await open(sub); await search('missing');
    expect(find('common.noResults')).toBeDefined();
    expect(find(expected.name)).toBeUndefined();
    const input = await search(query);
    await key(input, 'ArrowDown');
    await act(async () => vi.advanceTimersToNextFrame());
    expect(document.activeElement).toBe(find(expected.name));
    await key(find(expected.name), 'ArrowUp'); expect(document.activeElement).toBe(input);
    await key(input, 'Enter'); expect(onChoose).toHaveBeenCalledExactlyOnceWith(expected);
  },
);
it('filters connections by account and host without reloading or searching private fields', async () => {
  const onSelect = vi.fn();
  await render({ kind: 'draft', projectId: 'project', selected: null, onSelect }); await open('connections.reference.attach');
  await search('private-key-path'); expect(find('Remote')).toBeUndefined();
  await search('OPS@SERVER'); expect(find('Remote')).toBeDefined();
  await key(await search('server:22'), 'Enter');
  expect(onSelect).toHaveBeenCalledExactlyOnceWith({ id: server.id, name: server.name });
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)); });
  expect(document.activeElement).toBe(textareaRef.current);
  expect(listServerConnections).toHaveBeenCalledTimes(1);
});
it('searches the workspace once for the latest query and selects a nested file by path', async () => {
  const entry = { name: 'plan.md', relativePath: 'docs/plan.md', canonicalPath: '/project/docs/plan.md', kind: 'file' as const,
    byteLength: 24, modifiedAtNs: null, hasChildren: false };
  vi.mocked(listWorkspaceDirectory).mockResolvedValue([]);
  const other = { ...entry, relativePath: 'archive/plan.md', canonicalPath: '/project/archive/plan.md' };
  vi.mocked(searchWorkspaceFiles).mockResolvedValue({ entries: [other, entry], requestId: 'search', truncated: false });
  await render(); await open('acp.addWorkspaceFile'); await search('p'); await search('plan');
  expect(searchWorkspaceFiles).not.toHaveBeenCalled();
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 200)); });
  expect(searchWorkspaceFiles).toHaveBeenCalledExactlyOnceWith({ projectId: 'project', workspacePath: null }, 'plan', expect.any(String), 20);
  expect(find('archive/plan.md')).toBeDefined();
  await act(async () => find('docs/plan.md').click());
  expect(onFile).toHaveBeenCalledExactlyOnceWith(entry);
});
it('returns to the browsed directory when a workspace search is cleared', async () => {
  const dir = { name: 'src', relativePath: 'src', canonicalPath: '/project/src', kind: 'directory' as const,
    byteLength: null, modifiedAtNs: null, hasChildren: true };
  vi.mocked(listWorkspaceDirectory).mockImplementation(async (_, path) => path === '' ? [dir] : []);
  await render(); await open('acp.addWorkspaceFile');
  await act(async () => find('src').click());
  await search('elsewhere'); await search('');
  expect(listWorkspaceDirectory).toHaveBeenLastCalledWith({ projectId: 'project', workspacePath: null }, 'src');
  expect(find('src')).toBeDefined();
  expect(searchWorkspaceFiles).not.toHaveBeenCalled();
});
it.each([['acp.mentionRoles', role], ['acp.addSkill', skill]] as const)('selects a catalog identity from %s', async (sub, item) => {
  await render(); await open(sub);
  await act(async () => find(item.name).click());
  expect(onChoose).toHaveBeenCalledExactlyOnceWith(item);
});
it('references the selected workspace file without invoking the attachment picker', async () => {
  const entry = { name: 'note.md', relativePath: 'note.md', canonicalPath: '/project/note.md', kind: 'file' as const,
    byteLength: 24, modifiedAtNs: null, hasChildren: false };
  vi.mocked(listWorkspaceDirectory).mockResolvedValue([entry]);
  await render(); await open('acp.addWorkspaceFile');
  expect(listWorkspaceDirectory).toHaveBeenCalledExactlyOnceWith({ projectId: 'project', workspacePath: null }, '');
  await act(async () => find('note.md').click());
  expect(onFile).toHaveBeenCalledExactlyOnceWith(entry);
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)); });
  expect(document.activeElement).toBe(textareaRef.current);
});
it('requires a new shell after the gateway port changes under the same ID', async () => {
  const onSelect = vi.fn();
  const gateway = { ...server, id: 'gw', name: 'Gateway', host: 'bastion', port: 2222 };
  const target = { ...server, jumpRef: gateway.id };
  const old = { ...target, jumpRoute: { host: gateway.host, port: 22, username: gateway.username, authMethod: gateway.authMethod } };
  vi.mocked(listServerConnections).mockResolvedValue([target, gateway]);
  vi.mocked(listTerminalSessions).mockResolvedValue([{ ...live, conversation: { projectId: 'project', connection: old } }]);
  vi.mocked(openRemoteTerminal).mockResolvedValue({ ...live, status: 'Connecting' });
  await render({ kind: 'draft', projectId: 'project', selected: null, onSelect });
  await open('connections.reference.attach');
  expect(find('Remote').textContent).not.toContain('connections.reference.connected');
  await act(async () => find('Remote').click());
  expect(onSelect).not.toHaveBeenCalled();
  expect(openRemoteTerminal).toHaveBeenCalledOnce();
  const fresh = { ...old, jumpRoute: { ...old.jumpRoute, port: gateway.port } };
  vi.mocked(listTerminalSessions).mockResolvedValue([{ ...live, conversation: { projectId: 'project', connection: fresh } }]);
  await act(async () => vi.mocked(subscribeTerminalEvents).mock.lastCall![0]({ event: 'connected', sessionId: 'ssh' }));
  expect(find('Remote').textContent).toContain('connections.reference.connected');
});

it('does not attach an offline connection until its own authenticated shell is ready', async () => {
  const onSelect = vi.fn();
  const sessions = vi.mocked(listTerminalSessions);
  sessions.mockResolvedValue([{ ...live, origin }, { ...live, conversation: undefined },
    { ...live, conversation: { ...live.conversation, projectId: 'other' } },
    { ...live, conversation: { ...live.conversation, connection: { ...server, host: 'changed' } } }]);
  vi.mocked(openRemoteTerminal).mockResolvedValue({ ...live, status: 'Connecting' });
  await render({ kind: 'draft', projectId: 'project', selected: null, onSelect }); await open('connections.reference.attach');
  const emit = vi.mocked(subscribeTerminalEvents).mock.lastCall![0];
  sessions.mockResolvedValue([{ ...live, status: 'Connecting' }]);
  await act(async () => { find('Remote').click(); find('Remote').click(); });
  expect(onSelect).not.toHaveBeenCalled();
  expect(openRemoteTerminal).toHaveBeenCalledExactlyOnceWith(server.id, { kind: 'draft', projectId: 'project' });
  expect(find('Remote').getAttribute('aria-disabled')).toBe('true');
  sessions.mockResolvedValue([{ ...live, status: 'AwaitingAuth' }]);
  await act(async () => emit({ event: 'authPrompt', sessionId: 'ssh', prompts: [] }));
  expect(find('Remote').textContent).toContain('terminal.awaitingAuth');
  sessions.mockResolvedValue([live]);
  await act(async () => emit({ event: 'connected', sessionId: 'ssh' }));
  expect(find('Remote').textContent).toContain('connections.reference.connected');
  expect(onSelect).not.toHaveBeenCalled();
  await act(async () => find('Remote').click());
  expect(onSelect).toHaveBeenCalledExactlyOnceWith({ id: server.id, name: server.name });
});
it('reconnects a bound shell without rebinding and reports failure before the first snapshot', async () => {
  const onAttach = vi.fn(), onRemove = vi.fn();
  await render({ kind: 'run', origin, connections: [server], onAttach, onRemove });
  await open('connections.reference.attach');
  const emit = vi.mocked(subscribeTerminalEvents).mock.lastCall![0];
  vi.mocked(listTerminalSessions).mockResolvedValue([]);
  await act(async () => emit({ event: 'exited', sessionId: 'other', exitCode: 0, status: 'Closed' }));
  expect(find('Remote').textContent).toContain('connections.recent.reconnect');
  vi.mocked(openRemoteTerminal).mockImplementationOnce(async () => {
    emit({ event: 'failed', sessionId: 'new', code: 'terminal.ssh-auth-failed', params: {} });
    return { ...live, origin, sessionId: 'new', status: 'Connecting' };
  });
  await act(async () => find('Remote').click());
  expect(find('Remote').textContent).toContain('terminal.failed.authFailed');
  expect(find('Remote').getAttribute('aria-checked')).toBe('true');
  vi.mocked(openRemoteTerminal).mockResolvedValueOnce({ ...live, origin });
  vi.mocked(listTerminalSessions).mockResolvedValue([{ ...live, origin }]);
  await act(async () => find('Remote').click());
  expect(find('Remote').textContent).toContain('connections.reference.connected');
  expect(openRemoteTerminal).toHaveBeenLastCalledWith(server.id, { kind: 'run', origin });
  expect(onAttach).not.toHaveBeenCalled();
  expect(onRemove).not.toHaveBeenCalled();
});
it.each([false, true])('toggles the pre-first-turn draft selection (bound=%s)', async selected => {
  const onSelect = vi.fn();
  await render({ kind: 'draft', projectId: 'project', selected: selected ? server : null, onSelect }); await open('connections.reference.attach');
  expect(listServerConnections).toHaveBeenCalledTimes(1);
  await act(async () => find('Remote').click());
  expect(onSelect).toHaveBeenCalledExactlyOnceWith(selected ? null : { id: server.id, name: server.name });
});
it.each([false, true])('uses the run binding and reports a failed mutation (bound=%s)', async bound => {
  const mutate = vi.fn().mockRejectedValue(new Error());
  await render({ kind: 'run', origin, connections: bound ? [server] : [], onRemove: mutate, onAttach: mutate }); await open('connections.reference.attach');
  expect(document.body.textContent).not.toContain('private-key-path');
  expect(find('Remote').getAttribute('aria-checked')).toBe(String(bound));
  await act(async () => find('Remote').click());
  expect(mutate).toHaveBeenCalledExactlyOnceWith(server.id);
  expect(document.querySelector('[role="alert"]')?.textContent).toBe(bound ? 'connections.reference.removeFailed' : 'connections.reference.attachFailed');
});
