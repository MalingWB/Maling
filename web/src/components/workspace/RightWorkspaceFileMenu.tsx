import { useEffect, useRef, useState, type ReactElement, type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Pin, PinOff } from 'lucide-react';
import { ContextMenu, ContextMenuContent, ContextMenuItem, ContextMenuSeparator, ContextMenuTrigger } from '@/components/ui/context-menu';
import { openWorkspacePathInFileManager } from '@/api';
import { openWorkspaceFileReference } from '@/lib/workspace-file-reference';
import { Popover, PopoverAnchor, PopoverContent } from '@/components/ui/popover';
import { useReadOnlyExperience } from '@/components/ReadOnlyExperience';
import { displayAppError } from '@/i18n';
import { openExternalAppSettings } from '@/lib/external-apps-store';
import { workspaceFileErrorMessage } from '@/lib/workspace-file-errors';
import { resolveRightWorkspaceFileTarget, revealRightWorkspaceFile } from '@/api';
import type { PromptWorkspaceFileRef, RightWorkspaceFileTargetVm } from '@/types';
import { fileReferenceIdentity, rightWorkspaceFileSource } from '@/lib/file-reference-source';
import { useRightWorkspaceCommands, type RightWorkspaceResource } from './right-workspace-context';
import { useWorkspaceFileReferenceCommands, useWorkspaceFileReferencePresentation } from './workspace-file-reference-bridge';
import { WorkspaceFileActionItems } from './files/WorkspaceFileActionItems';
import { fileContentStore } from './files/file-content-store';
import type { OpenWithTarget } from './files/OpenWithMenuItem';

type TargetState = { kind: 'idle' | 'loading' } | { kind: 'ready'; value: RightWorkspaceFileTargetVm } | { kind: 'error'; message: string };

/** 关闭 ── 关闭其他 · 关闭右侧 · 全部关闭; every close goes through the per-resource veto. */
function CloseFamilyItems({ tabKey, title, tabsAfter }: { tabKey: string; title: string; tabsAfter: number }) {
  const { t } = useTranslation();
  const commands = useRightWorkspaceCommands();
  // Read on render (menu content mounts when opened) without subscribing the menu to tab changes.
  const right = tabsAfter < 0 ? tabsToRight(commands.listTabs(), tabKey) : tabsAfter;
  return <>
    <ContextMenuItem data-resource-close={tabKey} onSelect={() => void commands.closeTab(tabKey)}>
      {t('common.close')} <span className="max-w-48 truncate">{title}</span>
    </ContextMenuItem>
    <ContextMenuItem disabled={right < 1} onSelect={() => void commands.closeOtherTabs(tabKey)}>{t('workspace.filesPanel.closeOtherTabs')}</ContextMenuItem>
    <ContextMenuItem disabled={right < 1} onSelect={() => void commands.closeTabsToRight(tabKey)}>{t('workspace.filesPanel.closeTabsToRight')}</ContextMenuItem>
    <ContextMenuItem onSelect={() => void commands.closeAllTabs()}>{t('workspace.filesPanel.closeAllTabs')}</ContextMenuItem>
  </>;
}

/** Tabs after the given key in dock order; pinned ones still count because closing them is simply skipped. */
function tabsToRight(tabs: RightWorkspaceResource[], key: string): number {
  const index = tabs.findIndex((tab) => tab.key === key);
  return index < 0 ? 0 : Math.max(0, tabs.length - 1 - index);
}

export function RightWorkspaceFileMenu({ tab, children, switchItems }: { tab: RightWorkspaceResource; children: ReactElement; switchItems?: ReactNode }) {
  const { t } = useTranslation();
  const commands = useRightWorkspaceCommands();
  const source = rightWorkspaceFileSource(tab);
  const pinned = Boolean(tab.pinned);
  const pinItem = <>
    <ContextMenuItem onSelect={() => commands.setTabPinned(tab.key, !pinned)}>
      {pinned ? <PinOff className="size-3.5" /> : <Pin className="size-3.5" />}
      {t(pinned ? 'workspace.filesPanel.unpinTab' : 'workspace.filesPanel.pinTab')}
    </ContextMenuItem>
    <ContextMenuSeparator className="my-1" />
  </>;
  const closeItem = <>
    {pinItem}
    {tab.kind !== 'file-browser' && <CloseFamilyItems tabKey={tab.key} title={tab.title} tabsAfter={-1} />}
    {switchItems}
  </>;
  if (!source) {
    if (tab.kind === 'file-browser') {
      return <WorkspaceCurrentFileMenu tab={tab} pinned={pinned} switchItems={switchItems}>{children}</WorkspaceCurrentFileMenu>;
    }
    return <ContextMenu>
      <ContextMenuTrigger asChild>{children}</ContextMenuTrigger>
      <ContextMenuContent className="min-w-48">
        {pinItem}
        <ContextMenuItem data-resource-close={tab.key} onSelect={() => void commands.closeTab(tab.key)}>
          {t('common.close')} <span className="max-w-48 truncate">{tab.title}</span>
        </ContextMenuItem>
        {switchItems}
      </ContextMenuContent>
    </ContextMenu>;
  }
  const identity = fileReferenceIdentity(source);
  const isCurrent = () => {
    const tabNow = commands.getResource(tab.key);
    const sourceNow = tabNow && rightWorkspaceFileSource(tabNow);
    return !!sourceNow && fileReferenceIdentity(sourceNow) === identity;
  };
  return <WorkspaceSourceFileMenu key={identity} menuKey={tab.key} source={source} isCurrent={isCurrent}
    closeItem={<><CloseFamilyItems tabKey={tab.key} title={tab.title} tabsAfter={-1} />{switchItems}</>} pinItem={pinItem}>{children}</WorkspaceSourceFileMenu>;
}

