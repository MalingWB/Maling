import { AgentIcon } from '@/components/AgentIdentityLabel';
import { DEFAULT_AGENT_ICON_KEY } from '@/lib/agent-icons';
import { cn } from '@/lib/utils';
import { Button } from '@/components/ui/button';
import { Tooltip, TooltipTrigger } from '@/components/ui/tooltip';
import { RoleTooltipContent } from './SlashCommandInputTag';
import type { UserPromptRole } from '@/types';
import { ComposerChipRemoveButton } from './ComposerChipRemoveButton';

export function ComposerRoleChip({ role, disabled, onRemove, onReplace }: {
  role: UserPromptRole; disabled?: boolean; onRemove: () => void; onReplace: () => void;
}) {
  return <span className={cn('inline-flex h-7 min-w-0 max-w-40 items-center rounded-md bg-muted/60 pl-1', !disabled && 'group/chip')} data-composer-role>
    <ComposerChipRemoveButton name={role.name} disabled={disabled} onRemove={onRemove}>
      <AgentIcon iconKey={DEFAULT_AGENT_ICON_KEY} />
    </ComposerChipRemoveButton>
    <Tooltip><TooltipTrigger asChild><Button variant="ghost" size="sm" type="button" disabled={disabled}
      onClick={onReplace} className="h-full min-w-0 shrink pl-0.5 pr-1.5">
      <span className="truncate">{role.name}</span>
    </Button></TooltipTrigger><RoleTooltipContent content={role.content} /></Tooltip>
  </span>;
}
