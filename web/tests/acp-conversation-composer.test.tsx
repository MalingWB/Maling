/** @vitest-environment jsdom */

import React, { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { AcpConversationComposer } from '@/components/conversation/AcpConversationComposer';
import { ReadOnlyExperience } from '@/components/ReadOnlyExperience';
import { SlashCommandMenu } from '@/components/conversation/SlashCommandMenu';
import { ACP_SESSION_COMPOSER_LAYOUT } from '@/lib/conversation-composer-layout';
import '@/i18n';
import { deriveAcpRuntimeComposerState } from '@/lib/acp-runtime-composer-state';
import type { ConversationAttemptLifecycleVm } from '@/types';

globalThis.IS_REACT_ACT_ENVIRONMENT = true;

type ComposerProps = React.ComponentProps<typeof AcpConversationComposer>;

function baseProps(overrides: Partial<ComposerProps> = {}): ComposerProps {
  return {
    prompt: '',
    onPromptChange: vi.fn(),
    onHistoryTextCommit: vi.fn(),
    canSubmitHistory: true,
    onSubmit: vi.fn(),
    sending: false,
    attachments: [],
    quotes: [],
    workspaceFiles: [],
    contextError: null,
    onRemoveQuote: vi.fn(),
    onRemoveWorkspaceFile: vi.fn(),
    onOpenWorkspaceFile: vi.fn(),
    onRemoveAttachment: vi.fn(),
    onPreviewAttachment: vi.fn(),
    onClearAttachments: vi.fn(),
    fileError: null,
    slashGroups: [],
    slashMenuOpen: false,
    slashMenuActiveIndex: 0,
    onSlashMenuActiveIndexChange: vi.fn(),
    onSlashMenuDismiss: vi.fn(),
    onSlashMenuSelect: vi.fn(),
    textareaRef: React.createRef<HTMLTextAreaElement>(),
    committedSlashCommand: null,
    placeholder: '继续会话...',
    inputDisabled: false,
    onTextareaKeyDown: vi.fn(),
    onDragEnter: vi.fn(),
    onDragOver: vi.fn(),
    onDrop: vi.fn(),
    onPaste: vi.fn(),
    fileInputRef: React.createRef<HTMLInputElement>(),
    onFilesChange: vi.fn(),
    onPickFiles: vi.fn(),
    canStop: false,
    stopInProgress: false,
    stopCommandInFlight: false,
    onStop: vi.fn(),
    canSubmit: true,
    sendButtonBusy: false,
    showRuntimeContinue: false,
    runtimeContinueKind: null,
    runtimeContinueSubmitting: false,
    onRuntimeContinue: vi.fn(),
    configBar: null,
    attachedPanelVisible: true,
    integratedInfoTab: false,
    queueSubmit: true,
    ...overrides,
  };
}

describe('AcpConversationComposer', () => {
  let host: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    vi.stubGlobal('ResizeObserver', class {
      observe() {}
      unobserve() {}
      disconnect() {}
    });
    Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', {
      configurable: true,
      value: vi.fn(),
    });
    host = document.createElement('div');
    document.body.appendChild(host);
    root = createRoot(host);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    host.remove();
    vi.unstubAllGlobals();
    Reflect.deleteProperty(HTMLElement.prototype, 'scrollIntoView');
  });

  async function renderComposer(props: Partial<ComposerProps> = {}) {
    await act(async () => root.render(<AcpConversationComposer {...baseProps(props)} />));
  }

  it('keeps the native caret above both inline skills and uses the skill menu icon', async () => {
    await renderComposer({ prompt: '〔✦pretext〕niha〔✦pretext〕', agentIconSrc: '/agent-icons/claude.svg' });
    const input = host.querySelector<HTMLTextAreaElement>('textarea:not([aria-hidden])')!;
    expect(input.style.caretColor).toBe('var(--foreground)');
    expect(input.classList.contains('relative')).toBe(true);
    expect(input.classList.contains('z-[1]')).toBe(true);
    expect(input.classList.contains('selection:text-transparent')).toBe(true);
    expect(input.classList.contains('selection:bg-primary/20')).toBe(true);
    expect(input.classList.contains('transition-shadow')).toBe(true);
    expect(input.classList.contains('transition-[color,box-shadow]')).toBe(false);
    expect(host.querySelectorAll('[data-inline-skill] .lucide-wand-sparkles')).toHaveLength(2);
    expect(host.querySelector('[data-inline-skill] img')).toBeNull();
    expect(host.querySelector('[data-inline-skill]')?.parentElement?.classList.contains('pointer-events-none')).toBe(true);
    input.focus();
    input.setSelectionRange(input.value.length, input.value.length);
    await act(async () => { input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true })); });
    expect(input.selectionStart).toBe(input.value.lastIndexOf('〔'));
  });

  it('removes only the clicked skill and keeps the native command, surrounding text and caret', async () => {
    const onSubmit = vi.fn();
    const update = vi.fn();
    const before = ' 甲〔✦build〕 🐈 ';
    const after = ' 乙〔✦test〕';
    function Draft() {
      const [prompt, setPrompt] = React.useState('/review' + before + '〔✦build〕' + after);
      return <AcpConversationComposer {...baseProps({ prompt, onSubmit,
        committedSlashCommand: { kind: 'command', prefix: '/review', description: 'Review' },
        onPromptChange: next => { update(next); setPrompt(next); },
      })} />;
    }
    await act(async () => root.render(<Draft />));
    const input = host.querySelector<HTMLTextAreaElement>('textarea:not([aria-hidden])')!;
    const buttons = host.querySelectorAll<HTMLButtonElement>('[data-inline-skill="build"] button');
    expect(buttons).toHaveLength(2);
    expect(buttons[1].getAttribute('aria-label')).toBe('移除: build');
    expect(buttons[1].closest('[aria-hidden="true"]')).toBeNull();
    expect(buttons[1].querySelector('.lucide-x')).not.toBeNull();
    input.setSelectionRange(0, input.value.length);
    await act(async () => buttons[1].click());
    expect(update).toHaveBeenCalledExactlyOnceWith('/review' + before + after);
    expect(input.value).toBe(before + after);
    expect(document.activeElement).toBe(input);
    expect([input.selectionStart, input.selectionEnd]).toEqual([before.length, before.length]);
    expect(onSubmit).not.toHaveBeenCalled();
  });

  it('deletes a selection across skills as one edit and retains the hidden command prefix', async () => {
    const update = vi.fn();
    const text = ' 前〔✦build〕 and 〔✦test〕尾';
    await renderComposer({
      prompt: '/review' + text, onPromptChange: update,
      committedSlashCommand: { kind: 'command', prefix: '/review', description: 'Review' },
    });
    const input = host.querySelector<HTMLTextAreaElement>('textarea:not([aria-hidden])')!;
    input.setSelectionRange(text.indexOf('build'), text.indexOf('test') + 1);
    const press = async (isComposing: boolean) => {
      const event = new KeyboardEvent('keydown', { key: 'Delete', isComposing, bubbles: true, cancelable: true });
      await act(async () => { input.dispatchEvent(event); });
      return event.defaultPrevented;
    };
    expect(await press(true)).toBe(false);
    expect(update).not.toHaveBeenCalled();
    expect(await press(false)).toBe(true);
    expect(update).toHaveBeenCalledExactlyOnceWith('/review 前尾');
  });

  it('restores the exact ordered sources on native undo and redo without borrowing from another draft', async () => {
    const original = '〔✦review@./skills/one〕 + 〔✦review@~/skills/two〕';
    const compact = '〔✦review〕 + 〔✦review〕';
    const update = vi.fn();
    let replaceDraft!: (prompt: string) => void;
    function Draft() {
      const [prompt, setPrompt] = React.useState('/verify ' + original);
      replaceDraft = setPrompt;
      return <AcpConversationComposer {...baseProps({
        prompt, committedSlashCommand: { kind: 'command', prefix: '/verify', description: 'Verify' },
        onPromptChange: next => { update(next); setPrompt(next); },
      })} />;
    }
    await act(async () => root.render(<Draft />));
    const input = host.querySelector<HTMLTextAreaElement>('textarea:not([aria-hidden])')!;
    const edit = async (value: string, inputType: string) => {
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(input, value);
        input.dispatchEvent(new InputEvent('input', { bubbles: true, inputType }));
      });
    };
    await edit(' t', 'insertText');
    await edit(' temporary', 'insertText');
    await edit(' ' + compact, 'historyUndo');
    expect(update).toHaveBeenLastCalledWith('/verify ' + original);
    expect(input.value).toBe(' ' + compact);
    await edit(' temporary', 'historyRedo');
    expect(update).toHaveBeenLastCalledWith('/verify temporary');
    await edit(' ' + compact, 'historyUndo');
    expect(update).toHaveBeenLastCalledWith('/verify ' + original);
    await edit('other', 'insertText');
    await act(async () => replaceDraft('/verify new draft'));
    await edit(' ' + compact, 'historyUndo');
    expect(update.mock.lastCall?.[0]).not.toContain('@');
  });

  it('keeps prose while deduplicating pasted skills by source', async () => {
    const first = '〔✦review@./.claude/skills/aaa〕';
    const second = '〔✦review@~/.claude/skills/zzz〕';
    function Draft() {
      const [prompt, setPrompt] = React.useState(first);
      return <AcpConversationComposer {...baseProps({ prompt, onPromptChange: setPrompt })} />;
    }
    await act(async () => root.render(<Draft />));
    const input = host.querySelector<HTMLTextAreaElement>('textarea:not([aria-hidden])')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(input, input.value + 'A' + first + 'B' + second);
      input.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertFromPaste' }));
    });
    expect(input.value).toBe('〔✦review〕AB〔✦review〕');
    expect(host.textContent).not.toContain('.claude/skills/');
    expect(host.querySelectorAll('[data-inline-skill="review"]')).toHaveLength(2);
  });

  it('shows only the hovered path and keeps the source when copying and cutting a compact label', async () => {
    const first = '〔✦inspect@~/.codex/skills/perf〕';
    const second = '〔✦inspect@./.codex/skills/safety〕';
    const onPromptChange = vi.fn();
    await renderComposer({ prompt: first + second, onPromptChange });
    const input = host.querySelector<HTMLTextAreaElement>('textarea:not([aria-hidden])')!;
    const chips = host.querySelectorAll<HTMLElement>('[data-inline-skill]');
    expect(input.value).toBe('〔✦inspect〕〔✦inspect〕');
    expect(host.textContent).not.toContain('skills/');
    expect(document.querySelector('[role=tooltip]')).toBeNull();
    Object.defineProperty(document, 'elementsFromPoint', { configurable: true, value: () => [input, chips[1]] });
    try {
      await act(async () => {
        input.dispatchEvent(new MouseEvent('pointermove', { clientX: 80 }));
        await new Promise(requestAnimationFrame);
      });
      expect(document.querySelector('[role=tooltip]')?.textContent).toBe('./.codex/skills/safety/SKILL.md');
      await act(async () => { input.dispatchEvent(new MouseEvent('pointerleave')); });
      expect(document.querySelector('[role=tooltip]')).toBeNull();
      input.setSelectionRange('〔✦inspect〕'.length, input.value.length);
      for (const type of ['copy', 'cut']) {
        const event = new Event(type, { bubbles: true, cancelable: true });
        const setData = vi.fn();
        Object.defineProperty(event, 'clipboardData', { value: { setData } });
        await act(async () => { input.dispatchEvent(event); });
        expect(setData).toHaveBeenCalledWith('text/plain', second);
      }
      expect(onPromptChange).toHaveBeenCalledExactlyOnceWith(first);
    } finally {
      Reflect.deleteProperty(document, 'elementsFromPoint');
    }
  });

  it('accepts pasting the same skill back immediately after removing it', async () => {
    const initial = '前〔✦build〕尾';
    function Draft() {
      const [prompt, setPrompt] = React.useState(initial);
      return <AcpConversationComposer {...baseProps({ prompt, onPromptChange: setPrompt })} />;
    }
    await act(async () => root.render(<Draft />));
    const input = host.querySelector<HTMLTextAreaElement>('textarea:not([aria-hidden])')!;
    await act(async () => host.querySelector<HTMLButtonElement>('[data-inline-skill] button')!.click());
    expect(input.value).toBe('前尾');
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(input, initial);
      input.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertFromPaste' }));
    });
    expect(input.value).toBe(initial);
    expect(host.querySelector('[data-inline-skill="build"] button')).not.toBeNull();
  });

  it('tracks hover through the textarea once per frame without capturing clicks on skill names', async () => {
    const onPromptChange = vi.fn();
    await renderComposer({ prompt: '〔✦build〕 and 〔✦build〕', onPromptChange });
    const input = host.querySelector<HTMLTextAreaElement>('textarea:not([aria-hidden])')!;
    const [first, second] = host.querySelectorAll<HTMLElement>('[data-inline-skill]');
    const hit = vi.fn((x: number) => [input, x < 50 ? first : second]);
    Object.defineProperty(document, 'elementsFromPoint', { configurable: true, value: hit });
    const move = (clientX: number) => input.dispatchEvent(new MouseEvent('pointermove', { clientX }));
    try {
      move(10);
      move(80);
      await new Promise(requestAnimationFrame);
      expect(hit).toHaveBeenCalledTimes(1);
      expect(first.hasAttribute('data-hovered')).toBe(false);
      expect(second.hasAttribute('data-hovered')).toBe(true);
      input.dispatchEvent(new MouseEvent('pointerleave'));
      expect(second.hasAttribute('data-hovered')).toBe(false);
      move(80);
      await renderComposer({ prompt: 'plain' });
      await new Promise(requestAnimationFrame);
      expect(hit).toHaveBeenCalledTimes(1);
      expect(onPromptChange).not.toHaveBeenCalled();
    } finally {
      Reflect.deleteProperty(document, 'elementsFromPoint');
    }
  });

  it('omits command and skill removal buttons while the composer is disabled', async () => {
    await renderComposer({
      prompt: '/review 〔✦build〕', inputDisabled: true,
      committedSlashCommand: { kind: 'command', prefix: '/review', description: 'Review', onRemove: vi.fn() },
    });
    expect(host.querySelector('[data-slash-tag-kind="command"]')?.textContent).toContain('review');
    expect(host.querySelector('[data-slash-tag-kind="command"] .lucide-x')).toBeNull();
    expect(host.querySelector('[data-inline-skill] .lucide-wand-sparkles')).not.toBeNull();
    expect(host.querySelector('[data-inline-skill] button')).toBeNull();
  });

  it.each(['failed', 'cancelled'] as const)(
    'restores send after an ACP %s terminal notification despite stale local busy flags',
    async (terminalStatus) => {
      const onStop = vi.fn();
      const onSubmit = vi.fn();
      const lifecycle: ConversationAttemptLifecycleVm = {
        runtime: { status: 'completed', outcome: null, pauseReason: null, resumable: false, current: false, active: false, continuable: false, phase: 'terminal' },
        control: { mode: 'non-runtime-controlled' },
        acp: { sessionAvailability: 'established', liveTurnActivity: 'running', latestTurnStatus: 'none', stopping: false, turnId: 'turn-1' },
        displayStatus: 'running',
        runtimeDisplay: { code: 'completed', tone: 'neutral', icon: 'dot', terminal: true, resumable: false, reasonCode: null, blockingError: false },
        continueKind: null,
        composer: { mode: 'normal', submitTarget: 'acp-prompt', processingKind: 'processing', statusKey: null, canStop: true, lockInput: false },
      };
      const renderState = async (stopping: boolean, localTurnId = 'turn-1') => {
        const state = deriveAcpRuntimeComposerState({
          lifecycle, workflowValid: true, hasPayload: true, waitingForUserInteraction: false,
          sending: true, awaitingResponse: true, waitingForOptimisticPrompt: false,
          localTurnId, cancelling: stopping, stopCommandPending: stopping,
          turnAccepted: true, hasResponseAfterTurn: false, hasTimelineItems: true,
          hasEffectiveEvents: true, timelineProcessingKind: 'tool',
        });
        await renderComposer({
          prompt: 'try again', queueSubmit: false, onStop, onSubmit,
          inputDisabled: state.inputDisabled, canSubmit: state.canSubmit,
          canStop: state.canStop, stopInProgress: state.stopInProgress,
          stopCommandInFlight: state.stopCommandInFlight,
          sendButtonBusy: state.statusActive,
        });
      };
      const sendButton = () => host.querySelector<HTMLButtonElement>('[data-acp-send="true"]')!;
      await renderState(false);
      expect(sendButton().disabled).toBe(true);
      if (terminalStatus === 'cancelled') {
        const stop = [...host.querySelectorAll<HTMLButtonElement>('button')].find((button) => button.textContent === '停止')!;
        expect(stop).toBeDefined();
        await act(async () => stop.click());
        expect(onStop).toHaveBeenCalledTimes(1);
        lifecycle.acp.stopping = true;
        lifecycle.acp.liveTurnActivity = 'cancel-requested';
        lifecycle.composer.mode = 'stopping';
        await renderState(true);
        expect(sendButton().disabled).toBe(true);
        const stopping = [...host.querySelectorAll<HTMLButtonElement>('button')].find((button) => button.textContent?.includes('正在停止'));
        expect(stopping?.disabled).toBe(true);
      }
      lifecycle.acp.liveTurnActivity = 'idle';
      lifecycle.acp.latestTurnStatus = terminalStatus;
      lifecycle.acp.stopping = false;
      await renderState(terminalStatus === 'cancelled');
      expect(sendButton().disabled).toBe(false);
      expect(sendButton().querySelector('.animate-spin')).toBeNull();
      expect(host.querySelector<HTMLTextAreaElement>('textarea')?.disabled).toBe(false);
      expect(host.textContent).not.toContain('正在停止');
      await act(async () => sendButton().click());
      expect(onSubmit).toHaveBeenCalledTimes(1);
      lifecycle.acp = { ...lifecycle.acp, turnId: 'turn-2', liveTurnActivity: 'running', latestTurnStatus: 'none' };
      lifecycle.composer.mode = 'normal';
      await renderState(false, 'turn-2');
      expect(sendButton().disabled).toBe(true);
      expect(host.textContent).toContain('停止');
    },
  );

  it('keeps a backend-only stopping turn retryable so a repeated Stop can settle it', async () => {
    // After a restart the persisted lifecycle still says stopping, but no
    // local stop command is in flight. Stop must stay clickable.
    const onStop = vi.fn();
    const lifecycle: ConversationAttemptLifecycleVm = {
      runtime: { status: 'paused', outcome: null, pauseReason: 'process-interrupted', resumable: true, current: true, active: false, continuable: true, phase: 'paused' },
      control: { mode: 'non-runtime-controlled' },
      acp: { sessionAvailability: 'established', liveTurnActivity: 'cancel-requested', latestTurnStatus: 'none', stopping: true, turnId: 'turn-1' },
      displayStatus: 'cancelling',
      runtimeDisplay: { code: 'paused', tone: 'warning', icon: 'pause', terminal: false, resumable: false, reasonCode: null, blockingError: false },
      continueKind: null,
      composer: { mode: 'normal', submitTarget: 'none', processingKind: 'processing', statusKey: null, canStop: false, lockInput: true },
    };
    const renderState = async (localStopPending: boolean) => {
      const state = deriveAcpRuntimeComposerState({
        lifecycle, workflowValid: true, hasPayload: false, waitingForUserInteraction: false,
        sending: false, awaitingResponse: false, waitingForOptimisticPrompt: false,
        localTurnId: null, cancelling: localStopPending, stopCommandPending: localStopPending,
        turnAccepted: false, hasResponseAfterTurn: false, hasTimelineItems: true,
        hasEffectiveEvents: true, timelineProcessingKind: 'tool',
      });
      await renderComposer({
        onStop, inputDisabled: state.inputDisabled, canSubmit: state.canSubmit,
        canStop: state.canStop, stopInProgress: state.stopInProgress,
        stopCommandInFlight: state.stopCommandInFlight, sendButtonBusy: state.statusActive,
      });
    };
    const stopButton = () => [...host.querySelectorAll<HTMLButtonElement>('button')]
      .find((button) => button.textContent?.includes('正在停止'));

    await renderState(false);
    expect(stopButton()).toBeDefined();
    expect(stopButton()!.disabled).toBe(false);
    await act(async () => stopButton()!.click());
    expect(onStop).toHaveBeenCalledTimes(1);

    await renderState(true);
    expect(stopButton()!.disabled).toBe(true);
  });

  it('keeps the demo composer visible while blocking input, attachments and submission', async () => {
    const props = baseProps({ prompt: 'existing draft', canSubmit: true, canStop: true, showRuntimeContinue: true });
    await act(async () => root.render(<ReadOnlyExperience.Provider value={true}><AcpConversationComposer {...props} /></ReadOnlyExperience.Provider>));
    const textarea = host.querySelector('textarea')!;
    expect(textarea).not.toBeNull();
    expect(textarea.disabled).toBe(true);
    expect(textarea.value).toBe('');
    expect(textarea.placeholder).toContain('Demo');
    const buttons = [...host.querySelectorAll('button')];
    expect(buttons.length).toBeGreaterThan(0);
    await act(async () => buttons.forEach((button) => button.click()));
    expect(props.onSubmit).not.toHaveBeenCalled();
    expect(props.onPickFiles).not.toHaveBeenCalled();
    expect(props.onStop).not.toHaveBeenCalled();
    expect(props.onRuntimeContinue).not.toHaveBeenCalled();
  });

  it('does not render an empty attachment spacer between an attached queue and the prompt input', async () => {
    await renderComposer({ attachments: [], attachedPanelVisible: true });

    const composerRoot = host.querySelector('[data-conversation-composer="acp"]');
    expect(composerRoot?.querySelector('[data-acp-composer-attachment-row="true"]')).toBeNull();
    expect(composerRoot?.querySelector('[class*="rounded-t-none"]')).toBeTruthy();
  });

  it('renders config, workflow continuation, and send in one bottom command bar', async () => {
    await renderComposer({ showRuntimeContinue: true, roleChip: <span data-test-role>role</span>, configBar: <span data-test-config="true">config</span> });

    const commandBar = host.querySelector('[data-acp-composer-command-bar="true"]');
    const continueButton = host.querySelector('[data-acp-continue-workflow="true"]');
    const sendButton = host.querySelector('[data-acp-send="true"]');
    const config = host.querySelector('[data-test-config="true"]');
    expect(commandBar).toBeTruthy();
    expect(continueButton).toBeTruthy();
    expect(sendButton).toBeTruthy();
    expect(commandBar?.contains(continueButton)).toBe(true);
    expect(commandBar?.contains(sendButton)).toBe(true);
    expect(commandBar?.contains(config)).toBe(true);
    expect(commandBar?.lastElementChild?.contains(config)).toBe(true);
    expect(commandBar?.firstElementChild?.querySelector('[data-test-role]')).toBeTruthy();
    expect(commandBar?.className).toBe(ACP_SESSION_COMPOSER_LAYOUT.commandBarClassName);
    expect(sendButton?.className).toContain(ACP_SESSION_COMPOSER_LAYOUT.actionButtonClassName);
  });

  it('uses the shared send eligibility for continue labels and action hints', async () => {
    await renderComposer({
      canSubmit: false,
      queueSubmit: false,
      showRuntimeContinue: true,
      runtimeContinueKind: 'continue-current-attempt',
    });

    let continueButton = host.querySelector<HTMLButtonElement>('[data-acp-continue-workflow="true"]');
    let sendButton = host.querySelector<HTMLButtonElement>('[data-acp-send="true"]');
    expect(continueButton?.textContent).toContain('继续工作流');
    expect(continueButton?.getAttribute('aria-label')).toBe('继续运行工作流');
    expect(sendButton?.getAttribute('aria-label')).toBe('发送消息');

    await renderComposer({
      prompt: '请继续',
      canSubmit: true,
      queueSubmit: false,
      showRuntimeContinue: true,
      runtimeContinueKind: 'continue-current-attempt',
    });
    continueButton = host.querySelector<HTMLButtonElement>('[data-acp-continue-workflow="true"]');
    sendButton = host.querySelector<HTMLButtonElement>('[data-acp-send="true"]');
    expect(continueButton?.textContent).toContain('继续并发送');
    expect(continueButton?.getAttribute('aria-label')).toBe('发送消息并继续工作流');
    expect(sendButton?.getAttribute('aria-label')).toBe('发送消息');
  });

  it('places the localized attachment action before config and keeps the textarea autosize-only', async () => {
    await renderComposer({ configBar: <span data-test-config="true">config</span> });

    const commandBar = host.querySelector('[data-acp-composer-command-bar="true"]');
    const attachmentButton = host.querySelector<HTMLButtonElement>('button[aria-label="添加附件"]');
    const config = host.querySelector('[data-test-config="true"]');
    const textarea = host.querySelector('textarea');
    expect(attachmentButton).toBeTruthy();
    expect(config).toBeTruthy();
    expect(commandBar?.contains(attachmentButton)).toBe(true);
    expect(attachmentButton?.compareDocumentPosition(config as Node) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(textarea?.className).toContain('resize-none');
    expect(textarea?.className).not.toContain('resize-y');
    expect(textarea?.className).toContain('min-h-12');
    expect(textarea?.className).toContain('py-2');
    expect(textarea?.style.maxHeight).toBe('');
  });

  it('keeps command adornment horizontal-only while the textarea owns vertical inset', async () => {
    await renderComposer({
      prompt: '/review continue',
      committedSlashCommand: { kind: 'command', prefix: '/review', description: 'Review' },
    });

    const wrapper = host.querySelector('[data-slot="prompt-input-textarea-field"][data-leading-adornment="true"]');
    const textarea = wrapper?.querySelector('textarea');
    const adornment = wrapper?.querySelector(':scope > span');
    expect(wrapper?.className).toContain('px-2.5');
    expect(wrapper?.className).not.toContain('py-2');
    expect(textarea?.className).toContain('px-0');
    expect(textarea?.className).not.toContain('px-2.5');
    expect(textarea?.className).toContain('py-2');
    expect(adornment?.className).toContain('top-2');
    expect(adornment?.className).toContain('left-2.5');
    expect(adornment?.className).toContain('h-6');
    expect(adornment?.className).toContain('items-center');
    const tag = host.querySelector('[data-slot="slash-command-input-tag"]');
    expect(tag?.textContent).toBe('review');
    expect(tag?.className).toContain('h-6');
    expect(tag?.className).not.toMatch(/(^|\s)h-7(\s|$)/);
  });

  it('does not reserve a standalone keyboard-hint row', async () => {
    await renderComposer();

    expect(host.textContent).not.toContain('Enter 发送');
    expect(host.textContent).not.toContain('Shift+Enter');
  });

  it('keeps a manually pinned height uncapped instead of re-capping the textarea at 320px', async () => {
    // A persisted manual height above the 320px autosize cap must reach the
    // PromptInput as maxHeight=null (uncapped), not fall back to 320 via a
    // `null ?? 320` coercion; the pinned scroll container owns scrolling.
    window.localStorage.setItem('composer/input-height-px', '400');
    await renderComposer({ attachedPanelVisible: false });
    const textarea = host.querySelector('textarea');
    expect(textarea).toBeTruthy();
    // Uncapped mode: the textarea never scrolls itself (overflowY hidden).
    expect(textarea?.style.overflowY).toBe('hidden');
    window.localStorage.removeItem('composer/input-height-px');
  });

  it('renders the agent heading and omits a role group heading', async () => {
    await act(async () => root.render(
      <SlashCommandMenu
        open
        variant="inline"
        groups={[
          {
            id: 'roles',
            heading: '',
            items: [{ kind: 'role', id: 'pf-dev', name: 'dev', description: 'Dev role', content: '完整定义' }],
          },
          {
            id: 'agent',
            heading: 'Agent',
            items: [{ kind: 'command', id: 'review', name: 'review', description: 'Review the current change' }],
          },
        ]}
        activeIndex={0}
        onActiveIndexChange={vi.fn()}
        onDismiss={vi.fn()}
        onSelect={vi.fn()}
      >
        <textarea aria-label="test composer" />
      </SlashCommandMenu>,
    ));

    const menu = host.querySelector('[data-slot="slash-command-menu"]');
    expect(menu).toBeTruthy();
    expect(menu?.textContent).not.toContain('Gold Band');
    expect(menu?.textContent).toContain('Agent');
    expect(host.querySelectorAll('[data-slash-item-kind="role"]').length).toBe(1);
    expect(host.querySelectorAll('[data-slash-item-kind="command"]').length).toBe(1);
  });

  it('does not render row icons in the slash menu', async () => {
    await act(async () => root.render(
      <SlashCommandMenu
        open
        variant="inline"
        groups={[
          {
            id: 'roles',
            heading: '',
            items: [{ kind: 'role', id: 'pf-dev', name: 'dev', description: 'Dev role', content: '完整定义' }],
          },
          {
            id: 'agent',
            heading: 'Agent',
            items: [{ kind: 'command', id: 'review', name: 'review', description: 'Review the current change' }],
          },
        ]}
        activeIndex={0}
        onActiveIndexChange={vi.fn()}
        onDismiss={vi.fn()}
        onSelect={vi.fn()}
      >
        <textarea aria-label="test composer" />
      </SlashCommandMenu>,
    ));

    const menu = host.querySelector('[data-slot="slash-command-menu"]');
    expect(menu?.querySelectorAll('img').length).toBe(0);
    expect(host.querySelector('[data-slash-item-kind="role"] span')?.textContent).toBe('dev');
    expect(menu?.textContent).not.toContain('@dev');
    expect(menu?.textContent).toContain('/review');
  });

  it('highlights only the hovered slash row', async () => {
    function Harness() {
      const [activeIndex, setActiveIndex] = React.useState(0);
      return (
        <SlashCommandMenu
          open
          variant="inline"
          groups={[{
            id: 'roles',
            heading: '',
            items: [
              { kind: 'role', id: 'pf-ci', name: 'CI-CD', description: 'CI/CD 角色' },
              { kind: 'role', id: 'pf-dev', name: '开发', description: '开发角色' },
            ],
          }]}
          activeIndex={activeIndex}
          onActiveIndexChange={setActiveIndex}
          onDismiss={vi.fn()}
          onSelect={vi.fn()}
        >
          <textarea aria-label="test composer" />
        </SlashCommandMenu>
      );
    }

    await act(async () => root.render(<Harness />));
    const menu = host.querySelector('[data-slot="slash-command-menu"]');
    const items = [...(menu?.querySelectorAll('[data-slot="command-item"]') ?? [])];
    expect(items).toHaveLength(2);

    await act(async () => {
      items[1].dispatchEvent(new MouseEvent('pointermove', { bubbles: true }));
    });

    const active = menu?.querySelectorAll('[data-slash-active="true"]');
    expect(active).toHaveLength(1);
    expect(active?.[0]?.querySelector('span')?.textContent).toBe('开发');
    expect(active?.[0]?.textContent).not.toContain('@');
    expect(items[0].className).not.toMatch(/data-\[selected=true\]:before:opacity-100/);
  });

  it('renders the slash command popover on an opaque semantic surface', async () => {
    await act(async () => root.render(
      <SlashCommandMenu
        open
        variant="inline"
        groups={[{
          id: 'agent',
          heading: 'Agent',
          items: [{ kind: 'command', id: 'review', name: 'review', description: 'Review the current change' }],
        }]}
        activeIndex={0}
        onActiveIndexChange={vi.fn()}
        onDismiss={vi.fn()}
        onSelect={vi.fn()}
      >
        <textarea aria-label="test composer" />
      </SlashCommandMenu>,
    ));

    const menu = host.querySelector('[data-slot="slash-command-menu"]');
    expect(menu).toBeTruthy();
    expect(menu?.classList.contains('bg-popover')).toBe(true);
    expect(menu?.className).not.toMatch(/bg-popover\/[0-9]/);
    expect(menu?.className).not.toContain('backdrop-blur');
  });

  it('raises the open inline slash menu above later composer controls only while open', async () => {
    const props = {
      commands: [{ name: 'review', description: 'Review the current change' }],
      activeIndex: 0,
      onActiveIndexChange: vi.fn(),
      onDismiss: vi.fn(),
      onSelect: vi.fn(),
      variant: 'inline' as const,
    };
    await act(async () => root.render(
      <SlashCommandMenu {...props} open>
        <textarea aria-label="test composer" />
      </SlashCommandMenu>,
    ));

    const menu = host.querySelector('[data-slot="slash-command-menu"]');
    expect(menu?.parentElement?.classList.contains('z-50')).toBe(true);
    expect(menu?.classList.contains('bg-popover')).toBe(true);

    await act(async () => root.render(
      <SlashCommandMenu {...props} open={false}>
        <textarea aria-label="test composer" />
      </SlashCommandMenu>,
    ));
    expect(host.firstElementChild?.classList.contains('z-50')).toBe(false);
  });

  it('renders quotes and attachments inside the prompt input context area', async () => {
    await renderComposer({
      quotes: [{ id: 'quote-1', text: '引用内容', source: { kind: 'agentMessage', messageKey: 'answer-1' } }],
      attachments: [{ id: 'image-1', name: 'image.png', size: 12, mime: 'image/png', source: 'dialog', previewUrl: 'blob:image' }],
    });

    const contextArea = host.querySelector('[data-composer-context-area="true"]');
    const promptInput = host.querySelector('[data-slot="prompt-input"]');
    expect(promptInput?.classList.contains('border')).toBe(true);
    expect(promptInput?.classList.contains('border-border')).toBe(true);
    expect(promptInput?.classList.contains('border-border/60')).toBe(false);
    expect(promptInput?.classList.contains('border-0')).toBe(false);
    const textarea = host.querySelector('textarea');
    expect(contextArea).toBeTruthy();
    expect(promptInput).toBeTruthy();
    expect(promptInput?.contains(contextArea)).toBe(true);
    expect(promptInput?.contains(textarea)).toBe(true);
    expect(contextArea?.querySelector('[data-composer-quote-chip="true"]')).toBeTruthy();
    const imageChip = contextArea?.querySelector('[data-composer-attachment-chip="true"]');
    const imagePreview = imageChip?.querySelector('img');
    expect(imagePreview).toBeTruthy();
    expect(imagePreview?.classList.contains('border')).toBe(true);
    expect(imagePreview?.classList.contains('border-border')).toBe(true);
    expect(imagePreview?.classList.contains('border-border/60')).toBe(false);
    expect(imageChip?.textContent).not.toContain('image.png');
  });

  it('replaces the textarea with a linked read-only notice for a superseded session', async () => {
    const onNavigate = vi.fn();
    const onDrop = vi.fn();
    await renderComposer({
      inputDisabled: true,
      canSubmit: false,
      queueSubmit: false,
      onDrop,
      supersededSession: {
        label: 'node-x / attempt-003',
        href: '/chat/projects/project-a/tasks/task-a/runs/run-a/rounds/round-a/nodes/node-x/attempts/attempt-003',
        onNavigate,
      },
    });

    const notice = host.querySelector('[data-acp-session-superseded="true"]');
    const link = notice?.querySelector<HTMLAnchorElement>('a');
    const attachmentButton = host.querySelector<HTMLButtonElement>('button[aria-label="添加附件"]');
    const sendButton = host.querySelector<HTMLButtonElement>('[data-acp-send="true"]');
    expect(host.querySelector('textarea')).toBeNull();
    expect(notice?.textContent).toContain('此会话已由 node-x / attempt-003 接续');
    expect(link?.getAttribute('href')).toContain('/nodes/node-x/attempts/attempt-003');
    expect(link?.className).toContain('text-link');
    expect(link?.className).toContain('text-xs');
    expect(attachmentButton?.disabled).toBe(true);
    expect(sendButton?.disabled).toBe(true);

    await act(async () => link?.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, button: 0 })));
    expect(onNavigate).toHaveBeenCalledTimes(1);
    await act(async () => notice?.closest('[data-attachment-dropzone]')?.dispatchEvent(new Event('drop', { bubbles: true })));
    expect(onDrop).not.toHaveBeenCalled();
  });
});
