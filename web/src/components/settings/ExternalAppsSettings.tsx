import { ArrowDown, ArrowUp, ChevronDown, ChevronRight, Loader2, Plus, RefreshCw, Trash2 } from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { pickExternalAppExecutable } from '@/api';
import { Button } from '@/components/ui/button';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { Switch } from '@/components/ui/switch';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { ExternalAppIcon } from '@/components/workspace/files/ExternalAppIcon';
import { externalAppsStore, splitForSettings, useExternalApps, type ExternalAppEdit } from '@/lib/external-apps-store';

export { EXTERNAL_APPS_SETTINGS_SECTION_ID } from '@/lib/external-apps-store';

/**
 * "外部应用" settings: detected editors and custom commands in the order the「打开方式」menu shows
 * them, a switch per app, and the apps this machine does not have folded away. Adding a custom
 * command is picking its executable: the file's version information names it and it opens the
 * file path like every editor does. Saving replaces the whole preference document all-or-nothing;
 * the backend re-detects on every save.
 */
export function ExternalAppsSettings() {
  const { t } = useTranslation();
  const snapshot = useExternalApps();
  const [adding, setAdding] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const [othersOpen, setOthersOpen] = useState(false);

  useEffect(() => { void externalAppsStore.ensure(); }, []);

  const { entries, preferences, status } = snapshot;
  const { detected, undetected } = useMemo(() => splitForSettings(entries, preferences), [entries, preferences]);
  const loading = status === 'loading';
  const writable = status === 'ready';

  const persist = async (change: ExternalAppEdit) => {
    setFailure(null);
    try {
      await externalAppsStore.edit(change);
    } catch (reason) {
      const params = (reason as { params?: { reason?: string } } | null)?.params;
      setFailure(t(params?.reason === 'duplicate-label' ? 'settings.externalApps.invalidDuplicateLabel' : 'settings.externalApps.invalidGeneric'));
    }
  };
  // The platform file picker names the executable; that is all a custom command needs.
  const addCustom = async () => {
    if (adding) return;
    setAdding(true);
    try {
      const picked = await pickExternalAppExecutable(t('settings.externalApps.executableFilter'));
      if (!picked) return;
      await persist({ kind: 'add', ...picked });
    } catch {
      // A platform without a picker cannot add commands; nothing was saved.
    } finally {
      setAdding(false);
    }
  };

  return (
    <div className="flex max-w-3xl flex-col gap-4" data-external-apps-settings="true">
      <p className="text-sm text-muted-foreground">{t('settings.externalApps.description')}</p>
      <section className="flex flex-col gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <h3 className="min-w-0 flex-1 text-sm font-medium text-foreground">{t('settings.externalApps.detectedSection', { count: detected.length })}</h3>
          <Button size="sm" variant="secondary" disabled={loading} onClick={() => void externalAppsStore.refresh()}>
            {loading ? <Loader2 className="size-3.5 animate-spin" /> : <RefreshCw className="size-3.5" />}{t('settings.externalApps.refresh')}
          </Button>
          <Button size="sm" variant="secondary" disabled={!writable || adding} onClick={() => void addCustom()} data-external-app-add="true">
            {adding ? <Loader2 className="size-3.5 animate-spin" /> : <Plus className="size-3.5" />}{t('settings.externalApps.add')}
          </Button>
        </div>
        <ul className="flex flex-col gap-1" data-external-apps-list="true">
          {detected.map((app, index) => (
            <li key={app.id} className="flex min-w-0 items-center gap-2 rounded-md px-2 py-1.5 hover:bg-muted/40" data-external-app={app.id} data-available={app.available}>
              <span className="flex size-6 shrink-0 items-center justify-center rounded-md bg-foreground/10">
                <ExternalAppIcon iconKey={app.iconKey} label={app.label} appId={app.id} className="size-5" />
              </span>
              <span className="min-w-0 flex-1">
                <span className="block truncate text-sm text-foreground">{app.label}</span>
                <span className="block truncate font-mono text-ui-micro text-muted-foreground" data-external-app-path={app.executable ?? undefined}>
                  {app.available ? app.executable : t('settings.externalApps.notDetected')}
                </span>
              </span>
              <Tooltip>
                <TooltipTrigger asChild>
                  <Button size="icon" variant="ghost" className="size-7" disabled={!writable || index === 0} aria-label={t('settings.externalApps.moveUp')} data-external-app-move="up" onClick={() => void persist({ kind: 'move', id: app.id, direction: -1 })}>
                    <ArrowUp className="size-3.5" />
                  </Button>
                </TooltipTrigger>
                <TooltipContent>{t('settings.externalApps.moveUp')}</TooltipContent>
              </Tooltip>
              <Tooltip>
                <TooltipTrigger asChild>
                  <Button size="icon" variant="ghost" className="size-7" disabled={!writable || index === detected.length - 1} aria-label={t('settings.externalApps.moveDown')} data-external-app-move="down" onClick={() => void persist({ kind: 'move', id: app.id, direction: 1 })}>
                    <ArrowDown className="size-3.5" />
                  </Button>
                </TooltipTrigger>
                <TooltipContent>{t('settings.externalApps.moveDown')}</TooltipContent>
              </Tooltip>
              <Switch checked={!app.hidden} disabled={!writable} onCheckedChange={(checked) => void persist({ kind: 'visibility', id: app.id, hidden: !checked })} aria-label={t('settings.externalApps.showInMenu')} data-external-app-visible={!app.hidden} />
              {!app.builtin ? (
                <Button size="icon" variant="ghost" className="size-7" disabled={!writable} aria-label={t('settings.externalApps.remove')} data-external-app-remove={app.id} onClick={() => void persist({ kind: 'remove', id: app.id })}>
                  <Trash2 className="size-3.5" />
                </Button>
              ) : null}
            </li>
          ))}
        </ul>
      </section>
      {undetected.length > 0 ? (
        <Collapsible open={othersOpen} onOpenChange={setOthersOpen} data-external-apps-undetected="true">
          <CollapsibleTrigger asChild>
            <button type="button" className="flex items-center gap-1.5 rounded-md text-sm text-muted-foreground hover:text-foreground" data-external-apps-undetected-toggle="true">
              {othersOpen ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />}
              {t('settings.externalApps.undetectedSection', { count: undetected.length })}
            </button>
          </CollapsibleTrigger>
          <CollapsibleContent>
            <ul className="mt-2 flex flex-col gap-1">
              {undetected.map((app) => (
                <li key={app.id} className="flex min-w-0 items-center gap-2 rounded-md px-2 py-1.5" data-external-app={app.id} data-available="false">
                  <span className="flex size-6 shrink-0 items-center justify-center rounded-md bg-foreground/10">
                    <ExternalAppIcon iconKey={app.iconKey} label={app.label} className="size-5" />
                  </span>
                  <span className="min-w-0 flex-1 truncate text-sm text-muted-foreground">{app.label}</span>
                </li>
              ))}
            </ul>
          </CollapsibleContent>
        </Collapsible>
      ) : null}
      {failure ? <p role="alert" className="text-sm text-destructive">{failure}</p> : null}
    </div>
  );
}
