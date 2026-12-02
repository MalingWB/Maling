// C-2 / C-7（评审 round 2）：authPrompt 事件负载归一化契约。
//
// TerminalPanel 与 App 壳层两个订阅点共用 normalizeAuthPromptEvent，防御必须
// 对称：旧负载 {message}、新契约 {instructions, prompts}、契约违反（prompts
// 缺失/非数组/元素非法）都要映射到同一种可用形态，任何一路都不抛 TypeError。
// 合法的 0 提示数组（RFC 4256 信息请求）必须保持为空数组——0 提示自动提交
// 契约依赖它。
import { describe, expect, it } from 'vitest';
import { normalizeAuthPromptEvent, normalizeAuthPromptPrompts } from '@/lib/terminal-auth-prompt';

describe('normalizeAuthPromptEvent (C-2)', () => {
  it('normalizes the legacy {message} payload into a single masked prompt', () => {
    const normalized = normalizeAuthPromptEvent({ sessionId: 's1', message: 'Enter OTP' });
    expect(normalized.instructions).toBe('Enter OTP');
    expect(normalized.prompts).toEqual([{ text: '', echo: false }]);
    expect(normalized.name).toBeNull();
  });

  it('passes the new-contract payload through, including a legal empty prompts array', () => {
    const normalized = normalizeAuthPromptEvent({
      sessionId: 's1',
      name: 'conn-a',
      instructions: 'Two-factor',
      prompts: [{ text: 'Username:', echo: true }, { text: 'Password:', echo: false }],
    });
    expect(normalized.name).toBe('conn-a');
    expect(normalized.instructions).toBe('Two-factor');
    expect(normalized.prompts).toEqual([
      { text: 'Username:', echo: true },
      { text: 'Password:', echo: false },
    ]);

    // RFC 4256 信息请求：合法 0 提示保持为空（0 提示自动提交契约依赖它）。
    const empty = normalizeAuthPromptEvent({
      sessionId: 's1', instructions: '', prompts: [],
    });
    expect(empty.prompts).toEqual([]);
  });

  it('never throws on contract violations: missing or non-array prompts (C-7)', () => {
    const missing = normalizeAuthPromptEvent({ sessionId: 's1', instructions: 'x' });
    expect(missing.prompts).toEqual([{ text: '', echo: false }]);

    const nonArray = normalizeAuthPromptEvent({ sessionId: 's1', instructions: 'x', prompts: 'oops' });
    expect(nonArray.prompts).toEqual([{ text: '', echo: false }]);

    const invalidElements = normalizeAuthPromptEvent({
      sessionId: 's1', instructions: 'x', prompts: [null, 42, { echo: false }],
    });
    expect(invalidElements.prompts).toEqual([{ text: '', echo: false }]);

    const nullEvent = normalizeAuthPromptEvent(null);
    expect(nullEvent.prompts).toEqual([{ text: '', echo: false }]);
    expect(nullEvent.instructions).toBe('');
  });

  it('falls back instructions -> message -> empty for the display copy', () => {
    expect(normalizeAuthPromptEvent({ instructions: 'a', message: 'b' }).instructions).toBe('a');
    expect(normalizeAuthPromptEvent({ message: 'b' }).instructions).toBe('b');
    expect(normalizeAuthPromptEvent({}).instructions).toBe('');
  });

  it('keeps the origin locator through normalization', () => {
    const origin = { projectId: 'p', taskId: 't', runId: 'r' };
    expect(normalizeAuthPromptEvent({ origin }).origin).toEqual(origin);
    expect(normalizeAuthPromptEvent({}).origin).toBeNull();
  });

  it('normalizeAuthPromptPrompts distinguishes legacy from legal-empty', () => {
    // 旧负载：无论 prompts 是什么都归一为单提示。
    expect(normalizeAuthPromptPrompts(undefined, true)).toEqual([{ text: '', echo: false }]);
    expect(normalizeAuthPromptPrompts([], true)).toEqual([{ text: '', echo: false }]);
    // 新契约：合法空数组保持空。
    expect(normalizeAuthPromptPrompts([], false)).toEqual([]);
  });
});
