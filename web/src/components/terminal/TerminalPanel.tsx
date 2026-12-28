import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from '@/components/ui/alert-dialog';
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { WindowHeader } from '@/components/workspace/WorkspaceWindowActions';
import type { ReactNode } from 'react';
import { ListX, MoreHorizontal, Plug, Plus, Router, SquareTerminal, X } from 'lucide-react';
import {
  closeTerminalSession,
  createServerConnection,
  listTerminalSessions,
  openLocalTerminal,
  openRemoteTerminal,
  pickDirectory,
  provideTerminalAuth,
  subscribeTerminalEvents,
} from '@/api';
import { changeCandidate, useConnectionCandidates } from '@/lib/connection-candidates';
import { useTerminalOtpRequests } from '@/lib/terminal-otp-bus';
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
  initialSessionId?: string | null;
  onSelection?: (id: string | null) => void;
  windowAction?: (id: string | null, blocked: boolean) => ReactNode;
  detached?: boolean;
  onTransferBlocked?: (blocked: boolean) => void;
  workspaces?: readonly { projectId: string; name: string }[];
  workspaceRoot?: string | null;
  activeWorkspacePath?: string | null;
  /** Directory requested by "在此目录打开终端": opens a local session there once, then hands control back. */
  initialCwd?: string | null;
  /** Called after the session for initialCwd opened, so the caller can drop the request. */
  onInitialCwdConsumed?: () => void;
  activeWorkspaceUnavailable?: boolean;
};

// Only tab IDs survive a dock remount. PTYs and bounded history belong to Rust.
const lastTerminalTab = new Map<string, string>();
const terminalOpened = new EventTarget();

function SessionIcon({ session, className }: { session: TerminalSessionVm; className: string }) {
  const Icon = session.kind === 'remote' ? Plug : SquareTerminal;
  return <Icon className={className} aria-hidden="true" />;
}

