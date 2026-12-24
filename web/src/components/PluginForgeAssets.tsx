import { memo, useCallback, useEffect, useId, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import type { TFunction } from 'i18next';
import { AlertCircle, Bot, ChevronDown, ChevronRight, Command, FolderOpen, Loader2, Package, RefreshCw, Search, Sparkles } from 'lucide-react';
import { forgetWorkBuddySource, importPluginAsset, selectWorkBuddySource } from '../api';
import { displayAppError } from '../i18n';
import { AgentIdentityLabel } from '@/components/AgentIdentityLabel';
import { AssetCardGrid } from '@/components/EntitySection';
import { EmptyState } from '@/components/PageScaffold';
import { AlertDialog, AlertDialogContent, AlertDialogHeader, AlertDialogTitle, AlertDialogDescription, AlertDialogFooter, AlertDialogCancel, AlertDialogAction } from '@/components/ui/alert-dialog';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardTitle, CardDescription } from '@/components/ui/card';
import { Pagination, PaginationContent, PaginationItem } from '@/components/ui/pagination';
import { Input } from '@/components/ui/input';
import { ScrollArea } from '@/components/ui/scroll-area';
import { Sheet, SheetClose, SheetContent, SheetDescription, SheetFooter, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip';
import { Checkbox } from '@/components/ui/checkbox';
import { forgeItemKey, pluginForgeEntry, pluginPackageEntry, pluginSelectionState, type ForgeSelectionEntry } from '@/lib/forge-items';
import { invalidatePluginInventory, usePluginInventory } from '@/lib/plugin-inventory-cache';
import type { AgentCatalogEntryVm, InstalledPluginAssetVm, InstalledPluginVm, PluginImportBlockerVm } from '../types';

type ImportSelection = { projectId: string | null; assetId: string; name: string; kind: 'skill' | 'agent' };
type PluginAction = ImportSelection | { kind: 'forget'; projectId: string | null; pluginId: string; name: string };
interface PluginForgeAssetsProps {
  projectId: string | null;
  projectName: string | null;
  catalog?: AgentCatalogEntryVm[];
  refreshToken: number;
  forgeSelection: Map<string, ForgeSelectionEntry>;
  forgeBusy?: boolean;
  forgeError?: string | null;
  onToggleItem: (entry: ForgeSelectionEntry) => void;
  onItemsListed: (plugins: InstalledPluginVm[]) => void;
  onLoadingChange: (loading: boolean) => void;
  onImported: (result: ImportSelection) => void;
  canGenerate: boolean;
  readOnly: boolean;
}

export function PluginForgeAssets(props: PluginForgeAssetsProps) {
  // Empty/ready/error, disclosure, picker and confirmation all belong to this exact scope.
  return <ScopedInventory key={JSON.stringify([props.projectId, props.readOnly])} {...props} />;
}

function ScopedInventory(props: PluginForgeAssetsProps) {
  const { projectId, projectName, refreshToken, readOnly, onImported } = props;
  const { t } = useTranslation();
  const inventory = usePluginInventory(projectId);
  const plugins = inventory?.plugins;
  const loading = !inventory || inventory.state === 'loading';
  const error = inventory?.state === 'error' ? displayAppError(t, inventory.error) : '';
  const [notice, setNotice] = useState('');
  const [panel, setPanel] = useState<{ key: string; action: PluginAction | null } | null>(null);
  const selection = panel?.action;
  const setSelection = (action: PluginAction | null) => setPanel(current => current && { ...current, action });
  const opener = useRef<HTMLButtonElement | null>(null);
  const [page, setPage] = useState(0);
  const pages = Math.max(1, Math.ceil((plugins?.length ?? 0) / CARDS_PER_PAGE));
  const currentPage = Math.min(page, pages - 1);
  const summaries = useMemo(() => plugins?.slice(currentPage * CARDS_PER_PAGE, (currentPage + 1) * CARDS_PER_PAGE).map(summarizePlugin) ?? [], [currentPage, plugins]);
  const detailKey = panel?.key;
  const detail = useMemo(() => {
    if (!detailKey) return null;
    const visible = summaries.find(item => item.key === detailKey);
    if (visible) return visible;
    const plugin = plugins?.find(item => installationKey(item) === detailKey);
    return plugin ? summarizePlugin(plugin) : null;
  }, [detailKey, plugins, summaries]);
  const activeDetail = useRef(detail);
  activeDetail.current = detail;
  useEffect(() => { if (page !== currentPage) setPage(currentPage); }, [currentPage, page]);
  const hosts = useMemo(() => new Map(props.catalog?.map(host => [host.agentType, host])), [props.catalog]);
  const [operation, setOperation] = useState<'pick' | 'confirm' | null>(null);
  const lastRefresh = useRef(refreshToken);
  const mounted = useRef(false);
  const busy = useRef(false);
  const callbacks = useRef(props);
  callbacks.current = props;
  const toggle = useCallback((entry: ForgeSelectionEntry) => callbacks.current.onToggleItem(entry), []);
  const open = useCallback((key: string, trigger: HTMLButtonElement) => {
    opener.current = trigger;
    setNotice('');
    setPanel({ key, action: null });
  }, []);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; callbacks.current.onLoadingChange(false); };
  }, []);

  useEffect(() => {
    if (lastRefresh.current === refreshToken) return;
    lastRefresh.current = refreshToken;
    // Even a project scan reads global sources; manual refresh can discover external changes to either.
    invalidatePluginInventory(null);
  }, [refreshToken]);

  const pending = loading || !!operation;
  useEffect(() => { callbacks.current.onLoadingChange(pending); }, [pending]);
  useEffect(() => {
    if (!inventory?.plugins || inventory.state === 'loading') return;
    callbacks.current.onItemsListed(inventory.plugins);
    // Refresh the open installation by identity, never by display name. Removal also
    // dismisses any confirmation so a later re-install cannot inherit the old action.
    setPanel(current => {
      if (!current) return null;
      const plugin = inventory.plugins?.find(item => installationKey(item) === current.key);
      if (!plugin) return null;
      const action = current.action;
      if (!action) return current;
      const valid = action.kind === 'forget'
        ? plugin.canForget || plugin.provenance === 'manual-directory'
        : !plugin.unavailable && plugin.assets.some(a => a.assetId === action.assetId && a.kind === action.kind && a.importable);
      return valid ? current : { ...current, action: null };
    });
  }, [inventory]);

  async function pickDirectory() {
    if (readOnly || busy.current || loading) return;
    busy.current = true; setOperation('pick'); setNotice('');
    try {
      const picked = await selectWorkBuddySource(projectId);
      // A pin can resolve to multiple bundles; it remains changed even if the picker outlived this tab.
      if (picked) invalidatePluginInventory(projectId);
    } catch (err) { if (mounted.current) setNotice(displayAppError(t, err)); }
    finally { busy.current = false; if (mounted.current) setOperation(null); }
  }
  async function confirmSelection() {
    if (readOnly || !selection || !detail || busy.current || loading) return;
    busy.current = true; setOperation('confirm');
    try {
      if (selection.kind === 'forget') {
        const removed = await forgetWorkBuddySource(selection.projectId, selection.pluginId);
        if (mounted.current) {
          if (removed) setPanel(null);
          else setNotice(t('errors.plugin.asset-unavailable'));
        }
        invalidatePluginInventory(selection.projectId, removed ? detail.plugin : undefined);
        return;
      }
      await importPluginAsset({ projectId: selection.projectId, assetId: selection.assetId });
      onImported(selection);
      if (mounted.current) setNotice(t(selection.kind === 'skill' ? 'plugin.skillImported' : 'plugin.roleImported'));
    } catch (err) { if (mounted.current) setNotice(displayAppError(t, err)); }
    finally { busy.current = false; if (mounted.current) { setSelection(null); setOperation(null); } }
  }
  const hasManual = useMemo(() => plugins?.some(p => (p.canForget || p.provenance === 'manual-directory') && p.source === (projectId ? 'project' : 'global')), [plugins, projectId]);
  const actionLabel = selection?.kind === 'forget' ? 'plugin.forget' : selection?.kind === 'skill' ? 'plugin.importSkill' : 'plugin.importRole';
  const directoryHintId = useId();
  const viewFor = (summary: Summary): PluginView => {
    const { plugin } = summary;
    const manual = plugin.provenance === 'manual-directory';
    const host = hosts.get(plugin.providerId);
    const sourceName = manual ? t('plugin.manualSource')
      : plugin.provenance === 'desktop-bundled' ? t('plugin.desktopBundled')
      : plugin.provenance === 'desktop-registry' ? t('plugin.desktopRegistry')
      : plugin.providerId === 'codebuddy-code' ? t('plugin.codeBuddyCli') : host?.label ?? t('plugin.hostSource');
    const selected = !readOnly && props.canGenerate && plugin.assets.length > 0 && !plugin.unavailable
      ? pluginSelectionState(props.forgeSelection, plugin) : null;
    return {
      ...summary, sourceName, manual, selected,
      name: plugin.displayName || plugin.name,
      iconKey: manual ? undefined : host?.iconKey,
      scope: plugin.source === 'global' ? t('forge.itemsPrefill.scope.global') : [t('forge.itemsPrefill.scope.project'), projectName].filter(Boolean).join(' · '),
      disabled: pending || (plugin.source === 'project' && !projectId),
      canImport: !readOnly, toggle, forgeBusy: !!props.forgeBusy,
    };
  };
  return <div className="min-w-0" data-plugin-forge-assets>
    {!readOnly && <div className="flex flex-wrap items-center gap-x-3 gap-y-1 px-4 pt-3"><Button size="sm" variant="outline" className="max-w-full" aria-describedby={directoryHintId} disabled={!!operation || loading} onClick={() => void pickDirectory()}>
      {operation === 'pick' ? <Loader2 className="animate-spin" /> : <FolderOpen />}<span className="truncate">{t(hasManual ? 'plugin.replaceDirectory' : 'plugin.selectDirectory')}</span>
    </Button><p id={directoryHintId} className="text-xs text-muted-foreground">{t('plugin.directoryHint')}</p></div>}
    {notice && !detail && <p role="status" className="px-4 pt-3 text-xs text-muted-foreground">{notice}</p>}
    {error && <div role="alert" className="flex flex-wrap items-center gap-2 px-4 pt-3 text-sm text-destructive">{error}<Button variant="ghost" size="sm" disabled={loading} onClick={() => invalidatePluginInventory(projectId)}>{t('common.retry')}</Button></div>}
    {!plugins && loading ? <div role="status" className="flex items-center justify-center gap-2 p-5 text-sm text-muted-foreground"><Loader2 className="size-4 animate-spin" />{t('contextManagement.skills.plugins.loading')}</div> : null}
    {plugins?.length === 0 && !error && <div className="p-5"><EmptyState>{t('contextManagement.skills.plugins.empty')}</EmptyState></div>}
    {pages > 1 && <Pagination aria-label={t('contextManagement.skills.plugins.tab')} className="mt-2 justify-end px-4">
      <PaginationContent>
        <PaginationItem><Button variant="ghost" size="xs" disabled={currentPage === 0} onClick={() => setPage(currentPage - 1)}>{t('common.previousPage')}</Button></PaginationItem>
        <PaginationItem className="px-1 text-xs tabular-nums" aria-live="polite">{currentPage + 1} / {pages}</PaginationItem>
        <PaginationItem><Button variant="ghost" size="xs" disabled={currentPage + 1 >= pages} onClick={() => setPage(currentPage + 1)}>{t('common.nextPage')}</Button></PaginationItem>
      </PaginationContent>
    </Pagination>}
    {summaries.length > 0 && <TooltipProvider><AssetCardGrid>
      {summaries.map(summary => {
        const { key, selected, ...view } = viewFor(summary);
        return <PluginCard key={key} {...view} installation={key} count={selected?.count ?? null} onOpen={open} />;
      })}
    </AssetCardGrid></TooltipProvider>}
    <Sheet modal={false} open={!!detail} onOpenChange={open => {
      if (!open && !selection && !busy.current) setPanel(null);
    }}>
      <SheetContent data-plugin-sheet side="right" closeLabel={t('common.close')}
        resizeStorageKey="context-management/plugin-details" minSize={360} defaultSize={580} maxSize={960}
        className="min-h-0 min-w-0 gap-0 overflow-hidden p-0"
        onInteractOutside={event => {
          if (selection || busy.current || (event.target instanceof Element && event.target.closest('[data-entity-refresh]'))) event.preventDefault();
        }}
        onCloseAutoFocus={event => {
          // A later sheet owns focus now. Restoring its opener would dismiss it as an outside interaction.
          if (activeDetail.current) { event.preventDefault(); return; }
          if (opener.current?.isConnected && (document.activeElement === document.body || document.activeElement?.closest('[data-plugin-sheet]'))) {
            event.preventDefault();
            opener.current.focus({ preventScroll: true });
          }
        }}>
        {detail && <PluginDetails key={detail.key} view={viewFor(detail)} notice={notice} error={error || props.forgeError || ''}
          onForget={() => { setNotice(''); setSelection({ kind: 'forget', projectId: detail.plugin.source === 'project' ? projectId : null, pluginId: detail.plugin.pluginId, name: detail.plugin.displayName || detail.plugin.name }); }}
          onImport={asset => { setNotice(''); setSelection({ ...asset, projectId: detail.plugin.source === 'project' ? projectId : null }); }} />}
      </SheetContent>
    </Sheet>
    <AlertDialog open={!!detail && !!selection} onOpenChange={open => { if (!open && !busy.current) setSelection(null); }}>
      <AlertDialogContent><AlertDialogHeader>
        <AlertDialogTitle className="break-words">{t(actionLabel)} · {selection?.name}</AlertDialogTitle>
        <AlertDialogDescription>{t(selection?.kind === 'forget' ? 'plugin.forgetConfirm' : selection?.kind === 'skill' ? 'plugin.skillConfirm' : 'plugin.roleConfirm')}</AlertDialogDescription>
      </AlertDialogHeader><AlertDialogFooter><AlertDialogCancel disabled={!!operation}>{t('common.cancel')}</AlertDialogCancel>
        <AlertDialogAction disabled={pending || !detail} onClick={event => { event.preventDefault(); void confirmSelection(); }}>
          {operation === 'confirm' && <Loader2 className="size-3 animate-spin" />}{t('common.confirm')}
        </AlertDialogAction></AlertDialogFooter></AlertDialogContent>
    </AlertDialog>
  </div>;
}

