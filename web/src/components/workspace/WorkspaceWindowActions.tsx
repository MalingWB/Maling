import type { ReactNode } from 'react';
import { AppWindow, LoaderCircle, PictureInPicture2, RotateCw, PanelRightDashed } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui/button';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';

const icons = { open: PictureInPicture2, focus: AppWindow, return: PanelRightDashed, retry: RotateCw };

export function WindowAction({ action, busy, onAction, disabled }: {
  action: keyof typeof icons; busy?: boolean; disabled?: boolean; onAction: () => void;
}) {
  const { t } = useTranslation();
  const Icon = icons[action];
  const label = t(action === 'retry' ? 'common.retry' : `workspace.windows.${action}`);
  return <Tooltip>
    <TooltipTrigger asChild>
      <Button type="button" variant="ghost" size="icon" className="size-8 shrink-0 text-muted-foreground hover:text-foreground"
        data-window-action={action} aria-label={label} aria-busy={!!busy} disabled={busy || disabled} onClick={onAction}>
        {busy ? <LoaderCircle className="size-4 animate-spin" /> : <Icon className="size-4" />}
      </Button>
    </TooltipTrigger>
    <TooltipContent>{label}</TooltipContent>
  </Tooltip>;
}

export function WindowHeader({ title, detail, icon, children, detached }: {
  title: string; detail?: string; icon?: ReactNode; children: ReactNode; detached?: boolean;
}) {
  const heading = <h1 tabIndex={detail ? 0 : undefined} className="min-w-0 flex-1 truncate text-sm font-medium">{title}</h1>;
  return <header data-detached-titlebar={detached || undefined} className="flex h-12 min-w-0 shrink-0 items-center gap-2 border-b border-border/60 pl-3 pr-2">
    {icon}{detail ? <Tooltip><TooltipTrigger asChild>{heading}</TooltipTrigger>
      <TooltipContent className="max-w-72 break-all">{detail}</TooltipContent></Tooltip> : heading}{children}
  </header>;
}
