import { useCallback, useEffect, useRef, useState, type ComponentProps } from 'react';
import { useTranslation } from 'react-i18next';
import { Check, ChevronDown, Loader2, Search } from 'lucide-react';
import { getRemoteTaskOptions } from '@/api';
import { Button } from '@/components/ui/button';
import { Command, CommandEmpty, CommandGroup, CommandInput, CommandItem, CommandList } from '@/components/ui/command';
import { Input } from '@/components/ui/input';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { cn } from '@/lib/utils';
import { usePortalContainer } from '@/lib/portal-container';
import type { RemoteTaskOptionsPageVm } from '@/types';
import { checkBoardScope, useTaskRead, type AccessLost, type BoardScope } from './remoteTaskReads';

// The server returns projects in full without pagination; 500 is a client-side defensive cap.
const PROJECT_OPTION_LIMIT = 500;
const OPTION_PAGE_SIZE = 50;
const SEARCH_DELAY_MS = 300;
/** One option list holds about eight rows; longer lists scroll inside it. */
const OPTION_LIST_MAX_HEIGHT = 'max-h-72';

type OptionPage = RemoteTaskOptionsPageVm & { clipped: boolean };
interface OptionProps {
  scope: BoardScope;
  allowAll?: boolean;
  disabled?: boolean;
  registrationId?: string;
  projectId?: string | null;
  value: string | null | undefined;
  onChange: (id: string | null | undefined) => void;
  onAccessLost: AccessLost;
}

// Values are tagged so server IDs cannot collide with navigation or null/all.
const ID = 'id:';
const CHOICE = '__';
const ALL = `${CHOICE}all`;
const UNSCHEDULED = `${CHOICE}unscheduled`;
const BACK = `${CHOICE}back`;
const MORE = `${CHOICE}more`;

// Navigation entries always stay listed but rank below real matches while searching,
// so Enter and the arrow keys pick a match first. Names match anywhere in them.
const filter: ComponentProps<typeof Command>['filter'] = (value, search, keywords) => {
  const query = search.trim().toLowerCase();
  if (!query) return 1;
  return value.startsWith(CHOICE) ? 0.5
    : (keywords ?? []).some(keyword => keyword.toLowerCase().includes(query)) ? 1
    : 0;
};

