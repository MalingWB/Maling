import { useCallback, useEffect, useMemo, useState, type ReactNode } from 'react';
import {
  Check,
  CheckCircle2,
  CircleX,
  Download,
  GitBranch,
  LoaderCircle,
  MoreHorizontal,
  TriangleAlert,
  Undo2,
  X,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useReadOnlyExperience } from '@/components/ReadOnlyExperience';
import { openExternalUrl, resolveWorkspaceFileLink } from '@/api';
import { Button } from '@/components/ui/button';
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from '@/components/ui/alert-dialog';
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu';
import { Input } from '@/components/ui/input';
import { Virtuoso } from 'react-virtuoso';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { Textarea } from '@/components/ui/textarea';
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip';
import { cn } from '@/lib/utils';
import { GIT_DOWNLOAD_URL } from '@/lib/git-capability';
import type {
  GitFileChangeVm,
  GitMutationRequestVm,
  GitOperationErrorVm,
  GitOperationRequestVm,
  GitSourceControlOverviewVm,
} from '@/types';
import {
  gitDiffReviewWorkspaceResourceKey,
  fileWorkspaceResourceKey,
  useRightWorkspace,
  type SourceControlWorkspaceResource,
} from '../right-workspace-context';
import { SourceControlCommitButton } from './SourceControlCommitButton';
import { SourceControlRepositoryView } from './SourceControlRepositoryView';
import { DiscardConfirmation, SourceControlDiscardMenu } from './SourceControlDiscardMenu';
import { SourceControlDiffFileRow } from './SourceControlDiffFileRow';
import { SourceControlChangesToolbar, SourceControlSyncActions } from './SourceControlChangesToolbar';
import { SourceControlGitHubView } from './SourceControlGitHubView';
import { SourceControlHistoryView } from './SourceControlHistoryView';
import { WorkspaceRootUnavailable } from '../WorkspaceRootUnavailable';
import { sameWorkspacePath, workspaceRootKey, workspaceRootRef } from '@/lib/workspace-root';
import { diffReviewStore, workspaceReviewItems } from './diff-review-store';
import { sourceControlStore, useSourceControlSession, type SourceControlSessionSnapshot, type SourceControlTab } from './source-control-store';

export { workspaceReviewItems } from './diff-review-store';

export function SourceControlWorkspacePanel({ resource }: { resource: SourceControlWorkspaceResource }) {
  const workspace = useRightWorkspace();
  if (resource.root.kind === 'unavailable') {
    return (
      <WorkspaceRootUnavailable
        root={resource.root}
        onBrowseMain={() => void workspace.openResource({ ...resource, browseMain: true })}
      />
    );
  }
  return <SourceControlRootPanel resource={resource} workspacePath={resource.root.workspacePath} />;
}

