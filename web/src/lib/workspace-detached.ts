import { createContext, useContext, useState, useSyncExternalStore } from 'react';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { listen } from '@tauri-apps/api/event';
import { invokeCommand, isTauriRuntime } from '@/api/shared';
import type { AppConfigVm, BrowserPreferences, ConversationPage, SessionWorkLocationVm } from '@/types';
import type { ConversationWorkspaceScope, RightWorkspaceResource } from '@/components/workspace/right-workspace-context';
import type { WorkspaceFileHandoff } from '@/components/workspace/files/file-handoff';
import { workspaceRootRef } from '@/lib/workspace-root';
import type { ConversationDirectoryView } from '@/components/workspace/conversation-directory-view';
import type { FileExplorerWindowView } from '@/components/workspace/files/file-explorer-store';
import type { SourceControlWindowView } from '@/components/workspace/source-control/source-control-store';
import type { BrowserSessionState } from '@/components/workspace/browser/browser-session-store';

export type PanelResource = Extract<RightWorkspaceResource, {kind: 'file-browser' | 'source-control' | 'conversation-directory' | 'file' | 'browser' | 'terminal'}>;
export interface PanelEnvironment {
  scope: ConversationWorkspaceScope | null;
  workLocation: SessionWorkLocationVm | null;
  config: AppConfigVm['workspaceFiles'];
  layout: AppConfigVm['workspaceLayout']['rightWorkspace']['file'];
  browserPreferences: BrowserPreferences;
  page: ConversationPage;
  terminal?: { scopeKey: string | null; activeWorkspacePath: string | null; remoteConnectionsEnabled: boolean; workspaces: { projectId: string; name: string }[] };
}
type PanelViewState = { kind: 'file-browser'; value: FileExplorerWindowView }
  | { kind: 'source-control'; value: SourceControlWindowView }
  | { kind: 'conversation-directory'; key: string; value: ConversationDirectoryView };

export interface PanelTransfer {
  resource: PanelResource;
  environment: PanelEnvironment;
  view: PanelViewState | null;
  appearance: { language: string; dark: boolean; theme: string; colorScheme: string; visualQuality: string; materialModel: string; style: string };
  file: WorkspaceFileHandoff | null;
  browser: BrowserSessionState | null;
}
export const PanelEnvironmentContext = createContext<PanelEnvironment | null>(null);

export function isPanelResource(resource: RightWorkspaceResource | null): resource is PanelResource {
  return resource != null && ['file-browser', 'source-control', 'conversation-directory', 'file', 'browser', 'terminal'].includes(resource.kind);
}

export function panelKey(resource: PanelResource) {
  return resource.kind === 'browser' || resource.kind === 'file'
    ? resource.key : JSON.stringify([resource.scopeKey, resource.key]);
}

export function isWorkspaceWindowShell() {
  return typeof window !== 'undefined' && isTauriRuntime() && getCurrentWebview().label.startsWith('workspace-panel-');
}

interface Ownership { revision: number; owners: {key: string; label: string}[] }
let revision = -1;
let owners = new Map<string, string>();
const subscribers = new Set<() => void>();
const opening = new Map<string, Promise<void>>();
let watching: Promise<unknown> | null = null;

const notify = () => subscribers.forEach((listener) => listener());
function acceptWorkspaceOwners(next: Ownership) {
  if (next.revision <= revision) return;
  owners = new Map(next.owners.map(({key, label}) => [key, label]));
  revision = next.revision;
  notify();
}

export async function refreshWorkspaceOwners() {
  acceptWorkspaceOwners(await invokeCommand<Ownership>('workspace_window_owners'));
}

export function watchWorkspaceWindows() {
  if (!isTauriRuntime()) return Promise.resolve();
  if (!watching) watching = listen('workspace-windows-changed', () => { void refreshWorkspaceOwners().catch(() => {}); })
    .then(async (stop) => {
      try { await refreshWorkspaceOwners(); } catch (error) { stop(); throw error; }
    }).catch((error) => { watching = null; throw error; });
  return watching;
}

