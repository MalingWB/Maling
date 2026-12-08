import React from 'react';
import { createRoot } from 'react-dom/client';
import { isWorkspaceWindowShell } from '@/lib/workspace-detached';
import { OnboardingGate } from './onboarding/OnboardingGate';
import { AppProviders } from '@/components/AppProviders';
import { DetachedApp } from '@/components/terminal/DetachedApp';
import { parseDetachedRoute } from '@/lib/detached';
import './i18n';
import { installUiErrorDiagnostics, shouldLogUiError } from '@/lib/ui-error-diagnostics';
import '@/lib/acp-streaming-diagnostics';
import { disposeAcpComposerDrafts } from '@/lib/acp-composer-draft';
import { installDesktopPageZoomGuard } from '@/lib/desktop-page-zoom';
import '@xyflow/react/dist/style.css';
import './styles.css';
import './webview-compatibility.css';

const uiErrorDiagnostics = installUiErrorDiagnostics();
const disposeDesktopPageZoomGuard = installDesktopPageZoomGuard();
window.addEventListener('pagehide', () => {
  uiErrorDiagnostics?.dispose();
  disposeDesktopPageZoomGuard();
  disposeAcpComposerDrafts();
});

const detachedRoute = parseDetachedRoute();
const appRoot = createRoot(document.getElementById('root') as HTMLElement, {
  onUncaughtError(error, errorInfo) {
    uiErrorDiagnostics?.report('react-uncaught', error, {
      componentStack: errorInfo.componentStack || null,
    });
    if (!shouldLogUiError(error)) console.error(error);
  },
});
if (isWorkspaceWindowShell()) {
  void import('@/components/workspace/DetachedWorkspaceApp').then(({ DetachedWorkspaceApp }) => {
    appRoot.render(<AppProviders><DetachedWorkspaceApp /></AppProviders>);
  });
} else if (detachedRoute.isDetached && detachedRoute.kind) {
  appRoot.render(
    <React.StrictMode>
      <AppProviders><DetachedApp kind={detachedRoute.kind} sessionId={detachedRoute.sessionId} /></AppProviders>
    </React.StrictMode>,
  );
} else {
  appRoot.render(<React.StrictMode><AppProviders><OnboardingGate /></AppProviders></React.StrictMode>);
}
