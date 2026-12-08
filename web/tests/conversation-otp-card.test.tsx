/** @vitest-environment jsdom */
// 会话内口令输入卡片（连接→对话）的最小 DOM 验收：
// 1) 请求出现时卡片与口令输入框可见（用户实际可见结果，而非内部状态）；
// 2) 提交把口令交给 onSubmit（不经过模型，直接走 provide_terminal_auth 通道）；
// 3) 提交失败保留输入与错误提示，用户可重试或放弃；
// 4) 取消交给 onDismiss。
import { describe, expect, it, vi } from 'vitest';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react';

import '@/i18n';
import { ConversationOtpCard } from '@/components/terminal/ConversationOtpCard';
import type { TerminalOtpRequest } from '@/lib/terminal-otp-bus';

// F4-8（评审 round 4）：缺这个标志时 act() 的批处理/刷新契约不生效，
// stderr 会刷 "not configured to support act(...)"，断言虽能过但属隐患。
Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

function mountCard(request: TerminalOtpRequest, handlers: {
  onSubmit: (sessionId: string, answers: string[]) => Promise<void>;
  onDismiss: (sessionId: string) => void;
}): { root: Root; container: HTMLElement } {
  const container = document.createElement('div');
  document.body.appendChild(container);
  const root = createRoot(container);
  act(() => {
    root.render(
      <ConversationOtpCard request={request} onSubmit={handlers.onSubmit} onDismiss={handlers.onDismiss} />,
    );
  });
  return { root, container };
}

const request: TerminalOtpRequest = {
  sessionId: 'sess-otp',
  message: 'Dynamic password:',
  label: 'webank',
  origin: { projectId: 'p1', taskId: 't1', runId: 'run-1' },
};

