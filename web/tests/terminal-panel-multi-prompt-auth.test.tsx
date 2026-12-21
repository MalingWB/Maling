/** @vitest-environment jsdom */
// 修复02+11前端：多提示认证 + 会话作用域化（PR-46 评审）。
//
// 契约（后端并行开发，前端先行）：
// - AuthPrompt 事件负载 `{ sessionId, name, instructions, prompts: [{text, echo}] }`
// - 提交命令 `provideTerminalAuth(sessionId, answers: string[])`，answers 数量
//   必须等于 prompts 数量、按序对应；
// - prompts 为 0 时立即发送空数组（RFC 4256 信息请求无提示 → 直接放行）；
// - 多提示按序渲染（instructions 可为空字符串），echo=false 的输入框用密码样式；
// - 待认证状态按 AuthPrompt 的 sessionId 作用域化：两个并行会话各自收到自己的
//   应答，互不错投（修复02）。
//
// 面板内的认证 UI 只服务「手动从终端面板打开」的会话（agent 驱动的会话由
// App 壳层/ACPChatDialog 通过口令桥承接），这里验证面板状态机本身。
import { describe, expect, it, vi, beforeEach } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react';

const h = vi.hoisted(() => {
  const state: {
    listeners: Array<(event: Record<string, unknown>) => void>;
    sessionList: Record<string, unknown>[];
    loads: number[];
    authCalls: Array<{ sessionId: string; answers: string[] }>;
    provideImpl: ((sessionId: string, answers: string[]) => Promise<void>) | null;
  } = {
    listeners: [], sessionList: [], loads: [], authCalls: [],
    provideImpl: null,
  };
  return {
    state,
    emit(event: Record<string, unknown>) {
      // TerminalPanel 与每个 TerminalView 都订阅事件流：多播给全部监听者。
      for (const listener of state.listeners) listener(event);
    },
    setSessionList(next: typeof state.sessionList) { state.sessionList = next; },
    setProvideTerminalAuthImpl(impl: (sessionId: string, answers: string[]) => Promise<void>) {
      state.provideImpl = impl;
    },
  };
});

vi.mock('@/api', () => ({
  listTerminalSessions: () => {
    h.state.loads.push(h.state.loads.length + 1);
    return Promise.resolve(h.state.sessionList);
  },
  listServerConnections: () => Promise.resolve([]),
  listDetachedWindows: () => Promise.resolve([]),
  subscribeDetachedWindowClosed: () => Promise.resolve(() => {}),
  subscribeTerminalEvents: (listener: (event: Record<string, unknown>) => void) => {
    h.state.listeners.push(listener);
    return Promise.resolve(() => {
      const index = h.state.listeners.indexOf(listener);
      if (index >= 0) h.state.listeners.splice(index, 1);
    });
  },
  openLocalTerminal: () => Promise.reject(new Error('not used')),
  openRemoteTerminal: () => Promise.reject(new Error('not used')),
  closeTerminalSession: () => Promise.resolve(),
  openDetachedWindow: () => Promise.resolve(),
  pickDirectory: () => Promise.resolve(null),
  provideTerminalAuth: (sessionId: string, answers: string[]) => {
    if (h.state.provideImpl) return h.state.provideImpl(sessionId, answers);
    h.state.authCalls.push({ sessionId, answers });
    return Promise.resolve();
  },
  resizeTerminal: () => Promise.resolve(),
  writeTerminalInput: () => Promise.resolve(),
  getTerminalHistory: () => Promise.resolve(''),
}));

vi.mock('@/lib/feature-availability', () => ({
  useFeatureAvailability: () => ({ remoteConnectionsEnabled: true }),
}));

vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    handler: ((d: string) => void) | null = null;
    selectionHandler: ((e: unknown) => void) | null = null;
    element = document.createElement('div');
    options = {};
    loadAddon() {}
    open() {}
    onData(cb: (d: string) => void) { this.handler = cb; return { dispose() {} }; }
    onSelectionChange(cb: (e: unknown) => void) { this.selectionHandler = cb; return { dispose() {} }; }
    onResize() { return { dispose() {} }; }
    hasSelection() { return false; }
    getSelection() { return ''; }
    clearSelection() {}
    attachCustomKeyEventHandler() {}
    attachCustomWheelEventHandler() {}
    paste() {}
    scrollLines() {}
    buffer = { active: { viewportY: 0, length: 1 } };
    cols = 80;
    rows = 24;
    write() {}
    focus() {}
    dispose() {}
  },
}));