// Use exact binary units: rounding a nearby limit up would promise a size that cannot be imported.
function formatByteLimit(bytes: number, locale: string) {
  const units = ['B', 'KiB', 'MiB', 'GiB'];
  let unit = 0;
  while (bytes >= 1024 && bytes % 256 === 0 && unit < units.length - 1) {
    bytes /= 1024;
    unit++;
  }
  return `${bytes.toLocaleString(locale)} ${units[unit]}`;
}

function importBlockerNote(t: TFunction, locale: string, blocker?: PluginImportBlockerVm) {
  const code = blocker?.code;
  const limit = blocker?.limit;
  let reason: string;
  let path = blocker?.path;
  switch (code) {
    case 'unsupported-directory': case 'unsupported-file': case 'hidden-entry': case 'special-entry': case 'inspection-incomplete':
      reason = t(`plugin.importBlocker.${code}`);
      break;
    case 'depth-limit': case 'file-count-limit': case 'file-size-limit': case 'bundle-size-limit':
      reason = typeof limit === 'number' && Number.isSafeInteger(limit) && limit >= 0
        ? t(`plugin.importBlocker.${code}-value`, { limit: code === 'file-size-limit' || code === 'bundle-size-limit' ? formatByteLimit(limit, locale) : limit.toLocaleString(locale) })
        : t(`plugin.importBlocker.${code}`);
      break;
    default:
      reason = t('plugin.importBlocker.unknown');
      path = undefined;
  }
  // Display only the supplied bundle-relative path, never an asset id or inferred filename.
  const showPath = path && !/[\\:\p{Cc}\p{Bidi_Control}]/u.test(path) && path.split('/').every(part => part && part !== '.' && part !== '..');
  return <p className="text-xs text-muted-foreground">{t('plugin.importBlocker.message', { reason })}
    {showPath && <bdi className="block break-all">{path}</bdi>}
  </p>;
}