describe('ConversationOtpCard', () => {
  // React 受控输入：必须用原型 setter 赋值再派发 input 事件才能触发 onChange。
  const typeAnswer = (input: HTMLInputElement, value: string) => {
    const valueSetter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
    act(() => {
      valueSetter.call(input, value);
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
  };

  it('renders the passphrase input for the connection', () => {
    const { root, container } = mountCard(request, { onSubmit: vi.fn(), onDismiss: vi.fn() });
    const input = container.querySelector<HTMLInputElement>('input[type="password"]');
    expect(input).not.toBeNull();
    expect(input?.disabled).toBe(false);
    expect(container.textContent).toContain('webank');
    act(() => root.unmount());
    container.remove();
  });

  it('submits the typed answer through the provided channel', async () => {
    const onSubmit = vi.fn().mockResolvedValue(undefined);
    const onDismiss = vi.fn();
    const { root, container } = mountCard(request, { onSubmit, onDismiss });
    const input = container.querySelector<HTMLInputElement>('input[type="password"]')!;
    // 渲染顺序固定：[0]=提交，[1]=取消（i18n 默认 zh-CN，不用文案匹配）。
    const submit = container.querySelectorAll('button')[0] as HTMLButtonElement;;
    expect(submit.disabled).toBe(true);
    typeAnswer(input, '654321');
    expect(submit.disabled).toBe(false);
    await act(async () => {
      submit.click();
    });
    expect(onSubmit).toHaveBeenCalledWith('sess-otp', ['654321']);
    expect(onDismiss).not.toHaveBeenCalled();
    act(() => root.unmount());
    container.remove();
  });

  it('keeps the input and shows the error when the answer is rejected', async () => {
    const onSubmit = vi.fn().mockRejectedValue(new Error('rejected'));
    const { root, container } = mountCard(request, { onSubmit, onDismiss: vi.fn() });
    const input = container.querySelector<HTMLInputElement>('input[type="password"]')!;
    // 渲染顺序固定：[0]=提交，[1]=取消（i18n 默认 zh-CN，不用文案匹配）。
    const submit = container.querySelectorAll('button')[0] as HTMLButtonElement;;
    typeAnswer(input, 'wrong');
    await act(async () => {
      submit.click();
    });
    expect(container.querySelector('[role="alert"]')?.textContent).toBeTruthy();
    expect(container.querySelector<HTMLInputElement>('input[type="password"]')).not.toBeNull();
    act(() => root.unmount());
    container.remove();
  });

  it('hands dismissal to the parent instead of submitting', () => {
    const onDismiss = vi.fn();
    const onSubmit = vi.fn();
    const { root, container } = mountCard(request, { onSubmit, onDismiss });
    const cancel = container.querySelectorAll('button')[1] as HTMLButtonElement;;
    act(() => {
      cancel.click();
    });
    expect(onDismiss).toHaveBeenCalledWith('sess-otp');
    expect(onSubmit).not.toHaveBeenCalled();
    act(() => root.unmount());
    container.remove();
  });

  // C-10（评审 round 1）：同一会话进入新一轮（提示数量/内容变化）时，输入槽
  // 必须重建——旧实现没有任何同步，answers 仍是上一轮长度，提交时后端数量
  // 校验必然失败，且多出的输入框为空、缺的答案无法表达。
  it('rebuilds the answer slots when the prompt round changes (C-10)', async () => {
    const onSubmit = vi.fn().mockResolvedValue(undefined);
    const onDismiss = vi.fn();
    const { root, container } = mountCard(request, { onSubmit, onDismiss });
    const single = container.querySelector<HTMLInputElement>('input[type="password"]')!;
    typeAnswer(single, 'first-round');

    // 同一会话的第二轮：两个提示（用户名 + 口令）。
    act(() => {
      root.render(
        <ConversationOtpCard
          request={{
            ...request,
            message: 'round 2',
            prompts: [
              { text: 'User:', echo: true },
              { text: 'OTP:', echo: false },
            ],
          }}
          onSubmit={onSubmit}
          onDismiss={onDismiss}
        />,
      );
    });

    const inputs = Array.from(container.querySelectorAll<HTMLInputElement>('input'));
    expect(inputs).toHaveLength(2);
    expect(inputs[0].value).toBe('');
    expect(inputs[1].value).toBe('');
    typeAnswer(inputs[0], 'ops');
    typeAnswer(inputs[1], '123456');

    const submit = container.querySelectorAll('button')[0] as HTMLButtonElement;
    await act(async () => {
      submit.click();
    });
    expect(onSubmit).toHaveBeenCalledWith('sess-otp', ['ops', '123456']);
    act(() => root.unmount());
    container.remove();
  });

  // C-10：reconcile 可能用内容相同的**新数组**（引用变化）驱动重渲染——
  // 那不算新一轮，绝不能清空用户正在输入的答案。
  it('keeps typed answers when an identical prompt array is re-delivered (C-10)', () => {
    const onSubmit = vi.fn();
    const onDismiss = vi.fn();
    const { root, container } = mountCard(request, { onSubmit, onDismiss });
    const input = container.querySelector<HTMLInputElement>('input[type="password"]')!;
    typeAnswer(input, 'keep-me');

    act(() => {
      root.render(
        <ConversationOtpCard
          request={{ ...request, prompts: [{ text: '', echo: false }] }}
          onSubmit={onSubmit}
          onDismiss={onDismiss}
        />,
      );
    });

    expect(container.querySelector<HTMLInputElement>('input[type="password"]')!.value).toBe('keep-me');
    act(() => root.unmount());
    container.remove();
  });

  // F4-1（评审 round 4）：合法的 0 提示轮保持在卡片里也是 0 个输入框
  // （壳层会直接空答、不创建请求；这里是防御性断言）。
  it('renders no input for a legitimate zero-prompt request (F4-1)', () => {
    const { root, container } = mountCard(
      { ...request, prompts: [] },
      { onSubmit: vi.fn(), onDismiss: vi.fn() },
    );
    expect(container.querySelectorAll('input')).toHaveLength(0);
    act(() => root.unmount());
    container.remove();
  });
});