function SourceControlRootPanel({ resource, workspacePath }: { resource: SourceControlWorkspaceResource; workspacePath: string | null }) {
  const readOnly = useReadOnlyExperience();
  const { t } = useTranslation();
  const workspace = useRightWorkspace();
  const session = useSourceControlSession(resource.projectId, workspacePath);
  const {
    activeOperation,
    activeTab,
    body,
    capability,
    error,
    pendingAction,
    repositoryTab,
    snapshot,
    subject,
  } = session;

  const load = useCallback(async () => {
    await sourceControlStore.refresh(resource.projectId, workspacePath);
  }, [resource.projectId, workspacePath]);

  useEffect(() => {
    void sourceControlStore.ensureLoaded(resource.projectId, workspacePath);
  }, [resource.projectId, workspacePath]);

  const changeTab = useCallback((value: SourceControlTab) => {
    sourceControlStore.setActiveTab(resource.projectId, workspacePath, value);
  }, [resource.projectId, workspacePath]);

  const changeRepositoryTab = useCallback((value: import('./source-control-store').SourceControlRepositoryTab) => {
    sourceControlStore.setRepositoryTab(resource.projectId, workspacePath, value);
  }, [resource.projectId, workspacePath]);

  const mutate = useCallback((input: GitMutationRequestVm) => {
    void sourceControlStore.mutate(resource.projectId, workspacePath, input);
  }, [resource.projectId, workspacePath]);

  const startOperation = useCallback((input: GitOperationRequestVm) => {
    void sourceControlStore.startOperation(resource.projectId, workspacePath, input);
  }, [resource.projectId, workspacePath]);

  const cancelOperation = useCallback(() => {
    void sourceControlStore.cancelOperation(resource.projectId, workspacePath);
  }, [resource.projectId, workspacePath]);

  const dismissOperation = useCallback(() => {
    sourceControlStore.dismissOperationResult(resource.projectId, workspacePath);
  }, [resource.projectId, workspacePath]);

  const initializeRepository = useCallback(() => {
    void sourceControlStore.initializeRepository(resource.projectId, workspacePath);
  }, [resource.projectId, workspacePath]);

  const retryRemotes = useCallback(() => {
    void sourceControlStore.retryRemotes(resource.projectId, workspacePath);
  }, [resource.projectId, workspacePath]);

  const openDiff = useCallback((change: GitFileChangeVm, area: 'staged' | 'unstaged') => {
    if (!workspace.scopeKey || !snapshot) return;
    const reviewSessionId = `${resource.projectId}:workspace:${workspacePath ?? 'main'}:${area}:${snapshot.repository.revision}`;
    const cached = diffReviewStore.get(reviewSessionId);
    const items = cached?.items ?? workspaceReviewItems(workspacePath, area, area === 'staged'
      ? snapshot.status.staged : [...snapshot.status.unstaged, ...snapshot.status.untracked]);
    const [item] = workspaceReviewItems(workspacePath, area, [change]);
    if (!cached) diffReviewStore.save({
      id: reviewSessionId,
      projectId: resource.projectId,
      revision: snapshot.repository.revision,
      items,
      workspace: { workspacePath: workspacePath ?? null, area },
    });
    void workspace.openResource({
      kind: 'file-diff',
      key: gitDiffReviewWorkspaceResourceKey(resource.projectId, reviewSessionId),
      scopeKey: workspace.scopeKey,
      title: change.path.split('/').at(-1) ?? change.path,
      description: change.path,
      attention: false,
      projectId: resource.projectId,
      gitSource: item.source,
      reviewSessionId,
      reviewItemId: item.id,
      reviewLanding: 'top',
    });
  }, [resource.projectId, workspacePath, snapshot, workspace]);

  const openConflictFile = useCallback(async (change: GitFileChangeVm) => {
    if (!workspace.scopeKey) return;
    const resolved = await resolveWorkspaceFileLink(workspaceRootRef(resource.projectId, workspacePath), change.path, snapshot?.repository.workspacePath ?? null);
    workspace.openResource({
      kind: 'file',
      key: fileWorkspaceResourceKey(resource.projectId, resolved.locator.canonicalPath),
      scopeKey: workspace.scopeKey,
      projectId: resource.projectId,
      workspacePath,
      title: change.path.split('/').at(-1) ?? change.path,
      description: change.path,
      attention: false,
      locator: resolved.locator,
      target: null,
      targetRevision: 0,
    });
  }, [resource.projectId, snapshot?.repository.workspacePath, workspace, workspacePath]);

  if (!snapshot && !error) {
    if (session.status === 'unavailable' && capability) {
      return (
        <SourceControlUnavailableState
          capability={capability}
          initializing={pendingAction?.kind === 'repository-initialize'}
          onInitialize={initializeRepository}
          onRetry={load}
        />
      );
    }
    return <PanelState icon={<LoaderCircle className="size-4 animate-spin" />} text={t('sourceControl.loading')} />;
  }
  if (!snapshot) {
    return <PanelState icon={<TriangleAlert className="size-4 text-destructive" />} text={t(`errors.${error?.code}`, { ...error?.params, defaultValue: t('sourceControl.loadFailed') })} action={<Button size="sm" variant="outline" onClick={() => void load()}>{t('common.refresh')}</Button>} />;
  }

  const locked = snapshot.repository.lock.locked;
  const conflictWorkflowActive = snapshot.status.operationInProgress?.kind === 'merge' || snapshot.status.operationInProgress?.kind === 'rebase';
  const writeLocked = readOnly || locked || conflictWorkflowActive;
  const hasConflicts = snapshot.status.conflicts.length > 0;
  const activeOperationPending = Boolean(activeOperation && ['queued', 'running'].includes(activeOperation.status));
  const busyActionKind = pendingAction?.kind ?? (activeOperationPending ? activeOperation?.kind ?? null : null);
  const busy = busyActionKind !== null;
  const workspaceClean = snapshot.status.conflicts.length
    + snapshot.status.staged.length
    + snapshot.status.unstaged.length
    + snapshot.status.untracked.length === 0;
  const canCommit = snapshot.status.staged.length > 0 && !hasConflicts && !writeLocked && subject.trim().length > 0;

  return (
    <section
      className="flex min-h-0 flex-1 flex-col"
      data-source-control-workspace="true"
      data-source-control-workspace-path={workspacePath ?? 'main'}
      data-theme-role="diff"
    >
      <header className="shrink-0 border-b border-border/60 px-3 py-2">
        <div className="flex min-w-0 items-center gap-2">
          <GitBranch className="size-4 shrink-0 text-foreground" />
          <span className="min-w-0 flex-1 truncate text-sm font-medium">{snapshot.repository.currentBranch ?? t('sourceControl.detached')}</span>
          <SourceControlSyncActions
            key={`${resource.projectId}:${workspacePath}`}
            projectId={resource.projectId}
            workspacePath={workspacePath}
            snapshot={snapshot}
            busyActionKind={busyActionKind}
            locked={writeLocked}
            remotesLoading={session.remotesLoading}
            remotesError={session.remotesError !== null}
            onRetryRemotes={retryRemotes}
            onOperation={startOperation}
          />
        </div>
        {locked ? <div className="mt-1 text-ui-caption text-amber-600 dark:text-amber-400">{t('sourceControl.locked', { operation: snapshot.repository.lock.operation ?? '' })}</div> : null}
        {activeOperation ? <SourceControlOperationStatus operation={activeOperation} onCancel={cancelOperation} onDismiss={dismissOperation} /> : null}
        {error ? <SourceControlError error={error} /> : null}
        {snapshot.status.operationInProgress?.kind === 'merge' || snapshot.status.operationInProgress?.kind === 'rebase'
          ? <SourceControlConflictWorkflow operation={snapshot.status.operationInProgress} busy={busy} onOperation={startOperation} />
          : null}
      </header>

      <Tabs value={activeTab} onValueChange={(value) => changeTab(value as SourceControlTab)} className="min-h-0 flex-1 gap-0">
        <TabsList variant="line" className="h-9 w-full shrink-0 justify-start border-b border-border/50 px-2">
          <TabsTrigger value="changes" className="text-xs">{t('sourceControl.changes')}</TabsTrigger>
          <TabsTrigger value="history" className="text-xs">{t('sourceControl.history')}</TabsTrigger>
          <TabsTrigger value="repository" className="text-xs">{t('sourceControl.repository')}</TabsTrigger>
          <TabsTrigger value="github" className="text-xs">GitHub</TabsTrigger>
        </TabsList>

        {session.catalog && (activeTab === 'repository' || activeTab === 'github') && session.catalogError ? (
          <div role="alert" className="flex shrink-0 items-center justify-between gap-2 px-3 py-1 text-xs">
            <SourceControlError error={session.catalogError} />
            <Button size="sm" variant="ghost" onClick={() => changeTab(activeTab)}>{t('sourceControl.checkAgain')}</Button>
          </div>
        ) : null}

        <TabsContent value="changes" className="min-h-0 data-[state=active]:flex data-[state=active]:flex-1 data-[state=active]:flex-col">
          <SourceControlChangesToolbar snapshot={snapshot} busyActionKind={busyActionKind} locked={writeLocked} onMutation={mutate} onOperation={startOperation} />
          {workspaceClean ? (
            <div
              className="flex min-h-0 flex-1 items-center justify-center px-6 text-center text-sm text-muted-foreground"
              data-source-control-changes-empty="true"
            >
              {t('sourceControl.clean')}
            </div>
          ) : (
            <ChangeList
              key={JSON.stringify([
                workspaceRootKey(resource.projectId, workspacePath),
                workspaceRootKey(snapshot.repository.projectId, snapshot.repository.workspacePath),
              ])}
              scope={{ projectId: resource.projectId, workspacePath, resolvedPath: snapshot.repository.workspacePath }}
              groups={[
              { title: t('sourceControl.conflicts'), changes: snapshot.status.conflicts, tone: 'conflict', onOpen: change => void openConflictFile(change) },
              ...(['staged', 'unstaged', 'untracked'] as const).map((tone): ChangeGroup => {
                const staged = tone === 'staged';
                const kind = staged ? 'unstage-paths' : 'stage-paths';
                return {
                  title: t(`sourceControl.${tone}`), changes: snapshot.status[tone], tone,
                  onDiscard: (change, contentRevision) => mutate({ kind: 'discard-path', path: change.path, contentRevision }),
                  discardPendingPath: pendingAction?.kind === 'discard-path' ? pendingAction.path : null,
                  onOpen: change => openDiff(change, staged ? 'staged' : 'unstaged'),
                  actionLabel: staged ? t('sourceControl.unstage') : t('sourceControl.stage'),
                  actionIcon: staged ? <Undo2 className="size-3" /> : <Check className="size-3" />,
                  pendingPath: pendingAction?.kind === kind ? pendingAction.path : null,
                  disabled: writeLocked || busy,
                  onAction: change => mutate({ kind, paths: [change.path] }),
                };
              }),
            ]} />
          )}
          <div className="shrink-0 border-t border-border/60 p-2.5">
            <Input
              value={subject}
              onChange={(event) => sourceControlStore.setSubject(resource.projectId, workspacePath, event.target.value)}
              placeholder={t('sourceControl.commitSubject')}
              disabled={writeLocked || busy}
              className="h-8 text-xs"
            />
            <Textarea
              value={body}
              onChange={(event) => sourceControlStore.setBody(resource.projectId, workspacePath, event.target.value)}
              placeholder={t('sourceControl.commitBody')}
              disabled={writeLocked || busy}
              className="mt-2 min-h-16 resize-y text-xs"
            />
            <div className="mt-2 flex items-center justify-between gap-2">
              <span className="text-ui-caption text-muted-foreground">{t('sourceControl.stagedCount', { count: snapshot.status.staged.length })}</span>
              <SourceControlCommitButton
                key={JSON.stringify([resource.projectId, workspacePath])}
                projectId={resource.projectId} workspacePath={snapshot.repository.workspacePath}
                subject={subject} body={body} revision={snapshot.repository.revision}
                disabled={!canCommit || busy} committing={pendingAction?.kind === 'commit'} onCommit={mutate}
              />
            </div>
          </div>
        </TabsContent>

        <TabsContent value="history" className="min-h-0 data-[state=active]:flex data-[state=active]:flex-1 data-[state=active]:flex-col">
          <SourceControlHistoryView resource={resource} workspacePath={workspacePath} session={session} snapshot={snapshot} busy={busy} />
        </TabsContent>

        <TabsContent value="repository" className="min-h-0 data-[state=active]:flex data-[state=active]:flex-1 data-[state=active]:flex-col">
          {session.catalog ? <SourceControlRepositoryView snapshot={{ ...session.catalog, ...snapshot }} busyActionKind={busyActionKind} busyActionPath={pendingAction?.path ?? null} locked={writeLocked || session.catalogLoading || Boolean(session.catalogError) || Boolean(session.refreshing)} onMutation={mutate} onOperation={startOperation} activeTab={repositoryTab} onTabChange={changeRepositoryTab} /> : <PanelState icon={<LoaderCircle className="size-4 animate-spin" />} text={session.catalogError ? t('sourceControl.loadFailed') : t('sourceControl.loading')} action={session.catalogError ? <Button onClick={() => changeTab('repository')}>{t('sourceControl.checkAgain')}</Button> : undefined} />}
        </TabsContent>

        <TabsContent value="github" className="min-h-0 data-[state=active]:flex data-[state=active]:flex-1 data-[state=active]:flex-col">
          {session.catalog ? <SourceControlGitHubView
            key={`${resource.projectId}:${workspacePath}`}
            projectId={resource.projectId}
            workspacePath={workspacePath}
            snapshot={{ ...session.catalog, ...snapshot }}
            busy={busy}
            onPush={(prepared) => startOperation({ kind: 'push', ...prepared })}
          /> : <PanelState icon={<LoaderCircle className="size-4 animate-spin" />} text={session.catalogError ? t('sourceControl.loadFailed') : t('sourceControl.loading')} action={session.catalogError ? <Button onClick={() => changeTab('github')}>{t('sourceControl.checkAgain')}</Button> : undefined} />}
        </TabsContent>
      </Tabs>
    </section>
  );
}

