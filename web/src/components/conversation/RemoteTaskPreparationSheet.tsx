import { useCallback, useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Loader2 } from 'lucide-react';
import { getConversationWorkspaces, previewRemoteQueuedTask } from '@/api';
import { Button } from '@/components/ui/button';
import { Label } from '@/components/ui/label';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Sheet, SheetContent, SheetFooter, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import { Textarea } from '@/components/ui/textarea';
import type {
  ConversationWorkspaceVm, RemoteBoardTaskVm, RemoteQueueLocator, RemoteQueuePreviewVm, RemoteTaskGroupVm,
} from '@/types';
import { checkBoardScope, useTaskRead, type AccessLost, type ReadState } from './remoteTaskReads';

interface PreparationProps {
  locator: RemoteQueueLocator;
  group: RemoteTaskGroupVm;
  task: RemoteBoardTaskVm;
  onClose: () => void;
  onAccessLost?: AccessLost;
}

export function RemoteTaskPreparationSheet(props: PreparationProps) {
  const { locator, task } = props;
  if (task.status !== 'queued' || task.remoteTaskId !== locator.remoteTaskId) return null;
  return <PreparationSession key={JSON.stringify([locator.bindingGeneration, locator.workspaceId, locator.runtimeId, locator.registrationId, locator.remoteTaskId])} {...props} />;
}

function PreparationSession({ locator, group, task, onClose, onAccessLost }: PreparationProps) {
  const { t } = useTranslation();
  const { state: preview, load: readPreview } = useTaskRead<RemoteQueuePreviewVm>(onAccessLost);
  const { state: projects, load: readProjects } = useTaskRead<ConversationWorkspaceVm[]>();
  const opener = useRef<HTMLElement | null>(null);
  const { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId } = locator;
  const loadPreview = useCallback(() => readPreview('preview', async () => {
    const target = { workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId };
    const result = await previewRemoteQueuedTask(target);
    checkBoardScope(target, result);
    if (result.runtimeId !== runtimeId || result.registrationId !== registrationId) throw { code: 'multica.runtime-offline' };
    if (result.remoteTaskId !== remoteTaskId) throw new Error('Unexpected preview target');
    return result;
  }), [workspaceId, bindingGeneration, runtimeId, registrationId, remoteTaskId, readPreview]);
  const loadProjects = useCallback(() => readProjects('projects', getConversationWorkspaces), [readProjects]);
  useEffect(() => { void loadPreview(); void loadProjects(); }, [loadPreview, loadProjects]);

  return (
    <Sheet open onOpenChange={open => { if (!open) onClose(); }}>
      <SheetContent
        data-testid="remote-queue-sheet" aria-describedby={undefined} closeLabel={t('common.close')}
        resizeStorageKey="remote-task-preparation" minSize={320} defaultSize={560} maxSize={960}
        className="min-h-0 min-w-0 gap-0 overflow-hidden"
        onOpenAutoFocus={() => { opener.current = document.activeElement instanceof HTMLElement ? document.activeElement : null; }}
        onCloseAutoFocus={event => {
          if (opener.current?.isConnected) {
            event.preventDefault();
            opener.current.focus({ preventScroll: true });
          }
        }}
      >
        <SheetHeader className="shrink-0 pr-12">
          <SheetTitle className="[overflow-wrap:anywhere]">{t('remote.queue.preview')}</SheetTitle>
        </SheetHeader>
        <div className="min-h-0 min-w-0 flex-1 space-y-5 overflow-x-hidden overflow-y-auto px-4 pb-4 text-sm [overflow-wrap:anywhere]">
          <div className="space-y-1">
            <h3 className="font-medium"><span className="mr-2 break-all text-xs text-muted-foreground">{group.issueKey ?? group.issueId}</span>{group.issueTitle}</h3>
            <p>{task.nodeName}</p>
            <p className="flex flex-wrap gap-x-3 text-xs text-muted-foreground">
              <span>{t('remote.queue.round', { round: task.round })}</span><span>{task.agentName}</span>
            </p>
          </div>
          {preview?.value ? <>
            <PreviewText value={preview.value} />
            <Preparation projects={projects} retry={loadProjects} />
          </> : preview?.status === 'unavailable' ? <p role="status">{t('remote.queue.unavailable')}</p>
            : preview?.status === 'error' ? <ReadError text={t('remote.queue.previewFailed')} retry={loadPreview} />
            : <p role="status" className="flex items-center gap-2 text-muted-foreground"><Loader2 className="size-4 animate-spin" />{t('remote.queue.loadingPreview')}</p>}
        </div>
        {preview?.value && (
          <SheetFooter className="shrink-0 flex-row flex-wrap items-center justify-end border-t border-border/60">
            <p id="remote-queue-unavailable" className="min-w-0 flex-auto text-xs text-muted-foreground [overflow-wrap:anywhere]">{t('remote.queue.executionUnavailable')}</p>
            <Button type="button" disabled data-testid="remote-queue-start" aria-describedby="remote-queue-unavailable">{t('remote.queue.start')}</Button>
          </SheetFooter>
        )}
      </SheetContent>
    </Sheet>
  );
}

