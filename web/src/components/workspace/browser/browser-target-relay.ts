import { emit, emitTo, listen } from '@tauri-apps/api/event';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { refreshWorkspaceOwners, workspaceWindowOwner, workspaceWindowOwns } from '@/lib/workspace-detached';
import type { RightWorkspaceResource } from '../right-workspace-context';
import { browserSessionStore } from './browser-session-store';

const OPEN = 'workspace-browser-open';
const OPENED = 'workspace-browser-opened';
const READY = 'workspace-browser-owner-ready';
// The native window creation handshake can take up to 30 seconds.
const REQUEST_TIMEOUT_MS = 32_000;

interface TargetRequest { id: string; from: string; url: string }
interface OpenedTarget { pageId: string; label: string }
interface TargetResult { id: string; target?: OpenedTarget; code?: string }
let receiving: Promise<() => void> | undefined;

export function announceBrowserTargetOwner() {
  // A readiness notification carries no address. Senders rediscover the trusted owner.
  return emit(READY);
}

export function receiveBrowserTargets() {
  return receiving ??= getCurrentWebview().listen<TargetRequest>(OPEN, async ({ payload }) => {
    let result: TargetResult;
    try {
      const pageId = browserSessionStore.openTarget(payload.url);
      if (!pageId) return;
      result = { id: payload.id, target: { pageId, label: getCurrentWebview().label } };
    } catch {
      result = { id: payload.id, code: 'browser.page.limit_reached' };
    }
    await emitTo({ kind: 'Webview', label: payload.from }, OPENED, result);
  }).catch((error) => { receiving = undefined; throw error; });
}

export async function sendBrowserTarget(resource: RightWorkspaceResource, url: string): Promise<OpenedTarget> {
  const current = getCurrentWebview();
  const request: TargetRequest = { id: crypto.randomUUID(), from: current.label, url };
  const stops: (() => void)[] = [];
  let timer: ReturnType<typeof setTimeout> | undefined;
  let done = false;
  const deliver = async () => {
    await refreshWorkspaceOwners();
    if (done) return;
    const owner = workspaceWindowOwner(resource) ?? (workspaceWindowOwns(resource) ? current.label : 'main');
    // During return the registry still lists the old window until main acknowledges.
    // Only the hydrated owner accepts the request. External URLs reuse their existing tab.
    const destinations = new Set(['main', owner]);
    await Promise.allSettled([...destinations].map((label) => emitTo({ kind: 'Webview', label }, OPEN, request)));
  };
  try {
    let resolve!: (target: OpenedTarget) => void;
    let reject!: (error: unknown) => void;
    const result = new Promise<OpenedTarget>((accept, fail) => { resolve = accept; reject = fail; });
    stops.push(await current.listen<TargetResult>(OPENED, ({ payload }) => {
      if (payload.id !== request.id) return;
      if (payload.target) resolve(payload.target);
      else reject({ code: payload.code, params: {} });
    }));
    stops.push(await listen(READY, () => { void deliver().catch(reject); }));
    timer = setTimeout(() => reject({ code: 'browser.webview.unavailable', params: {} }), REQUEST_TIMEOUT_MS);
    void deliver().catch(reject);
    return await result;
  } finally {
    done = true;
    clearTimeout(timer);
    for (const stop of stops) stop();
  }
}
