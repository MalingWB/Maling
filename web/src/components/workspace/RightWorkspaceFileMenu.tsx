import { useEffect, useRef, useState, type ReactElement, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { ContextMenu, ContextMenuContent, ContextMenuItem, ContextMenuTrigger } from '@/components/ui/context-menu';
import { openWorkspaceFileReference } from '@/lib/workspace-file-reference';
import { Popover, PopoverAnchor, PopoverContent } from '@/components/ui/popover';
import { useReadOnlyExperience } from '@/components/ReadOnlyExperience';
import { displayAppError } from '@/i18n';
import { resolveRightWorkspaceFileTarget, revealRightWorkspaceFile } from '@/api';
import type { PromptWorkspaceFileRef, RightWorkspaceFileTargetVm } from '@/types';
import { fileReferenceIdentity, rightWorkspaceFileSource } from '@/lib/file-reference-source';
import { useRightWorkspaceCommands, type RightWorkspaceResource } from './right-workspace-context';
import { useWorkspaceFileReferenceCommands, useWorkspaceFileReferencePresentation } from './workspace-file-reference-bridge';
import { WorkspaceFileActionItems } from './files/WorkspaceFileActionItems';

type TargetState = { kind: 'idle' | 'loading' } | { kind: 'ready'; value: RightWorkspaceFileTargetVm } | { kind: 'error'; message: string };

export function RightWorkspaceFileMenu({ tab, children, switchItems }: { tab: RightWorkspaceResource; children: ReactElement; switchItems?: ReactNode }) {
  const source = rightWorkspaceFileSource(tab);
  const commands = useRightWorkspaceCommands();
  const { t } = useTranslation();
  const closeItem = <>
    {tab.kind !== 'file-browser' && <ContextMenuItem data-resource-close={tab.key} onSelect={() => void commands.closeTab(tab.key)}>
      {t('common.close')} <span className="max-w-48 truncate">{tab.title}</span>
    </ContextMenuItem>}
    {switchItems}
  </>;
  if (!source) return <ContextMenu>
    <ContextMenuTrigger asChild>{children}</ContextMenuTrigger>
    <ContextMenuContent>{closeItem}</ContextMenuContent>
  </ContextMenu>;
  const identity = fileReferenceIdentity(source);
  const isCurrent = () => {
    const tabNow = commands.getResource(tab.key);
    const sourceNow = tabNow && rightWorkspaceFileSource(tabNow);
    return !!sourceNow && fileReferenceIdentity(sourceNow) === identity;
  };
  return <WorkspaceSourceFileMenu key={identity} menuKey={tab.key} source={source} isCurrent={isCurrent} closeItem={closeItem}>{children}</WorkspaceSourceFileMenu>;
}

export function WorkspaceSourceFileMenu({ menuKey, source, children, isCurrent, historyItems, closeItem, onOpenChange }: {
  closeItem?: ReactNode;
  menuKey: string;
  source: PromptWorkspaceFileRef;
  children: ReactElement;
  isCurrent?: () => boolean;
  historyItems?: ReactNode;
  onOpenChange?: (open: boolean) => void;
}) {
  const { t } = useTranslation();
  const readOnly = useReadOnlyExperience();
  const commands = useRightWorkspaceCommands();
  const composer = useWorkspaceFileReferenceCommands();
  const { isDocked } = useWorkspaceFileReferencePresentation();
  const [state, setState] = useState<TargetState>({ kind: 'idle' });
  const [failure, setFailure] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const pendingAction = useRef(false);
  const request = useRef(0);
  const mounted = useRef(true);
  const sourceKey = fileReferenceIdentity(source);
  const currentKey = useRef(sourceKey);
  currentKey.current = sourceKey;
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; request.current++; }; }, []);
  const stillCurrent = () => mounted.current && currentKey.current === sourceKey && (isCurrent?.() ?? true);
  const openChanged = (open: boolean) => {
    onOpenChange?.(open);
    const revision = ++request.current;
    if (!open) return;
    setFailure(null);
    setState({ kind: 'loading' });
    void resolveRightWorkspaceFileTarget(source).then(value => {
      if (revision === request.current && stillCurrent()) setState({ kind: 'ready', value });
    }, error => {
      if (revision === request.current && stillCurrent()) setState({ kind: 'error', message: displayAppError(t, error) });
    });
  };
  const run = (action: 'reference' | 'reveal' | 'open') => {
    if (pendingAction.current || !stillCurrent()) return;
    const addReference = action === 'reference' ? composer?.captureFileReferenceTarget() : null;
    if (action === 'reference' && !addReference) return;
    pendingAction.current = true;
    setBusy(true);
    void (async () => {
      if (action === 'reveal') { await revealRightWorkspaceFile(source); return; }
      if (action === 'open') {
        if (!target || !commands.scopeKey) return;
        await openWorkspaceFileReference({
          source, projectId: target.projectId, relativePath: target.relativePath ?? target.name, name: target.name,
        }, commands.scopeKey, resource => stillCurrent() && commands.openResource(resource), commands.currentFileRoot());
        return;
      }
      const current = await resolveRightWorkspaceFileTarget(source);
      if (!stillCurrent() || !addReference) return;
      if (current.availability.kind !== 'available') throw current.availability;
      addReference({ id: sourceKey, source, projectId: current.projectId,
        relativePath: current.relativePath ?? current.name, name: current.name, byteLength: current.byteLength,
        mimeType: current.mimeType, ...(current.absolutePath ? { canonicalPath: current.absolutePath } : {}) }, { isDocked });
    })().catch(error => { if (stillCurrent()) setFailure(displayAppError(t, error)); })
      .finally(() => { pendingAction.current = false; if (mounted.current) setBusy(false); });
  };
  const target = state.kind === 'ready' ? state.value : null;
  const unavailable = target?.availability.kind === 'unavailable' ? displayAppError(t, target.availability) : null;
  return <Popover open={failure !== null || busy} onOpenChange={open => { if (!open) setFailure(null); }}>
    <ContextMenu onOpenChange={openChanged}>
      <PopoverAnchor asChild><ContextMenuTrigger asChild>{children}</ContextMenuTrigger></PopoverAnchor>
      <ContextMenuContent className="min-w-48" data-right-workspace-file-menu={menuKey}>
        {historyItems}
        {historyItems && <ContextMenuItem className="h-8 px-2 py-1 text-xs"
          disabled={busy || !commands.scopeKey || target?.availability.kind !== 'available'}
          onSelect={event => { event.stopPropagation(); run('open'); }}>
          {t('turnFiles.openCurrentFile')}
        </ContextMenuItem>}
        <WorkspaceFileActionItems absolutePath={target?.absolutePath ?? null} relativePath={target?.relativePath ?? null}
          relativeBaseLabel={target ? t(target.relativeBase === 'attempt'
            ? 'workspace.filesPanel.relativeToRunDirectory'
            : target.relativeBase === 'attachment'
              ? 'workspace.filesPanel.relativeToAttachmentDirectory'
              : 'workspace.filesPanel.relativeToSourceWorkspace') : undefined}
          onCopyFailed={() => { if (stillCurrent()) setFailure(t('workspace.filesPanel.pathCopyFailed')); }}
          reveal={{ disabled: readOnly || busy || target?.availability.kind !== 'available', run: () => run('reveal') }}
          reference={{ disabled: readOnly || busy || !composer?.available || target?.availability.kind !== 'available', run: () => run('reference') }} />
        {closeItem}
        {state.kind === 'loading' || state.kind === 'error' || unavailable ? <p role="status" className="max-w-64 px-2 py-1 text-xs text-muted-foreground">
          {state.kind === 'loading' ? t('workspace.filesPanel.loadingFile') : state.kind === 'error' ? state.message : unavailable}
        </p> : null}
      </ContextMenuContent>
    </ContextMenu>
    <PopoverContent className="max-w-72 p-2 text-xs" role={busy ? 'status' : 'alert'} side="bottom"
      onOpenAutoFocus={event => event.preventDefault()} onCloseAutoFocus={event => event.preventDefault()}>
      <span className={failure ? 'text-destructive' : 'text-muted-foreground'}>{busy ? t('workspace.filesPanel.loadingFile') : failure}</span>
    </PopoverContent>
  </Popover>;
}
