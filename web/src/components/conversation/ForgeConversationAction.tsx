import { Eye, Hammer } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui/button';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';

export function ForgeConversationAction({ preview = false, disabled, count, onClick }: {
  preview?: boolean;
  disabled?: boolean;
  /** 待决定数量（预览入口的头部投影）：null 表示未加载或不可用，不显示为 0。 */
  count?: number | null;
  onClick: () => void;
}) {
  const { t } = useTranslation();
  const label = count != null && count > 0
    ? t('forge.preview.openPending', { count })
    : t(preview ? 'forge.preview.open' : 'forge.entry.action');
  const Icon = preview ? Eye : Hammer;
  return <Tooltip>
    <TooltipTrigger asChild>
      <Button type="button" variant="ghost" size="sm" className="h-6 min-w-0 gap-1 px-1.5 text-xs"
        aria-label={label} disabled={disabled} onClick={onClick}>
        <span className="relative shrink-0"><Icon className="size-3.5" aria-hidden="true" />
          {count != null && count > 0 && <span aria-hidden="true" className="absolute -right-0.5 -top-0.5 size-1.5 rounded-full bg-amber-500 sm:hidden" />}
        </span>
        {count != null && count > 0 ? <span data-forge-pending-count={count} className="hidden truncate font-medium tabular-nums text-gold-warning sm:inline">
          {t('forge.preview.decisionsPending', {count})}
        </span> : <span className="max-w-24 truncate">{t(preview ? 'forge.preview.title' : 'forge.entry.action')}</span>}
      </Button>
    </TooltipTrigger>
    <TooltipContent>{label}</TooltipContent>
  </Tooltip>;
}
