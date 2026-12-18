import { useCallback, useRef, useState, type ReactNode } from 'react';
import { NavigationMenu, Portal } from 'radix-ui';
import * as Popper from '@radix-ui/react-popper';
import { ChevronRight, Ellipsis } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { cn } from '@/lib/utils';
import { usePortalContainer } from '@/lib/portal-container';

export function SidebarMoreNavigation({ label, active, children }: { label: string; active: boolean; children: ReactNode }) {
  const [value, setValue] = useState('');
  const content = useRef<HTMLDivElement>(null);
  const keyboardEntry = useRef(false);
  const container = usePortalContainer();
  const attachContent = useCallback((node: HTMLDivElement | null) => {
    content.current = node;
    if (node && keyboardEntry.current) {
      node.querySelector<HTMLElement>('[role="menuitem"]')?.focus();
      keyboardEntry.current = false;
    }
  }, []);
  return <NavigationMenu.Root aria-label={label} value={value} onValueChange={setValue} orientation="vertical">
    <NavigationMenu.List><NavigationMenu.Item value="more"><Popper.Root>
      <Popper.Anchor asChild><NavigationMenu.Trigger asChild>
        <Button variant="ghost" aria-current={active ? 'page' : undefined} aria-haspopup="menu"
          className={cn('h-6.5 w-full justify-start gap-2 rounded-md px-2 text-sm text-sidebar-foreground hover:bg-sidebar-accent hover:text-sidebar-accent-foreground', active && 'bg-sidebar-accent text-sidebar-accent-foreground')}
          onKeyDown={event => {
            if (['ArrowDown', 'ArrowRight', 'Enter', ' '].includes(event.key)) {
              event.preventDefault();
              if (value) content.current?.querySelector<HTMLElement>('[role="menuitem"]')?.focus();
              else { keyboardEntry.current = true; setValue('more'); }
            }
          }}>
          <span><Ellipsis className="size-3.5" /></span>
          <span className="min-w-0 flex-1 truncate text-left">{label}</span>
          <span className="shrink-0"><ChevronRight className="size-3.5" /></span>
        </Button>
      </NavigationMenu.Trigger></Popper.Anchor>
      {value && <Portal.Root container={container ?? undefined} asChild>
        <Popper.Content side="right" align="start" sideOffset={4} collisionPadding={8} className="z-50">
          <NavigationMenu.Content ref={attachContent} role="menu" data-conversation-sidebar-more-content data-slot="popover-content"
            data-theme-role="popover" data-theme-material-layer="isolated"
            className="flex max-h-(--radix-popper-available-height) min-w-32 flex-col overflow-y-auto rounded-md border bg-popover p-1 text-popover-foreground shadow-md">
            {children}
          </NavigationMenu.Content>
        </Popper.Content>
      </Portal.Root>}
    </Popper.Root></NavigationMenu.Item></NavigationMenu.List>
  </NavigationMenu.Root>;
}

export function SidebarMoreItem({ active, onSelect, children }: { active: boolean; onSelect: () => void; children: ReactNode }) {
  return <NavigationMenu.Link asChild onSelect={onSelect}>
    <Button variant="ghost" role="menuitem" aria-current={active ? 'page' : undefined}
      className="h-8 justify-start rounded-sm px-2 font-normal focus-visible:bg-accent aria-[current=page]:bg-accent">
      {children}
    </Button>
  </NavigationMenu.Link>;
}