function SourceControlUnavailableState({ capability, initializing, onInitialize, onRetry }: {
  capability: NonNullable<SourceControlSessionSnapshot['capability']>;
  initializing: boolean;
  onInitialize: () => void;
  onRetry: () => void | Promise<void>;
}) {
  const { t } = useTranslation();
  if (capability.status === 'not-installed') {
    return <PanelState icon={<Download className="size-4" />} text={t('sourceControl.gitNotInstalled')} description={t('sourceControl.gitNotInstalledDescription')} action={<div className="flex flex-wrap justify-center gap-2"><Button size="sm" onClick={() => void openExternalUrl(GIT_DOWNLOAD_URL)}>{t('sourceControl.openGitDownload')}</Button><Button size="sm" variant="outline" onClick={() => void onRetry()}>{t('sourceControl.checkAgain')}</Button></div>} />;
  }
  if (capability.status === 'repository-required') {
    return <PanelState icon={<GitBranch className="size-4" />} text={t('sourceControl.repositoryRequired')} description={t('sourceControl.repositoryRequiredDescription')} action={<Button size="sm" disabled={initializing} onClick={onInitialize}>{initializing ? <LoaderCircle className="size-3.5 animate-spin" /> : null}{initializing ? t('sourceControl.initializingRepository') : t('sourceControl.initializeRepository')}</Button>} />;
  }
  if (capability.status === 'version-unsupported' || capability.status === 'version-unavailable') {
    return (
      <PanelState
        icon={<TriangleAlert className="size-4 text-amber-600 dark:text-amber-400" />}
        text={t(`sourceControl.capability.${capability.status}.title`)}
        description={t(`sourceControl.capability.${capability.status}.description`, {
          installedVersion: capability.installedVersion ?? '',
          minimumVersion: capability.minimumVersion,
        })}
        action={(
          <div className="flex flex-wrap justify-center gap-2">
            <Button size="sm" onClick={() => void openExternalUrl(GIT_DOWNLOAD_URL)}>{t('sourceControl.openGitDownload')}</Button>
            <Button size="sm" variant="outline" onClick={() => void onRetry()}>{t('sourceControl.checkAgain')}</Button>
          </div>
        )}
      />
    );
  }
  return <PanelState icon={<TriangleAlert className="size-4 text-destructive" />} text={t(`sourceControl.capability.${capability.status}.title`)} description={t(`sourceControl.capability.${capability.status}.description`)} action={<Button size="sm" variant="outline" onClick={() => void onRetry()}>{t('sourceControl.checkAgain')}</Button>} />;
}

