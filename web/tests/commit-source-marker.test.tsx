/** @vitest-environment jsdom */
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { GitCommitMessagePreviewVm } from '@/types';
import { CommitSourceMarkerSettings } from '@/components/settings/CommitSourceMarkerSettings';
import { SourceControlCommitButton } from '@/components/workspace/source-control/SourceControlCommitButton';

const api = vi.hoisted(() => ({ getCommitSourceMarkerSettings: vi.fn(), saveCommitSourceMarkerSettings: vi.fn(), previewGitCommitMessage: vi.fn() }));
vi.mock('@/api', () => api);

let host: HTMLDivElement, root: Root;
beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  vi.resetAllMocks();
  host = document.createElement('div'); document.body.append(host); root = createRoot(host);
});
afterEach(async () => { await act(async () => root.unmount()); host.remove(); });
const button = () => host.querySelector('button')!;
const click = async (element: HTMLElement) => act(async () => element.click());
const props = { projectId: 'project', workspacePath: 'D:/linked-worktree', revision: 'rev', subject: '--story=[123] 公司需求', body: 'feat: 描述\n#AI COMMIT#\n\nReviewed-by: X  ', disabled: false, committing: false, onCommit: vi.fn() };
const finalMessage = '--story=[123] 公司需求\nfeat: 描述\n#AI COMMIT#\n\nReviewed-by: X  \nSubmitted-via: Maling\n';

it('loads the saved switch, blocks duplicate saves and keeps the authoritative value on failure', async () => {
  api.getCommitSourceMarkerSettings.mockResolvedValue({ commitSourceMarkerEnabled: false });
  let saved!: (result: { commitSourceMarkerEnabled: boolean }) => void;
  api.saveCommitSourceMarkerSettings.mockReturnValueOnce(new Promise(resolve => { saved = resolve; }));
  await act(async () => root.render(<CommitSourceMarkerSettings />));
  expect(button().getAttribute('aria-checked')).toBe('false');
  await click(button()); expect(button().disabled).toBe(true);
  await click(button()); expect(api.saveCommitSourceMarkerSettings.mock.calls).toEqual([[true]]);
  await act(async () => saved({ commitSourceMarkerEnabled: true }));
  expect(button().getAttribute('aria-checked')).toBe('true');
  api.saveCommitSourceMarkerSettings.mockRejectedValueOnce({ code: 'app.unexpected', params: { message: 'save' } });
  await click(button());
  expect(button().getAttribute('aria-checked')).toBe('true');
  expect(host.querySelector('[role="alert"]')).not.toBeNull();
  expect(button().disabled).toBe(false);
});

it('rejects confirmation after toggling the preference in the browser demonstration without touching Git', async () => {
  const { browserApi } = await import('@/api/browser');
  vi.useFakeTimers();
  try {
    await browserApi.saveCommitSourceMarkerSettings(true);
    const draft = { kind: 'commit' as const, subject: props.subject, body: props.body + '\nSubmitted-via: Maling\nSubmitted-via: Maling' };
    const preview = await browserApi.previewGitCommitMessage('project', props.workspacePath, draft.subject, draft.body);
    expect(preview).toEqual({ commitSourceMarkerEnabled: true, message: finalMessage, stagedRevision: expect.any(String) });
    const confirmation = { ...draft, expectedMessage: preview.message, expectedStagedRevision: preview.stagedRevision };
    const wrongRoot = expect(browserApi.executeGitMutation('project', 'D:/different-worktree', confirmation)).rejects.toMatchObject({ code: 'git.ref-changed' });
    await vi.runAllTimersAsync(); await wrongRoot;
    await browserApi.saveCommitSourceMarkerSettings(false);
    const rejection = expect(browserApi.executeGitMutation('project', props.workspacePath, confirmation)).rejects.toMatchObject({ code: 'git.commit-message-changed' });
    await vi.runAllTimersAsync(); await rejection;
    expect((await browserApi.previewGitCommitMessage('project', props.workspacePath, draft.subject, draft.body)).message).toContain('Submitted-via: Maling\nSubmitted-via: Maling');
  } finally { await browserApi.saveCommitSourceMarkerSettings(false); vi.useRealTimers(); }
});

it('shows the exact backend message, and only sends it after explicit confirmation', async () => {
  api.previewGitCommitMessage.mockResolvedValue({ message: finalMessage, commitSourceMarkerEnabled: true, stagedRevision: 'opaque-stage-token' });
  await act(async () => root.render(<SourceControlCommitButton {...props} />));
  expect(api.previewGitCommitMessage).not.toHaveBeenCalled();
  await click(button());
  expect(api.previewGitCommitMessage).toHaveBeenCalledWith(props.projectId, props.workspacePath, props.subject, props.body);
  expect(document.querySelector('[data-commit-message-preview]')?.textContent).toBe(finalMessage);
  expect(props.onCommit).not.toHaveBeenCalled();
  const footerButtons = () => document.querySelectorAll<HTMLButtonElement>('[data-slot="dialog-footer"] button');
  await click(footerButtons()[0]); expect(props.onCommit).not.toHaveBeenCalled();
  await click(button()); await click(footerButtons()[1]);
  expect(props.onCommit.mock.calls).toEqual([[{ kind: 'commit', subject: props.subject, body: props.body, expectedRevision: props.revision, expectedMessage: finalMessage, expectedStagedRevision: 'opaque-stage-token' }]]);
});

it('drops an open confirmation when switching worktrees with identical draft and revision', async () => {
  api.previewGitCommitMessage.mockResolvedValue({ message: finalMessage, commitSourceMarkerEnabled: true, stagedRevision: 'worktree-a-token' });
  await act(async () => root.render(<SourceControlCommitButton {...props} />)); await click(button());
  expect(document.querySelector('[role="dialog"]')).not.toBeNull();
  await act(async () => root.render(<SourceControlCommitButton {...props} workspacePath="D:/other-worktree" />));
  expect(document.querySelector('[role="dialog"]')).toBeNull();
  expect(props.onCommit).not.toHaveBeenCalled();
});

it('preserves the original one-click commit when the marker is disabled', async () => {
  api.previewGitCommitMessage.mockResolvedValue({ message: 'ordinary\n', stagedRevision: null, commitSourceMarkerEnabled: false });
  await act(async () => root.render(<SourceControlCommitButton {...props} />));
  await click(button());
  expect(document.querySelector('[role="dialog"]')).toBeNull();
  expect(props.onCommit.mock.calls).toEqual([[{ kind: 'commit', subject: props.subject, body: props.body, expectedRevision: props.revision, expectedMessage: undefined }]]);
});

it('does not commit a stale draft or repository revision after an asynchronous preparation', async () => {
  let complete!: (result: GitCommitMessagePreviewVm) => void;
  api.previewGitCommitMessage.mockReturnValueOnce(new Promise(resolve => { complete = resolve; }));
  await act(async () => root.render(<SourceControlCommitButton {...props} />)); await click(button());
  expect(button().disabled).toBe(true);
  await act(async () => root.render(<SourceControlCommitButton {...props} revision="new-index" />));
  await act(async () => complete({ message: 'ordinary\n', stagedRevision: null, commitSourceMarkerEnabled: false }));
  expect(props.onCommit).not.toHaveBeenCalled(); expect(button().disabled).toBe(false);
});
