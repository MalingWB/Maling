import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from '@/components/ui/alert-dialog';
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { ExternalLink, ListX, MoreHorizontal, Plug, Plus, Router, SquareTerminal, X } from 'lucide-react';
import {
  closeTerminalSession,
  createServerConnection,
  listDetachedWindows,
  listTerminalSessions,
  openDetachedWindow,
  openLocalTerminal,
  openRemoteTerminal,
  pickDirectory,
  provideTerminalAuth,
  subscribeDetachedWindowClosed,
  subscribeTerminalEvents,
} from '@/api';
import { changeCandidate, useConnectionCandidates } from '@/lib/connection-candidates';
import { useTerminalOtpRequests } from '@/lib/terminal-otp-bus';
import { detachedTerminalSessionId } from '@/lib/detached';
import { normalizeAuthPromptEvent } from '@/lib/terminal-auth-prompt';
import { emitTerminalQuote } from '@/lib/terminal-quote-bus';
import { useFeatureAvailability } from '@/lib/feature-availability';
import { ConnectionDialog, actionErrorMessage } from '@/components/connections/ConnectionDialog';
import { TerminalView } from '@/components/terminal/TerminalView';
import {
  MAX_TERMINAL_SESSIONS,
  isTerminalSessionLimitReached,
  sessionLabel,
  terminalFailedMessage,
} from '@/components/terminal/sessionModel';
import { Button } from '@/components/ui/button';
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu';
import { Input } from '@/components/ui/input';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import type { ServerConnectionInput, ServerConnectionVm, TerminalAuthPromptVm, TerminalEventVm, TerminalSessionVm } from '@/types';

type TerminalPanelProps = {
  scopeKey?: string | null;
  workspaceName?: string;
  workspaces?: readonly { projectId: string; name: string }[];
  workspaceRoot?: string | null;
  activeWorkspacePath?: string | null;
  activeWorkspaceUnavailable?: boolean;
};

// Only tab IDs survive a dock remount. PTYs and bounded history belong to Rust.
const lastLocalTab = new Map<string, string>();
const localOpened = new EventTarget();

