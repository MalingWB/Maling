import { useTranslation } from 'react-i18next';
import { Hammer, ListChecks, Loader2, X } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { ScrollArea } from '@/components/ui/scroll-area';
import { forgeItemKey, type ForgeSelectionEntry } from '@/lib/forge-items';

/**
 * 上下文管理页头的共享生成操作（入口 B/C）。
 *
 * 生成按钮 + 已选素材轻量清单同属页头 `actions` 槽位：主按钮文案恒定为
 * “生成工作流”，已选数量只在“已选 N 项”摘要按钮上出现；零选择禁用，
 * 生成中显示 spinner 并禁止再触发。清单按稳定 key 核对名称、类型和来源，
 * 可逐项移除或清空；移除最后一项时摘要按钮卸载，弹层随之关闭。
 * 清单只渲染已选素材的轻量展示信息，不触发任何目录读取。
 */
export function ForgeSelectionAction({
  entries,
  busy,
  onGenerate,
  onRemove,
  onClear,
}: {
  entries: ForgeSelectionEntry[];
  busy: boolean;
  onGenerate: () => void;
  onRemove: (key: string) => void;
  onClear: () => void;
}) {
  const { t } = useTranslation();
  const count = entries.length;
  return (
    <div data-slot="forge-selection-action" className="flex min-w-0 flex-wrap items-center gap-2">
      {count > 0 ? (
        <Popover>
          <PopoverTrigger asChild>
            <Button
              type="button"
              variant="outline"
              size="sm"
              className="h-8 gap-1.5 px-2.5 text-xs font-normal text-muted-foreground"
              data-slot="forge-selection-summary"
              disabled={busy}
            >
              <ListChecks className="size-3.5 shrink-0" aria-hidden="true" />
              <span className="tabular-nums">{t('contextManagement.skills.forgeSummaryCount', { count })}</span>
            </Button>
          </PopoverTrigger>
          <PopoverContent align="end" sideOffset={8} className="w-80 max-w-[var(--radix-popover-content-available-width)] p-0">
            <ForgeSelectionList entries={entries} onRemove={onRemove} onClear={onClear} />
          </PopoverContent>
        </Popover>
      ) : null}
      <Button
        type="button"
        size="sm"
        variant="outline"
        className="h-8 gap-1.5 px-3"
        disabled={busy || count === 0}
        onClick={onGenerate}
      >
        {busy ? <Loader2 className="size-3.5 shrink-0 animate-spin" aria-hidden="true" /> : <Hammer className="size-3.5 shrink-0" aria-hidden="true" />}
        {t('forge.entry.action')}
      </Button>
    </div>
  );
}

function ForgeSelectionList({ entries, onRemove, onClear }: {
  entries: ForgeSelectionEntry[];
  onRemove: (key: string) => void;
  onClear: () => void;
}) {
  const { t } = useTranslation();
  return (
    <div data-slot="forge-selection-list" className="flex min-h-0 flex-col">
      <div className="flex items-center justify-between gap-2 border-b px-3 py-2.5">
        <span className="text-xs font-medium">{t('contextManagement.skills.forgeSummaryTitle', { count: entries.length })}</span>
        <Button
          type="button"
          variant="ghost"
          size="xs"
          className="h-6 px-1.5 text-xs text-muted-foreground"
          data-slot="forge-selection-clear"
          onClick={() => onClear()}
        >
          {t('common.clear')}
        </Button>
      </div>
      <ScrollArea className="[&>[data-slot=scroll-area-viewport]]:max-h-[min(18rem,calc(var(--radix-popover-content-available-height)_-_3.5rem))]">
        <ul className="min-w-0 space-y-0.5 p-2">
          {entries.map(entry => {
            const { item, name, kind, origin } = entry;
            const key = forgeItemKey(item);
            return (
              <li
                key={key}
                data-slot="forge-selection-row"
                data-forge-key={key}
                className="flex min-w-0 items-center gap-2 rounded-md px-1.5 py-1 text-xs"
              >
                <div className="min-w-0 flex-1">
                  <span className="block truncate font-medium">{name}</span>
                  <span className="mt-0.5 block truncate text-muted-foreground">
                    {t(`forge.itemsPrefill.kind.${kind}`)}
                    <span className="mx-1.5" aria-hidden="true">·</span>
                    {t(`forge.itemsPrefill.scope.${item.source}`)}
                    {origin ? <><span className="mx-1.5" aria-hidden="true">·</span><span className="truncate">{origin}</span></> : null}
                  </span>
                  {entry.kind === 'pluginPackage' && <span className="mt-0.5 block break-words tabular-nums text-muted-foreground">
                    {t('plugin.packageSelection', { selected: entry.total - entry.item.excludedAssetIds.length, total: entry.total })}
                  </span>}
                </div>
                <Button
                  type="button" size="icon" variant="ghost"
                  data-slot="forge-selection-remove"
                  aria-label={t('contextManagement.skills.forgeRemoveItem', { name })}
                  className="size-6 shrink-0 text-muted-foreground"
                  onClick={() => onRemove(key)}
                >
                  <X className="size-3" aria-hidden="true" />
                </Button>
              </li>
            );
          })}
        </ul>
      </ScrollArea>
    </div>
  );
}
