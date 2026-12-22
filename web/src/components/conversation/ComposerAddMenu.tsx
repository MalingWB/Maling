import { ArrowLeft, File, Folder, FolderOpen, Plug, Plus, Settings2, UserRound, WandSparkles } from 'lucide-react';
import { useImperativeHandle, useRef, useState, type Ref, type RefObject } from 'react';
import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui/button';
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSub, DropdownMenuSubTrigger, DropdownMenuTrigger } from '@/components/ui/dropdown-menu';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { useMentionWorkspaceFiles } from '@/hooks/useMentionWorkspaceFiles';
import { skillSourcePath } from '@/lib/inline-skill';
import { changeCandidate, useConnectionCandidates } from '@/lib/connection-candidates';
import type { SlashCatalogGroup, SlashCatalogItem } from '@/lib/slash-command';
import type { WorkspaceDirectoryEntryVm, WorkspaceRootRef } from '@/types';

import { ComposerSearchBody, ComposerSearchSubContent, matchesComposerQuery } from './ComposerMenuSearch';
import { ComposerConnectionMenu, ConnectionChoices, type ComposerConnectionBinding, type ConnectionLabel } from './ComposerConnectionMenu';
import { ComposerCreateConnectionDialog } from './ComposerCreateConnectionDialog';
import { useComposerConnectionContext } from './ComposerConnectionContext';
import type { ConversationPage } from '@/types';

export function ComposerRunConnections({ scope, binding }: {
  scope: string;
  binding: Extract<ComposerConnectionBinding, { kind: 'run' }>;
}) {
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const context = useComposerConnectionContext(scope, binding, false);
  if (!context.content && !binding.onAttach) return null;
  return <div className="flex min-w-0 flex-wrap items-center gap-1.5">
    {context.content}
    {binding.onAttach && <ComposerAddMenu connectionsOnly connection={binding} onConnectionSaved={context.onSaved}
      groups={[]} root={null} disabled={false} textareaRef={textareaRef} onChoose={() => {}} onFile={() => {}} />}
  </div>;
}

export type OpenComposerManagement = (page: Extract<ConversationPage, { kind: 'contexts' }>) => void;
type MenuView = { kind: 'closed' | 'menu' | 'roles' | 'create' }
  | { kind: 'saved'; row: ConnectionLabel };

function WorkspaceFiles({ root, choose, query }: { root: WorkspaceRootRef; choose: (entry: WorkspaceDirectoryEntryVm) => void; query: string }) {
  const { t } = useTranslation();
  const [path, setPath] = useState('');
  const files = useMentionWorkspaceFiles(root, query ? { kind: 'search', query } : { kind: 'directory', path });
  const entries = files.entries.filter(entry => entry.kind === 'directory' || entry.kind === 'file');
  return <>
    {!query && path && <DropdownMenuItem onSelect={event => { event.preventDefault(); setPath(path.slice(0, Math.max(0, path.lastIndexOf('/')))); }}>
      <ArrowLeft /><span className="truncate">{path}</span>
    </DropdownMenuItem>}
    {files.status !== 'ready' || !entries.length ? <DropdownMenuItem disabled>
      {t(files.status === 'error' ? 'acp.mentionError' : files.status === 'loading' ? 'acp.mentionLoading' : 'acp.mentionEmpty')}
    </DropdownMenuItem> : entries.map(entry => <DropdownMenuItem key={entry.relativePath} onSelect={event => {
      if (entry.kind === 'directory') { event.preventDefault(); setPath(entry.relativePath.replaceAll('\\', '/')); }
      else choose(entry);
    }}>
      {entry.kind === 'directory' ? <Folder /> : <File />}<span className="min-w-0">
        <span className="block truncate">{entry.name}</span>
        {query && entry.relativePath !== entry.name && <span className="block break-all text-xs text-muted-foreground">{entry.relativePath}</span>}
      </span>
    </DropdownMenuItem>)}
  </>;
}