vi.mock('@xterm/addon-fit', () => ({ FitAddon: class { loadAddon() {} fit() {} dispose() {} } }));

import { TerminalPanel } from '@/components/terminal/TerminalPanel';
import { TooltipProvider } from '@/components/ui/tooltip';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  document.body.replaceChildren();
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
  h.setSessionList([]);
  h.state.loads.length = 0;
  h.state.listeners.length = 0;
  h.state.authCalls.length = 0;
  h.state.provideImpl = null;
});

const render = async (scopeKey?: string) => {
  Object.assign(globalThis, {
    ResizeObserver: class { observe() {} disconnect() {} unobserve() {} },
  });
  await act(async () => {
    root.render(
      <TooltipProvider>
        <TerminalPanel scopeKey={scopeKey} workspaceRoot="/repo" />
      </TooltipProvider>,
    );
  });
};

const flush = async () => {
  await act(async () => {
    await Promise.resolve();
  });
};

/** React 受控输入：原型 setter 赋值再派发 input 事件。 */
const typeInto = (input: HTMLInputElement, value: string) => {
  const valueSetter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  act(() => {
    valueSetter.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
};

const inputsInPromptRow = (): HTMLInputElement[] => {
  const rows = host.querySelectorAll('[data-terminal-auth-prompt]');
  const last = rows[rows.length - 1];
  return Array.from(last.querySelectorAll('input'));
};

describe('TerminalPanel scoped multi-prompt auth (fix 02 + 11FE)', () => {
  it('preserves both SSH prompts across workspace changes', async () => {
    h.setSessionList([{ sessionId: 'remote', kind: 'remote', status: 'AwaitingAuth', label: 'test' }]);
    await render('a');
    await act(async () => h.emit({ event: 'authPrompt', sessionId: 'remote', name: 'test', instructions: '', prompts: [{ text: 'First', echo: true }, { text: 'Second', echo: false }] }));
    expect(inputsInPromptRow()).toHaveLength(2);
    await render('b');
    expect(inputsInPromptRow()).toHaveLength(2);
  });
  it('measures the tab row when the async session list first arrives', async () => {
    const width = vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(220);
    try {
      h.setSessionList(Array.from({ length: 5 }, (_, i) => ({
        sessionId: `remote-${i}`, kind: 'remote' as const, status: 'Connected' as const, cwd: null, label: `long-host-name-${i}`,
      })));
      await render();
      await flush();
      expect(host.querySelector('[data-testid="terminal-tab-overflow"]')?.textContent).toContain('4');
    } finally { width.mockRestore(); await act(async () => root.unmount()); }
  });
  it('renders each prompt of a multi-prompt auth event and submits answers in order', async () => {
    await render();
    await flush();
    h.setSessionList([
      { sessionId: 'sess-multi', kind: 'remote', status: 'AwaitingAuth', cwd: null, label: 'webank (a)' },
    ]);
    await act(async () => {
      h.emit({
        event: 'authPrompt',
        sessionId: 'sess-multi',
        name: 'webank (a)',
        instructions: 'Two-factor login',
        prompts: [
          { text: 'Username:', echo: true },
          { text: 'Password:', echo: false },
        ],
      });
    });
    await flush();

    const row = host.querySelector('[data-terminal-auth-prompt]');
    expect(row).not.toBeNull();
    expect(row?.textContent).toContain('webank (a)');
    expect(row?.textContent).toContain('Two-factor login');
    expect(row?.textContent).toContain('Username:');
    expect(row?.textContent).toContain('Password:');
    const inputs = inputsInPromptRow();
    expect(inputs).toHaveLength(2);
    // echo=true 明文、echo=false 密码样式
    expect(inputs[0].type).toBe('text');
    expect(inputs[1].type).toBe('password');

    typeInto(inputs[0], 'alice');
    typeInto(inputs[1], 's3cret');
    const submit = Array.from(row!.querySelectorAll('button')).find((b) => !b.disabled) as HTMLButtonElement;
    await act(async () => {
      submit.click();
    });
    await flush();
    // 提交按序对应且只发给该会话
    expect(h.state.authCalls).toEqual([{ sessionId: 'sess-multi', answers: ['alice', 's3cret'] }]);
    // 成功后提示行消失
    expect(host.querySelector('[data-terminal-auth-prompt]')).toBeNull();
  });

  it('keeps two sessions waiting separately and never cross-delivers answers (fix 02)', async () => {
    await render();
    await flush();
    h.setSessionList([
      { sessionId: 'sess-a', kind: 'remote', status: 'AwaitingAuth', cwd: null, label: 'conn-a' },
      { sessionId: 'sess-b', kind: 'remote', status: 'AwaitingAuth', cwd: null, label: 'conn-b' },
    ]);
    await act(async () => {
      h.emit({
        event: 'authPrompt',
        sessionId: 'sess-a',
        name: 'conn-a',
        instructions: '',
        prompts: [{ text: 'OTP for A:', echo: false }],
      });
    });
    await flush();
    // 会话 A 的提示行显示会话名（作用域可视化）
    const rowA = host.querySelector('[data-terminal-auth-prompt]')!;
    expect(rowA.textContent).toContain('conn-a');
    typeInto(inputsInPromptRow()[0], 'answer-a');

    // 会话 B 的 authPrompt 到达：提示行切换到 B，但 A 已输入的答案不丢
    await act(async () => {
      h.emit({
        event: 'authPrompt',
        sessionId: 'sess-b',
        name: 'conn-b',
        instructions: '',
        prompts: [{ text: 'OTP for B:', echo: false }],
      });
    });
    await flush();
    const rowB = host.querySelector('[data-terminal-auth-prompt]')!;
    expect(rowB.textContent).toContain('conn-b');
    expect(rowB.textContent).toContain('OTP for B:');
    typeInto(inputsInPromptRow()[0], 'answer-b');

    // 先提交 B：只发 B 的答案
    const submitB = Array.from(rowB.querySelectorAll('button')).find((b) => !b.disabled) as HTMLButtonElement;
    await act(async () => { submitB.click(); });
    await flush();
    expect(h.state.authCalls).toEqual([{ sessionId: 'sess-b', answers: ['answer-b'] }]);

    // 切回 A：不重发事件——直接点 A 的 tab（真实交互；重发事件会重置草稿，
    // 与「事件只代表新提示到达」语义一致）。
    const tabA = Array.from(host.querySelectorAll('button')).find((button) => button.textContent?.includes('conn-a'))!;
    await act(async () => { tabA.click(); });
    await flush();
    const rowA2 = host.querySelector('[data-terminal-auth-prompt]')!;
    expect(rowA2.textContent).toContain('conn-a');
    expect((inputsInPromptRow()[0] as HTMLInputElement).value).toBe('answer-a');
    const submitA = Array.from(rowA2.querySelectorAll('button')).find((b) => !b.disabled) as HTMLButtonElement;
    await act(async () => { submitA.click(); });
    await flush();
    expect(h.state.authCalls).toEqual([
      { sessionId: 'sess-b', answers: ['answer-b'] },
      { sessionId: 'sess-a', answers: ['answer-a'] },
    ]);
  });

  it('does not double-answer informational rounds (RFC 4256)', async () => {
    await render();
    await flush();
    h.setSessionList([
      { sessionId: 'sess-empty', kind: 'remote', status: 'Connected', cwd: null, label: 'conn-empty' },
    ]);
    await act(async () => {
      h.emit({
        event: 'authPrompt',
        sessionId: 'sess-empty',
        name: 'conn-empty',
        instructions: '',
        prompts: [],
      });
    });
    await flush();
    expect(h.state.authCalls).toEqual([]);
    expect(host.querySelectorAll('[data-terminal-auth-prompt]').length).toBe(0);
  });

  it('clears only the scoped prompt of a session that exits or fails', async () => {
    await render();
    await flush();
    h.setSessionList([
      { sessionId: 'sess-a', kind: 'remote', status: 'AwaitingAuth', cwd: null, label: 'conn-a' },
      { sessionId: 'sess-b', kind: 'remote', status: 'AwaitingAuth', cwd: null, label: 'conn-b' },
    ]);
    // 先让面板装载会话列表（unknown-session refresh），tab 才存在
    await act(async () => {
      h.emit({ event: 'output', sessionId: 'sess-a' });
    });
    await flush();
    await act(async () => {
      h.emit({
        event: 'authPrompt', sessionId: 'sess-a', name: 'conn-a', instructions: '',
        prompts: [{ text: 'A:', echo: false }],
      });
      h.emit({
        event: 'authPrompt', sessionId: 'sess-b', name: 'conn-b', instructions: '',
        prompts: [{ text: 'B:', echo: false }],
      });
    });
    await flush();
    // 面板一次只显示激活会话的提示行；切到 B 的 tab 后显示 B 的。
    const tabB = Array.from(host.querySelectorAll('button')).find((button) => button.textContent?.includes('conn-b'))!;
    await act(async () => { tabB.click(); });
    await flush();
    const rowB = host.querySelector('[data-terminal-auth-prompt]')!;
    expect(rowB.textContent).toContain('conn-b');
    // B 失败：只有 B 的作用域提示被清理
    await act(async () => {
      h.emit({ event: 'failed', sessionId: 'sess-b', code: 'terminal.auth-required', params: {} });
    });
    await flush();
    expect(host.querySelector('[data-terminal-auth-prompt]')).toBeNull();
    // 切回 A：A 的提示仍在，可正常提交
    const tabA = Array.from(host.querySelectorAll('button')).find((button) => button.textContent?.includes('conn-a'))!;
    await act(async () => { tabA.click(); });
    await flush();
    const row = host.querySelector('[data-terminal-auth-prompt]')!;
    expect(row.textContent).toContain('conn-a');
    typeInto(inputsInPromptRow()[0], 'answer-a');
    const submit = Array.from(row.querySelectorAll('button')).find((b) => !b.disabled) as HTMLButtonElement;
    await act(async () => { submit.click(); });
    await flush();
    expect(h.state.authCalls).toEqual([{ sessionId: 'sess-a', answers: ['answer-a'] }]);
  });

  // C-1（评审 round 2）：authPrompts 是内存 state，面板重挂载 / webview 重载 /
  // 错过 authPrompt 事件时它为空，而会话状态 AwaitingAuth 由 loadSessions()
  // 恢复。此时必须渲染兜底输入行，否则用户永久失去输入口令的入口。
  it('renders a fallback input row for an AwaitingAuth session without a scoped prompt (C-1)', async () => {
    await render();
    await flush();
    // 会话列表恢复了一个 AwaitingAuth 会话，但没有任何 authPrompt 事件到达
    // （模拟面板重挂载后事件丢失）。
    h.setSessionList([
      { sessionId: 'sess-orphan', kind: 'remote', status: 'AwaitingAuth', cwd: null, label: 'conn-orphan' },
    ]);
    // 触发 unknown-session refresh 使 tab 出现并成为激活会话。
    await act(async () => {
      h.emit({ event: 'output', sessionId: 'sess-orphan' });
    });
    await flush();

    const row = host.querySelector('[data-terminal-auth-prompt][data-terminal-auth-fallback]');
    expect(row).not.toBeNull();
    expect(row?.textContent).toContain('conn-orphan');
    const inputs = inputsInPromptRow();
    expect(inputs).toHaveLength(1);
    expect(inputs[0].type).toBe('password');

    typeInto(inputs[0], 'fallback-otp');
    const submit = Array.from(row!.querySelectorAll('button')).find((b) => !b.disabled) as HTMLButtonElement;
    await act(async () => { submit.click(); });
    await flush();
    // 兜底行提交单条答案给该会话
    expect(h.state.authCalls).toEqual([{ sessionId: 'sess-orphan', answers: ['fallback-otp'] }]);
  });

  it('prefers the scoped prompt row over the fallback (C-1)', async () => {
    await render();
    await flush();
    h.setSessionList([
      { sessionId: 'sess-scoped', kind: 'remote', status: 'AwaitingAuth', cwd: null, label: 'conn-scoped' },
    ]);
    await act(async () => {
      h.emit({
        event: 'authPrompt', sessionId: 'sess-scoped', name: 'conn-scoped', instructions: 'round 1',
        prompts: [{ text: 'Username:', echo: true }, { text: 'Password:', echo: false }],
      });
    });
    await flush();
    // 有作用域提示时：渲染完整逐条行（两个输入框），不是兜底行
    const fallbackRow = host.querySelector('[data-terminal-auth-fallback]');
    expect(fallbackRow).toBeNull();
    const row = host.querySelector('[data-terminal-auth-prompt]');
    expect(row).not.toBeNull();
    expect(inputsInPromptRow()).toHaveLength(2);
    expect(row?.textContent).toContain('Username:');
    expect(row?.textContent).toContain('Password:');
  });

  it('never renders the fallback for a connected session (C-1)', async () => {
    await render();
    await flush();
    h.setSessionList([
      { sessionId: 'sess-ok', kind: 'remote', status: 'Connected', cwd: null, label: 'conn-ok' },
    ]);
    await act(async () => {
      h.emit({ event: 'output', sessionId: 'sess-ok' });
    });
    await flush();
    expect(host.querySelector('[data-terminal-auth-prompt]')).toBeNull();
  });

  // C-4（评审 round 2）：per-session 提交互斥——A 会话提交在途时 B 会话的提交
  // 必须照常发出（旧全局互斥会静默吞掉 B）；提交飞行中按钮禁用（可见反馈）。
  it('lets a second session submit while the first session is still in flight (C-4)', async () => {
    // provideTerminalAuth 对 sess-a 挂起不返回，模拟慢网络。
    let resolveA: ((value: void) => void) | null = null;
    h.setProvideTerminalAuthImpl((sessionId: string, answers: string[]) => {
      h.state.authCalls.push({ sessionId, answers });
      if (sessionId === 'sess-a') {
        return new Promise<void>((resolve) => { resolveA = resolve; });
      }
      return Promise.resolve();
    });

    await render();
    await flush();
    h.setSessionList([
      { sessionId: 'sess-a', kind: 'remote', status: 'AwaitingAuth', cwd: null, label: 'conn-a' },
      { sessionId: 'sess-b', kind: 'remote', status: 'AwaitingAuth', cwd: null, label: 'conn-b' },
    ]);
    await act(async () => {
      h.emit({
        event: 'authPrompt', sessionId: 'sess-a', name: 'conn-a', instructions: '',
        prompts: [{ text: 'A:', echo: false }],
      });
      h.emit({
        event: 'authPrompt', sessionId: 'sess-b', name: 'conn-b', instructions: '',
        prompts: [{ text: 'B:', echo: false }],
      });
    });
    await flush();

    // authPrompt 事件把激活会话切到最后到达的 B；先切回 A 的 tab 再提交 A。
    const tabA = Array.from(host.querySelectorAll('button')).find((button) => button.textContent?.includes('conn-a'))!;
    await act(async () => { tabA.click(); });
    await flush();
    typeInto(inputsInPromptRow()[0], 'answer-a');
    // R3F-3：结构化锚点替代复合选择器（后者返回 Element，`.disabled` 触发
    // TS2339，且按钮禁用态属于契约的一部分，用 data-testid 定位更稳）。
    const submitA = host.querySelector('[data-testid="terminal-auth-submit"]') as HTMLButtonElement;
    await act(async () => { submitA.click(); });
    await flush();
    expect(h.state.authCalls).toEqual([{ sessionId: 'sess-a', answers: ['answer-a'] }]);

    // 切到 B 提交：A 在途不得阻塞 B（per-session 互斥的核心验收）。
    const tabB = Array.from(host.querySelectorAll('button')).find((button) => button.textContent?.includes('conn-b'))!;
    await act(async () => { tabB.click(); });
    await flush();
    typeInto(inputsInPromptRow()[0], 'answer-b');
    const submitB = host.querySelector('[data-testid="terminal-auth-submit"]') as HTMLButtonElement;
    await act(async () => { submitB.click(); });
    await flush();
    expect(h.state.authCalls).toEqual([
      { sessionId: 'sess-a', answers: ['answer-a'] },
      { sessionId: 'sess-b', answers: ['answer-b'] },
    ]);

    // A 完成后，A 的提示行消失（乐观状态 + 成功清理）。
    await act(async () => { resolveA?.(); });
    await flush();
    expect(h.state.authCalls).toEqual([
      { sessionId: 'sess-a', answers: ['answer-a'] },
      { sessionId: 'sess-b', answers: ['answer-b'] },
    ]);
  });

  it('disables inputs and the submit button while a submission is in flight (C-4)', async () => {
    let resolveSubmit: ((value: void) => void) | null = null;
    h.setProvideTerminalAuthImpl((sessionId: string, answers: string[]) => {
      h.state.authCalls.push({ sessionId, answers });
      return new Promise<void>((resolve) => { resolveSubmit = resolve; });
    });

    await render();
    await flush();
    h.setSessionList([
      { sessionId: 'sess-slow', kind: 'remote', status: 'AwaitingAuth', cwd: null, label: 'conn-slow' },
    ]);
    await act(async () => {
      h.emit({
        event: 'authPrompt', sessionId: 'sess-slow', name: 'conn-slow', instructions: '',
        prompts: [{ text: 'OTP:', echo: false }],
      });
    });
    await flush();

    typeInto(inputsInPromptRow()[0], 'answer-slow');
    const row = host.querySelector('[data-terminal-auth-prompt]')!;
    const submit = Array.from(row.querySelectorAll('button')).find((b) => !b.disabled) as HTMLButtonElement;
    await act(async () => { submit.click(); });
    await flush();

    // 在途：输入框与按钮都禁用（可见反馈，旧实现缺失）。R3F-3：data-testid
    // 结构化锚点——不再依赖 i18n key 回显（i18n 接线修复后 key 会渲染成真实
    // 文案，文本匹配即碎）。
    const rowInFlight = host.querySelector('[data-terminal-auth-prompt]')!;
    const inputInFlight = rowInFlight.querySelector('input') as HTMLInputElement;
    const buttonInFlight = rowInFlight.querySelector(
      '[data-testid="terminal-auth-submit"]',
    ) as HTMLButtonElement;
    expect(inputInFlight.disabled).toBe(true);
    expect(buttonInFlight.disabled).toBe(true);

    // 完成后恢复（提示行成功清理消失）。
    await act(async () => { resolveSubmit?.(); });
    await flush();
    expect(host.querySelector('[data-terminal-auth-prompt]')).toBeNull();
  });

  // R3F-4（评审 round 3）：兜底行提交被后端拒绝时，输入必须原样保留以支持重试
  // （submitFallbackAuth 的 catch 刻意不清 fallbackAuthAnswer）。提交按钮也要
  // 从在途禁用恢复可用——否则用户被永久卡在无法重试的状态。
  it('keeps the fallback answer and re-enables submit when the answer is rejected (R3F-4)', async () => {
    h.setProvideTerminalAuthImpl(() => Promise.reject({ code: 'terminal.ssh-auth-failed', params: {} }));
    await render();
    await flush();
    h.setSessionList([
      { sessionId: 'sess-retry', kind: 'remote', status: 'AwaitingAuth', cwd: null, label: 'conn-retry' },
    ]);
    await act(async () => {
      h.emit({ event: 'output', sessionId: 'sess-retry' });
    });
    await flush();

    const row = host.querySelector('[data-terminal-auth-prompt][data-terminal-auth-fallback]');
    expect(row).not.toBeNull();
    const input = row!.querySelector('input') as HTMLInputElement;
    typeInto(input, 'bad-otp');
    const submit = row!.querySelector('[data-testid="terminal-auth-fallback-submit"]') as HTMLButtonElement;
    expect(submit.disabled).toBe(false);
    await act(async () => { submit.click(); });
    await flush();

    // 拒绝后：兜底行仍在、输入保留、按钮恢复可用（catch 分支不吞输入）。
    const rowAfter = host.querySelector('[data-terminal-auth-prompt][data-terminal-auth-fallback]');
    expect(rowAfter).not.toBeNull();
    expect((rowAfter!.querySelector('input') as HTMLInputElement).value).toBe('bad-otp');
    const submitAfter = rowAfter!.querySelector('[data-testid="terminal-auth-fallback-submit"]') as HTMLButtonElement;
    expect(submitAfter.disabled).toBe(false);
  });

  it('keeps a newer authentication round when the previous IPC response arrives late', async () => {
    let finish!: () => void;
    h.setProvideTerminalAuthImpl(() => new Promise<void>(resolve => { finish = resolve; }));
    await render();
    await flush();
    const sessionId = 'sess-fast';
    h.setSessionList([{ sessionId, kind: 'remote', status: 'AwaitingAuth', cwd: null, label: 'gateway' }]);
    const prompt = (text: string) => h.emit({
      event: 'authPrompt', sessionId, name: 'gateway', instructions: '', prompts: [{ text, echo: false }],
    });
    await act(async () => prompt('Gateway OTP'));
    await flush();
    typeInto(inputsInPromptRow()[0], 'first');
    await act(async () => host.querySelector<HTMLButtonElement>('[data-testid="terminal-auth-submit"]')!.click());
    await act(async () => prompt('Target OTP'));
    await act(async () => finish());
    await flush();
    expect(host.querySelector('[data-terminal-auth-prompt]')?.textContent).toContain('Target OTP');
    expect(host.querySelector('[data-testid="terminal-tab-status"]')?.getAttribute('data-status')).toBe('AwaitingAuth');
  });

  it('waits for shell confirmation after an OTP and accepts a subsequent prompt', async () => {
    await render();
    await flush();
    h.setSessionList([
      { sessionId: 'sess-round2', kind: 'remote', status: 'AwaitingAuth', cwd: null, label: 'conn-round2' },
    ]);
    await act(async () => {
      h.emit({
        event: 'authPrompt', sessionId: 'sess-round2', name: 'conn-round2', instructions: '',
        prompts: [{ text: 'OTP:', echo: false }],
      });
    });
    await flush();
    expect(host.querySelector('[data-testid="terminal-tab-status"]')?.getAttribute('data-status')).toBe('AwaitingAuth');

    typeInto(inputsInPromptRow()[0], 'first-otp');
    const submit = host.querySelector('[data-testid="terminal-auth-submit"]') as HTMLButtonElement;
    await act(async () => { submit.click(); });
    await flush();
    expect(host.querySelector('[data-terminal-auth-prompt]')).toBeNull();
    const status = () => host.querySelector('[data-testid="terminal-tab-status"]')?.getAttribute('data-status');
    expect(status()).toBe('Connecting');
    await act(async () => h.emit({ event: 'output', sessionId: 'sess-round2', base64: btoa('banner'), endOffset: 6 }));
    expect(status()).toBe('Connecting');

    // 第二轮提示（服务器 RFC 4256 InfoRequest）：状态翻回 AwaitingAuth，
    // 提示行按新负载重建，且不叠加兜底行（避免双输入入口）。
    await act(async () => {
      h.emit({
        event: 'authPrompt', sessionId: 'sess-round2', name: 'conn-round2', instructions: 'round 2',
        prompts: [{ text: 'Second OTP:', echo: false }],
      });
    });
    await flush();
    expect(host.querySelector('[data-testid="terminal-tab-status"]')?.getAttribute('data-status')).toBe('AwaitingAuth');
    const row = host.querySelector('[data-terminal-auth-prompt]');
    expect(row).not.toBeNull();
    expect(row?.textContent).toContain('Second OTP:');
    expect(host.querySelector('[data-terminal-auth-fallback]')).toBeNull();
    await act(async () => h.emit({ event: 'connected', sessionId: 'sess-round2' }));
    expect(host.querySelector('[data-terminal-auth-prompt]')).toBeNull();
    expect(status()).toBeUndefined();
  });
});
