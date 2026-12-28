import { ExternalLink, MoreHorizontal, Settings2 } from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { openFileWithSystemApp } from '@/api';
import {
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuSub,
  ContextMenuSubContent,
  ContextMenuSubTrigger,
} from '@/components/ui/context-menu';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import type { OpenWithExternalAppInput } from '@/types';
import {
  externalAppsStore,
  orderExternalApps,
  splitInlineApps,
  useExternalApps,
} from '@/lib/external-apps-store';
import { ExternalAppIcon } from './ExternalAppIcon';

/** Where to open: the same authorization input as reading the file, plus an optional 1-based position. */
export type OpenWithTarget = Omit<OpenWithExternalAppInput, 'appId'>;

interface OpenWithMenuItemProps {
  target: OpenWithTarget;
  /** Receives a stable `workspace-file.*` code when neither the app nor the default app could open the file. */
  onError: (code: string) => void;
  /** Opens the settings section for custom applications; omit to hide the entry. */
  onCustomize?: () => void;
}

type LaunchState = { kind: 'idle' } | { kind: 'opening'; appId: string };

/**
 * The「打开方式」row of a file context menu: `打开方式 [VS Code] [Cursor] [Zed] [⋯]`. Every icon is a
 * standard menu item (focusable, arrow-key reachable, Enter activates) with a hover tooltip that
 * names the application; the last-used app leads with a small dot. `⋯` opens the full list plus
 * "用默认应用打开" and "自定义…". With no detected editor the row degrades to a single
 * "用默认应用打开" item, so the action is always available.
 */
export function OpenWithMenuItem({ target, onError, onCustomize }: OpenWithMenuItemProps) {
  const { t } = useTranslation();
  const snapshot = useExternalApps();
  const [launch, setLaunch] = useState<LaunchState>({ kind: 'idle' });
  const ordered = useMemo(
    () => orderExternalApps(snapshot.entries, snapshot.preferences, snapshot.lastUsedAppId),
    [snapshot.entries, snapshot.preferences, snapshot.lastUsedAppId],
  );
  const { inline } = useMemo(() => splitInlineApps(ordered), [ordered]);

  useEffect(() => {
    // Only the first open triggers detection; a failed detection degrades to the default-app item
    // and is retried by the settings page or the next TTL window, never in a render loop.
    if (snapshot.status === 'idle') void externalAppsStore.ensure();
  }, [snapshot.status]);

  const openApp = async (appId: string) => {
    setLaunch({ kind: 'opening', appId });
    try {
      // The store launches and remembers the last-used app in one step.
      await externalAppsStore.openWith(appId, target);
    } catch (reason) {
      onError((reason as { code?: string } | null)?.code ?? 'workspace-file.external-app-launch-failed');
    } finally {
      setLaunch({ kind: 'idle' });
    }
  };
  const openDefault = async () => {
    try {
      await openFileWithSystemApp({
        projectId: target.projectId,
        workspacePath: target.workspacePath,
        canonicalPath: target.canonicalPath,
        externalAccessToken: target.externalAccessToken,
      });
    } catch (reason) {
      onError((reason as { code?: string } | null)?.code ?? 'workspace-file.system-open-failed');
    }
  };

  const available = snapshot.status === 'ready' && ordered.length > 0;
  if (!available) {
    return (
      <ContextMenuItem
        className="h-8 gap-2 px-2 py-1 text-xs"
        data-open-with-default="true"
        aria-busy={snapshot.status === 'loading'}
        onSelect={(event) => { event.stopPropagation(); void openDefault(); }}
      >
        <ExternalLink className="size-3.5" />{t('workspace.filesPanel.openWithDefaultApp')}
      </ContextMenuItem>
    );
  }

  return (
    <div className="flex h-8 items-center gap-0.5 px-2 py-1" data-open-with-row="true">
      <span className="min-w-0 flex-1 truncate text-xs text-foreground/80">{t('workspace.filesPanel.openWith')}</span>
      {inline.map((app) => {
        const isLastUsed = app.id === snapshot.lastUsedAppId;
        const item = (
          <ContextMenuItem
            className="h-6 w-6 justify-center rounded-md p-0"
            data-open-with-app={app.id}
            aria-label={app.label}
            disabled={launch.kind === 'opening'}
            onSelect={(event) => { event.stopPropagation(); void openApp(app.id); }}
          >
            <span className="relative flex size-5 items-center justify-center rounded-[5px] bg-foreground/10" data-open-with-substrate="true">
              <ExternalAppIcon iconKey={app.iconKey} label={app.label} appId={app.id} />
              {isLastUsed ? <span className="absolute -right-0.5 -top-0.5 size-1.5 rounded-full bg-primary" data-open-with-last-used="true" /> : null}
            </span>
          </ContextMenuItem>
        );
        return (
          <Tooltip key={app.id}>
            <TooltipTrigger asChild>{item}</TooltipTrigger>
            <TooltipContent side="top">{app.label}</TooltipContent>
          </Tooltip>
        );
      })}
      <ContextMenuSub>
        <ContextMenuSubTrigger
          className="h-6 w-6 justify-center rounded-md p-0 [&>svg.ml-auto]:hidden"
          data-open-with-more="true"
          aria-label={t('workspace.filesPanel.openWithMoreApps')}
        >
          <MoreHorizontal className="size-3.5" />
        </ContextMenuSubTrigger>
        <ContextMenuSubContent className="min-w-44">
          {ordered.map((app) => (
            <ContextMenuItem key={app.id} className="h-8 gap-2 px-2 py-1 text-xs" onSelect={(event) => { event.stopPropagation(); void openApp(app.id); }}>
              <span className="flex size-5 items-center justify-center rounded-[5px] bg-foreground/10">
                <ExternalAppIcon iconKey={app.iconKey} label={app.label} appId={app.id} />
              </span>
              <span className="min-w-0 flex-1 truncate">{app.label}</span>
              {app.id === snapshot.lastUsedAppId ? <span className="size-1.5 rounded-full bg-primary" data-open-with-last-used="true" /> : null}
            </ContextMenuItem>
          ))}
          <ContextMenuSeparator className="my-1" />
          <ContextMenuItem className="h-8 gap-2 px-2 py-1 text-xs" onSelect={(event) => { event.stopPropagation(); void openDefault(); }}>
            <ExternalLink className="size-3.5" />{t('workspace.filesPanel.openWithDefaultApp')}
          </ContextMenuItem>
          {onCustomize ? (
            <ContextMenuItem className="h-8 gap-2 px-2 py-1 text-xs" onSelect={(event) => { event.stopPropagation(); onCustomize(); }}>
              <Settings2 className="size-3.5" />
              {t('workspace.filesPanel.openWithCustomize')}
            </ContextMenuItem>
          ) : null}
        </ContextMenuSubContent>
      </ContextMenuSub>
    </div>
  );
}
