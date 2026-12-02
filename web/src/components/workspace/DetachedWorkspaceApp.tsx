import { flushSync } from 'react-dom';
import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { LoaderCircle, PanelRightClose } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { invokeCommand } from '@/api/shared';
import { loadI18nLanguage } from '@/i18n';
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
  latest.current = resource;
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const [released, setReleased] = useState(false);
  const pending = useRef<{id: string; snapshot?: PanelTransfer} | null>(null);
  const restore = useCallback(async (snapshot?: PanelTransfer) => {
    try { if (snapshot) await acceptPanel(snapshot); }
    finally {
      pending.current = null;
      setBusy(false);
      setReleased(false);
      setFailed(true);
    }
  }, []);
  const returnToMain = useCallback(async (reveal: boolean) => {
    if (pending.current || document.getElementById('root')?.hasAttribute('inert')) return;
    const request = { id: crypto.randomUUID(), snapshot: undefined as PanelTransfer | undefined };
    pending.current = request;
    setBusy(true);
    setFailed(false);
    try {
      const snapshot = await capturePanel(latest.current, data.environment);
      request.snapshot = snapshot;
      // Unmount first so React releases this WebView's native watches before it is destroyed.
      flushSync(() => setReleased(true));
      const target = snapshot.resource;
      if (target.kind === 'source-control' && target.root.kind === 'available') {
        const { sourceControlStore } = await import('./source-control/source-control-store');
        await sourceControlStore.releaseWindowSession(target.projectId, target.root.workspacePath);
      }
      await fileContentStore.finishWindowWatches();
      if (target.kind === 'file') await fileContentStore.release(target.key);
      await invokeCommand('workspace_window_return', { requestId: request.id, reveal, data: snapshot });
    } catch {
      await restore(request.snapshot).catch(() => {});
    }
  }, [data.environment, restore]);
  useEffect(() => {
    let stopped = false;
    const native = getCurrentWindow();
    const setup = Promise.all([
      native.onCloseRequested((event) => { event.preventDefault(); void returnToMain(false); }),
      getCurrentWebview().listen<string>('workspace-window-return-failed', async ({payload}) => {
        if (pending.current?.id !== payload) return;
        await restore(pending.current.snapshot).catch(() => {});
      }),
    ]);
    void setup.then(async () => {
      if (!stopped) await invokeCommand('workspace_window_ready');
    }).catch(() => { void native.destroy(); });
    return () => { stopped = true; void setup.then((stops) => stops.forEach((stop) => stop())); };
  }, [restore, returnToMain]);
  return (
    <main className="flex h-screen min-h-0 min-w-0 flex-col bg-background text-foreground">
      <header className="flex min-h-10 shrink-0 items-center gap-2 border-b px-3">
        <h1 className="min-w-0 flex-1 truncate text-sm font-medium">{resource.title}</h1>
        <Button variant="ghost" size="sm" disabled={busy} onClick={() => void returnToMain(true)}>
          {busy ? <LoaderCircle className="size-4 animate-spin" /> : <PanelRightClose className="size-4" />}
          {t('workspace.windows.return')}
        </Button>
      </header>
      {failed && <p role="alert" className="px-3 text-xs text-destructive">{t('workspace.windows.failed')}</p>}
      <div className="flex min-h-0 flex-1 flex-col" inert={busy}>
        {released ? null : resource.kind === 'file' ? <DetachedFileContent resource={resource} /> : renderResource(resource)}
      </div>
    </main>
  );
}