const CARDS_PER_PAGE = 12;
const ASSET_TYPES = ['skill', 'agent', 'command'] as const;
const TYPE_ICONS = { skill: Sparkles, agent: Bot, command: Command };
const DETAIL_BATCH = 20;
type Filter = 'all' | InstalledPluginAssetVm['kind'];

function installationKey(plugin: InstalledPluginVm) { return JSON.stringify([plugin.source, plugin.pluginId]); }

function summarizePlugin(plugin: InstalledPluginVm) {
  const counts = { skill: 0, agent: 0, command: 0 };
  for (const asset of plugin.assets) counts[asset.kind]++;
  return { key: installationKey(plugin), plugin, counts };
}

type Summary = ReturnType<typeof summarizePlugin>;
type PluginView = Summary & {
  name: string;
  sourceName: string;
  scope: string;
  manual: boolean;
  iconKey?: string;
  selected: ReturnType<typeof pluginSelectionState> | null;
  disabled: boolean;
  forgeBusy: boolean;
  canImport: boolean;
  toggle: PluginForgeAssetsProps['onToggleItem'];
};

type PackageControl = Pick<PluginView, 'disabled' | 'forgeBusy' | 'plugin' | 'toggle' | 'name' | 'sourceName'>;
function PackageCheckbox({ view, count }: { view: PackageControl; count: number }) {
  const { t } = useTranslation();
  const { disabled, forgeBusy, plugin, toggle, name, sourceName } = view;
  return <Checkbox data-slot="forge-package-checkbox" disabled={disabled || forgeBusy}
    checked={count === 0 ? false : count === plugin.assets.length ? true : 'indeterminate'}
    onCheckedChange={() => toggle(pluginPackageEntry(plugin, sourceName))}
    aria-label={t('plugin.selectPackage', { name })} />;
}