export function TerminalPanel({ scopeKey = null, workspaceName, workspaces, workspaceRoot, activeWorkspacePath, activeWorkspaceUnavailable = false }: TerminalPanelProps) {
  const { t } = useTranslation();
  const { remoteConnectionsEnabled } = useFeatureAvailability();
  const [sessions, setSessions] = useState<TerminalSessionVm[]>([]);
  const connections = useConnectionCandidates(remoteConnectionsEnabled);
  const otpRequests = useTerminalOtpRequests();
  const localGeneration = useRef(0);
  const currentScope = useRef(scopeKey);
  const [detachedIds, setDetachedIds] = useState<Set<string>>(new Set());
  const [activeSessionId, setActiveSessionId] = useState<string | null>(() => scopeKey ? lastLocalTab.get(scopeKey) ?? null : null);
  const listVersion = useRef(0);
  const mounted = useRef(false);
  useLayoutEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; listVersion.current++; };
  }, []);
  const [terminalErrorCode, setTerminalErrorCode] = useState<string | null>(null);
  const [remoteLoading, setRemoteLoading] = useState(false);
  const [localLoading, setLocalLoading] = useState(false);
  const terminalLoading = remoteLoading || localLoading;
  // 修复02：待认证状态按 sessionId 作用域化——多会话并行等待认证时各自持有
  // 自己的提示与草稿，提交只发给对应会话，互不错投。
  const [authPrompts, setAuthPrompts] = useState<Record<string, {
    name: string | null;
    instructions: string;
    prompts: TerminalAuthPromptVm[];
    answers: string[];
  }>>({});

  // A gateway and its target may prompt in quick succession. Only the
  // submission for the current round can clear its input or change status.
  const authSubmittingRef = useRef<Record<string, symbol>>({});
  const [, setAuthSubmittingTick] = useState(0);
  const isAuthSubmitting = (id: string | null | undefined) => Boolean(id && authSubmittingRef.current[id]);
  const submitAnswers = useCallback(async (sessionId: string, answers: string[]) => {
    const pending = authSubmittingRef.current;
    if (pending[sessionId]) return false;
    const round = Symbol();
    pending[sessionId] = round;
    setAuthSubmittingTick(tick => tick + 1);
    try {
      await provideTerminalAuth(sessionId, answers);
      if (pending[sessionId] !== round) return false;
      // Only the SSH manager can confirm shell readiness. Its connected
      // event can also arrive before this IPC response.
      setSessions(current => current.map(session =>
        session.sessionId === sessionId && session.status === 'AwaitingAuth'
          ? { ...session, status: 'Connecting' } : session));
      setAuthPrompts(current => {
        if (!(sessionId in current)) return current;
        const next = { ...current };
        delete next[sessionId];
        return next;
      });
      return true;
    } catch {
      // Keep the prompt and answers available for retry.
      return false;
    } finally {
      if (pending[sessionId] === round) {
        delete pending[sessionId];
        setAuthSubmittingTick(tick => tick + 1);
      }
    }
  }, []);

  // Keep the latest path inputs readable from async handlers without re-arming effects.
  const pathRef = useRef({ workspaceRoot, activeWorkspacePath, activeWorkspaceUnavailable });
  pathRef.current = { workspaceRoot, activeWorkspacePath, activeWorkspaceUnavailable };

  // Sessions opened outside this panel (an agent driving the shared connection
  // MCP tools) surface here through the same event stream; when an event names
  // an unknown session, refresh the list once so its tab appears.
  const sessionsRef = useRef<TerminalSessionVm[]>([]);
  sessionsRef.current = sessions;
  const unknownSessionRefreshInflightRef = useRef(false);

  const loadSessions = useCallback(() => {
    const version = ++listVersion.current;
    return listTerminalSessions()
      .then((next) => {
        if (version !== listVersion.current) return;
        setSessions(next);
        setActiveSessionId(current => current && next.some(item => item.sessionId === current) ? current
          : next.find(item => item.kind === 'local' && (item.scopeKey ?? null) === scopeKey && item.status !== 'Closed')?.sessionId
            ?? next.find(item => item.kind === 'remote' && item.status !== 'Closed')?.sessionId ?? null);
        for (const [key, id] of lastLocalTab) {
          if (!next.some(item => item.sessionId === id && item.scopeKey === key)) lastLocalTab.delete(key);
        }
      })
      .catch(() => { if (version === listVersion.current) setTerminalErrorCode('terminal.io'); });
  }, [scopeKey]);

  // A previous panel may finish opening a PTY after a rapid A → B → A.
  useEffect(() => {
    const refresh = () => { void loadSessions(); };
    localOpened.addEventListener('opened', refresh);
    return () => localOpened.removeEventListener('opened', refresh);
  }, [loadSessions]);

  const refreshIfUnknownSession = useCallback((sessionId: string) => {
    if (sessionsRef.current.some((session) => session.sessionId === sessionId)) return;
    if (unknownSessionRefreshInflightRef.current) return;
    unknownSessionRefreshInflightRef.current = true;
    void loadSessions().finally(() => {
      unknownSessionRefreshInflightRef.current = false;
    });
  }, [loadSessions]);

  useEffect(() => { void loadSessions(); }, [loadSessions]);
  useLayoutEffect(() => {
    if (currentScope.current === scopeKey) return;
    currentScope.current = scopeKey;
    localGeneration.current++;
    setLocalLoading(false);
    setInvalidPath(null);
    setTerminalErrorCode(null);
    setActiveSessionId(id => sessionsRef.current.some(s => s.sessionId === id && s.kind === 'remote')
      ? id : (scopeKey && lastLocalTab.get(scopeKey)) || null);
  }, [scopeKey]);

  // A session popped out to its own OS window is hidden from this panel (its tab
  // "disappears"); when that window closes it re-attaches and reappears.
  const refreshDetached = useCallback(() => {
    return listDetachedWindows()
      .then((windows) => {
        setDetachedIds(new Set(windows
          .map((window) => detachedTerminalSessionId(window.label))
          .filter((id): id is string => Boolean(id))));
      })
      .catch(() => {});
  }, []);

  useEffect(() => {
    void refreshDetached();
  }, [refreshDetached]);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void subscribeTerminalEvents((event: TerminalEventVm) => {
      if (disposed) return;
      if (event.event === 'failed' || event.event === 'exited') {
        if (sessionsRef.current.length) listVersion.current++;
      } else {
        refreshIfUnknownSession(event.sessionId);
      }
      if (event.event === 'connected') {
        setSessions((current) => current.map((session) => session.sessionId === event.sessionId
          ? { ...session, status: session.status === 'Connected' || session.status === 'Closed' ? session.status : 'Connected' }
          : session));
        setAuthPrompts((current) => {
          if (!(event.sessionId in current)) return current;
          const next = { ...current };
          delete next[event.sessionId];
          return next;
        });
      } else if (event.event === 'authPrompt') {
        const normalized = normalizeAuthPromptEvent(event);
        const prompts = normalized.prompts;
        if (!prompts.length) return;
        setSessions((current) => current.map((session) => session.sessionId === event.sessionId
          ? { ...session, status: 'AwaitingAuth' }
          : session));
        // A new challenge supersedes any pending response from the previous round.
        delete authSubmittingRef.current[event.sessionId];
        setAuthPrompts((current) => ({
          ...current,
          [event.sessionId]: {
            // 事件负载优先；旧负载（无 name）回退到会话标签。
            name: normalized.name ?? sessionsRef.current.find((session) => session.sessionId === event.sessionId)?.label ?? null,
            instructions: normalized.instructions,
            prompts,
            answers: prompts.map(() => ''),
          },
        }));
        setActiveSessionId(event.sessionId);
      } else if (event.event === 'failed') {
        const failed = sessionsRef.current.find(item => item.sessionId === event.sessionId);
        if (failed?.kind !== 'local' || (failed.scopeKey ?? null) === scopeKey) setTerminalErrorCode(event.code);
        setSessions((current) => current.filter((session) => session.sessionId !== event.sessionId));
        setActiveSessionId((current) => current === event.sessionId ? null : current);
        setAuthPrompts((current) => {
          if (!(event.sessionId in current)) return current;
          const next = { ...current };
          delete next[event.sessionId];
          return next;
        });
      } else if (event.event === 'exited') {
        setSessions((current) => current.filter((session) => session.sessionId !== event.sessionId));
        setActiveSessionId((current) => current === event.sessionId ? null : current);
        setAuthPrompts((current) => {
          if (!(event.sessionId in current)) return current;
          const next = { ...current };
          delete next[event.sessionId];
          return next;
        });
        // T11: a session whose detached window was natively closed (or that
        // ended while popped out) may still sit in `detachedIds` and silently
        // hide whatever remains of it. Re-sync the window registry on exit.
        void refreshDetached();
      }
    }).then((fn) => {
      if (disposed) fn();
      else unlisten = fn;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [refreshIfUnknownSession, scopeKey]);

  // Re-attach when a detached window closes: refresh the detached set + session
  // list so the session's tab reappears (it never ended, just came back).
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void subscribeDetachedWindowClosed(() => {
      void refreshDetached();
      void loadSessions();
    }).then((fn) => {
      if (disposed) fn();
      else unlisten = fn;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [refreshDetached, loadSessions]);

  const [invalidPath, setInvalidPath] = useState<string | null>(null);
  const openLocalSession = async () => {
    if (terminalLoading || isTerminalSessionLimitReached(sessions.length, MAX_TERMINAL_SESSIONS)) return;
    const generation = localGeneration.current;
    const current = () => mounted.current && generation === localGeneration.current;
    setLocalLoading(true);
    setTerminalErrorCode(null);
    try {
      // A rejected preset requires an explicit directory on the next attempt.
      // 修复06：工作位置不可用（worktree 已释放/未解析）时两条预设路径都被
      // 跳过——主仓库根目录绝不自动充当 cwd，否则 shell 会作用于主仓库文件；
      // 仅允许用户通过目录选择器显式指定。
      const { activeWorkspacePath, workspaceRoot, activeWorkspaceUnavailable } = pathRef.current;
      const preset = activeWorkspaceUnavailable ? null : (activeWorkspacePath || workspaceRoot);
      const cwd = preset && preset !== invalidPath ? preset : await pickDirectory();
      if (!cwd || !current()) return;
      const session = await openLocalTerminal(cwd, scopeKey);
      if (!current()) {
        localOpened.dispatchEvent(new Event('opened'));
        return;
      }
      setSessions(current => current.some(item => item.sessionId === session.sessionId) ? current : [...current, session]);
      void loadSessions();
      setActiveSessionId(session.sessionId);
    } catch (error) {
      if (!current()) return;
      const invalid = error && typeof error === 'object' && 'code' in error && error.code === 'terminal.invalid-cwd';
      setTerminalErrorCode(invalid ? 'terminal.invalid-cwd' : 'terminal.local-start-failed');
      if (invalid) setInvalidPath(activeWorkspacePath || workspaceRoot || null);
    } finally {
      if (current()) setLocalLoading(false);
    }
  };

  const openRemote = async (connection: ServerConnectionVm) => {
    if (terminalLoading || isTerminalSessionLimitReached(sessions.length, MAX_TERMINAL_SESSIONS)) return;
    setRemoteLoading(true);
    setTerminalErrorCode(null);
    try {
      const session = await openRemoteTerminal(connection.id);
      setSessions((current) => [...current, session]);
      setActiveSessionId(session.sessionId);
    } catch (error) {
      const code = (error as { code?: string } | null)?.code ?? 'terminal.connection-lost';
      setTerminalErrorCode(code);
    } finally {
      setRemoteLoading(false);
    }
  };

  // QUICK CONNECT: embed the shared create-connection dialog so the user never
  // leaves the conversation. Saving refreshes the list; the new connection is
  // NOT auto-opened (the user just created it and may want to review it), but
  // it immediately appears in the plug dropdown for one-click connect.
  const [connectionDialogOpen, setConnectionDialogOpen] = useState(false);
  const [connectionSaving, setConnectionSaving] = useState(false);
  const [connectionDialogError, setConnectionDialogError] = useState<string | null>(null);
  const saveQuickConnection = async (input: ServerConnectionInput) => {
    if (connectionSaving) return;
    setConnectionSaving(true);
    setConnectionDialogError(null);
    try {
      const created = await createServerConnection(input);
      changeCandidate(created.id, created);
      setConnectionDialogOpen(false);
    } catch (error) {
      setConnectionDialogError(actionErrorMessage(t, error));
    } finally {
      setConnectionSaving(false);
    }
  };

  const closeSession = async (sessionId: string) => {
    try {
      await closeTerminalSession(sessionId);
    } catch {
      setTerminalErrorCode('terminal.io');
      void loadSessions();
      return;
    }
    listVersion.current++;
    setSessions((current) => current.filter((session) => session.sessionId !== sessionId));
    setActiveSessionId((current) => current === sessionId ? null : current);
    setAuthPrompts((current) => {
      if (!(sessionId in current)) return current;
      const next = { ...current };
      delete next[sessionId];
      return next;
    });
  };

  const submitAuth = (sessionId: string) => {
    const scoped = authPrompts[sessionId];
    if (scoped) return submitAnswers(sessionId, scoped.answers);
  };

  const setScopedAnswer = (sessionId: string, index: number, value: string) => {
    setAuthPrompts((current) => {
      const scoped = current[sessionId];
      if (!scoped) return current;
      const answers = scoped.answers.slice();
      answers[index] = value;
      return { ...current, [sessionId]: { ...scoped, answers } };
    });
  };

  const [fallbackAuthAnswer, setFallbackAuthAnswer] = useState('');
  const submitFallbackAuth = async () => {
    const id = effectiveActiveSessionId;
    if (id && await submitAnswers(id, [fallbackAuthAnswer])) setFallbackAuthAnswer('');
  };

  // Sessions currently popped out to their own window are hidden here; they are
  // still live in the backend and reappear when the detached window closes.
  const visibleSessions = sessions.filter(session => !detachedIds.has(session.sessionId)
    && (scopeKey === null || session.kind === 'remote' || session.scopeKey === scopeKey));
  const otherLocals = sessions.filter(s => scopeKey !== null && s.kind === 'local'
    && s.scopeKey !== scopeKey && !detachedIds.has(s.sessionId));
  const [closeTarget, setCloseTarget] = useState<string | null>(null);
  const closing = otherLocals.find(session => session.sessionId === closeTarget);
  const projectId = closing?.scopeKey?.split('\0', 1)[0];
  useLayoutEffect(() => { setCloseTarget(null); }, [scopeKey]);
  useEffect(() => { if (!closing) setCloseTarget(null); }, [closing]);
  const visibleSessionIds = new Set(visibleSessions.map((session) => session.sessionId));
  const effectiveActiveSessionId = activeSessionId && visibleSessionIds.has(activeSessionId) ? activeSessionId
    : (scopeKey && visibleSessionIds.has(lastLocalTab.get(scopeKey) ?? '') ? lastLocalTab.get(scopeKey)! : null)
      ?? visibleSessions.find(item => item.kind === 'local' && item.status !== 'Closed')?.sessionId ?? null;
  const activeSession = visibleSessions.find((session) => session.sessionId === effectiveActiveSessionId) ?? null;
  useLayoutEffect(() => {
    if (scopeKey && activeSession?.kind === 'local') lastLocalTab.set(scopeKey, activeSession.sessionId);
  }, [scopeKey, activeSession?.kind, activeSession?.sessionId]);
  const limitReached = isTerminalSessionLimitReached(sessions.length, MAX_TERMINAL_SESSIONS);

  // 修复02：面板只在激活会话的作用域内渲染其提示行；提示必须属于可见会话。
  // C-1（评审 round 2）：authPrompts 是内存 state——webview 重载 / 面板重挂载 /
  // 错过 authPrompt 事件时它为空，而会话状态 `AwaitingAuth` 由后端
  // loadSessions() 持续恢复。此时若什么都不渲染，用户永久失去输入口令的入口
  // （后端在 120s 窗口后以 terminal.auth-required 失败）。兜底：激活会话处于
  // AwaitingAuth 且作用域提示缺失时，渲染单条通用提示行（覆盖最常见的
  // 堡垒机单提示 OTP 场景）；提交一条答案，后端按 RFC 4256 校验数量。
  const scopedAuth = effectiveActiveSessionId ? authPrompts[effectiveActiveSessionId] ?? null : null;
  const request = otpRequests.find(item => item.sessionId === effectiveActiveSessionId);
  useLayoutEffect(() => {
    if (scopedAuth || activeSession?.status !== 'AwaitingAuth' || !request?.prompts?.length) return;
    const { sessionId, prompts } = request;
    setAuthPrompts(previous => previous[sessionId] ? previous : { ...previous, [sessionId]: {
      name: request.label ?? null, instructions: request.message, prompts, answers: prompts.map(() => ''),
    } });
  }, [request, activeSession?.status, scopedAuth]);
  useLayoutEffect(() => { setFallbackAuthAnswer(''); }, [effectiveActiveSessionId]);
  const showFallbackAuth = !scopedAuth
    && activeSession?.kind === 'remote'
    && activeSession.status === 'AwaitingAuth';

  const openInNewWindow = async (sessionId: string) => {
    await openDetachedWindow('terminal', sessionId);
    await refreshDetached();
  };

  // TAB OVERFLOW: the tab row gets a fixed per-tab width budget instead of a
  // horizontal scrollbar — hidden sessions move into an overflow dropdown
  // (browser-style) where they stay selectable and closable. The measure pass
  // runs on layout + session-list changes; the row simply hides tabs past the
  // computed budget, so no virtualization or resize-per-tab is needed.
  const tabRowRef = useRef<HTMLDivElement | null>(null);
  const hasSessions = visibleSessions.length > 0;
  const [rowWidth, setRowWidth] = useState(0);
  useLayoutEffect(() => {
    const row = tabRowRef.current;
    if (!row) return;
    const measure = () => setRowWidth(row.clientWidth);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(row);
    return () => observer.disconnect();
  }, [hasSessions]);

  // Keep the CSS tab basis, gap and overflow trigger in sync. Zero means
  // the host has not been laid out yet, not a one-tab window.
  const tabWidth = 144;
  const gap = 4;
  const menuWidth = 52;
  const allFit = !rowWidth || visibleSessions.length * (tabWidth + gap) <= rowWidth + gap;
  const keep = allFit ? visibleSessions.length : Math.max(1, Math.floor((rowWidth - menuWidth) / (tabWidth + gap)));
  const inlineSessions = visibleSessions.slice(0, keep);
  const activeIndex = visibleSessions.findIndex(session => session.sessionId === effectiveActiveSessionId);
  if (activeIndex >= keep) inlineSessions[keep - 1] = visibleSessions[activeIndex];
  const overflowSessions = allFit ? [] : visibleSessions.filter(session => !inlineSessions.includes(session));

  const [overflowMenuOpen, setOverflowMenuOpen] = useState(false);

  const renderTabButton = (session: TerminalSessionVm, index: number) => {
    const active = session.sessionId === effectiveActiveSessionId;
    const label = sessionLabel(t, session, index);
    return (
      <Tooltip key={session.sessionId}>
        <TooltipTrigger asChild>
          <button
            type="button"
            aria-pressed={active}
            onClick={() => setActiveSessionId(session.sessionId)}
            style={{ width: tabWidth }}
            className={`group flex min-w-0 items-center gap-1 rounded-t-md border border-b-0 px-2.5 py-1.5 text-xs ${active ? 'border-border bg-muted text-foreground' : 'border-transparent text-muted-foreground hover:bg-muted/60 hover:text-foreground'}`}
          >
            <SquareTerminal className="size-3" />
            <span className="max-w-36 truncate">{label}</span>
            {session.kind === 'remote' && session.status !== 'Connected' ? (
              <span
                className="min-w-0 truncate text-[10px] text-amber-600 dark:text-amber-400"
                data-testid="terminal-tab-status"
                data-status={session.status}
              >
                {session.status === 'AwaitingAuth' ? t('terminal.awaitingAuth') : t('terminal.connecting')}
              </span>
            ) : null}
            <span
              role="button"
              tabIndex={0}
              className="rounded p-0.5 text-muted-foreground hover:bg-foreground/10 hover:text-foreground"
              onClick={(event) => { event.preventDefault(); event.stopPropagation(); void openInNewWindow(session.sessionId); }}
              onKeyDown={(event) => { if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); event.stopPropagation(); void openInNewWindow(session.sessionId); } }}
              aria-label={t('terminal.openInNewWindow')}
            >
              <ExternalLink className="size-3" />
            </span>
            <span
              role="button"
              tabIndex={0}
              className="rounded p-0.5 text-muted-foreground hover:bg-foreground/10 hover:text-foreground"
              onClick={(event) => { event.preventDefault(); event.stopPropagation(); void closeSession(session.sessionId); }}
              onKeyDown={(event) => { if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); event.stopPropagation(); void closeSession(session.sessionId); } }}
              aria-label={t('terminal.close')}
            >
              <X className="size-3" />
            </span>
          </button>
        </TooltipTrigger>
        <TooltipContent className="max-w-72 break-all">{label}</TooltipContent>
      </Tooltip>
    );
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {closing && <AlertDialog open onOpenChange={open => { if (!open) setCloseTarget(null); }}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{t('terminal.closeOtherLocal')}</AlertDialogTitle>
            <AlertDialogDescription>{t('terminal.stopProcess')}</AlertDialogDescription>
          </AlertDialogHeader>
          <div className="break-all text-sm">
            <p>{workspaces?.find(item => item.projectId === projectId)?.name ?? t('terminal.unknownWorkspace')}</p>
            <p>{closing.cwd || closing.label}</p><p>{closing.sessionId}</p>
          </div>
          <AlertDialogFooter>
            <AlertDialogCancel>{t('common.cancel')}</AlertDialogCancel>
            <AlertDialogAction variant="destructive" onClick={() => void closeSession(closing.sessionId)}>{t('terminal.close')}</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>}
      {workspaceName && (
        <Tooltip>
          <TooltipTrigger asChild>
            <div className="truncate px-3 pt-1 text-xs text-muted-foreground" tabIndex={0}>{workspaceName}</div>
          </TooltipTrigger>
          <TooltipContent className="max-w-72 break-all">{activeWorkspacePath ?? workspaceName}</TooltipContent>
        </Tooltip>
      )}
      {/* Session tab bar + compact actions in one row. The dock's own tab already
          labels the panel, so there is no separate heading. Tabs beyond the row
          width collapse into the overflow dropdown instead of scrolling. */}
      <div className="flex items-center gap-2 border-b border-border/60 px-3 pt-1.5">
        {visibleSessions.length > 0 ? (
          <div ref={tabRowRef} className="flex min-w-0 flex-1 items-end gap-1 overflow-hidden">
            {inlineSessions.map(session => renderTabButton(session, visibleSessions.indexOf(session)))}
            {overflowSessions.length > 0 ? (
              <DropdownMenu open={overflowMenuOpen} onOpenChange={setOverflowMenuOpen}>
                <DropdownMenuTrigger asChild>
                  <button
                    type="button"
                    style={{ width: menuWidth }}
                    className="flex shrink-0 items-center gap-1 rounded-t-md border border-b-0 px-2 py-1.5 text-xs text-muted-foreground hover:bg-muted/60 hover:text-foreground"
                    aria-label={t('terminal.moreSessions')}
                    data-testid="terminal-tab-overflow"
                  >
                    <MoreHorizontal className="size-3.5" />
                    <span>{overflowSessions.length}</span>
                  </button>
                </DropdownMenuTrigger>
                <DropdownMenuContent align="start" className="min-w-56">
                  {overflowSessions.map((session) => {
                    const active = session.sessionId === effectiveActiveSessionId;
                    return (
                      <DropdownMenuItem
                        key={session.sessionId}
                        className="gap-2"
                        onSelect={() => { setActiveSessionId(session.sessionId); setOverflowMenuOpen(false); }}
                      >
                        <SquareTerminal className="size-3.5 shrink-0" />
                        <span className="min-w-0 flex-1 truncate">{sessionLabel(t, session, visibleSessions.indexOf(session))}</span>
                        {session.kind === 'remote' && session.status !== 'Connected' ? (
                          <span className="min-w-0 truncate text-[10px] text-amber-600 dark:text-amber-400" data-status={session.status}>
                            {session.status === 'AwaitingAuth' ? t('terminal.awaitingAuth') : t('terminal.connecting')}
                          </span>
                        ) : null}
                        <span
                          role="button"
                          tabIndex={0}
                          className="rounded p-0.5 text-muted-foreground hover:bg-foreground/10 hover:text-foreground"
                          onClick={(event) => { event.preventDefault(); event.stopPropagation(); void openInNewWindow(session.sessionId); }}
                          onKeyDown={(event) => { if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); event.stopPropagation(); void openInNewWindow(session.sessionId); } }}
                          aria-label={t('terminal.openInNewWindow')}
                        >
                          <ExternalLink className="size-3" />
                        </span>
                        <span
                          role="button"
                          tabIndex={0}
                          className="rounded p-0.5 text-muted-foreground hover:bg-foreground/10 hover:text-foreground"
                          onClick={(event) => { event.preventDefault(); event.stopPropagation(); void closeSession(session.sessionId); }}
                          onKeyDown={(event) => { if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); event.stopPropagation(); void closeSession(session.sessionId); } }}
                          aria-label={t('terminal.close')}
                        >
                          <X className="size-3" />
                        </span>
                        {active ? <span className="sr-only">{t('terminal.activeSession')}</span> : null}
                      </DropdownMenuItem>
                    );
                  })}
                </DropdownMenuContent>
              </DropdownMenu>
            ) : null}
          </div>
        ) : (
          <span className="flex-1 text-xs text-muted-foreground">{t('terminal.empty')}</span>
        )}

        <div className="flex shrink-0 items-center gap-1 pb-1.5">
          {otherLocals.length > 0 && <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button variant="ghost" size="icon" className="size-7" aria-label={t('terminal.closeOtherLocal')}>
                <ListX className="size-4" />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end" className="max-w-[80vw]">
              {otherLocals.map(session => <DropdownMenuItem key={session.sessionId}
                onSelect={() => setCloseTarget(session.sessionId)}>
                <X className="size-4" />{t('terminal.close')} <span className="break-all">{session.cwd || session.label} · {session.sessionId.slice(-6)}</span>
              </DropdownMenuItem>)}
            </DropdownMenuContent>
          </DropdownMenu>}
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                variant="ghost"
                size="icon"
                className="size-7"
                onClick={() => void openLocalSession()}
                disabled={terminalLoading || limitReached}
                aria-label={t('terminal.newLocal')}
              >
                <SquareTerminal className="size-3.5" />
              </Button>
            </TooltipTrigger>
            <TooltipContent>{t('terminal.newLocal')}{!activeWorkspaceUnavailable && activeWorkspacePath && activeWorkspacePath !== invalidPath ? ` · ${activeWorkspacePath}` : ''}</TooltipContent>
          </Tooltip>
          {remoteConnectionsEnabled ? (
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button
                  variant="ghost"
                  size="icon"
                  className="size-7"
                  disabled={terminalLoading || limitReached}
                  aria-label={t('terminal.connect')}
                >
                  <Plug className="size-3.5" />
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end" className="min-w-56">
                {connections.length === 0 ? (
                  <>
                    <DropdownMenuItem disabled>{t('connections.management.empty')}</DropdownMenuItem>
                    {/* QUICK CONNECT: creating a connection must not force the
                        user out of the current conversation into the standalone
                        connections page — the same create dialog is embedded
                        here and opens a session right after saving. */}
                    <DropdownMenuItem
                      data-testid="terminal-quick-create-connection"
                      onClick={() => setConnectionDialogOpen(true)}
                    >
                      <Plus className="size-3.5" />
                      <span>{t('terminal.quickCreateConnection')}</span>
                    </DropdownMenuItem>
                  </>
                ) : (
                  <>
                    {connections.map((connection) => (
                      <DropdownMenuItem key={connection.id} onClick={() => void openRemote(connection)}>
                        <Router className="size-3.5" />
                        <span className="truncate">{connection.name}</span>
                        <span className="ml-2 text-muted-foreground">{connection.host}:{connection.port}</span>
                      </DropdownMenuItem>
                    ))}
                    <DropdownMenuItem
                      data-testid="terminal-quick-create-connection"
                      onClick={() => setConnectionDialogOpen(true)}
                    >
                      <Plus className="size-3.5" />
                      <span>{t('terminal.quickCreateConnection')}</span>
                    </DropdownMenuItem>
                  </>
                )}
              </DropdownMenuContent>
            </DropdownMenu>
          ) : null}
        </div>
      </div>

      {connectionDialogOpen && remoteConnectionsEnabled ? (
        <ConnectionDialog
          t={t}
          editing={null}
          connections={connections}
          saving={connectionSaving}
          errorMessage={connectionDialogError}
          onDismissError={() => setConnectionDialogError(null)}
          onClose={() => setConnectionDialogOpen(false)}
          onSave={(input) => void saveQuickConnection(input)}
        />
      ) : null}

      {terminalErrorCode ? (
        <div className="mx-3 mt-2 flex items-start gap-2 rounded-md border border-destructive/40 bg-destructive/5 px-3 py-2 text-xs text-destructive">
          <span className="min-w-0 flex-1">{terminalFailedMessage(t, terminalErrorCode)}</span>
          <button type="button" onClick={() => setTerminalErrorCode(null)} aria-label={t('terminal.dismissError')} className="shrink-0 rounded p-0.5 hover:bg-destructive/10">
            <X className="size-3.5" />
          </button>
        </div>
      ) : null}

      <div className="flex min-h-0 flex-1 flex-col">
        {scopedAuth && effectiveActiveSessionId ? (
          <div data-terminal-auth-prompt className="flex shrink-0 flex-col gap-2 border-b border-border/60 px-3 py-2">
            {/* 修复02：UI 明确显示哪个会话/连接在等待，避免多会话时错投；
                C-5：同一连接开两个会话时连接名相同，补 sessionId 尾号区分。 */}
            <div className="flex items-center gap-2">
              <span className="min-w-0 truncate text-xs font-medium text-foreground">
                {scopedAuth.name ?? activeSession?.label ?? t('terminal.authPending')}
                <span className="ml-1 shrink-0 font-mono text-[10px] text-muted-foreground">
                  #{effectiveActiveSessionId.slice(-4)}
                </span>
              </span>
              {scopedAuth.instructions ? (
                <span className="min-w-0 flex-1 truncate text-xs text-muted-foreground">{scopedAuth.instructions}</span>
              ) : null}
            </div>
            {scopedAuth.prompts.map((prompt, index) => (
              <div key={index} className="flex items-center gap-2">
                <span className="shrink-0 text-xs text-muted-foreground">{prompt.text}</span>
                <Input
                  type={prompt.echo ? 'text' : 'password'}
                  value={scopedAuth.answers[index] ?? ''}
                  onChange={(event) => setScopedAnswer(effectiveActiveSessionId, index, event.target.value)}
                  placeholder={t('terminal.authPromptPlaceholder')}
                  aria-label={prompt.text}
                  className="h-8 max-w-56"
                  autoFocus={index === 0}
                  disabled={isAuthSubmitting(effectiveActiveSessionId)}
                  onKeyDown={(event) => { if (event.key === 'Enter') void submitAuth(effectiveActiveSessionId); }}
                />
              </div>
            ))}
            <div className="flex items-center justify-end gap-2">
              {/* C-4：提交飞行中禁用按钮——ref 互斥时代此处不禁用，重复点击
                  全部静默 no-op；现在状态可见且与互斥一致。R3F-3：data-testid
                  结构化锚点，测试不再依赖 i18n key 回显文本。 */}
              <Button
                size="sm"
                className="h-8"
                data-testid="terminal-auth-submit"
                disabled={(scopedAuth.prompts.length > 0 && scopedAuth.answers.some((answer) => !answer.trim())) || isAuthSubmitting(effectiveActiveSessionId)}
                onClick={() => void submitAuth(effectiveActiveSessionId)}
              >
                {t('terminal.authPromptSubmit')}
              </Button>
            </div>
          </div>
        ) : showFallbackAuth && effectiveActiveSessionId ? (
          // C-1：作用域提示缺失（面板重挂载 / 错过事件）但会话确实在等待口令。
          // 单条通用提示行让用户重新获得输入入口；prompt 文案缺失无法逐条渲染，
          // 就提交单条答案——堡垒机 OTP 是单提示场景。R3F-2（评审 round 3）：
          // 多提示轮次若经此行提交，后端数量校验（answers.len() != prompt_count）
          // 会直接 AuthFailed 终结整个 connect flow（会话收到 failed 事件删除，
          // auth_tx 一次性消费不可重试）——不是"拒绝后可重试"。此行只适合
          // 单提示场景；多提示请重开会话。
          <div data-terminal-auth-prompt data-terminal-auth-fallback className="flex shrink-0 flex-col gap-2 border-b border-border/60 px-3 py-2">
            <div className="flex items-center gap-2">
              <span className="min-w-0 truncate text-xs font-medium text-foreground">
                {activeSession?.label ?? t('terminal.authPending')}
                <span className="ml-1 shrink-0 font-mono text-[10px] text-muted-foreground">
                  #{effectiveActiveSessionId.slice(-4)}
                </span>
              </span>
              <span className="min-w-0 flex-1 truncate text-xs text-muted-foreground">{t('terminal.authPending')}</span>
            </div>
            <div className="flex items-center gap-2">
              <Input
                type="password"
                value={fallbackAuthAnswer}
                onChange={(event) => setFallbackAuthAnswer(event.target.value)}
                placeholder={t('terminal.authPromptPlaceholder')}
                aria-label={t('terminal.authPromptPlaceholder')}
                className="h-8 max-w-56"
                autoFocus
                disabled={isAuthSubmitting(effectiveActiveSessionId)}
                onKeyDown={(event) => { if (event.key === 'Enter') void submitFallbackAuth(); }}
              />
            </div>
            <div className="flex items-center justify-end gap-2">
              <Button
                size="sm"
                className="h-8"
                data-testid="terminal-auth-fallback-submit"
                disabled={!fallbackAuthAnswer.trim() || isAuthSubmitting(effectiveActiveSessionId)}
                onClick={() => void submitFallbackAuth()}
              >
                {t('terminal.authPromptSubmit')}
              </Button>
            </div>
          </div>
        ) : null}
        <div className="relative min-h-0 flex-1 bg-background">
          {/* Keep every session's TerminalView mounted so switching tabs never
              re-creates the xterm: each terminal keeps its scrollback and keeps
              receiving its own session output. Inactive terminals are hidden but
              stay live; TerminalView refits + refocuses when it becomes active. */}
          {visibleSessions.map((session) => {
            const active = session.sessionId === effectiveActiveSessionId;
            return (
              <div key={session.sessionId} className={active ? 'h-full' : 'hidden'}>
                <TerminalView
                  sessionId={session.sessionId}
                  active={active}
                  onSelectionQuote={(text) => emitTerminalQuote(text)}
                />
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
}