function SourceControlOperationStatus({ operation, onCancel, onDismiss }: {
  operation: NonNullable<SourceControlSessionSnapshot['activeOperation']>;
  onCancel: () => void;
  onDismiss: () => void;
}) {
  const { t } = useTranslation();
  const pending = operation.status === 'queued' || operation.status === 'running';
  const failed = operation.status === 'failed' || operation.status === 'conflicted';
  const operationName = t(`sourceControl.operationNames.${operation.kind}`);
  const text = pending
    ? t(`sourceControl.operationKinds.${operation.kind}`)
    : t(`sourceControl.operationResults.${operation.status}`, { operation: operationName });
  return (
    <div
      className={cn('mt-1 flex min-w-0 items-center gap-2 text-ui-caption', failed ? 'text-destructive' : operation.status === 'succeeded' ? 'text-emerald-600 dark:text-emerald-400' : 'text-muted-foreground')}
      role={failed ? 'alert' : 'status'}
      aria-live="polite"
      data-source-control-operation-status={operation.status}
    >
      {pending ? <LoaderCircle className="size-3 shrink-0 animate-spin" /> : operation.status === 'succeeded' ? <CheckCircle2 className="size-3 shrink-0" /> : <CircleX className="size-3 shrink-0" />}
      <span className="min-w-0 flex-1 truncate">{text}</span>
      {pending && operation.cancelable ? <Button size="xs" variant="ghost" onClick={onCancel}>{t('common.cancel')}</Button> : null}
      {!pending ? <Button type="button" size="icon-xs" variant="ghost" aria-label={t('sourceControl.dismissOperationResult')} onClick={onDismiss}><X className="size-3" /></Button> : null}
    </div>
  );
}

