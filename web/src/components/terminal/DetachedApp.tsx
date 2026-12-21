import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { WindowAction } from '@/components/workspace/WorkspaceWindowActions';
import { closeDetachedWindow, getAppBootstrap } from '@/api';
import { isTauriRuntime } from '@/api/shared';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { loadI18nLanguage } from '@/i18n';
import { FeatureAvailabilityProvider } from '@/lib/feature-availability';
import { DetachedTerminal } from '@/components/terminal/DetachedTerminal';
import { ConnectionsTerminalPage } from '@/pages/ConnectionsTerminalPage';
import type { AppInfoVm, DetachedWindowKind } from '@/types';

function currentWindowLabel(): string {
  return isTauriRuntime() ? getCurrentWindow().label : '';
}

/**
 * T10: a detached webview bypasses the main `<App/>` shell, so nothing loaded
 * the channel capabilities (appInfo) or the user's language — the connections
 * page rendered raw i18n keys and the default-disabled availability. Load the
 * same bootstrap the main window uses and feed the same providers.
 */
function useDetachedBootstrap(): AppInfoVm | null {
  const [appInfo, setAppInfo] = useState<AppInfoVm | null>(null);
  useEffect(() => {
    let active = true;
    void getAppBootstrap()
      .then(async (bootstrap) => {
        const tag = await loadI18nLanguage(bootstrap.preferences.language);
        if (!active) return;
        document.documentElement.lang = tag;
        setAppInfo(bootstrap.appInfo);
      })
      .catch(() => {
        // Keep the safe defaults (remote connections disabled) on failure.
      });
    return () => {
      active = false;
    };
  }, []);
  return appInfo;
}

/**
 * The UI tree rendered only in a pop-out "detached" webview window (not the main
 * one). `main.tsx` renders this instead of the full `<App/>` shell when it
 * detects `?window=...` in the URL. It hosts exactly one resource (an isolated
 * terminal session or the connections page) with a slim title bar that offers
 * "return to main window".
 */
export function DetachedApp({ kind, sessionId }: { kind: DetachedWindowKind; sessionId: string | null }) {
  const { t } = useTranslation();
  const appInfo = useDetachedBootstrap();

  const [returning, setReturning] = useState(false);
  const [failed, setFailed] = useState(false);
  const returnToMain = async () => {
    if (returning) return;
    setReturning(true);
    setFailed(false);
    try { await closeDetachedWindow(currentWindowLabel()); }
    catch { setFailed(true); }
    finally { setReturning(false); }
  };

  return (
    <FeatureAvailabilityProvider remoteConnectionsEnabled={appInfo?.remoteConnectionsEnabled ?? false}>
      <div className="flex h-screen flex-col bg-background text-foreground">
        {failed && <p role="alert" className="px-3 text-sm text-destructive">{t('workspace.windows.failed')}</p>}
        {kind === 'connections' ? (
          <div className="min-h-0 flex-1">
            <ConnectionsTerminalPage returnAction={<WindowAction action="return" busy={returning} onAction={returnToMain} />} />
          </div>
        ) : <DetachedTerminal key={sessionId} sessionId={sessionId ?? ''} onReturn={returnToMain} returning={returning} />}
      </div>
    </FeatureAvailabilityProvider>
  );
}