function selectionLabel(t: TFunction, plugin: InstalledPluginVm, count?: number | null) {
  return count
    ? t('plugin.packageSelection', { selected: count, total: plugin.assets.length })
    : t('plugin.summaryTotal', { count: plugin.assets.length });
}

const PluginCard = memo(function PluginCard(view: Omit<PluginView, 'selected' | 'key'> & { count: number | null; installation: string; onOpen: (key: string, trigger: HTMLButtonElement) => void }) {
  const { t } = useTranslation();
  const { name, plugin, counts, count, sourceName, iconKey, scope } = view;
  const SourceIcon = view.manual ? FolderOpen : Package;
  return <Card data-plugin-name={plugin.name} data-selected={!!count}
    className="relative h-[13rem] min-w-0 gap-0 overflow-hidden border-border/50 py-0 transition-colors hover:border-foreground/25 focus-within:ring-2 focus-within:ring-ring/50 data-[selected=true]:border-accent-foreground/25 data-[selected=true]:bg-accent/35">
    <div className="flex min-h-0 min-w-0 flex-1 flex-col gap-2 px-4 pt-4 pb-3">
      <div className="flex h-5 min-w-0 items-center gap-2">
        {count !== null && <span className="relative z-10 inline-flex shrink-0"><PackageCheckbox view={view} count={count} /></span>}
        <CardTitle className="min-w-0 flex-1 truncate text-sm leading-5">{name}</CardTitle>
        {plugin.version && <span className="max-w-[34%] truncate text-xs tabular-nums text-muted-foreground">{plugin.version}</span>}
      </div>
      <div className="flex min-w-0 items-center gap-2 text-xs text-muted-foreground" data-plugin-provider={plugin.providerId}>
        {iconKey ? <AgentIdentityLabel name={sourceName} iconKey={iconKey} /> :
          <span className="inline-flex min-w-0 items-center gap-2"><SourceIcon className="size-4 shrink-0" /><span className="truncate">{sourceName}</span></span>}
        <Badge variant="secondary" className="min-w-0 max-w-[45%] shrink-0 text-ui-micro"><span className="truncate">{scope}</span></Badge>
      </div>
      <div className="min-h-0 flex-1 overflow-hidden">
        {plugin.unavailable ? <p className="flex items-start gap-1.5 text-xs text-muted-foreground"><AlertCircle className="size-4 shrink-0" />{t('plugin.unavailable')}</p>
          : plugin.description && <CardDescription className="line-clamp-2 break-words text-xs leading-5">{plugin.description}</CardDescription>}
      </div>
      {!plugin.unavailable && (plugin.assets.length ? <div className="flex min-w-0 shrink-0 items-center gap-3 text-xs">
        {ASSET_TYPES.map(kind => {
          if (!counts[kind]) return null;
          const Icon = TYPE_ICONS[kind];
          return <span key={kind} data-plugin-count={kind} className="inline-flex min-w-0 items-center gap-1 text-muted-foreground">
            <Icon className="size-3.5 shrink-0" aria-hidden="true" />
            <span className="truncate">{t(`plugin.type.${kind}`)}</span>
            <span className="font-medium tabular-nums text-foreground">{counts[kind]}</span>
          </span>;
        })}
      </div> : <p className="line-clamp-2 break-words text-xs text-muted-foreground">{t('contextManagement.skills.plugins.noAssets')}</p>)}
    </div>
    <div className="flex h-11 min-w-0 shrink-0 items-center justify-between gap-2 border-t border-border/40 px-4 text-xs">
      <span className="min-w-0 truncate text-muted-foreground tabular-nums">{!plugin.unavailable && selectionLabel(t, plugin, count)}</span>
      <Tooltip delayDuration={600}>
        <TooltipTrigger asChild>
          <Button type="button" variant="link" size="sm" data-plugin-details aria-haspopup="dialog" aria-label={t('plugin.openDetails', { name })}
            className="static h-auto min-w-0 max-w-full gap-1 px-0 text-xs text-foreground after:absolute after:inset-0 has-[>svg]:px-0"
            onClick={event => view.onOpen(view.installation, event.currentTarget)}>
            <span className="truncate">{t('plugin.details')}</span><ChevronRight className="size-3.5 text-muted-foreground" />
          </Button>
        </TooltipTrigger>
        <TooltipContent className="max-w-[min(22rem,90vw)] break-all">{name} {plugin.version}</TooltipContent>
      </Tooltip>
    </div>
  </Card>;
});