function SourceControlConflictWorkflow({ operation, busy, onOperation }: {
  operation: NonNullable<GitSourceControlOverviewVm['status']['operationInProgress']>;
  busy: boolean;
  onOperation: (input: GitOperationRequestVm) => void;
}) {
  const { t } = useTranslation();
  const [confirm, setConfirm] = useState<'continue' | 'abort' | 'skip' | null>(null);
  const rebase = operation.kind === 'rebase';
  const submit = () => {
    if (confirm === 'continue') onOperation({ kind: rebase ? 'rebase-continue' : 'merge-continue' });
    if (confirm === 'abort') onOperation({ kind: rebase ? 'rebase-abort' : 'merge-abort' });
    if (confirm === 'skip' && rebase) onOperation({ kind: 'rebase-skip' });
    setConfirm(null);
  };
  return (
    <div className="mt-2 flex min-w-0 items-center gap-2 rounded-md bg-amber-500/10 px-2 py-1.5 text-xs text-amber-700 dark:text-amber-300" data-source-control-conflict-workflow={operation.kind}>
      <span className="min-w-0 flex-1 truncate">{t(`sourceControl.conflictWorkflow.${operation.kind}InProgress`)}</span>
      <Button type="button" size="xs" disabled={busy} onClick={() => setConfirm('continue')}>{t(`sourceControl.conflictWorkflow.${rebase ? 'continueRebase' : 'completeMerge'}`)}</Button>
      <DropdownMenu>
        <DropdownMenuTrigger asChild><Button type="button" size="icon-xs" variant="ghost" disabled={busy} aria-label={t('sourceControl.conflictWorkflow.moreActions')}><MoreHorizontal className="size-3.5" /></Button></DropdownMenuTrigger>
        <DropdownMenuContent align="end">
          {rebase ? <DropdownMenuItem variant="destructive" onSelect={() => setConfirm('skip')}>{t('sourceControl.conflictWorkflow.skipCommit')}</DropdownMenuItem> : null}
          <DropdownMenuItem variant="destructive" onSelect={() => setConfirm('abort')}>{t(`sourceControl.conflictWorkflow.${rebase ? 'abortRebase' : 'abortMerge'}`)}</DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
      <AlertDialog open={confirm !== null} onOpenChange={(open) => { if (!open) setConfirm(null); }}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{t(`sourceControl.conflictWorkflow.confirm.${confirm ?? 'continue'}.title`, { operation: rebase ? 'Rebase' : 'Merge' })}</AlertDialogTitle>
            <AlertDialogDescription>{t(`sourceControl.conflictWorkflow.confirm.${confirm ?? 'continue'}.description`, {
              operation: rebase ? 'Rebase' : 'Merge',
              sha: operation.currentOid?.slice(0, 8) ?? '',
              subject: operation.currentSubject ?? '',
            })}</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter><AlertDialogCancel>{t('common.cancel')}</AlertDialogCancel><AlertDialogAction className={confirm === 'continue' ? undefined : 'bg-destructive text-destructive-foreground hover:bg-destructive/90'} onClick={submit}>{t('common.confirm')}</AlertDialogAction></AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  );
}