/**
 * Menu of the project file-browser tab: actions target the currently selected file, and "打开方式"
 * positions at the editor's caret line. Without a selected file only the close family is offered.
 */
function WorkspaceCurrentFileMenu({ tab, pinned, switchItems, children }: { tab: Extract<RightWorkspaceResource, { kind: 'file-browser' }>; pinned: boolean; switchItems?: ReactNode; children: ReactElement }) {
  const { t } = useTranslation();
  const commands = useRightWorkspaceCommands();
  const readOnly = useReadOnlyExperience();
  const [failure, setFailure] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const file = tab.selectedFile;
  const tabsAfter = tabsToRight(commands.listTabs(), tab.key);
  const openWith: OpenWithTarget | null = file ? {
    projectId: file.projectId,
    workspacePath: file.workspacePath,
    canonicalPath: file.locator.canonicalPath,
    externalAccessToken: fileContentStore.externalAccessToken(file.key),
    line: fileContentStore.cursorLine(file.key),
    column: null,
  } : null;
  const relativePath = file?.locator.relativePath ?? null;
  const reveal = async () => {
    if (!file || relativePath === null) return;
    setBusy(true);
    try {
      await openWorkspacePathInFileManager({ projectId: file.projectId, workspacePath: file.workspacePath }, relativePath);
    } catch (error) {
      setFailure(displayAppError(t, error));
    } finally {
      setBusy(false);
    }
  };
  return <Popover open={failure !== null || busy} onOpenChange={open => { if (!open) setFailure(null); }}>
    <ContextMenu>
      <PopoverAnchor asChild><ContextMenuTrigger asChild>{children}</ContextMenuTrigger></PopoverAnchor>
      <ContextMenuContent className="min-w-48" data-right-workspace-file-menu={tab.key}>
        {file && openWith ? <>
          <WorkspaceFileActionItems absolutePath={file.locator.canonicalPath} relativePath={file.locator.relativePath}
            onCopyFailed={() => setFailure(t('workspace.filesPanel.pathCopyFailed'))}
            openWith={{ target: openWith, onError: code => setFailure(workspaceFileErrorMessage(t, { code })), onCustomize: openExternalAppSettings }}
            reveal={{ disabled: readOnly || busy || relativePath === null, run: () => void reveal() }} />
          <ContextMenuSeparator className="my-1" />
        </> : null}
        <ContextMenuItem onSelect={() => commands.setTabPinned(tab.key, !pinned)}>
          {pinned ? <PinOff className="size-3.5" /> : <Pin className="size-3.5" />}
          {t(pinned ? 'workspace.filesPanel.unpinTab' : 'workspace.filesPanel.pinTab')}
        </ContextMenuItem>
        <ContextMenuSeparator className="my-1" />
        <ContextMenuItem data-resource-close={tab.key} onSelect={() => void commands.closeTab(tab.key)}>{t('common.close')}</ContextMenuItem>
        <ContextMenuItem disabled={tabsAfter < 1} onSelect={() => void commands.closeOtherTabs(tab.key)}>{t('workspace.filesPanel.closeOtherTabs')}</ContextMenuItem>
        <ContextMenuItem disabled={tabsAfter < 1} onSelect={() => void commands.closeTabsToRight(tab.key)}>{t('workspace.filesPanel.closeTabsToRight')}</ContextMenuItem>
        <ContextMenuItem onSelect={() => void commands.closeAllTabs()}>{t('workspace.filesPanel.closeAllTabs')}</ContextMenuItem>
        {switchItems}
      </ContextMenuContent>
    </ContextMenu>
    <PopoverContent className="max-w-72 p-2 text-xs" role={failure ? 'alert' : 'status'} side="bottom"
      onOpenAutoFocus={event => event.preventDefault()} onCloseAutoFocus={event => event.preventDefault()}>
      <span className={failure ? 'text-destructive' : 'text-muted-foreground'}>{busy ? t('workspace.filesPanel.loadingFile') : failure}</span>
    </PopoverContent>
  </Popover>;
}

export function WorkspaceSourceFileMenu({ menuKey, source, children, isCurrent, historyItems, closeItem, pinItem, onOpenChange }: {
  closeItem?: ReactNode;
  pinItem?: ReactNode;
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
  // Attachments and run-directory files live outside the workspace; their open grant authorizes external apps too.
  const openWith = target && target.availability.kind === 'available' && target.absolutePath !== null ? {
    target: {
      projectId: target.projectId,
      workspacePath: target.workspacePath,
      canonicalPath: target.absolutePath,
      externalAccessToken: fileContentStore.externalAccessToken(menuKey),
      line: fileContentStore.cursorLine(menuKey),
      column: null,
    } satisfies OpenWithTarget,
    onError: (code: string) => { if (stillCurrent()) setFailure(workspaceFileErrorMessage(t, { code })); },
    onCustomize: openExternalAppSettings,
  } : undefined;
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
          reference={{ disabled: readOnly || busy || !composer?.available || target?.availability.kind !== 'available', run: () => run('reference') }}
          openWith={openWith} />
        {pinItem}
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