function PluginDetails({ view, notice, error, onImport, onForget }: {
  view: PluginView;
  notice: string;
  error: string;
  onImport: (asset: Omit<ImportSelection, 'projectId'>) => void;
  onForget: () => void;
}) {
  const { t, i18n } = useTranslation();
  const { plugin, manual, counts, selected, disabled, forgeBusy, canImport, toggle } = view;
  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState<Filter>('all');
  const [limit, setLimit] = useState(DETAIL_BATCH);
  const viewport = useRef<HTMLDivElement>(null);
  const resetWindow = () => {
    setLimit(DETAIL_BATCH);
    if (viewport.current) viewport.current.scrollTop = 0;
  };
  const matches = useMemo(() => {
    const term = query.trim().toLowerCase();
    if (!term && filter === 'all') return plugin.assets;
    return plugin.assets.filter(asset => (filter === 'all' || asset.kind === filter)
      && (!term || asset.name.toLowerCase().includes(term) || asset.description.toLowerCase().includes(term)));
  }, [plugin.assets, query, filter]);
  const remaining = matches.length - limit;
  const browsable = !plugin.unavailable && plugin.assets.length > 0;
  return <>
    <SheetHeader className="min-w-0 shrink-0 gap-2 border-b border-border/50 p-4">
      <div className="mr-7 flex min-w-0 items-start justify-between gap-2">
        <SheetTitle className="line-clamp-2 min-w-0 break-all text-base">{view.name}</SheetTitle>
        <TooltipProvider><Tooltip>
          <TooltipTrigger asChild>
            <Button data-plugin-refresh type="button" size="icon-xs" variant="ghost" aria-label={t('common.refresh')}
              disabled={disabled} onClick={() => invalidatePluginInventory(null)}>
              <RefreshCw className={disabled ? 'size-4 animate-spin' : 'size-4'} />
            </Button>
          </TooltipTrigger>
          <TooltipContent>{t('common.refresh')}</TooltipContent>
        </Tooltip></TooltipProvider>
      </div>
      <SheetDescription className="line-clamp-2 break-all text-xs">{view.sourceName} · {view.scope}</SheetDescription>
      {browsable && <>
        <div className="relative mt-1">
          <Search aria-hidden="true" className="pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2 text-muted-foreground" />
          <Input data-plugin-search type="search" value={query} placeholder={t('plugin.search')} aria-label={t('plugin.search')}
            className="h-9 pl-9" onChange={event => { setQuery(event.target.value); resetWindow(); }} />
        </div>
        <div className="flex min-w-0 flex-wrap gap-1" role="group" aria-label={t('plugin.details')}>
          {(['all', ...ASSET_TYPES] as const).map(kind => <Button key={kind} type="button" variant="ghost" size="xs"
            data-plugin-filter={kind} aria-pressed={filter === kind}
            className="h-7 tabular-nums aria-pressed:bg-accent aria-pressed:text-accent-foreground"
            onClick={() => { if (filter !== kind) { setFilter(kind); resetWindow(); } }}>
            {kind === 'all' ? t('plugin.all') : t(`plugin.type.${kind}`)}
            <span className="text-muted-foreground">{kind === 'all' ? plugin.assets.length : counts[kind]}</span>
          </Button>)}
        </div>
        <div className="flex min-w-0 flex-wrap items-center justify-between gap-2 text-xs">
          {selected && <label className="inline-flex min-w-0 items-center gap-2"><PackageCheckbox view={view} count={selected.count} />{t('plugin.selectAll')}</label>}
          <span className="text-muted-foreground tabular-nums">{selectionLabel(t, plugin, selected?.count)}</span>
        </div>
      </>}
      {error && <p role="alert" className="line-clamp-3 break-words text-xs text-destructive">{error}</p>}
    </SheetHeader>
    <ScrollArea viewportRef={viewport} className="min-h-0 min-w-0 flex-1">
      <div className="min-w-0 px-4 py-3">
        <div className="space-y-1 break-words text-xs leading-relaxed text-muted-foreground">
          {plugin.version && <p className="break-all">{plugin.version}</p>}
          {manual && <p>{t('plugin.manualEngine')}</p>}
          {plugin.description && <p>{plugin.description}</p>}
        </div>
        {notice && <p role="status" className="mt-2 break-words text-xs">{notice}</p>}
        {!browsable || !matches.length ? <p className="py-8 text-center text-sm text-muted-foreground">
          {plugin.unavailable ? t('plugin.unavailable') : browsable ? t('plugin.noMatches') : t('contextManagement.skills.plugins.noAssets')}
        </p> : <ul className="mt-2 divide-y divide-border/40">
          {matches.slice(0, limit).map(asset => {
            const { name, assetId, kind, description, importable, importBlocker } = asset;
            const entry = pluginForgeEntry(plugin, asset);
            return <li key={forgeItemKey(entry.item)} data-plugin-asset className="flex min-w-0 flex-wrap items-start gap-2 py-3">
              {selected && <Checkbox className="mt-0.5" disabled={disabled || forgeBusy} checked={selected.includes(assetId)}
                onCheckedChange={() => toggle(entry)} aria-label={t('contextManagement.skills.forgeSelect', { name })} />}
              <div className="min-w-[min(100%,9rem)] flex-1 space-y-1 break-words">
                <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
                  <span className="break-all text-sm font-medium">{name}</span>
                  <span className="text-xs text-muted-foreground">{t(`plugin.type.${kind}`)}</span>
                </div>
                {description && <p className="whitespace-pre-wrap text-xs leading-relaxed text-muted-foreground">{description}</p>}
                {kind === 'skill' && !importable && importBlockerNote(t, i18n.language, importBlocker)}
              </div>
              {canImport && importable && (kind === 'skill' || kind === 'agent') && <Button type="button" size="sm" variant="outline"
                className="ml-auto h-auto max-w-full whitespace-normal break-words px-2 py-1 text-xs" disabled={disabled}
                onClick={() => onImport({ assetId, name, kind })}>{t(kind === 'skill' ? 'plugin.importSkill' : 'plugin.importRole')}</Button>}
            </li>;
          })}</ul>}
        {browsable && remaining > 0 && <Button type="button" data-plugin-more variant="ghost" size="sm" className="w-full gap-1 text-xs"
          onClick={() => setLimit(before => before + DETAIL_BATCH)}>
          <ChevronDown />{t('plugin.showNext', { count: Math.min(remaining, DETAIL_BATCH) })}
        </Button>}
      </div>
    </ScrollArea>
    <SheetFooter className="shrink-0 flex-row flex-wrap items-center justify-between gap-2 border-t border-border/50 p-4">
      {canImport && (manual || plugin.canForget) && <Button type="button" size="sm" variant="ghost" disabled={disabled}
        className="h-auto max-w-full whitespace-normal break-words py-1.5 text-muted-foreground" onClick={onForget}>{t('plugin.forget')}</Button>}
      <SheetClose asChild><Button type="button" data-plugin-done size="sm" className="ml-auto">{t('plugin.done')}</Button></SheetClose>
    </SheetFooter>
  </>;
}
