import { Slash } from 'lucide-react';
import { Button, buttonVariants } from '@/components/ui/button';
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip';
import {
  COMPOSER_LEADING_ADORNMENT_CHIP_CLASS_NAME,
  USER_MESSAGE_META_CHIP_CLASS_NAME,
} from '@/lib/conversation-composer-layout';
import { cn } from '@/lib/utils';
import { slashTagDisplayName, type SlashCatalogItemKind } from '@/lib/slash-command';
import { ComposerChipRemoveButton } from './ComposerChipRemoveButton';

interface SlashCommandInputTagProps {
  prefix: string;
  description?: string;
  content?: string;
  kind?: SlashCatalogItemKind;
  iconSrc?: string | null;
  iconClassName?: string;
  surface?: 'composer' | 'meta';
  onRemove?: () => void;
}

export function RoleTooltipContent({ content }: { content: string }) {
  return (
    <TooltipContent side="top" sideOffset={6} className="pointer-events-auto max-w-80 p-0 text-pretty leading-5">
      <div
        data-slash-role-tooltip="true"
        className="gold-themed-scrollbar max-h-64 overflow-y-auto overscroll-contain whitespace-pre-wrap break-words px-3 py-2 [overflow-wrap:anywhere]"
      >
        {content}
      </div>
    </TooltipContent>
  );
}

export function SlashCommandInputTag({
  prefix,
  description,
  content,
  kind = 'command',
  iconSrc,
  iconClassName,
  surface = 'composer',
  onRemove,
}: SlashCommandInputTagProps) {
  const tooltipText = kind === 'role' ? (content || description) : description;
  const name = slashTagDisplayName(prefix);
  const icon = iconSrc ? (
    <img src={iconSrc} alt="" className={cn('size-3.5 shrink-0 object-contain', iconClassName)} />
  ) : null;
  const removeCommand = kind === 'command' && surface === 'composer' ? onRemove : undefined;
  const tag = removeCommand ? (
    <span className="inline-flex h-full min-w-0 items-center"><span className="truncate">{name}</span></span>
  ) : (
    <Button
      type="button"
      variant="outline"
      size="xs"
      data-slot="slash-command-input-tag"
      data-slash-tag-kind={kind}
      className={surface === 'meta' ? USER_MESSAGE_META_CHIP_CLASS_NAME : COMPOSER_LEADING_ADORNMENT_CHIP_CLASS_NAME}
    >
      {icon}
      {name}
    </Button>
  );

  if (!tooltipText && !removeCommand) return tag;

  const label = tooltipText ? (
    <Tooltip>
      <TooltipTrigger asChild>{tag}</TooltipTrigger>
      {kind === 'role' ? <RoleTooltipContent content={tooltipText} /> : (
        <TooltipContent side="top" sideOffset={6} className="max-w-80 px-3 py-1.5 text-pretty leading-5">
          {tooltipText}
        </TooltipContent>
      )}
    </Tooltip>
  ) : tag;
  return (
    <TooltipProvider>
      {removeCommand ? (
        <span
          data-slot="slash-command-input-tag"
          data-slash-tag-kind={kind}
          className={cn(
            buttonVariants({ variant: 'outline', size: 'xs' }),
            COMPOSER_LEADING_ADORNMENT_CHIP_CLASS_NAME,
            'group/chip min-w-0 max-w-48 shrink gap-0.5 pl-0.5',
          )}
        >
          <ComposerChipRemoveButton name={name} onRemove={removeCommand} className="rounded-full">
            {icon ?? <Slash aria-hidden className="size-3.5" />}
          </ComposerChipRemoveButton>
          {label}
        </span>
      ) : label}
    </TooltipProvider>
  );
}
