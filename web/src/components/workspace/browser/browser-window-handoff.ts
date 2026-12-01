import { getCurrentWebview } from '@tauri-apps/api/webview';
import { isTauriRuntime, invokeCommand } from '@/api/shared';
import { browserSessionStore, type BrowserSessionState } from './browser-session-store';
import { browserWebviewHost } from './browser-webview-host';
import { announceBrowserTargetOwner, receiveBrowserTargets } from './browser-target-relay';

let recoverySnapshot: BrowserSessionState | null = null;
let recoveryListener: Promise<() => void> | undefined;

export async function captureBrowserHandoff() {
  const main = isTauriRuntime() && getCurrentWebview().label === 'main';
  if (main) {
    recoveryListener ??= getCurrentWebview().listen<string>('workspace-browser-owner-lost', ({ payload }) => {
      const snapshot = recoverySnapshot;
      if (snapshot) void acceptBrowserHandoff(snapshot, payload).catch(() => {});
    }).catch((error) => { recoveryListener = undefined; throw error; });
    await recoveryListener;
  }
  const snapshot = await browserWebviewHost.prepareHandoff();
  if (main) recoverySnapshot = snapshot;
  return snapshot;
}

export async function acceptBrowserHandoff(snapshot: BrowserSessionState, lostOwner?: string) {
  if (isTauriRuntime()) {
    if (getCurrentWebview().label !== 'main') browserSessionStore.pauseTargetInput();
    await receiveBrowserTargets();
  }
  await browserWebviewHost.restoreHandoff(snapshot, async () => isTauriRuntime()
    ? invokeCommand<Record<string, string | null>>('browser_claim_host', { lostOwner: lostOwner ?? null })
    : Object.fromEntries(snapshot.pages.filter((page) => page.live).map((page) => [page.pageId, page.url])));
  recoverySnapshot = null;
  if (isTauriRuntime()) await announceBrowserTargetOwner();
}
