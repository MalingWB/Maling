import { useEffect, useId, useMemo, useRef, useState, type RefObject } from 'react';
import { useTranslation } from 'react-i18next';
import { CheckIcon, ChevronDownIcon } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Command, CommandGroup, CommandInput, CommandItem, CommandList } from '@/components/ui/command';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { getRuntimeApi } from '@/api/client';
import { usePortalContainer } from '@/lib/portal-container';
import type { FeedbackSessionCandidate, FeedbackSessionPage } from '@/types';

const ALL_WORKSPACES = 'all';
const SEARCH_DEBOUNCE_MS = 180;
const MAX_QUERY_LENGTH = 120;

interface SessionPickerProps {
  currentSession?: FeedbackSessionCandidate | null;
  selection: FeedbackSessionCandidate | null;
  onSelect: (session: FeedbackSessionCandidate | null) => void;
  disabled?: boolean;
}

function sessionKey(session: FeedbackSessionCandidate) {
  return JSON.stringify([session.projectId, session.taskId]);
}

export function FeedbackSessionPicker({ currentSession, selection, onSelect, disabled }: SessionPickerProps) {
  const { t } = useTranslation();
  const portalContainer = usePortalContainer();
  const [open, setOpen] = useState(false);
  const searchInput = useRef<HTMLInputElement>(null);
  const labelId = useId();
  const valueId = useId();
  return (
    <div className="flex min-w-0 flex-col gap-1.5">
      <span id={labelId} className="text-sm font-medium text-foreground">{t('common.feedbackRelatedSession')}</span>
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger asChild>
          <Button type="button" variant="outline" aria-labelledby={`${labelId} ${valueId}`} disabled={disabled}
            className="w-full min-w-0 justify-between">
            <span className="min-w-0 flex-1 truncate text-left" id={valueId}>{selection?.title ?? t('common.feedbackNoSession')}</span>
            <ChevronDownIcon className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
          </Button>
        </PopoverTrigger>
        <PopoverContent container={portalContainer} align="start" aria-labelledby={labelId}
          onOpenAutoFocus={event => {
            if (!searchInput.current) return;
            event.preventDefault();
            searchInput.current.focus();
          }}
          className="flex max-h-[var(--radix-popover-content-available-height)] w-[var(--radix-popover-trigger-width)] min-w-0 max-w-[var(--radix-popover-content-available-width)] flex-col p-0">
          {open ? <FeedbackSessionOptions searchInput={searchInput} currentSession={currentSession} selection={selection} onSelect={session => {
            onSelect(session);
            setOpen(false);
          }} /> : null}
        </PopoverContent>
      </Popover>
    </div>
  );
}

