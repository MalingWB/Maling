/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { TerminalPanel } from '@/components/terminal/TerminalPanel';
import { TooltipProvider } from '@/components/ui/tooltip';
import '@/i18n';

const api = vi.hoisted(() => ({
  openLocalTerminal: vi.fn(),
  listTerminalSessions: vi.fn(),
  pickDirectory: vi.fn(),
}));
vi.mock('@/api', () => ({
  openLocalTerminal: api.openLocalTerminal,
  listTerminalSessions: api.listTerminalSessions,
  pickDirectory: api.pickDirectory,
  closeTerminalSession: vi.fn(async () => undefined),
  createServerConnection: vi.fn(),
  openRemoteTerminal: vi.fn(),
  provideTerminalAuth: vi.fn(),
  subscribeTerminalEvents: vi.fn(async () => () => undefined),
  writeTerminalInput: vi.fn(async () => undefined),
  resizeTerminal: vi.fn(async () => undefined),
  getTerminalHistory: vi.fn(async () => ({ base64: '', base: 0, end: 0, trimmed: false })),
  listConnections: vi.fn(async () => []),
  listConnectionCandidates: vi.fn(async () => []),
}));
vi.mock('@/components/terminal/TerminalView', () => ({ TerminalView: () => <div data-terminal-view="true" /> }));
vi.mock('@/lib/feature-availability', () => ({ useFeatureAvailability: () => ({ remoteConnectionsEnabled: false }) }));
vi.mock('@/lib/connection-candidates', () => ({ changeCandidate: vi.fn(), useConnectionCandidates: () => [] }));
vi.mock('@/lib/terminal-otp-bus', () => ({ useTerminalOtpRequests: () => [] }));

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

describe('terminal "在此目录打开终端"', () => {
  beforeEach(() => {
    api.openLocalTerminal.mockReset().mockResolvedValue({ sessionId: 'sess-dir', kind: 'local', status: 'Connecting', cwd: 'D:\\repo\\src' });
    api.listTerminalSessions.mockReset().mockResolvedValue([]);
  });
  afterEach(() => document.body.replaceChildren());

  it('opens one local session in the requested directory and reports it consumed', async () => {
    const host = document.body.appendChild(document.createElement('div'));
    const root = createRoot(host);
    const onInitialCwdConsumed = vi.fn();
    try {
      await act(async () => root.render(
        <TooltipProvider>
          <TerminalPanel scopeKey="scope-1" initialCwd={'D:\\repo\\src'} workspaceRoot={'D:\\repo'} onInitialCwdConsumed={onInitialCwdConsumed} />
        </TooltipProvider>,
      ));
      await act(async () => { await vi.waitFor(() => expect(api.openLocalTerminal).toHaveBeenCalledTimes(1)); });
      expect(api.openLocalTerminal).toHaveBeenCalledWith('D:\\repo\\src', 'scope-1');
      expect(onInitialCwdConsumed).toHaveBeenCalledTimes(1);
      // Re-rendering with the same request does not open a second session.
      await act(async () => root.render(
        <TooltipProvider>
          <TerminalPanel scopeKey="scope-1" initialCwd={'D:\\repo\\src'} workspaceRoot={'D:\\repo'} onInitialCwdConsumed={onInitialCwdConsumed} />
        </TooltipProvider>,
      ));
      expect(api.openLocalTerminal).toHaveBeenCalledTimes(1);
      // A different directory is a new request.
      await act(async () => root.render(
        <TooltipProvider>
          <TerminalPanel scopeKey="scope-1" initialCwd={'D:\\repo\\docs'} workspaceRoot={'D:\\repo'} onInitialCwdConsumed={onInitialCwdConsumed} />
        </TooltipProvider>,
      ));
      await act(async () => { await vi.waitFor(() => expect(api.openLocalTerminal).toHaveBeenCalledTimes(2)); });
      expect(api.openLocalTerminal).toHaveBeenLastCalledWith('D:\\repo\\docs', 'scope-1');
    } finally {
      await act(async () => root.unmount());
    }
  });
});
