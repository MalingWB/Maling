import { useTranslation } from 'react-i18next';
import { WindowAction } from '../WorkspaceWindowActions';
import { isTauriRuntime } from '@/api/shared';
import { useWorkspaceWindow } from '@/lib/workspace-detached';
import { BrowserWorkspacePanel } from './BrowserWorkspacePanel';
import { browserResource } from './browser-surface';
import type { BrowserSearchEngine } from './web-target';

export default function BrowserPage({ searchEngine }: { searchEngine: BrowserSearchEngine }) {
  const { t } = useTranslation();
  const title = t('workspace.browser.title');
  const panel = useWorkspaceWindow(browserResource(title));
  return (
    <section className="flex h-full min-h-0 min-w-0 flex-1 flex-col">
      <header className="flex shrink-0 items-center justify-between gap-2 border-b px-3 py-1.5">
        <h1 className="text-sm font-medium">{title}</h1>
        {isTauriRuntime() && (
          <WindowAction action={panel.detached ? 'focus' : 'open'} busy={panel.busy} onAction={panel.detached ? panel.focus : panel.open} />
        )}
      </header>
      {panel.error != null && <p role="alert" className="px-3 text-sm text-destructive">{t('workspace.windows.failed')}</p>}
      {!panel.detached && !panel.busy && <BrowserWorkspacePanel searchEngine={searchEngine} />}
    </section>
  );
}
