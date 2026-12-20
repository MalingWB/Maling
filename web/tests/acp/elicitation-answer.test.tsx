/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ElicitationCard, type ElicitationSchema } from '@/components/acp/ElicitationCard';
import '@/i18n';

let root: Root;
let host: HTMLDivElement;
const options = [{ const: 'preset', title: '预设' }];
const custom = { type: 'string', description: '补充说明' } as const;
const single = { type: 'string', oneOf: options } as const;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  host = document.body.appendChild(document.createElement('div'));
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
});

async function openAnswer(properties: ElicitationSchema['properties']) {
  const onRespond = vi.fn();
  await act(async () => root.render(<ElicitationCard elicitationId="question" message="请选择"
    schema={{ type: 'object', properties }} onRespond={onRespond} />));
  await act(async () => host.querySelector('button .lucide-pencil')!.closest('button')!.click());
  return onRespond;
}

async function write(field: HTMLTextAreaElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(field, value);
    field.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function enter(field: HTMLElement, init: KeyboardEventInit = {}) {
  const event = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true, ...init });
  await act(async () => { field.dispatchEvent(event); });
  return event;
}

it.each([
  ['single', { q: single, q_custom: custom }, 'q_custom'],
  ['multi', { q: { type: 'array', items: { anyOf: options } }, q_custom: custom }, 'q_custom'],
  ['text', { answer: custom }, 'answer'],
] as const)('wraps long %s answers in a bounded scroller and preserves line breaks on submit', async (_, fields, key) => {
  const respond = await openAnswer(fields);
  const field = host.querySelector('textarea');
  expect(field).not.toBeNull();
  expect(document.activeElement).toBe(field);
  expect(field!.wrap).toBe('soft');
  expect(field!.className).toContain('[field-sizing:content]');
  expect(field!.className).toContain('max-h-[min(');
  expect(field!.className).toContain('overflow-y-auto');
  const answer = '第一行\n' + 'LongAnswer'.repeat(150);
  await write(field!, answer);
  expect((await enter(field!, { shiftKey: true })).defaultPrevented).toBe(false);
  expect(respond).not.toHaveBeenCalled();
  expect((await enter(field!)).defaultPrevented).toBe(true);
  expect(respond).toHaveBeenCalledExactlyOnceWith({ [key]: answer });
});

it.each(['', '先前的回答'])('submits only the selected presets after leaving a multi-select custom answer "%s"', async text => {
  const presets = [...options, { const: 'next', title: '另一项' }];
  const respond = await openAnswer({ q: { type: 'array', items: { anyOf: presets } }, q_custom: custom });
  await write(host.querySelector('textarea')!, text);
  for (const option of host.querySelectorAll<HTMLButtonElement>('button[aria-pressed]')) {
    await act(async () => option.click());
    expect(option.getAttribute('aria-pressed')).toBe('true');
  }
  await act(async () => host.querySelector<HTMLButtonElement>('button.bg-primary')!.click());
  expect(respond).toHaveBeenCalledExactlyOnceWith({ q: ['preset', 'next'] });
  expect(host.querySelector('textarea')).toBeNull();
});

it('retains the active draft through a refreshed request snapshot but resets for another request', async () => {
  const fields = { q: single, q_custom: custom };
  const respond = await openAnswer(fields);
  await write(host.querySelector('textarea')!, '第一段\n第二段');
  const refresh = (elicitationId: string) => act(async () => root.render(
    <ElicitationCard elicitationId={elicitationId} message="请选择"
      schema={{ type: 'object', properties: structuredClone(fields) }} onRespond={respond} />,
  ));
  await refresh('question');
  expect(host.querySelector('textarea')?.value).toBe('第一段\n第二段');
  await refresh('other-question');
  expect(host.querySelector('textarea')).toBeNull();
  expect(host.querySelector('button[aria-pressed]')?.getAttribute('aria-pressed')).toBe('false');
});

it('keeps input method confirmation separate from submitting an answer', async () => {
  const respond = await openAnswer({ q: single, q_custom: custom });
  const field = host.querySelector('textarea')!;
  await write(field, '中文');
  await enter(field, { isComposing: true });
  await enter(field, { keyCode: 229 });
  expect(respond).not.toHaveBeenCalled();
});

it('restores a multiline answer when going back and submits the edited value under its own key', async () => {
  const respond = await openAnswer({ q: single, q_custom: custom, next: single });
  const answer = '第一段\n第二段';
  const forward = async () => act(async () => host.querySelector<HTMLButtonElement>('button.bg-primary')!.click());
  await write(host.querySelector('textarea')!, answer);
  await forward();
  await act(async () => host.querySelector('.lucide-chevron-left')!.closest('button')!.click());
  const restored = host.querySelector('textarea')!;
  expect(restored.value).toBe(answer);
  await write(restored, '  ');
  expect(host.querySelector<HTMLButtonElement>('button.bg-primary')!.disabled).toBe(true);
  await enter(restored);
  expect(host.querySelector('textarea')).toBe(restored);
  await write(restored, answer + '。');
  await forward();
  await act(async () => host.querySelector<HTMLButtonElement>('button[aria-pressed]')!.click());
  await forward();
  expect(respond).toHaveBeenCalledExactlyOnceWith({ q_custom: answer + '。', next: 'preset' });
});
