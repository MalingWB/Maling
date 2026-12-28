import { useCallback, useEffect, useRef } from 'react';
import { useTranslation } from 'react-i18next';
import { Loader2 } from 'lucide-react';
import { previewRemoteQueuedTask } from '@/api';
import { Button } from '@/components/ui/button';
import { Sheet, SheetContent, SheetFooter, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import type {
  RemoteBoardTaskVm, RemoteOutputFieldVm, RemoteQueueExecution, RemoteQueueLocator, RemoteQueuePreviewVm, RemoteTaskGroupVm,
} from '@/types';
import { remoteIssueTitle, remoteTaskName } from './remoteTaskDraft';
import { checkBoardScope, useTaskRead, type AccessLost } from './remoteTaskReads';

interface PreviewProps {
  locator: RemoteQueueLocator;
  group: RemoteTaskGroupVm;
  task: RemoteBoardTaskVm;
  onClose: () => void;
  onAccessLost?: AccessLost;
  intent: 'preview' | 'execute';
  gate: RemoteQueueExecution;
  onExecute: (preview: RemoteQueuePreviewVm) => void;
}

/** One scoped read for preview or execution. Only the composer can actually claim the task. */
export function RemoteTaskPreviewSheet({ locator, group, task, intent, gate, onClose, onAccessLost, onExecute }: PreviewProps) {
  const { t } = useTranslation();
  const { state: preview, load: readPreview } = useTaskRead<RemoteQueuePreviewVm>(onAccessLost);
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
  useEffect(() => { void loadPreview(); }, [loadPreview]);

  const value = preview?.status === 'ready' ? preview.value : undefined;
  const execution = gate !== 'ready' ? gate : value?.execution;
  const handedOff = useRef(false);
  const handOff = useCallback(() => {
    if (!value || execution !== 'ready' || handedOff.current) return;
    handedOff.current = true;
    onExecute(value);
  }, [value, execution, onExecute]);
  useEffect(() => { if (intent === 'execute') handOff(); }, [intent, handOff]);
  // While checking an execution the row, not a drawer, owns the spinner. An explicit preview
  // or a refused read uses the same result, with a retry in place rather than a second request.
  if (intent === 'execute' && (!preview || preview.status === 'loading' || execution === 'ready')) return null;
  return (
    <Sheet open onOpenChange={open => { if (!open) onClose(); }}>
      <SheetContent
        data-testid="remote-queue-sheet" aria-describedby={undefined} closeLabel={t('common.close')}
        resizeStorageKey="remote-task-preparation" minSize={320} defaultSize={560} maxSize={960}
        className="min-h-0 min-w-0 gap-0 overflow-hidden"
        onOpenAutoFocus={() => {
          if (!opener.current || !opener.current.isConnected) {
            opener.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
          }
        }}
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
            <h3 className="font-medium">{group.issueKey && <span className="mr-2 break-all text-xs text-muted-foreground">{group.issueKey}</span>}{remoteIssueTitle(group)}</h3>
            <p>{remoteTaskName(t, task, remoteIssueTitle(group))}</p>
            <p className="flex flex-wrap gap-x-3 text-xs text-muted-foreground">
              {task.round > 0 && <span>{t('remote.queue.round', { round: task.round })}</span>}
              <span>{task.agentName}</span>
            </p>
          </div>
          {value ? <>
            <PreviewText value={value} />
            {execution && execution !== 'ready' && <p role="status" data-testid="remote-queue-unavailable"
              className="text-sm text-muted-foreground [overflow-wrap:anywhere]">{t(`remote.queue.execution.${execution}`)}</p>}
          </> : preview?.status === 'unavailable' ? <ReadError text={t('remote.queue.unavailable')} retry={loadPreview} />
            : preview?.status === 'error' ? <ReadError text={t('remote.queue.previewFailed')} retry={loadPreview} />
            : <p role="status" className="flex items-center gap-2 text-muted-foreground"><Loader2 className="size-4 animate-spin" />{t('remote.queue.loadingPreview')}</p>}
        </div>
        {value && execution === 'ready' && (
          <SheetFooter className="shrink-0 border-t border-border/60">
            <Button type="button" data-testid="remote-queue-execute" className="ml-auto" onClick={handOff}>
              {t('remote.board.execute')}
            </Button>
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
    <div data-testid="remote-queue-content">
      <dt className="mb-1 font-medium">{t('remote.queue.content')}</dt>
      <dd className="whitespace-pre-wrap [overflow-wrap:anywhere]">{value.content}</dd>
    </div>
    {value.handoff && <div data-testid="remote-queue-handoff">
      <dt className="mb-1 font-medium">{t('remote.queue.feedback')}</dt>
      <dd className="whitespace-pre-wrap [overflow-wrap:anywhere]">{value.handoff}</dd>
    </div>}
    {value.materials.length > 0 && <div>
      <dt className="mb-1 font-medium">{t('remote.queue.materials')}</dt>
      <dd><ul className="list-disc space-y-1 pl-5">{value.materials.map((line, index) => (
        <li key={index} className="whitespace-pre-wrap">{line}</li>
      ))}</ul></dd>
    </div>}
    {value.outputFields.length > 0 && <div data-testid="remote-queue-output-fields">
      <dt className="mb-1 font-medium">{t('remote.queue.requirements')}</dt>
      <dd><ul className="space-y-1 pl-5 list-disc">{value.outputFields.map(OutputField)}</ul></dd>
    </div>}
  </dl>;
}

function OutputField(field: RemoteOutputFieldVm) {
  return <li key={field.key} className="whitespace-pre-wrap">{field.name || field.key}{field.required && ' *'}
    <span className="text-xs text-muted-foreground"> · {field.kind}</span>
  </li>;
}
