import { Search } from 'lucide-react';
import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { DropdownMenuSubContent } from '@/components/ui/dropdown-menu';
import { Input } from '@/components/ui/input';
import { overlayCollisionPadding, useCollisionBoundary } from '@/lib/portal-container';

export function matchesComposerQuery(query: string, ...fields: (string | undefined)[]) {
  return !query || fields.some(field => field?.toLocaleLowerCase().includes(query));
}

type SearchBodyProps = { children: (query: string) => ReactNode; footer?: ReactNode; searchLabel?: string };

export function ComposerSearchSubContent({ docked, ...props }: SearchBodyProps & { docked?: boolean }) {
  return <ComposerSubContentFrame docked={docked}><ComposerSearchBody {...props} /></ComposerSubContentFrame>;
}

export function ComposerSubContentFrame({ children, docked = false }: { children: ReactNode; docked?: boolean }) {
  const height = docked
    ? 'min-h-[min(12rem,var(--radix-dropdown-menu-content-available-height))] max-h-[min(22rem,var(--radix-dropdown-menu-content-available-height))]'
    : 'max-h-[min(18rem,max(8rem,var(--composer-submenu-room,18rem)),var(--radix-dropdown-menu-content-available-height))]';
  return <DropdownMenuSubContent sideOffset={4} align={docked ? 'end' : 'start'}
    data-composer-submenu-layout={docked ? 'docked' : 'inline'} className={`flex w-72 flex-col ${height}`}>
    {children}
  </DropdownMenuSubContent>;
}

export function ComposerSearchBody({ children, footer, searchLabel }: SearchBodyProps) {
  const { t } = useTranslation();
  const [value, setValue] = useState('');
  const input = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const footerRef = useRef<HTMLDivElement>(null);
  const boundary = useCollisionBoundary();
  useLayoutEffect(() => {
    const menu = input.current?.closest<HTMLElement>('[data-composer-submenu-layout="inline"]');
    const trigger = document.getElementById(menu?.getAttribute('aria-labelledby') ?? '');
    if (!menu || !trigger) return;
    // Leave Radix in charge of placement. Limit the content before it shifts a tall flyout upward.
    const measure = () => {
      const bottom = Math.min(window.innerHeight, boundary?.getBoundingClientRect().bottom ?? window.innerHeight);
      menu.style.setProperty('--composer-submenu-room', `${bottom - overlayCollisionPadding - trigger.getBoundingClientRect().top}px`);
    };
    measure();
    let frame = 0;
    const schedule = () => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(measure);
    };
    const observer = boundary ? new ResizeObserver(schedule) : null;
    if (boundary) observer?.observe(boundary);
    window.addEventListener('resize', schedule);
    return () => { observer?.disconnect(); window.removeEventListener('resize', schedule); cancelAnimationFrame(frame); };
  }, [boundary]);
  const firstResult = () => list.current?.querySelector<HTMLElement>('[role^="menuitem"]:not([aria-disabled="true"])');
  useEffect(() => {
    // Radix moves focus into a newly opened submenu; start typing in its search field.
    const frame = requestAnimationFrame(() => input.current?.focus({ preventScroll: true }));
    return () => cancelAnimationFrame(frame);
  }, []);
  return <>
    <div className="relative shrink-0 p-1">
      <Search aria-hidden="true" className="pointer-events-none absolute top-1/2 left-3 size-3.5 -translate-y-1/2 text-muted-foreground" />
      <Input type="search" ref={input} variant="toolbar" className="h-8 pl-7" aria-label={searchLabel ?? t('conversation.sidebar.search')}
        placeholder={searchLabel ?? t('conversation.sidebar.search')} value={value} onChange={event => setValue(event.target.value)}
        onKeyDown={event => {
          if (event.key === 'Escape' || event.key === 'Tab') return;
          // Text editing (including spaces and cursor keys) must not reach menu typeahead.
          event.stopPropagation();
          if (event.nativeEvent.isComposing || event.keyCode === 229) return;
          if (event.key === 'ArrowDown' || event.key === 'Enter') {
            event.preventDefault();
            const first = firstResult();
            if (event.key === 'ArrowDown') (first ?? footerRef.current?.querySelector<HTMLElement>('[role="menuitem"]'))?.focus();
            else first?.click();
          }
        }} />
    </div>
    <div ref={list} className="min-h-0 flex-auto overflow-y-auto overscroll-contain"
      onKeyDownCapture={event => {
        if (event.key === 'ArrowUp' && event.target === firstResult()) {
          event.preventDefault(); event.stopPropagation(); input.current?.focus();
        }
      }}>
      {children(value.trim())}
    </div>
    {footer && <div ref={footerRef} className="shrink-0 border-t pt-1">{footer}</div>}
  </>;
}
