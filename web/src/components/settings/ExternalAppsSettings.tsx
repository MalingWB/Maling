import { ArrowDown, ArrowUp, ChevronDown, ChevronRight, Loader2, Plus, RefreshCw, Trash2 } from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { pickExternalAppExecutable, saveExternalAppPreferences } from '@/api';
import { Button } from '@/components/ui/button';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { Switch } from '@/components/ui/switch';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { ExternalAppIcon } from '@/components/workspace/files/ExternalAppIcon';
import { externalAppsStore, useExternalApps } from '@/lib/external-apps-store';

/** DOM id of the settings section, so「自定义…」can navigate straight to it. */
export const EXTERNAL_APPS_SETTINGS_SECTION_ID = 'settings-external-apps';
import type { CustomExternalAppVm, ExternalAppEntryVm, ExternalAppPreferencesVm } from '@/types';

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
  const [saving, setSaving] = useState(false);
  const [adding, setAdding] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const [othersOpen, setOthersOpen] = useState(false);

  useEffect(() => { void externalAppsStore.ensure(); }, []);

  const preferences: ExternalAppPreferencesVm = snapshot.preferences;
  const { detected, undetected } = useMemo(() => splitForSettings(snapshot.entries, preferences), [snapshot.entries, preferences]);
  const customApps = preferences.custom;
  const loading = snapshot.status === 'loading';

  const persist = async (next: ExternalAppPreferencesVm) => {
    setSaving(true);
    setFailure(null);
    try {
      await saveExternalAppPreferences(next);
      await externalAppsStore.refresh();
    } catch (reason) {
      const params = (reason as { params?: { reason?: string } } | null)?.params;
      setFailure(t(params?.reason === 'duplicate-label' ? 'settings.externalApps.invalidDuplicateLabel' : 'settings.externalApps.invalidGeneric'));
    } finally {
      setSaving(false);
    }
  };

  const setHidden = (app: ExternalAppEntryVm, hidden: boolean) => persist({
    ...preferences,
    hidden: hidden ? [...preferences.hidden.filter((id) => id !== app.id), app.id] : preferences.hidden.filter((id) => id !== app.id),
  });
  // The order is the list as shown; the menu keeps the same sequence minus hidden apps.
  const move = (app: ExternalAppEntryVm, direction: -1 | 1) => {
    const ids = detected.map((entry) => entry.id);
    const index = ids.indexOf(app.id);
    const target = index + direction;
    if (index < 0 || target < 0 || target >= ids.length) return;
    [ids[index], ids[target]] = [ids[target], ids[index]];
    void persist({ ...preferences, order: ids });
  };
  // The platform file picker names the executable; that is all a custom command needs.
  const addCustom = async () => {
    if (adding) return;
    setAdding(true);
    try {
      const picked = await pickExternalAppExecutable(t('settings.externalApps.executableFilter'));
      if (!picked) return;
      await persist({
        ...preferences,
        custom: [...preferences.custom, { id: '', label: picked.label, executable: picked.path, argumentTemplate: '{file}' }],
      });
    } catch {
      // A platform without a picker cannot add commands; nothing was saved.
    } finally {
      setAdding(false);
    }
  };
  const removeCustom = (custom: CustomExternalAppVm) => persist({
    ...preferences,
    custom: preferences.custom.filter((entry) => entry.id !== custom.id),
    hidden: preferences.hidden.filter((id) => id !== custom.id),
    order: preferences.order.filter((id) => id !== custom.id),
  });

  return (
    <div className="flex max-w-3xl flex-col gap-4" data-external-apps-settings="true">
      <p className="text-sm text-muted-foreground">{t('settings.externalApps.description')}</p>
      <section className="flex flex-col gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <h3 className="min-w-0 flex-1 text-sm font-medium text-foreground">{t('settings.externalApps.detectedSection', { count: detected.length })}</h3>
          <Button size="sm" variant="secondary" disabled={saving || loading} onClick={() => void externalAppsStore.refresh()}>
            {loading ? <Loader2 className="size-3.5 animate-spin" /> : <RefreshCw className="size-3.5" />}{t('settings.externalApps.refresh')}
          </Button>
          <Button size="sm" variant="secondary" disabled={saving || adding} onClick={() => void addCustom()} data-external-app-add="true">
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
                  <Button size="icon" variant="ghost" className="size-7" disabled={saving || index === 0} aria-label={t('settings.externalApps.moveUp')} data-external-app-move="up" onClick={() => move(app, -1)}>
                    <ArrowUp className="size-3.5" />
                  </Button>
                </TooltipTrigger>
                <TooltipContent>{t('settings.externalApps.moveUp')}</TooltipContent>
              </Tooltip>
              <Tooltip>
                <TooltipTrigger asChild>
                  <Button size="icon" variant="ghost" className="size-7" disabled={saving || index === detected.length - 1} aria-label={t('settings.externalApps.moveDown')} data-external-app-move="down" onClick={() => move(app, 1)}>
                    <ArrowDown className="size-3.5" />
                  </Button>
                </TooltipTrigger>
                <TooltipContent>{t('settings.externalApps.moveDown')}</TooltipContent>
              </Tooltip>
              <Switch checked={!app.hidden} disabled={saving} onCheckedChange={(checked) => void setHidden(app, !checked)} aria-label={t('settings.externalApps.showInMenu')} data-external-app-visible={!app.hidden} />
              {!app.builtin ? (
                <Button size="icon" variant="ghost" className="size-7" disabled={saving} aria-label={t('settings.externalApps.remove')} data-external-app-remove={app.id} onClick={() => removeCustom(customApps.find((entry) => entry.id === app.id)!)} >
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

/**
 * The main list is what the menu can show — detected built-ins and every custom command — in the
 * user's order (catalog order for apps never placed); built-ins this machine lacks fold away.
 */
export function splitForSettings(entries: readonly ExternalAppEntryVm[], preferences: ExternalAppPreferencesVm): { detected: ExternalAppEntryVm[]; undetected: ExternalAppEntryVm[] } {
  const rank = new Map(preferences.order.map((id, index) => [id, index]));
  const detected = entries
    .map((entry, index) => ({ entry, index }))
    .filter(({ entry }) => entry.available || !entry.builtin)
    .sort((left, right) => (rank.get(left.entry.id) ?? 500 + left.index) - (rank.get(right.entry.id) ?? 500 + right.index))
    .map(({ entry }) => entry);
  return { detected, undetected: entries.filter((entry) => !entry.available && entry.builtin) };
}
