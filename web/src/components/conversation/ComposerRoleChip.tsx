import { X } from 'lucide-react';
import { AgentIcon } from '@/components/AgentIdentityLabel';
import { DEFAULT_AGENT_ICON_KEY } from '@/lib/agent-icons';
import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui/button';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import type { UserPromptRole } from '@/types';

export function ComposerRoleChip({ role, disabled, onRemove, onReplace }: {
  role: UserPromptRole; disabled?: boolean; onRemove: () => void; onReplace: () => void;
}) {
  const { t } = useTranslation();
  return <span className="inline-flex h-7 min-w-0 max-w-40 items-center rounded-md bg-muted/60" data-composer-role>
    <Tooltip><TooltipTrigger asChild><Button variant="ghost" size="sm" type="button" disabled={disabled}
      onClick={onReplace} className="h-full min-w-0 gap-1 px-1.5">
      <AgentIcon iconKey={DEFAULT_AGENT_ICON_KEY} /><span className="truncate">{role.name}</span>
    </Button></TooltipTrigger><TooltipContent>{role.name}</TooltipContent></Tooltip>
    <Tooltip><TooltipTrigger asChild><Button variant="ghost" size="icon" type="button" disabled={disabled} onClick={onRemove}
      aria-label={`${t('common.remove')}: ${role.name}`} className="size-5 shrink-0"><X className="size-3"/></Button>
    </TooltipTrigger><TooltipContent>{t('common.remove')}</TooltipContent></Tooltip>
  </span>;
}