function subscribe(listener: () => void) {
  subscribers.add(listener);
  if (isTauriRuntime()) void watchWorkspaceWindows().catch(() => {});
  return () => { subscribers.delete(listener); };
}

export function useWorkspaceOwnerRevision() {
  return useSyncExternalStore(subscribe, () => revision);
}

export function workspaceWindowOwns(resource: RightWorkspaceResource) {
  return isTauriRuntime() && isPanelResource(resource) && owners.get(panelKey(resource)) === getCurrentWebview().label;
}

export function workspaceWindowOwner(resource: RightWorkspaceResource | null) {
  if (!isPanelResource(resource) || !isTauriRuntime()) return null;
  const owner = owners.get(panelKey(resource));
  return owner && owner !== getCurrentWebview().label ? owner : null;
}

export async function focusWorkspaceWindow(resource: RightWorkspaceResource | null) {
  if (!isPanelResource(resource) || !workspaceWindowOwner(resource)) return false;
  try {
    await invokeCommand('workspace_window_focus', { key: panelKey(resource) });
    return true;
  } catch (error) {
    await refreshWorkspaceOwners();
    if (workspaceWindowOwner(resource)) throw error;
    return false;
  }
}

async function captureView(resource: PanelResource): Promise<PanelViewState | null> {
  if (resource.kind === 'conversation-directory') {
    const { conversationDirectoryWorkspaceDataKey } = await import('@/components/workspace/right-workspace-context');
    const { conversationDirectoryView } = await import('@/components/workspace/conversation-directory-view');
    const key = conversationDirectoryWorkspaceDataKey(resource.locator);
    return { kind: resource.kind, key, value: conversationDirectoryView(key) };
  }
  if (resource.kind === 'file-browser' && resource.root.kind === 'available') {
    const { fileExplorerStore } = await import('@/components/workspace/files/file-explorer-store');
    return { kind: resource.kind, value: fileExplorerStore.captureWindowView(workspaceRootRef(resource.projectId, resource.root.workspacePath)) };
  }
  if (resource.kind === 'source-control' && resource.root.kind === 'available') {
    const { sourceControlStore } = await import('@/components/workspace/source-control/source-control-store');
    return { kind: resource.kind, value: sourceControlStore.captureWindowView(resource.projectId, resource.root.workspacePath, isWorkspaceWindowShell() ? 'return' : 'open') };
  }
  return null;
}

export async function capturePanel(resource: PanelResource, environment: PanelEnvironment): Promise<PanelTransfer> {
  if (resource.kind === 'file-browser' && resource.selectedFile && !isWorkspaceWindowShell() && !workspaceWindowOwner(resource.selectedFile)) {
    const { fileContentStore } = await import('@/components/workspace/files/file-content-store');
    if (!await fileContentStore.flush(resource.selectedFile.key)) throw { code: 'workspace-file.save-failed' };
  }
  const file = resource.kind === 'file'
    ? await (await import('@/components/workspace/files/file-handoff')).prepareWorkspaceFileHandoff(resource) : null;
  const browser = resource.kind === 'browser'
    ? await (await import('@/components/workspace/browser/browser-window-handoff')).captureBrowserHandoff() : null;
  const root = document.documentElement;
  const appearance = {
    language: root.lang, dark: root.classList.contains('dark'), theme: root.dataset.theme ?? '',
    colorScheme: root.dataset.colorScheme ?? '', visualQuality: root.dataset.visualQuality ?? '',
    materialModel: root.dataset.materialModel ?? '', style: root.style.cssText,
  };
  return { resource, environment, appearance, file, browser, view: await captureView(resource) };
}

export interface PanelReturnKey {
  label: string;
  requestId: string;
}

interface PanelAcceptanceOptions {
  signal?: AbortSignal;
  returning?: PanelReturnKey;
}