function FeedbackSessionOptions({ currentSession, selection, onSelect, searchInput }: Omit<SessionPickerProps, 'disabled'> & {
  searchInput: RefObject<HTMLInputElement | null>;
}) {
  const { t, i18n } = useTranslation();
  const [search, setSearch] = useState('');
  const [composing, setComposing] = useState(false);
  const [projectId, setProjectId] = useState<string>();
  const [cursor, setCursor] = useState<string>();
  const [attempt, setAttempt] = useState(0);
  const [response, setResponse] = useState<{ key: string; page: FeedbackSessionPage | null }>();
  const [workspaces, setWorkspaces] = useState<FeedbackSessionPage['workspaces']>([]);
  const query = search.trim();
  const key = JSON.stringify([query, projectId, cursor, attempt]);
  const responseForQuery = !composing && response?.key === key ? response : undefined;
  const page = responseForQuery?.page;
  const incomplete = page && (page.indexStatus === 'partial' || page.errors.length > 0);
  const current = !query && currentSession && (!projectId || projectId === currentSession.projectId)
    ? currentSession : null;
  const items = page?.items.filter(item => !current || sessionKey(item) !== sessionKey(current)) ?? [];
  const selectedKey = selection ? sessionKey(selection) : null;
  const dateFormatter = useMemo(() => new Intl.DateTimeFormat(i18n?.resolvedLanguage,
    { dateStyle: 'short', timeStyle: 'short' }), [i18n?.resolvedLanguage]);
  const repeatedNames = useMemo(() => {
    const names = new Set<string>();
    const repeated = new Set<string>();
    for (const workspace of workspaces) {
      if (names.has(workspace.name)) repeated.add(workspace.name);
      names.add(workspace.name);
    }
    return repeated;
  }, [workspaces]);

  useEffect(() => {
    if (composing) return;
    let active = true;
    const timer = setTimeout(() => {
      void getRuntimeApi().listFeedbackSessionCandidates({ query, projectId, cursor }).then(result => {
        if (!active) return;
        setWorkspaces(result.workspaces);
        setResponse({ key, page: result });
      }).catch(() => {
        if (active) setResponse({ key, page: null });
      });
    }, query && !cursor ? SEARCH_DEBOUNCE_MS : 0);
    return () => { active = false; clearTimeout(timer); };
  }, [composing, cursor, key, projectId, query]);

  const renderSession = (session: FeedbackSessionCandidate, isCurrent = false) => {
    const id = sessionKey(session);
    const millis = session.lastActivityAt ? Date.parse(session.lastActivityAt) : NaN;
    const name = repeatedNames.has(session.workspaceName)
      ? `${session.workspaceName} (${session.projectId})` : session.workspaceName;
    const metadata = [name, session.taskId, Number.isFinite(millis) ? dateFormatter.format(millis) : null];
    return (
      <CommandItem key={id} value={id} onSelect={() => onSelect(session)}
        className="min-w-0 items-start whitespace-normal [overflow-wrap:anywhere]">
        <span className="flex min-w-0 flex-1 flex-col">
          {isCurrent ? <span className="text-xs font-medium text-muted-foreground">{t('common.feedbackCurrentSession')}</span> : null}
          <span>{session.title}</span>
          <span className="text-xs text-muted-foreground">{metadata.filter(Boolean).join(' · ')}</span>
        </span>
        {id === selectedKey ? <CheckIcon className="mt-0.5 size-4" aria-hidden="true" /> : null}
      </CommandItem>
    );
  };

  const goToPage = (nextCursor: string | undefined) => {
    setCursor(nextCursor);
    searchInput.current?.focus();
  };

  return (
    <>
      {workspaces.length > 1 ? (
        <div className="min-w-0 shrink-0 border-b p-2">
          <Select value={projectId ?? ALL_WORKSPACES} onValueChange={value => {
            setProjectId(value === ALL_WORKSPACES ? undefined : value);
            setCursor(undefined);
          }}>
            <SelectTrigger aria-label={t('common.feedbackSessionWorkspace')}
              className="w-full min-w-0 *:data-[slot=select-value]:block *:data-[slot=select-value]:min-w-0 *:data-[slot=select-value]:truncate">
              <SelectValue />
            </SelectTrigger>
            <SelectContent align="start"
              className="w-[var(--radix-select-trigger-width)] min-w-0 max-w-[var(--radix-select-content-available-width)]">
              <SelectItem value={ALL_WORKSPACES}>{t('common.feedbackAllWorkspaces')}</SelectItem>
              {workspaces.map(workspace => <SelectItem key={workspace.projectId} value={workspace.projectId}
                className="min-w-0 whitespace-normal [overflow-wrap:anywhere] *:[span]:last:min-w-0">
                {repeatedNames.has(workspace.name) ? `${workspace.name} (${workspace.projectId})` : workspace.name}
              </SelectItem>)}
            </SelectContent>
          </Select>
        </div>
      ) : null}
      <Command shouldFilter={false} label={t('common.feedbackSearchSessions')}
        className="min-h-0 flex-1 [&>[data-slot=command-input-wrapper]]:shrink-0">
        <CommandInput ref={searchInput} value={search} onValueChange={value => { setSearch(value); setCursor(undefined); }}
          onCompositionStart={() => setComposing(true)} onCompositionEnd={() => setComposing(false)}
          maxLength={MAX_QUERY_LENGTH} placeholder={t('common.feedbackSearchSessions')} />
        <CommandList className="min-h-0 max-h-72 overscroll-contain">
          <CommandGroup>
            {current ? renderSession(current, true) : null}
            {selection ? <CommandItem value="clear-session" onSelect={() => onSelect(null)}>{t('common.feedbackNoSession')}</CommandItem> : null}
          </CommandGroup>
          {items.length ? <CommandGroup heading={query ? undefined : t('common.feedbackRecentSessions')}>{items.map(item => renderSession(item))}</CommandGroup> : null}
          {(!responseForQuery || incomplete || responseForQuery.page === null || (!items.length && !page?.nextCursor && !current)) ? (
            <div role={responseForQuery?.page === null ? 'alert' : 'status'} className="px-3 py-2 text-xs text-muted-foreground">
              {!responseForQuery ? t('common.loading') : responseForQuery.page === null ? t('common.feedbackSessionSearchFailed')
                : incomplete ? t('common.feedbackSessionsPartial') : t('common.feedbackNoSessionsFound')}
            </div>
          ) : null}
        </CommandList>
      </Command>
      {cursor || page?.nextCursor || incomplete || responseForQuery?.page === null ? (
        <div className="flex shrink-0 flex-wrap justify-end gap-1 border-t p-1">
          {(incomplete || responseForQuery?.page === null) ? (
            <Button type="button" size="sm" variant="ghost" onClick={() => {
              setAttempt(value => value + 1);
              searchInput.current?.focus();
            }}>{t('common.retry')}</Button>
          ) : null}
          {cursor ? (
            <Button type="button" size="sm" variant="ghost" disabled={!responseForQuery}
              onClick={() => goToPage(undefined)}>{t('common.feedbackFirstSessionPage')}</Button>
          ) : null}
          {page?.nextCursor ? (
            <Button type="button" size="sm" variant="ghost"
              onClick={() => goToPage(page.nextCursor ?? undefined)}>{t('common.feedbackNextSessionPage')}</Button>
          ) : null}
        </div>
      ) : null}
    </>
  );
}