export function TerminalPanel({ scopeKey = null, detached, onTransferBlocked, windowAction, initialSessionId, onSelection, workspaces, workspaceRoot, activeWorkspacePath, activeWorkspaceUnavailable = false, initialCwd = null, onInitialCwdConsumed }: TerminalPanelProps) {
  const { t } = useTranslation();
  const { remoteConnectionsEnabled } = useFeatureAvailability();
  const [sessions, setSessions] = useState<TerminalSessionVm[]>([]);
  const [sessionsLoaded, setSessionsLoaded] = useState(false);
  const connections = useConnectionCandidates(remoteConnectionsEnabled);
  const otpRequests = useTerminalOtpRequests();
  const scopeGeneration = useRef(0);
  const currentScope = useRef(scopeKey);
  const [activeSessionId, setActiveSessionId] = useState<string | null>(() => initialSessionId ?? (scopeKey ? lastTerminalTab.get(scopeKey) ?? null : null));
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

  // Keep the latest path inputs readable from async handlers without re-arming effects.
  const pathRef = useRef({ workspaceRoot, activeWorkspacePath, activeWorkspaceUnavailable });
  pathRef.current = { workspaceRoot, activeWorkspacePath, activeWorkspaceUnavailable };

  // Sessions opened outside this panel (an agent driving the shared connection
  // MCP tools) surface here through the same event stream; when an event names
  // an unknown session, refresh the list once so its tab appears.
  const sessionsRef = useRef<TerminalSessionVm[]>([]);
  sessionsRef.current = sessions;
  const unknownSessionRefreshInflightRef = useRef(false);

  const authRevision = useRef(0);
  const loadSessions = useCallback((): Promise<void> => {
    const version = ++listVersion.current;
    const revision = authRevision.current;
    return listTerminalSessions()
      .then((next) => {
        if (version !== listVersion.current) return;
        if (revision !== authRevision.current) {
          // The challenge changed during IPC. Do not restore an older round.
          void loadSessions();
          return;
        }
        setSessions(next);
        // A different window may have answered while this workspace was hidden.
        setAuthPrompts(previous => {
          const retained = Object.entries(previous).filter(([id, prompt]) => {
            const session = next.find(item => item.sessionId === id);
            if (session?.status !== 'AwaitingAuth') return false;
            const pending = session.pendingAuth;
            return !pending || (pending.message === prompt.instructions
              && JSON.stringify(pending.prompts) === JSON.stringify(prompt.prompts));
          });
          return retained.length === Object.keys(previous).length ? previous : Object.fromEntries(retained);
        });
        setSessionsLoaded(true);
        const scoped = next.filter(item => scopeKey === null || item.scopeKey === scopeKey);
        setActiveSessionId(current => current && scoped.some(item => item.sessionId === current) ? current
          : scoped.find(item => item.status !== 'Closed')?.sessionId ?? null);
        for (const [key, id] of lastTerminalTab) {
          if (!next.some(item => item.sessionId === id && item.scopeKey === key)) lastTerminalTab.delete(key);
        }
      })
      .catch(() => { if (version === listVersion.current) setTerminalErrorCode('terminal.io'); });
  }, [scopeKey]);

  // A previous panel may finish opening a PTY after a rapid A → B → A.
  useEffect(() => {
    const refresh = () => { void loadSessions(); };
    terminalOpened.addEventListener('opened', refresh);
    return () => terminalOpened.removeEventListener('opened', refresh);
  }, [loadSessions]);

  const refreshIfUnknownSession = useCallback((sessionId: string) => {
    if (sessionsRef.current.some((session) => session.sessionId === sessionId)) return;
    if (unknownSessionRefreshInflightRef.current) return;
    unknownSessionRefreshInflightRef.current = true;
    void loadSessions().finally(() => {
      unknownSessionRefreshInflightRef.current = false;
    });
  }, [loadSessions]);

  useLayoutEffect(() => {
    if (currentScope.current === scopeKey) return;
    currentScope.current = scopeKey;
    scopeGeneration.current++;
    listVersion.current++;
    setRemoteLoading(false);
    setLocalLoading(false);
    setInvalidPath(null);
    setTerminalErrorCode(null);
    setActiveSessionId((scopeKey && lastTerminalTab.get(scopeKey)) || null);
  }, [scopeKey]);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void subscribeTerminalEvents((event: TerminalEventVm) => {
      if (disposed) return;
      if (event.event === 'authPrompt') authRevision.current++;
      if (authSubmittingRef.current[event.sessionId]) superseded.current.add(event.sessionId);
      if (event.event === 'failed' || event.event === 'exited') {
        if (sessionsRef.current.length) listVersion.current++;
      } else {
        refreshIfUnknownSession(event.sessionId);
      }
      if (event.event === 'output') {
        if (sessionsRef.current.some(item => item.sessionId === event.sessionId && item.status === 'Connected')) return;
        setSessions((current) => current.map((session) => session.sessionId === event.sessionId
          ? { ...session, status: session.status === 'Connected' || session.status === 'Closed' ? session.status : 'Connected' }
          : session));
        // 输出到达意味着认证已被接受：清掉该会话作用域的提示（只清它自己的）。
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
        // 修复11前端 / C-2：负载归一抽到共享 lib（terminal-auth-prompt.ts），
        // 与 App 壳层订阅点共用同一解释——旧负载 {message}、新契约、prompts
        // 缺失（C-7）都在一处归一，防御不再不对称。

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
        const source = sessionsRef.current.find(item => item.sessionId === event.sessionId);
        if ((source?.scopeKey ?? event.scopeKey ?? null) === scopeKey) setActiveSessionId(event.sessionId);
      } else if (event.event === 'failed') {
        const failed = sessionsRef.current.find(item => item.sessionId === event.sessionId);
        if ((failed?.scopeKey ?? event.scopeKey ?? null) === scopeKey) setTerminalErrorCode(event.code);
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
      }
    }).then((fn) => {
      if (disposed) fn();
      else {
        unlisten = fn;
        // Subscribe first so an authentication challenge cannot fall between snapshot and events.
        void loadSessions();
      }
    }).catch(() => { if (!disposed) void loadSessions(); });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [refreshIfUnknownSession, loadSessions]);

  // A quiet remote shell may connect without emitting any output.
  useEffect(() => {
    if (!sessions.some(item => (scopeKey === null || item.scopeKey === scopeKey) && item.kind === 'remote' && item.status === 'Connecting')) return;
    const timer = window.setTimeout(() => void loadSessions(), 2000);
    return () => window.clearTimeout(timer);
  }, [sessions, scopeKey, loadSessions]);

  const [invalidPath, setInvalidPath] = useState<string | null>(null);
  // One local session per requested directory; a failed open surfaces the normal error state and
  // is not retried until the user asks for the directory again.
  const consumedCwd = useRef<string | null>(null);
  useEffect(() => {
    if (!initialCwd || consumedCwd.current === initialCwd) return;
    consumedCwd.current = initialCwd;
    void openLocalSession(initialCwd);
    // openLocalSession reads the latest session list through refs; only the request drives this.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [initialCwd]);
  const openLocalSession = async (requestedCwd?: string | null) => {
    if (terminalLoading || isTerminalSessionLimitReached(sessions.length, MAX_TERMINAL_SESSIONS)) return;
    const generation = scopeGeneration.current;
    const current = () => mounted.current && generation === scopeGeneration.current;
    setLocalLoading(true);
    setTerminalErrorCode(null);
    try {
      if (requestedCwd && requestedCwd !== invalidPath) {
        // "在此目录打开终端": the requested directory is authoritative for this one session.
        const session = await openLocalTerminal(requestedCwd, scopeKey);
        if (!current()) {
          terminalOpened.dispatchEvent(new Event('opened'));
          return;
        }
        setSessions(current => current.some(item => item.sessionId === session.sessionId) ? current : [...current, session]);
        void loadSessions();
        setActiveSessionId(session.sessionId);
        onInitialCwdConsumed?.();
        return;
      }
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
        terminalOpened.dispatchEvent(new Event('opened'));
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
    const generation = scopeGeneration.current;
    const current = () => mounted.current && generation === scopeGeneration.current;
    setRemoteLoading(true);
    setTerminalErrorCode(null);
    try {
      const session = await openRemoteTerminal(connection.id, scopeKey);
      if (!current()) {
        terminalOpened.dispatchEvent(new Event('opened'));
        return;
      }
      void loadSessions();
      setSessions(current => current.some(item => item.sessionId === session.sessionId) ? current : [...current, session]);
      setActiveSessionId(session.sessionId);
    } catch (error) {
      const code = (error as { code?: string } | null)?.code ?? 'terminal.connection-lost';
      if (current()) setTerminalErrorCode(code);
    } finally {
      if (current()) setRemoteLoading(false);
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
    const generation = scopeGeneration.current;
    try {
      await closeTerminalSession(sessionId);
    } catch {
      if (!mounted.current || generation !== scopeGeneration.current) return;
      setTerminalErrorCode('terminal.io');
      void loadSessions();
      return;
    }
    if (!mounted.current || generation !== scopeGeneration.current) {
      terminalOpened.dispatchEvent(new Event('opened'));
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

  // 修复02：提交严格绑定到该提示行所属的会话；answers 与 prompts 按序对应。
  // C-4（评审 round 2）：互斥从全局布尔 ref 改为 per-session Record。旧实现的
  // 两个缺陷：(a) 单布尔无法驱动 UI，提交飞行中按钮/输入框不禁用，重复点击
  // 全部静默 no-op；(b) 全局互斥使 A 会话提交在途时 B 会话的提交被静默吞掉
  // （用户以为已提交，实际 B 仍在等待）。后端按会话状态机处理提交，跨会话
  // 本就无需互斥；同一会话的并发提交才会造成 answers 顺序错乱。
  // 实现说明：ref Record 是唯一真源（事件闭包需要同步读），tick state 只负责
  // 在 ref 变化时触发重渲染让 UI 跟上——单一真源，不存在两份状态漂移。
  const authSubmittingRef = useRef<Record<string, boolean>>({});
  // Only track in-flight replies: a new challenge or output supersedes the old completion.
  const superseded = useRef(new Set<string>());
  const [authSubmittingTick, setAuthSubmittingTick] = useState(0);
  const isAuthSubmitting = (sessionId: string | null | undefined) =>
    Boolean(sessionId && authSubmittingRef.current[sessionId]);
  const markAuthSubmitting = (sessionId: string, submitting: boolean) => {
    if (submitting) authSubmittingRef.current[sessionId] = true;
    else {
      delete authSubmittingRef.current[sessionId];
      superseded.current.delete(sessionId);
    }
    setAuthSubmittingTick((tick) => tick + 1);
  };

  const submitAuth = async (sessionId: string) => {
    const scoped = authPrompts[sessionId];
    if (!scoped || isAuthSubmitting(sessionId)) return;
    markAuthSubmitting(sessionId, true);
    try {
      await provideTerminalAuth(sessionId, scoped.answers);
      // Delivery is not authentication success; a new prompt may already have arrived.
      if (superseded.current.has(sessionId)) return;
      authRevision.current++;
      setSessions((current) => current.map((session) => session.sessionId === sessionId
        ? { ...session, status: 'Connecting', pendingAuth: undefined }
        : session));
      setAuthPrompts((current) => {
        if (!(sessionId in current)) return current;
        const next = { ...current };
        delete next[sessionId];
        return next;
      });
    } catch {
      // The answer was rejected; keep the prompt so the user can retry.
    } finally {
      markAuthSubmitting(sessionId, false);
    }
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

  // C-1：兜底提示行的答案与提交。草稿存本组件 state（重挂载即丢，可接受——
  // 兜底行本来就在会话恢复的第一现场）；提交一条答案给该会话，真实提示数由
  // 后端按 RFC 4256 校验。成功提交后把该会话的作用域提示清掉，防止兜底行与
  // 迟到的 authPrompt 状态互相覆盖。
  const [fallbackAuthAnswer, setFallbackAuthAnswer] = useState('');
  const submitFallbackAuth = async () => {
    const sessionId = effectiveActiveSessionId;
    if (!sessionId || isAuthSubmitting(sessionId)) return;
    markAuthSubmitting(sessionId, true);
    try {
      await provideTerminalAuth(sessionId, [fallbackAuthAnswer]);
      if (superseded.current.has(sessionId)) return;
      authRevision.current++;
      setSessions((current) => current.map((session) => session.sessionId === sessionId
        ? { ...session, status: 'Connecting', pendingAuth: undefined }
        : session));
      setFallbackAuthAnswer('');
      setAuthPrompts((current) => {
        if (!(sessionId in current)) return current;
        const next = { ...current };
        delete next[sessionId];
        return next;
      });
    } catch {
      // The answer was rejected; keep the input so the user can retry.
    } finally {
      markAuthSubmitting(sessionId, false);
    }
  };

  // The global terminal remains the recovery surface for removed workspaces.
  const visibleSessions = sessions.filter(session => scopeKey === null || session.scopeKey === scopeKey);
  const otherLocals = sessions.filter(s => scopeKey !== null && s.kind === 'local' && s.scopeKey !== scopeKey);
  const [closeTarget, setCloseTarget] = useState<string | null>(null);
  const closing = otherLocals.find(session => session.sessionId === closeTarget);
  const projectId = closing?.scopeKey?.split('\0', 1)[0];
  useLayoutEffect(() => { setCloseTarget(null); }, [scopeKey]);
  useEffect(() => { if (!closing) setCloseTarget(null); }, [closing]);
  const visibleSessionIds = new Set(visibleSessions.map((session) => session.sessionId));
  const effectiveActiveSessionId = activeSessionId && visibleSessionIds.has(activeSessionId) ? activeSessionId
    : (scopeKey && visibleSessionIds.has(lastTerminalTab.get(scopeKey) ?? '') ? lastTerminalTab.get(scopeKey)! : null)
      ?? visibleSessions.find(item => item.kind === 'local' && item.status !== 'Closed')?.sessionId ?? null;
  const activeSession = visibleSessions.find((session) => session.sessionId === effectiveActiveSessionId) ?? null;
  useLayoutEffect(() => {
    if (scopeKey && activeSession) lastTerminalTab.set(scopeKey, activeSession.sessionId);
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
  const request = activeSession?.pendingAuth
    ? { ...activeSession.pendingAuth, sessionId: activeSession.sessionId, label: activeSession.label }
    : otpRequests.find(item => item.sessionId === effectiveActiveSessionId);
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

  useLayoutEffect(() => {
    // A just-mounted window has not yet resolved its transferred session.
    if (sessionsLoaded || effectiveActiveSessionId) onSelection?.(effectiveActiveSessionId);
  }, [onSelection, sessionsLoaded, effectiveActiveSessionId]);
  const blockTransfer = !sessionsLoaded || terminalLoading || connectionDialogOpen
    || visibleSessions.some(s => s.status === 'Connecting' || s.status === 'AwaitingAuth' || !!authPrompts[s.sessionId]);
  useLayoutEffect(() => { onTransferBlocked?.(blockTransfer); }, [blockTransfer, onTransferBlocked]);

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
            <SessionIcon session={session} className="size-3.5 shrink-0" />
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
      {!detached && <WindowHeader title={t('terminal.panelTitle')} detail={activeWorkspacePath ?? undefined} icon={<SquareTerminal className="size-4" />}>
        {windowAction?.(effectiveActiveSessionId, blockTransfer)}
      </WindowHeader>}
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
                        <SessionIcon session={session} className="size-3.5 shrink-0" />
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
          // Compatibility for older snapshots without pendingAuth. The backend checks
          // answer count before consuming a pending challenge.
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
                  onSelectionQuote={detached ? undefined : emitTerminalQuote}
                />
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
}