export async function acceptPanel(data: PanelTransfer, { signal, returning }: PanelAcceptanceOptions = {}) {
  signal?.throwIfAborted();
  const { view, resource } = data;
  if (view?.kind === 'conversation-directory') {
    const { rememberDirectoryView } = await import('@/components/workspace/conversation-directory-view');
    signal?.throwIfAborted();
    rememberDirectoryView(view.key, view.value);
  }
  if (view?.kind === 'file-browser' && resource.kind === 'file-browser' && resource.root.kind === 'available') {
    const { fileExplorerStore } = await import('@/components/workspace/files/file-explorer-store');
    signal?.throwIfAborted();
    fileExplorerStore.restoreWindowView(workspaceRootRef(resource.projectId, resource.root.workspacePath), view.value, resource.selectedFile?.locator.canonicalPath);
  }
  if (view?.kind === 'source-control' && resource.kind === 'source-control' && resource.root.kind === 'available') {
    const { sourceControlStore } = await import('@/components/workspace/source-control/source-control-store');
    signal?.throwIfAborted();
    return sourceControlStore.restoreWindowView(resource.projectId, resource.root.workspacePath, view.value, returning ? 'return' : 'open');
  }
  if (data.file) {
    const { acceptWorkspaceFileHandoff } = await import('@/components/workspace/files/file-handoff');
    await acceptWorkspaceFileHandoff(data.file, undefined, signal);
  }
  if (data.browser) {
    const { acceptBrowserHandoff } = await import('@/components/workspace/browser/browser-window-handoff');
    await acceptBrowserHandoff(data.browser, undefined, { signal, returning });
  }
}

export function openWorkspaceWindow(resource: PanelResource, environment: PanelEnvironment) {
  const key = panelKey(resource);
  const pending = opening.get(key);
  if (pending) return pending;
  const promise = (async () => {
    await watchWorkspaceWindows();
    if (await focusWorkspaceWindow(resource)) return;
    const data = await capturePanel(resource, environment);
    try {
      acceptWorkspaceOwners(await invokeCommand<Ownership>('workspace_window_open', { transfer: { key, title: resource.title, data } }));
    } catch (error) {
      if (data.browser) await acceptPanel(data);
      throw error;
    }
  })().finally(() => { opening.delete(key); notify(); });
  opening.set(key, promise);
  notify();
  return promise;
}

export function useWorkspaceWindow(resource: RightWorkspaceResource | null) {
  const environment = useContext(PanelEnvironmentContext);
  const [error, setError] = useState<unknown>(null);
  const key = isPanelResource(resource) ? panelKey(resource) : '';
  const owner = useSyncExternalStore(subscribe, () => workspaceWindowOwner(resource));
  const busy = useSyncExternalStore(subscribe, () => opening.has(key));
  const run = async (op: () => Promise<unknown>) => {
    setError(null);
    try { await op(); } catch (reason) { setError(reason); }
  };
  return {
    detached: Boolean(owner), busy, error,
    open: () => run(async () => {
      if (environment && isPanelResource(resource)) await openWorkspaceWindow(resource, environment);
    }),
    openTerminal: (terminal: NonNullable<PanelEnvironment['terminal']>, sessionId: string | null) => run(async () => {
      if (environment && resource?.kind === 'terminal') {
        await openWorkspaceWindow({ ...resource, selection: { scopeKey: terminal.scopeKey, sessionId } }, { ...environment, terminal });
      }
    }),
    focus: () => run(() => focusWorkspaceWindow(resource)),
  };
}

export interface PanelReturnRequest extends PanelReturnKey {
  reveal: boolean;
  data: PanelTransfer;
}

export interface PanelOpenRequest {
  environment: PanelEnvironment;
  resource: RightWorkspaceResource;
  review?: import('@/components/workspace/source-control/diff-review-store').GitDiffReviewSession;
}

export async function sendResourceToMain(request: PanelOpenRequest) {
  if (request.resource.kind === 'file-diff' && 'reviewSessionId' in request.resource && request.resource.reviewSessionId) {
    const { diffReviewStore } = await import('@/components/workspace/source-control/diff-review-store');
    const review = diffReviewStore.get(request.resource.reviewSessionId);
    if (review) request = { ...request, review };
  }
  await invokeCommand('workspace_window_open_resource', { data: request });
}
