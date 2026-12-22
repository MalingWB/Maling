import { X } from 'lucide-react';
import type { ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui/button';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { cn } from '@/lib/utils';

export function ComposerChipRemoveButton({ name, detail, children, disabled, onRemove, className }: {
  name: string;
  detail?: string;
  children: ReactNode;
  disabled?: boolean;
  onRemove: () => void;
  className?: string;
}) {
  const { t } = useTranslation();
  return <Tooltip>
    <TooltipTrigger asChild>
      <Button variant="ghost" size="icon" type="button" disabled={disabled}
        aria-label={`${t('common.remove')}: ${name}${detail ? ' · ' + detail : ''}`} onClick={onRemove}
        className={cn('group/remove size-5 cursor-pointer text-foreground', className)}>
        <span className="inline-flex group-hover/chip:hidden group-data-[hovered]/chip:hidden group-focus-visible/remove:hidden">
          {children}
        </span>
        <X aria-hidden="true" className="hidden size-3.5 group-hover/chip:block group-data-[hovered]/chip:block group-focus-visible/remove:block" />
      </Button>
    </TooltipTrigger>
    <TooltipContent className="max-w-xs break-all">{t('common.remove')}{detail && ` · ${detail}`}</TooltipContent>
  </Tooltip>;
}