export function ComposerAddMenu({ groups, root, disabled, docked, textareaRef, rolePickerRef, skillScope, onChoose, onFile, onManage, connection, onConnectionSaved, connectionsOnly = false }: {
  groups: readonly SlashCatalogGroup[];
  root: WorkspaceRootRef | null;
  disabled: boolean;
  docked?: boolean;
  rolePickerRef?: Ref<{ open: () => void }>;
  skillScope?: string | null;
  textareaRef: RefObject<HTMLTextAreaElement | null>;
  onChoose: (item: SlashCatalogItem) => void;
  onFile: (entry: WorkspaceDirectoryEntryVm) => void;
  onManage?: OpenComposerManagement;
  connection?: ComposerConnectionBinding;
  onConnectionSaved?: (connection: ConnectionLabel) => void;
  connectionsOnly?: boolean;
}) {
  const { t } = useTranslation();
  const closeFocus = useRef<'default' | 'handled' | 'composer'>('default');
  const trigger = useRef<HTMLButtonElement>(null);
  const [view, setView] = useState<MenuView>({ kind: 'closed' });
  const connections = useConnectionCandidates(view.kind === 'create', false);
  const triggerLabel = t(connectionsOnly ? 'connections.reference.attach' : 'acp.addMenu');
  const roles = groups.find(group => group.id === 'roles')?.items;
  const skills = groups.find(group => group.id === 'skills')?.items;
  useImperativeHandle(rolePickerRef, () => ({ open: () => {
    if (roles?.length) setView({ kind: 'roles' });
  } }), [roles]);
  const menuBinding = connection?.kind === 'draft' ? {
    ...connection,
    onSelect: (row: ConnectionLabel | null) => {
      closeFocus.current = 'composer';
      connection.onSelect(row);
    },
  } : connection?.onAttach ? connection : undefined;
  const createConnection = () => {
    closeFocus.current = 'handled';
    setView({ kind: 'create' });
  };
  const pickItem = (item: SlashCatalogItem) => {
    closeFocus.current = 'handled';
    onChoose(item);
  };
  const catalogSearch = (items: readonly SlashCatalogItem[] | undefined, tab: 'profiles' | 'skills') => ({
    searchLabel: t(tab === 'profiles' ? 'workflowEditor.searchProfiles' : 'acp.searchSkills'),
    footer: onManage && <DropdownMenuItem onSelect={() => onManage({ kind: 'contexts', tab })}>
      <Settings2 />{t(tab === 'profiles' ? 'workflowEditor.manageProfiles' : 'acp.manageSkills')}
    </DropdownMenuItem>,
    children: (query: string) => {
      const needle = query.toLocaleLowerCase();
      const matches = items?.filter(item => matchesComposerQuery(needle, item.name, item.profileName, item.description,
        item.skillSource && skillSourcePath(item.skillSource)));
      return matches?.length ? matches.map(item => <DropdownMenuItem key={item.id} onSelect={() => pickItem(item)}>
        {item.kind === 'skill' && <WandSparkles aria-hidden className="size-4 shrink-0" />}
        <span className="min-w-0">
          <span className="block truncate">{item.profileName ?? item.name}</span>
          {item.skillSource && <span className="block break-all text-xs text-muted-foreground">
            {t(item.skillSource.startsWith('~/') ? 'forge.itemsPrefill.scope.global' : 'forge.itemsPrefill.scope.project')} · {skillSourcePath(item.skillSource)}
          </span>}
          {item.description && <span className="block truncate text-xs text-muted-foreground">{item.description}</span>}
        </span>
      </DropdownMenuItem>) : <DropdownMenuItem disabled>{t('common.noResults')}</DropdownMenuItem>;
    },
  });
  const roleSearch = catalogSearch(roles, 'profiles');
  const replacingRole = view.kind === 'roles' && Boolean(roles?.length);
  return <><DropdownMenu modal={false} open={view.kind === 'menu' || view.kind === 'saved' || view.kind === 'roles'}
    onOpenChange={open => setView(current => current.kind === 'create' ? current : { kind: open ? 'menu' : 'closed' })}>
    <Tooltip><TooltipTrigger asChild><DropdownMenuTrigger asChild>
      <Button ref={trigger} variant="ghost" size="icon" className="size-7 shrink-0" disabled={disabled} aria-label={triggerLabel}>
        {connectionsOnly ? <Plug className="size-4" /> : <Plus className="size-4" />}
      </Button>
    </DropdownMenuTrigger></TooltipTrigger><TooltipContent>{triggerLabel}</TooltipContent></Tooltip>
    <DropdownMenuContent side="top" align="start" data-composer-saved-list={view.kind === 'saved' || undefined}
      className={view.kind === 'saved' || replacingRole || connectionsOnly ? 'flex max-h-[min(18rem,var(--radix-dropdown-menu-content-available-height))] w-72 flex-col overflow-hidden' : undefined}
      onCloseAutoFocus={event => {
      const target = closeFocus.current;
      closeFocus.current = 'default';
      if (target === 'handled') event.preventDefault();
      if (target === 'composer' && textareaRef.current?.isConnected && !textareaRef.current.disabled) {
        event.preventDefault();
        textareaRef.current.focus({ preventScroll: true });
      }
    }}>
      {replacingRole ? <ComposerSearchBody {...roleSearch} /> : (view.kind === 'saved' || connectionsOnly) && menuBinding ? <>
        {!connectionsOnly && <DropdownMenuItem className="shrink-0" aria-label={t('common.back')}
          onSelect={event => { event.preventDefault(); setView({ kind: 'menu' }); }}>
          <ArrowLeft />{t('connections.reference.attach')}
        </DropdownMenuItem>}
        <ConnectionChoices binding={menuBinding} saved={view.kind === 'saved' ? view.row : undefined} onCreate={createConnection} />
      </> : <>
      {Boolean(roles?.length) && <DropdownMenuSub>
        <DropdownMenuSubTrigger><UserRound />{t('acp.mentionRoles')}</DropdownMenuSubTrigger>
        <ComposerSearchSubContent docked={docked} {...roleSearch} />
      </DropdownMenuSub>}
      <DropdownMenuSub>
          <DropdownMenuSubTrigger disabled={!root}><FolderOpen />{t('acp.addWorkspaceFile')}</DropdownMenuSubTrigger>
          <ComposerSearchSubContent docked={docked}>{query => root && <WorkspaceFiles root={root} choose={entry => {
            closeFocus.current = 'composer';
            onFile(entry);
          }} query={query} />}</ComposerSearchSubContent>
      </DropdownMenuSub>
      {skills?.length ? <DropdownMenuSub key={skillScope}>
        <DropdownMenuSubTrigger><WandSparkles />{t('acp.addSkill')}</DropdownMenuSubTrigger>
        <ComposerSearchSubContent docked={docked} {...catalogSearch(skills, 'skills')} />
      </DropdownMenuSub> : null}
      {menuBinding && <ComposerConnectionMenu docked={docked} binding={menuBinding} onCreate={createConnection} />}
      </>}
    </DropdownMenuContent>
  </DropdownMenu>
    {connection && view.kind === 'create' && <ComposerCreateConnectionDialog connections={connections}
      onSaved={newest => {
        changeCandidate(newest.id, newest);
        const row = { id: newest.id, name: newest.name };
        onConnectionSaved?.(row);
        setView({ kind: 'saved', row });
      }}
      onClose={() => setView({ kind: 'closed' })} restoreFocus={() => trigger.current?.focus()} />}
  </>;
}