// An omitted project requests projects; a null project disables the plan picker.
export function RemoteTaskOptions({ scope, registrationId, projectId, value, onChange, onAccessLost,
  allowAll = true, disabled = false }: OptionProps) {
  const { t } = useTranslation();
  const portalContainer = usePortalContainer();
  const [open, setOpen] = useState(false);
  const plan = projectId !== undefined;
  const label = t(plan ? 'remote.board.plan' : 'remote.board.project');
  const all = t(plan ? 'remote.board.allPlans' : 'remote.board.allProjects');
  const unscheduled = t('remote.board.unscheduled');
  const { state, load } = useTaskRead<OptionPage>(onAccessLost);
  const options = state?.value;
  const matches = !registrationId || !options || registrationId === options.registrationId;
  const page = matches ? options : undefined;
  const read = useCallback((previous?: OptionPage) => load('options', async () => {
    const cursor = plan ? previous?.nextCursor ?? null : null;
    const result = await getRemoteTaskOptions({ ...scope, projectId: projectId ?? null, cursor,
      ...(plan && previous ? { registrationId: previous.registrationId } : {}) });
    checkBoardScope(scope, result);
    if (!result.registrationId || (plan && previous && result.registrationId !== previous.registrationId)) {
      throw { code: 'multica.runtime-offline' };
    }
    if (result.projectId !== (projectId ?? null)) throw new Error('Invalid option page');
    if (!plan) {
      if (result.nextCursor !== null || result.items.length > PROJECT_OPTION_LIMIT) {
        throw new Error('Invalid option page');
      }
      return { ...result, items: result.items, clipped: false };
    }
    if (result.items.length > OPTION_PAGE_SIZE || (cursor !== null && result.nextCursor === cursor)) {
      throw new Error('Invalid option page');
    }
    const items = new Map(previous?.items.map(item => [item.id, item]));
    for (const item of result.items) items.set(item.id, item);
    const retained = [...items.values()].slice(-OPTION_PAGE_SIZE * 2);
    const selected = value && items.get(value);
    if (selected && !retained.includes(selected)) retained.unshift(selected);
    return { ...result, items: retained, clipped: !!previous?.clipped || retained.length < items.size };
  }), [plan, projectId, scope, load, value]);
  useEffect(() => {
    if (projectId !== null && !state) void read();
  }, [read, projectId, state]);
  useEffect(() => {
    if (!matches) onAccessLost('runtime');
  }, [matches, onAccessLost]);
  const busy = projectId !== null && (!state || state.status === 'loading');
  const failed = state?.status === 'error' || state?.status === 'unavailable';
  const choice = value === undefined ? ALL : value === null ? UNSCHEDULED : `${ID}${value}`;
  const selected = choice === ALL ? (allowAll ? all : t('remote.auto.selectProject')) : choice === UNSCHEDULED ? unscheduled
    : page?.items.find(item => item.id === value)?.name ?? value ?? all;
  const choose = (next: string) => {
    setOpen(false);
    if (next === MORE) void read(page);
    else if (next === BACK) void read();
    else if (next === ALL) onChange(undefined);
    else if (next === UNSCHEDULED) onChange(null);
    else onChange(next.slice(ID.length));
  };
  return <div className="flex min-w-0 max-w-full flex-[1_1_8rem] flex-wrap items-center gap-1">
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <Button type="button" variant="outline" size="sm" role="combobox"
          data-testid={plan ? 'remote-board-plan' : allowAll ? 'remote-board-project' : 'remote-auto-project'} aria-label={label}
          aria-expanded={open} aria-busy={busy} disabled={disabled || projectId === null || busy || !page}
          onKeyDown={event => {
            // Opens from the keyboard, as a closed select trigger does.
            if (!open && ['Enter', ' ', 'ArrowDown'].includes(event.key)) {
              event.preventDefault();
              setOpen(true);
            }
          }}
          className="min-w-0 flex-1 justify-between font-normal">
          {busy && <Loader2 className="animate-spin" />}
          <span className="min-w-0 truncate">{selected}</span>
          <ChevronDown className="size-4 shrink-0 opacity-50" />
        </Button>
      </PopoverTrigger>
      <PopoverContent container={portalContainer} align="start" aria-label={label} className="p-0">
        <Command filter={filter}>
          <CommandInput placeholder={t(plan ? 'remote.board.searchPlans' : 'remote.board.searchProjects')} />
          <CommandList className={OPTION_LIST_MAX_HEIGHT}>
            <CommandEmpty>{t('common.noResults')}</CommandEmpty>
            <CommandGroup>
              {allowAll && <CommandItem value={ALL} onSelect={choose}>{all}</CommandItem>}
              {plan && page && <CommandItem value={UNSCHEDULED} onSelect={choose}>{unscheduled}</CommandItem>}
              {page?.clipped && <CommandItem value={BACK} onSelect={choose}>{t('common.back')}</CommandItem>}
              {page?.items.map(item => <CommandItem key={item.id} value={`${ID}${item.id}`} keywords={[item.name]} onSelect={choose}>
                <Check className={cn('size-4 shrink-0', value === item.id ? 'opacity-100' : 'opacity-0')} />
                <span className="min-w-0 [overflow-wrap:anywhere]">{item.name}</span>
              </CommandItem>)}
              {page?.nextCursor && <CommandItem value={MORE} onSelect={choose}>{t('remote.board.moreOptions')}</CommandItem>}
            </CommandGroup>
          </CommandList>
        </Command>
      </PopoverContent>
    </Popover>
    {failed && <Button type="button" variant="ghost" size="sm" className="h-auto max-w-full whitespace-normal text-xs text-destructive"
      onClick={() => void read(page)}>{t('remote.board.optionsFailed')} · {t('common.retry')}</Button>}
  </div>;
}

export function TaskSearch({ onSearch }: { onSearch: (search: string) => void }) {
  const { t } = useTranslation();
  const timer = useRef<number | undefined>(undefined);
  const composing = useRef(false);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const schedule = (value: string) => {
    window.clearTimeout(timer.current);
    if (!composing.current) timer.current = window.setTimeout(() => onSearch(value.trim()), SEARCH_DELAY_MS);
  };
  return <div className="relative min-w-0 max-w-full flex-[2_1_12rem]">
    <Search className="pointer-events-none absolute left-2.5 top-1/2 size-3.5 -translate-y-1/2 text-muted-foreground" />
    <Input type="search" className="h-8 pl-8" data-testid="task-search-input" placeholder={t('remote.board.search')}
      aria-label={t('remote.board.search')} onChange={event => schedule(event.target.value)}
      onCompositionStart={() => { composing.current = true; window.clearTimeout(timer.current); }}
      onCompositionEnd={event => { composing.current = false; schedule(event.currentTarget.value); }}
      onKeyDown={event => {
        if (event.key === 'Enter' && !event.nativeEvent.isComposing) {
          window.clearTimeout(timer.current);
          onSearch(event.currentTarget.value.trim());
        }
      }} />
  </div>;
}
