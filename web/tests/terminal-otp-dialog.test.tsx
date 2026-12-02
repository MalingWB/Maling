/** @vitest-environment jsdom */
// C-9（评审 round 1）：OTP 弹窗的答案必须只在「提示内容真正变化」时重置。
// 事件重放 / reconcile 会用内容相同的新数组驱动重渲染——引用变化不算新轮次，
// 不能清空用户已输入的答案。旧实现的 useEffect 依赖 `otp.prompts` 引用，
// 一次重建就把输入抹掉（用户输入过程被打断）。
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react';

import '@/i18n';
import { TerminalOtpDialog, type TerminalOtpDialogState } from '@/components/terminal/TerminalOtpDialog';

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  document.body.replaceChildren();
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
});

// F4-8：Radix Dialog 会 portal 到 body 并挂监听，不 unmount 会跨用例泄漏。
afterEach(() => {
  act(() => root.unmount());
  document.body.replaceChildren();
});

const renderDialog = async (otp: TerminalOtpDialogState) => {
  await act(async () => {
    root.render(
      <TerminalOtpDialog otp={otp} onSubmit={vi.fn().mockResolvedValue(undefined)} onClose={vi.fn()} />,
    );
  });
};

const answerInput = (): HTMLInputElement =>
  document.querySelector('[data-terminal-otp-dialog="true"] input[type="password"]') as HTMLInputElement;

const typeAnswer = (input: HTMLInputElement, value: string) => {
  const valueSetter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
  act(() => {
    valueSetter.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
};

const base: TerminalOtpDialogState = {
  sessionId: 'sess-otp-dialog',
  message: 'Dynamic password:',
  prompts: [{ text: 'OTP:', echo: false }],
  label: 'webank',
};

describe('TerminalOtpDialog answer reset (C-9)', () => {
  it('keeps the typed answer when an identical prompt array is re-delivered', async () => {
    await renderDialog(base);
    const input = answerInput();
    expect(input).not.toBeNull();
    typeAnswer(input, '654321');
    expect(answerInput().value).toBe('654321');

    // Same content, new array reference (what a reconcile/event replay does).
    await renderDialog({ ...base, prompts: [{ text: 'OTP:', echo: false }] });
    expect(answerInput().value).toBe('654321');
  });

  it('resets the answer when the prompt round actually changes', async () => {
    await renderDialog(base);
    typeAnswer(answerInput(), '654321');

    // A genuinely new round: different prompt text.
    await renderDialog({ ...base, prompts: [{ text: 'Verification code:', echo: false }] });
    expect(answerInput().value).toBe('');
  });

  it('resets the answer when a different session arrives', async () => {
    await renderDialog(base);
    typeAnswer(answerInput(), '654321');

    await renderDialog({ ...base, sessionId: 'sess-other' });
    expect(answerInput().value).toBe('');
  });

  // F4-1（评审 round 4）：合法的 0 提示轮（RFC 4256 InfoRequest）绝不能伪造
  // 输入框——否则用户提交 1 个答案，与后端 prompt_count=0 不符 → AuthFailed。
  it('renders no input for a legitimate zero-prompt round (F4-1)', async () => {
    await renderDialog({ ...base, prompts: [] });
    expect(document.querySelectorAll('[data-terminal-otp-dialog="true"] input')).toHaveLength(0);
  });
});