function ReadError({ text, retry }: { text: string; retry: () => void }) {
  const { t } = useTranslation();
  return <div className="flex flex-wrap items-center gap-2">
    <p role="alert" className="text-sm text-destructive">{text}</p>
    <Button type="button" variant="outline" size="sm" onClick={retry}>{t('common.retry')}</Button>
  </div>;
}

function PreviewText({ value }: { value: RemoteQueuePreviewVm }) {
  const { t } = useTranslation();
  return <dl className="space-y-4">
    <div><dt className="mb-1 font-medium">{t('remote.queue.goal')}</dt><dd className="whitespace-pre-wrap">{value.goal}</dd></div>
    {(['materials', 'requirements'] as const).map(field => value[field].length > 0 && (
      <div key={field}>
        <dt className="mb-1 font-medium">{t(`remote.queue.${field}`)}</dt>
        <dd><ul className="list-disc space-y-1 pl-5">{value[field].map((line, index) => (
          <li key={index} className="whitespace-pre-wrap">{line}</li>
        ))}</ul></dd>
      </div>
    ))}
    {value.feedback && <div><dt className="mb-1 font-medium">{t('remote.queue.feedback')}</dt><dd className="whitespace-pre-wrap">{value.feedback}</dd></div>}
  </dl>;
}

function Preparation({ projects, retry }: { projects?: ReadState<ConversationWorkspaceVm[]>; retry: () => void }) {
  const { t } = useTranslation();
  const [projectId, setProjectId] = useState('');
  const [mode, setMode] = useState('direct');
  return <div className="space-y-4 border-t border-border/60 pt-4">
    <div className="space-y-2">
      <Label htmlFor="remote-queue-project">{t('remote.queue.project')}</Label>
      {!projects || projects.status === 'loading' ? <span role="status" aria-label={t('remote.queue.project')}><Loader2 className="size-4 animate-spin text-muted-foreground" /></span>
        : !projects.value ? <ReadError text={t('remote.queue.projectsFailed')} retry={retry} />
        : !projects.value.length ? <p className="text-muted-foreground" role="status">{t('remote.queue.noProjects')}</p>
        : <Select value={projectId} onValueChange={setProjectId}>
          <SelectTrigger id="remote-queue-project" data-testid="remote-queue-project" className="w-full min-w-0 [&_small]:hidden">
            <SelectValue placeholder={t('remote.queue.chooseProject')} />
          </SelectTrigger>
          <SelectContent className="w-(--radix-select-trigger-width)">
            {projects.value.map(project => (
              <SelectItem key={project.projectId} value={project.projectId} textValue={project.name}>
                <span className="flex min-w-0 flex-col [overflow-wrap:anywhere]">
                  <span className="overflow-hidden text-ellipsis">{project.name}</span>
                  <small className="break-all text-xs text-muted-foreground">{project.workspacePath}</small>
                </span>
              </SelectItem>
            ))}
          </SelectContent>
        </Select>}
    </div>
    <div className="space-y-2">
      <Label htmlFor="remote-queue-mode">{t('remote.queue.mode')}</Label>
      <Select value={mode} onValueChange={setMode}>
        <SelectTrigger id="remote-queue-mode" data-testid="remote-queue-mode" className="w-full"><SelectValue /></SelectTrigger>
        <SelectContent>
          <SelectItem value="direct">{t('remote.queue.direct')}</SelectItem>
          <SelectItem value="workflow">{t('remote.queue.workflow')}</SelectItem>
        </SelectContent>
      </Select>
    </div>
    <div className="space-y-2">
      <Label htmlFor="remote-queue-supplement">{t('remote.queue.supplement')}</Label>
      <Textarea id="remote-queue-supplement" data-testid="remote-queue-supplement" className="resize-y" maxLength={500}
        placeholder={t('remote.queue.supplementPlaceholder')} />
    </div>
  </div>;
}
