// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { act } from 'react';

it('unregisters destroyed windows before notification without owning the terminal process', () => {
  const rust = readFileSync(resolve(__dirname, '../../src-tauri/src/detached_window/terminal.rs'), 'utf8');
  const hook = rust.slice(rust.indexOf('window.on_window_event'), rust.indexOf('Ok(DetachedWindowVm { label })', rust.indexOf('window.on_window_event')));
  expect(hook).not.toContain('close_terminal_state');
  expect(hook).toMatch(/WindowEvent::Destroyed[\s\S]*remove\([\s\S]*emit_to\(/);
  expect(hook).not.toContain('WindowEvent::CloseRequested');
});
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { TooltipProvider } from '@/components/ui/tooltip';
import { DetachedApp } from '@/components/terminal/DetachedApp';
import { closeDetachedWindow, closeTerminalSession } from '@/api';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

vi.mock('@/api', () => ({
  getAppBootstrap: async () => ({ preferences: { language: 'en' }, appInfo: { remoteConnectionsEnabled: true } }),
  listServerConnections: async () => [], listRecentConnections: async () => [],
  listTerminalSessions: async () => [{ sessionId: 'one', kind: 'local', cwd: 'D:/repo', label: 'CMD' }],
  closeDetachedWindow: vi.fn().mockResolvedValue(undefined), closeTerminalSession: vi.fn().mockResolvedValue(undefined),
}));
vi.mock('@/i18n', () => ({ loadI18nLanguage: async () => 'en' }));
it('shows a single connections title with create, refresh and return controls', async () => {
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  try {
    await act(async () => root.render(<TooltipProvider><DetachedApp kind="connections" sessionId={null} /></TooltipProvider>));
    expect(host.querySelectorAll('header h1')).toHaveLength(1);
    expect(host.querySelector('header h1')?.textContent).toBe('connections.management.title');
    expect(host.textContent).toContain('connections.management.create');
    expect(host.querySelector('[aria-label="connections.management.refresh"]')).not.toBeNull();
    expect(host.querySelectorAll('[data-window-action]')).toHaveLength(1);
    expect(host.querySelector('[data-window-action="return"]')).not.toBeNull();
  } finally { await act(async () => root.unmount()); host.remove(); }
});
vi.mock('@/components/terminal/TerminalView', () => ({ TerminalView: () => <div data-session /> }));
vi.mock('react-i18next', () => ({ useTranslation: () => ({ t: (key: string) => key }) }));

it('renders one terminal header and separates docking from confirmed termination', async () => {
  const host = document.body.appendChild(document.createElement('div'));
  const root = createRoot(host);
  const click = async (selector: string) => act(async () => document.querySelector<HTMLElement>(selector)!.click());
  try {
    await act(async () => root.render(<TooltipProvider><DetachedApp kind="terminal" sessionId="one" /></TooltipProvider>));
    expect(host.querySelectorAll('[data-detached-titlebar], [data-detached-terminal-titlebar]')).toHaveLength(1);
    expect(host.querySelector('[data-detached-titlebar]')?.textContent).toContain('CMD');
    await click('[data-window-action="return"]');
    expect(closeDetachedWindow).toHaveBeenCalledTimes(1);
    expect(closeTerminalSession).not.toHaveBeenCalled();
    const prompt = async () => {
      await act(async () => { host.querySelector('[data-terminal-actions]')!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })); });
      await click('[role="menuitem"]');
      expect(document.querySelector('[role="alertdialog"]')?.textContent).toContain('CMD');
    };
    await prompt();
    await click('[data-slot="alert-dialog-cancel"]');
    expect(closeTerminalSession).not.toHaveBeenCalled();
    await prompt();
    await click('[data-slot="alert-dialog-action"]');
    expect(closeTerminalSession).toHaveBeenCalledExactlyOnceWith('one');
    expect(closeDetachedWindow).toHaveBeenCalledTimes(2);
  } finally { await act(async () => root.unmount()); host.remove(); }
});
