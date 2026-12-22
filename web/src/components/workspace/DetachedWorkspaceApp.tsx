import { flushSync } from 'react-dom';
import { lazy, Suspense, useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { WindowAction, WindowHeader } from './WorkspaceWindowActions';
import { invokeCommand } from '@/api/shared';
import { displayAppError, loadI18nLanguage } from '@/i18n';
import { supportedLocaleTag } from '@/languages';
import { registerDetachedEditorFlush } from '@/lib/workspace-window-close';
import { WorkspaceWindowCloseProgress } from '@/components/WindowCloseCoordinator';
import { capturePanel, acceptPanel, PanelEnvironmentContext, sendResourceToMain, watchWorkspaceWindows, type PanelTransfer, type PanelResource } from '@/lib/workspace-detached';
import { RightWorkspaceProvider, useRightWorkspace, createDraftConversationWorkspaceScope, type RightWorkspaceResource } from './right-workspace-context';
import { effectiveWorkspaceTabRoot, workspaceTabRootForLocation } from '@/lib/workspace-root';
import { FileWorkspaceIntegration } from './WorkspaceShell';
import { DetachedFileContent } from './files/FileWorkspacePanel';
import { WorkspaceFileLinkProvider } from './files/WorkspaceFileLinkProvider';
import { MarkdownLocalImageConfigProvider } from '@/components/prompt-kit/markdown-local-images';
import { fileContentStore } from './files/file-content-store';
import { fileExplorerStore } from './files/file-explorer-store';
import { FeatureAvailabilityProvider } from '@/lib/feature-availability';
const TerminalPanel = lazy(() => import('../terminal/TerminalPanel').then(module => ({ default: module.TerminalPanel })));

interface LoadedWindow { data: PanelTransfer; dispose: () => void }

async function loadWindow(onInputPaused: (paused: boolean) => void): Promise<LoadedWindow> {
  const { data } = await invokeCommand<{ data: PanelTransfer }>('workspace_window_load');
  const { dark, theme, colorScheme, visualQuality, materialModel, style, language } = data.appearance;
  const root = document.documentElement;
  root.style.cssText = style;
  Object.assign(root.dataset, { theme, colorScheme, visualQuality, materialModel });
  root.classList.toggle('dark', dark);
  root.lang = await loadI18nLanguage(supportedLocaleTag(language));
  fileContentStore.configure(data.environment.config);
  fileExplorerStore.configure(data.environment.config);
  await watchWorkspaceWindows();
  const dispose = await registerDetachedEditorFlush(getCurrentWebview().label, onInputPaused);
  try {
    await acceptPanel(data);
    return { data, dispose };
  } catch (error) {
    dispose();
    throw error;
  }
}

export function DetachedWorkspaceApp() {
  const [loaded, setLoaded] = useState<LoadedWindow | null>(null);
  const [inputPaused, setInputPaused] = useState(false);
  useEffect(() => {
    let stopped = false;
    let release: (() => void) | undefined;
    void loadWindow((paused) => { if (!stopped) setInputPaused(paused); }).then((result) => {
      if (stopped) { result.dispose(); return; }
      release = result.dispose;
      setLoaded(result);
    }).catch(() => { void getCurrentWindow().destroy(); });
    return () => { stopped = true; release?.(); };
  }, []);
  return <>
    {inputPaused && <WorkspaceWindowCloseProgress />}
    {loaded && <WorkspaceWindowContent data={loaded.data} />}
  </>;
}

function WorkspaceWindowContent({ data }: { data: PanelTransfer }) {
  const { environment } = data;
  const [resource, setResource] = useState(data.resource);
  const interceptOpen = useCallback(async (next: RightWorkspaceResource) => {
    if (next.kind === resource.kind && next.key === resource.key && (next.kind === 'source-control' || next.kind === 'file-browser')) {
      const sessionRoot = workspaceTabRootForLocation(environment.workLocation);
      const browseMain = sessionRoot.kind === 'unavailable' && next.browseMain;
      setResource({ ...next, browseMain, root: effectiveWorkspaceTabRoot(sessionRoot, browseMain) });
    } else {
      await sendResourceToMain({ resource: next, environment });
      if (next.kind === 'file' && resource.kind === 'file-browser') {
        setResource((current) => current.kind === 'file-browser' ? { ...current, selectedFile: next } : current);
      }
    }
    return true;
  }, [resource.key, resource.kind, environment]);
  const scope = environment.scope ?? createDraftConversationWorkspaceScope('default');
  return (
    <PanelEnvironmentContext.Provider value={environment}>
      <RightWorkspaceProvider scope={scope} workLocation={environment.workLocation} interceptOpen={interceptOpen}>
        <WorkspaceFileLinkProvider browserPreferences={environment.browserPreferences}>
          <MarkdownLocalImageConfigProvider config={environment.config}>
            <FileWorkspaceIntegration config={environment.config} layout={environment.layout} browserPreferences={environment.browserPreferences} />
            <PanelView data={data} resource={resource} />
          </MarkdownLocalImageConfigProvider>
        </WorkspaceFileLinkProvider>
      </RightWorkspaceProvider>
    </PanelEnvironmentContext.Provider>
  );
}

function PanelView({ data, resource }: { data: PanelTransfer; resource: PanelResource }) {
  const { t } = useTranslation();
  const { renderResource } = useRightWorkspace();
  const latest = useRef(resource);
  const selected = useRef(resource.kind === 'terminal' ? resource.selection?.sessionId : null);
  const terminal = data.environment.terminal;
  const [transferBlocked, setTransferBlocked] = useState(resource.kind === 'terminal');
  const rememberSession = useCallback((sessionId: string | null) => { selected.current = sessionId; }, []);
  latest.current = resource;
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const [released, setReleased] = useState(false);
  const browserRecovery = useRef<PanelTransfer | null>(null);
  const pending = useRef<{id: string; snapshot?: PanelTransfer} | null>(null);
  const restore = useCallback(async (snapshot: PanelTransfer | undefined, reason: unknown) => {
    try {
      if (snapshot && snapshot.resource.kind !== 'file') await acceptPanel(snapshot);
      setReleased(false);
      browserRecovery.current = null;
    } catch (error) {
      reason ??= error;
      if (snapshot?.browser) browserRecovery.current = snapshot;
      else setReleased(false);
    } finally {
      pending.current = null;
      setBusy(false);
      const code = (reason as { code?: unknown } | undefined)?.code;
      setFailure(!reason ? null : code === 'source-control.commit-draft-conflict' ? displayAppError(t, reason) : t('workspace.windows.failed'));
    }
  }, [t]);
  const blockedRef = useRef(transferBlocked);
  const updateTransferBlocked = useCallback((blocked: boolean) => {
    blockedRef.current = blocked;
    setTransferBlocked(blocked);
  }, []);
  const returnToMain = useCallback(async (reveal: boolean) => {
    if (reveal && blockedRef.current) return;
    if (pending.current || browserRecovery.current || document.getElementById('root')?.hasAttribute('inert')) return;
    const request = { id: crypto.randomUUID(), snapshot: undefined as PanelTransfer | undefined };
    pending.current = request;
    setBusy(true);
    setFailure(null);
    try {
      const current = latest.current;
      const context = data.environment.terminal;
      const snapshot = await capturePanel(current.kind === 'terminal' && context
        ? { ...current, selection: { scopeKey: context.scopeKey, sessionId: selected.current ?? null } }
        : current, data.environment);
      request.snapshot = snapshot;
      // Unmount first so React releases this WebView's native watches before it is destroyed.
      flushSync(() => setReleased(true));
      const target = snapshot.resource;
      if (target.kind === 'source-control' && target.root.kind === 'available') {
        const { sourceControlStore } = await import('./source-control/source-control-store');
        await sourceControlStore.releaseWindowSession(target.projectId, target.root.workspacePath);
      }
      await fileContentStore.finishWindowWatches();
      await invokeCommand('workspace_window_return', { requestId: request.id, reveal, data: snapshot });
    } catch (error) {
      await restore(request.snapshot, error);
    }
  }, [data.environment, restore]);
  const retryBrowserRecovery = () => {
    const snapshot = browserRecovery.current;
    if (!snapshot || pending.current) return;
    pending.current = { id: crypto.randomUUID(), snapshot };
    setBusy(true);
    setFailure(null);
    void restore(snapshot, null);
  };
  useEffect(() => {
    let stopped = false;
    const native = getCurrentWindow();
    const setup = native.onCloseRequested((event) => { event.preventDefault(); void returnToMain(false); });
    void setup.then(async () => {
      if (!stopped) await invokeCommand('workspace_window_ready');
    }).catch(() => { void native.destroy(); });
    return () => { stopped = true; void setup.then((stop) => stop()).catch(() => {}); };
  }, [returnToMain]);
  return (
    <main className="flex h-screen min-h-0 min-w-0 flex-col bg-background text-foreground">
      <WindowHeader detached title={resource.title} detail={resource.kind === 'terminal' ? terminal?.activeWorkspacePath ?? undefined : undefined}>
        <WindowAction action={browserRecovery.current ? 'retry' : 'return'} busy={busy} disabled={transferBlocked}
          onAction={() => browserRecovery.current ? retryBrowserRecovery() : void returnToMain(true)} />
      </WindowHeader>
      {failure && <p role="alert" className="px-3 text-xs text-destructive">{failure}</p>}
      <div className="flex min-h-0 flex-1 flex-col" inert={busy}>
        {released ? null : resource.kind === 'terminal' && terminal ? (
          <FeatureAvailabilityProvider remoteConnectionsEnabled={terminal.remoteConnectionsEnabled}>
            <Suspense fallback={<span role="status">…</span>}>
              <TerminalPanel detached onTransferBlocked={updateTransferBlocked} scopeKey={terminal.scopeKey} workspaces={terminal.workspaces}
                activeWorkspacePath={terminal.activeWorkspacePath} initialSessionId={selected.current} onSelection={rememberSession} />
            </Suspense>
          </FeatureAvailabilityProvider>
        ) : resource.kind === 'file' ? <DetachedFileContent resource={resource} /> : renderResource(resource)}
      </div>
    </main>
  );
}