function SourceControlError({ error }: { error: GitOperationErrorVm }) {
  const { t } = useTranslation();
  const reason = typeof error.params.reason === 'string' ? error.params.reason.trim() : '';
  return (
    <div className="mt-1 text-ui-caption text-destructive" role="alert" aria-live="polite">
      <div>{t(`errors.${error.code}`, { ...error.params, defaultValue: t('sourceControl.operationFailed') })}</div>
      {reason ? <div className="mt-0.5 whitespace-pre-wrap break-words text-destructive/85">{reason}</div> : null}
    </div>
  );
}

interface ChangeGroup {
  title: string;
  changes: GitFileChangeVm[];
  tone: 'conflict' | 'staged' | 'unstaged' | 'untracked';
  onOpen: (change: GitFileChangeVm) => void;
  actionLabel?: string;
  actionIcon?: ReactNode;
  pendingPath?: string | null;
  disabled?: boolean;
  onAction?: (change: GitFileChangeVm) => void;
  onDiscard?: (change: GitFileChangeVm, contentRevision: string) => void;
  discardPendingPath?: string | null;
}

const INITIAL_ROWS = 24;

type DiscardScope = { projectId: string; workspacePath: string | null; resolvedPath: string };
type DiscardTarget = DiscardScope & Pick<GitFileChangeVm, 'path' | 'oldPath' | 'kind'> & { tone: ChangeGroup['tone'] };

function ChangeList({ groups, scope }: { groups: ChangeGroup[]; scope: DiscardScope }) {
  const [target, setTarget] = useState<DiscardTarget | null>(null);
  const owner = target && target.projectId === scope.projectId
    && sameWorkspacePath(target.workspacePath, scope.workspacePath)
    && sameWorkspacePath(target.resolvedPath, scope.resolvedPath)
    ? groups.find(group => group.tone === target.tone && !group.disabled && group.onDiscard)
    : undefined;
  const candidates = owner?.changes;
  const changeToDiscard = useMemo(() => target && candidates?.find(row => row.path === target.path && row.oldPath === target.oldPath && row.kind === target.kind && !row.submodule), [target, candidates]);
  useEffect(() => { if (target && !changeToDiscard) setTarget(null); }, [target, changeToDiscard]);
  const visible = groups.filter(group => group.changes.length);
  const total = visible.reduce((sum, group) => sum + 1 + group.changes.length, 0);
  const locate = (index: number) => {
    for (const group of visible) {
      if (index <= group.changes.length) return { group, change: group.changes[index - 1] };
      index -= group.changes.length + 1;
    }
  };
  const key = (index: number) => {
    const item = locate(index);
    return item ? `${item.group.tone}:${item.change?.path ?? ''}` : index;
  };
  const render = (index: number) => {
    const item = locate(index);
    if (!item) return null;
    const { group, change } = item;
    return change ? <ChangeRow group={group} change={change} requestDiscard={() => setTarget({
      ...scope, tone: group.tone, kind: change.kind, path: change.path, oldPath: change.oldPath,
    })} /> : (
      <div data-source-control-group={group.tone} className="flex h-9 items-center gap-2 px-3 text-ui-caption font-medium uppercase tracking-wide text-muted-foreground">
        <span>{group.title}</span><span className="tabular-nums">{group.changes.length}</span>
      </div>
    );
  };
  return <TooltipProvider>
    <div className="min-h-0 flex-1" data-source-control-window="true">
      <Virtuoso totalCount={total} initialItemCount={Math.min(total, INITIAL_ROWS)} defaultItemHeight={36}
        computeItemKey={key} itemContent={render} className="gold-themed-scrollbar" />
    </div>
    {/* Pin revision reads to the displayed root, even when the main route is null. */}
    {target && owner && changeToDiscard && <DiscardConfirmation
      key={target.path} projectId={target.projectId} workspacePath={target.resolvedPath} change={changeToDiscard}
      onCancel={() => setTarget(null)} onDiscard={revision => owner.onDiscard?.(changeToDiscard, revision)} />}
  </TooltipProvider>;
}

function ChangeRow({ group, change, requestDiscard }: { group: ChangeGroup; change: GitFileChangeVm; requestDiscard: () => void }) {
  const { onOpen, actionLabel, actionIcon, pendingPath, disabled, onAction, onDiscard, discardPendingPath } = group;
  const { t } = useTranslation();
  const actionPending = pendingPath === change.path;
  const row = (
    <SourceControlDiffFileRow
      path={change.path}
      oldPath={change.oldPath}
      kind={change.kind}
      addedLines={change.addedLines}
      deletedLines={change.deletedLines}
      onClick={() => onOpen(change)}
      trailing={discardPendingPath === change.path ? (
        <span className="flex size-6 shrink-0 items-center justify-center" data-source-control-row-progress="true">
          <LoaderCircle className="size-3 animate-spin" aria-label={t('sourceControl.discarding')} />
        </span>
      ) : onAction && (!disabled || actionPending) ? (
        <Tooltip>
          <TooltipTrigger asChild>
            <Button type="button" size="icon-xs" variant="ghost" className={cn('opacity-0 group-hover:opacity-100 focus-visible:opacity-100', actionPending && 'opacity-100 disabled:opacity-100')} disabled={disabled} aria-busy={actionPending} aria-label={`${actionLabel}: ${change.path}`} onClick={() => onAction(change)}>
              {actionPending ? <LoaderCircle className="size-3 animate-spin" /> : actionIcon}
            </Button>
          </TooltipTrigger>
          <TooltipContent>{actionLabel}</TooltipContent>
        </Tooltip>
      ) : null}
    />
  );
  return onDiscard ? <SourceControlDiscardMenu change={change} disabled={Boolean(disabled)} pending={discardPendingPath === change.path} onDiscard={requestDiscard}>{row}</SourceControlDiscardMenu> : row;
}

function PanelState({ icon, text, description, action }: { icon?: ReactNode; text: string; description?: string; action?: ReactNode }) {
  return <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-3 px-6 text-center text-sm text-muted-foreground"><span className="flex items-center gap-2 font-medium text-foreground">{icon}{text}</span>{description ? <p className="max-w-sm text-xs leading-relaxed">{description}</p> : null}{action}</div>;
}

function formatCommitTime(timestamp: string) {
  const date = new Date(timestamp);
  return Number.isNaN(date.getTime()) ? timestamp : date.toLocaleString([], { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });
}
