import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Loader2 } from 'lucide-react';
import {
  getAgentRegistry, getConversationWorkspaces, getWorkflowTemplates, previewRemoteQueuedTask, startRemoteQueuedTask,
} from '@/api';
import { displayAppError } from '@/i18n';
import { Button } from '@/components/ui/button';
import { Label } from '@/components/ui/label';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Sheet, SheetContent, SheetFooter, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import { Textarea } from '@/components/ui/textarea';
import type {
  AgentRegistryVm, ConversationWorkspaceVm, RemoteBoardTaskVm, RemoteQueueLocator, RemoteQueuePreviewVm,
  RemoteTaskGroupVm, StartRemoteTaskRequest, StartRemoteTaskVm, WorkflowTemplateStore,
} from '@/types';
import { RemoteDeliveryReviewSheet } from './RemoteDeliveryReviewSheet';
import { RemoteDeliverySupplementSheet } from './RemoteDeliverySupplementSheet';
import { RemoteDeliveryEditSheet } from './RemoteDeliveryEditSheet';
import { checkBoardScope, readFailure, useTaskRead, type AccessLost, type ReadState } from './remoteTaskReads';

type ExecutionMode = 'direct' | 'workflow';

interface PreparationProps {
  locator: RemoteQueueLocator;
  group: RemoteTaskGroupVm;
  task: RemoteBoardTaskVm;
  onClose: () => void;
  onAccessLost?: AccessLost;
  onStarted?: () => void;
}

export function RemoteTaskPreparationSheet(props: PreparationProps) {
  const { locator, task } = props;
  if (task.status !== 'queued' || task.remoteTaskId !== locator.remoteTaskId) return null;
  return <PreparationSession key={JSON.stringify([locator.bindingGeneration, locator.workspaceId, locator.runtimeId, locator.registrationId, locator.remoteTaskId])} {...props} />;
}

function PreparationSession({ locator, group, task, onClose, onAccessLost, onStarted }: PreparationProps) {
  const { t } = useTranslation();
  const { state: preview, load: readPreview } = useTaskRead<RemoteQueuePreviewVm>(onAccessLost);
  const { state: projects, load: readProjects } = useTaskRead<ConversationWorkspaceVm[]>();
  const { state: agents, load: readAgents } = useTaskRead<AgentRegistryVm>(onAccessLost);
  const { state: templates, load: readTemplates } = useTaskRead<WorkflowTemplateStore>(onAccessLost);
  const opener = useRef<HTMLElement | null>(null);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const savedScroll = useRef(0);
  const restoreScroll = useRef(false);
  const startingRef = useRef(false);
  const mountedRef = useRef(true);
  const [projectId, setProjectId] = useState('');
  const [mode, setMode] = useState<ExecutionMode>('direct');
  const [agentType, setAgentType] = useState('');
  const [templateId, setTemplateId] = useState('');
  const [supplement, setSupplement] = useState('');
  const [starting, setStarting] = useState(false);
  const [result, setResult] = useState<StartRemoteTaskVm | null>(null);
  const [sheetMode, setSheetMode] = useState<'review' | 'supplement' | 'edit' | null>(null);
  const [staleDelivery, setStaleDelivery] = useState(false);
  const [startFailure, setStartFailure] = useState<{ error: unknown } | null>(null);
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
  const loadAgents = useCallback(() => readAgents('agents', getAgentRegistry), [readAgents]);
  const loadTemplates = useCallback(() => readTemplates('templates', getWorkflowTemplates), [readTemplates]);
  useEffect(() => { void loadPreview(); void loadProjects(); }, [loadPreview, loadProjects]);
  useEffect(() => {
    mountedRef.current = true;
    return () => { mountedRef.current = false; };
  }, []);

  const previewValue = preview?.status === 'ready' ? preview.value : undefined;
  useEffect(() => {
    if (!previewValue) return;
    if (mode === 'direct' && !agents) void loadAgents();
    else if (mode === 'workflow' && !templates) void loadTemplates();
  }, [previewValue, mode, agents, templates, loadAgents, loadTemplates]);
  useLayoutEffect(() => {
    if (sheetMode !== null || !restoreScroll.current) return;
    restoreScroll.current = false;
    if (scrollRef.current) scrollRef.current.scrollTop = savedScroll.current;
  }, [sheetMode]);

  const canExecute = !!previewValue?.canExecute;
  const required = mode === 'direct' ? agentType : templateId;
  const locked = starting || result !== null;
  const startDisabled = !previewValue || starting || result !== null || !previewValue.canExecute || !projectId || !required;

  async function start() {
    if (!previewValue || startingRef.current || result || !previewValue.canExecute || !projectId || !required) return;
    startingRef.current = true;
    setStarting(true);
    setStartFailure(null);
    const request: StartRemoteTaskRequest = {
      locator: {
        workspaceId: previewValue.workspaceId,
        bindingGeneration: previewValue.bindingGeneration,
        runtimeId: previewValue.runtimeId,
        registrationId: previewValue.registrationId,
        remoteTaskId: previewValue.remoteTaskId,
      },
      projectId,
      mode,
      content: previewValue.content,
      supplement,
      ...(mode === 'direct' ? { agentType } : { workflowTemplateId: templateId }),
    };
    try {
      const next = await startRemoteQueuedTask(request);
      startingRef.current = false;
      if (!mountedRef.current) return;
      setResult(next);
      setStaleDelivery(false);
      setStarting(false);
      onStarted?.();
    } catch (error) {
      startingRef.current = false;
      if (!mountedRef.current) return;
      setStarting(false);
      readFailure(error, onAccessLost);
      setStartFailure({ error });
    }
  }

  const openSheet = (mode: 'review' | 'supplement' | 'edit') => {
    savedScroll.current = scrollRef.current?.scrollTop ?? 0;
    restoreScroll.current = true;
    setSheetMode(mode);
  };
  const markDeliveryStale = () => {
    setSheetMode(null);
    setStaleDelivery(true);
    onStarted?.();
  };

  if (sheetMode === 'review' && result?.delivery) {
    return <RemoteDeliveryReviewSheet
      locator={locator}
      revision={result.delivery.revision}
      onClose={() => setSheetMode(null)}
      onStale={markDeliveryStale}
      onSubmitted={delivery => {
        setResult(previous => previous ? { ...previous, delivery } : previous);
        onStarted?.();
      }}
      onAccessLost={onAccessLost}
    />;
  }
  if (sheetMode === 'supplement' && result?.delivery) {
    return <RemoteDeliverySupplementSheet
      locator={locator}
      revision={result.delivery.revision}
      onClose={() => setSheetMode(null)}
      onStale={markDeliveryStale}
      onSaved={delivery => {
        setResult(previous => previous ? { ...previous, delivery } : previous);
        onStarted?.();
      }}
      onAccessLost={onAccessLost}
    />;
  }
  if (sheetMode === 'edit' && result?.delivery) {
    return <RemoteDeliveryEditSheet
      locator={locator}
      revision={result.delivery.revision}
      editGeneration={result.delivery.editGeneration}
      onClose={() => setSheetMode(null)}
      onStale={markDeliveryStale}
      onSaved={delivery => {
        setResult(previous => previous ? { ...previous, delivery } : previous);
        onStarted?.();
      }}
      onAccessLost={onAccessLost}
    />;
  }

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
        <div ref={scrollRef} className="min-h-0 min-w-0 flex-1 space-y-5 overflow-x-hidden overflow-y-auto px-4 pb-4 text-sm [overflow-wrap:anywhere]">
          <div className="space-y-1">
            <h3 className="font-medium"><span className="mr-2 break-all text-xs text-muted-foreground">{group.issueKey ?? group.issueId}</span>{group.issueTitle}</h3>
            <p>{task.nodeName}</p>
            <p className="flex flex-wrap gap-x-3 text-xs text-muted-foreground">
              {task.round > 0 && <span>{t('remote.queue.round', { round: task.round })}</span>}
              <span>{task.agentName}</span>
            </p>
          </div>
          {preview?.value ? <>
            <PreviewText value={preview.value} />
            <Preparation
              projects={projects} retryProjects={loadProjects}
              agents={agents} retryAgents={loadAgents}
              templates={templates} retryTemplates={loadTemplates}
              projectId={projectId} onProjectChange={setProjectId}
              mode={mode} onModeChange={setMode}
              agentType={agentType} onAgentChange={setAgentType}
              templateId={templateId} onTemplateChange={setTemplateId}
              locked={locked} supplement={supplement} onSupplementChange={setSupplement}
            />
            {result && <ResultView result={result} stale={staleDelivery}
              onReview={() => openSheet('review')} onSupplement={() => openSheet('supplement')}
              onEdit={() => openSheet('edit')} />}
          </> : preview?.status === 'unavailable' ? <p role="status">{t('remote.queue.unavailable')}</p>
            : preview?.status === 'error' ? <ReadError text={t('remote.queue.previewFailed')} retry={loadPreview} />
            : <p role="status" className="flex items-center gap-2 text-muted-foreground"><Loader2 className="size-4 animate-spin" />{t('remote.queue.loadingPreview')}</p>}
        </div>
        {preview?.value && (
          <SheetFooter className="shrink-0 border-t border-border/60">
            {startFailure !== null && (
              <p role="alert" data-testid="remote-queue-error" className="min-w-0 text-sm text-destructive [overflow-wrap:anywhere]">
                {t('remote.queue.startFailed')} {displayAppError(t, startFailure.error)}
              </p>
            )}
            <div className="flex flex-wrap items-center justify-end gap-2">
              {!canExecute && (
                <p id="remote-queue-unavailable" className="min-w-0 flex-auto text-xs text-muted-foreground [overflow-wrap:anywhere]">
                  {t('remote.queue.executionUnavailable')}
                </p>
              )}
              <Button type="button" data-testid="remote-queue-start" disabled={startDisabled}
                aria-describedby={!canExecute ? 'remote-queue-unavailable' : undefined}
                onClick={() => void start()}>
                {starting ? <><Loader2 className="animate-spin" />{t('remote.queue.starting')}</> : t('remote.queue.start')}
              </Button>
            </div>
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

interface PreparationFormProps {
  projects?: ReadState<ConversationWorkspaceVm[]>;
  retryProjects: () => void;
  agents?: ReadState<AgentRegistryVm>;
  retryAgents: () => void;
  templates?: ReadState<WorkflowTemplateStore>;
  retryTemplates: () => void;
  projectId: string;
  onProjectChange: (projectId: string) => void;
  mode: ExecutionMode;
  onModeChange: (mode: ExecutionMode) => void;
  agentType: string;
  onAgentChange: (agentType: string) => void;
  templateId: string;
  onTemplateChange: (templateId: string) => void;
  locked: boolean;
  supplement: string;
  onSupplementChange: (value: string) => void;
}

function Preparation({
  projects, retryProjects, agents, retryAgents, templates, retryTemplates,
  projectId, onProjectChange, mode, onModeChange, agentType, onAgentChange,
  templateId, onTemplateChange, locked, supplement, onSupplementChange,
}: PreparationFormProps) {
  const { t } = useTranslation();
  return <div className="space-y-4 border-t border-border/60 pt-4">
    <div className="space-y-2">
      <Label htmlFor="remote-queue-project">{t('remote.queue.project')}</Label>
      {!projects || projects.status === 'loading' ? <span role="status" aria-label={t('remote.queue.project')}><Loader2 className="size-4 animate-spin text-muted-foreground" /></span>
        : !projects.value ? <ReadError text={t('remote.queue.projectsFailed')} retry={retryProjects} />
        : !projects.value.length ? <p className="text-muted-foreground" role="status">{t('remote.queue.noProjects')}</p>
        : <Select value={projectId} onValueChange={onProjectChange} disabled={locked}>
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
      <Select value={mode} onValueChange={value => onModeChange(value as ExecutionMode)} disabled={locked}>
        <SelectTrigger id="remote-queue-mode" data-testid="remote-queue-mode" className="w-full"><SelectValue /></SelectTrigger>
        <SelectContent>
          <SelectItem value="direct">{t('remote.queue.direct')}</SelectItem>
          <SelectItem value="workflow">{t('remote.queue.workflow')}</SelectItem>
        </SelectContent>
      </Select>
    </div>
    {mode === 'direct' ? <AgentField agents={agents} retry={retryAgents} value={agentType}
        onChange={onAgentChange} locked={locked} />
      : <TemplateField templates={templates} retry={retryTemplates} value={templateId}
        onChange={onTemplateChange} locked={locked} />}
    <div className="space-y-2">
      <Label htmlFor="remote-queue-supplement">{t('remote.queue.supplement')}</Label>
      <Textarea id="remote-queue-supplement" data-testid="remote-queue-supplement"
        className="resize-y" maxLength={500} disabled={locked}
        value={supplement} onChange={event => onSupplementChange(event.target.value)}
        placeholder={t('remote.queue.supplementPlaceholder')} />
    </div>
  </div>;
}

function AgentField({ agents, retry, value, onChange, locked }: {
  agents?: ReadState<AgentRegistryVm>;
  retry: () => void;
  value: string;
  onChange: (value: string) => void;
  locked: boolean;
}) {
  const { t } = useTranslation();
  return <div className="space-y-2">
    <Label htmlFor="remote-queue-agent">{t('remote.queue.agent')}</Label>
    {!agents || agents.status === 'loading' ? <span role="status" aria-label={t('remote.queue.agent')}><Loader2 className="size-4 animate-spin text-muted-foreground" /></span>
      : !agents.value ? <ReadError text={t('remote.queue.agentsFailed')} retry={retry} />
      : !agents.value.agents.length ? <p className="text-muted-foreground" role="status">{t('remote.queue.noAgents')}</p>
      : <Select value={value} onValueChange={onChange} disabled={locked}>
        <SelectTrigger id="remote-queue-agent" data-testid="remote-queue-agent" className="w-full min-w-0">
          <SelectValue placeholder={t('remote.queue.chooseAgent')} />
        </SelectTrigger>
        <SelectContent className="w-(--radix-select-trigger-width)">
          {agents.value.agents.map(agent => {
            const label = agent.displayName || agent.agentType;
            return <SelectItem key={agent.agentType} value={agent.agentType} textValue={label}>
              <span className="min-w-0 [overflow-wrap:anywhere]">{label}</span>
            </SelectItem>;
          })}
        </SelectContent>
      </Select>}
  </div>;
}

function TemplateField({ templates, retry, value, onChange, locked }: {
  templates?: ReadState<WorkflowTemplateStore>;
  retry: () => void;
  value: string;
  onChange: (value: string) => void;
  locked: boolean;
}) {
  const { t } = useTranslation();
  return <div className="space-y-2">
    <Label htmlFor="remote-queue-template">{t('remote.queue.template')}</Label>
    {!templates || templates.status === 'loading' ? <span role="status" aria-label={t('remote.queue.template')}><Loader2 className="size-4 animate-spin text-muted-foreground" /></span>
      : !templates.value ? <ReadError text={t('remote.queue.templatesFailed')} retry={retry} />
      : !templates.value.templates.length ? <p className="text-muted-foreground" role="status">{t('remote.queue.noTemplates')}</p>
      : <Select value={value} onValueChange={onChange} disabled={locked}>
        <SelectTrigger id="remote-queue-template" data-testid="remote-queue-template" className="w-full min-w-0">
          <SelectValue placeholder={t('remote.queue.chooseTemplate')} />
        </SelectTrigger>
        <SelectContent className="w-(--radix-select-trigger-width)">
          {templates.value.templates.map(template => (
            <SelectItem key={template.id} value={template.id} textValue={template.name}>
              <span className="min-w-0 [overflow-wrap:anywhere]">{template.name}</span>
            </SelectItem>
          ))}
        </SelectContent>
      </Select>}
  </div>;
}

function ResultView({ result, stale, onReview, onSupplement, onEdit }: {
  result: StartRemoteTaskVm;
  stale: boolean;
  onReview: () => void;
  onSupplement: () => void;
  onEdit: () => void;
}) {
  const { t } = useTranslation();
  const runText = result.runOutcome === 'success' ? t('remote.queue.resultSuccess')
    : result.runStatus === 'paused' ? t('remote.queue.resultPaused')
    : t('remote.queue.resultFailure');
  const submissionText = result.delivery?.submission
    ? result.delivery.submission.state === 'accepted' ? t('remote.queue.resultAccepted')
      : result.delivery.submission.state === 'unknown' ? t('remote.queue.resultUnknown')
      : result.delivery.submission.state === 'rejected' ? t('remote.queue.resultRejected')
      : t('remote.queue.resultPending')
    : null;
  const deliveryText = submissionText
    ?? (result.delivery?.missingResult ? t('remote.queue.resultMissing')
      : result.delivery?.conclusion ? t('remote.queue.resultDraft')
      : t('remote.queue.resultNoDraft'));
  const missingResult = result.delivery?.missingResult === true;
  const canSupplement = !stale && !!(result.delivery && !result.delivery.submission && missingResult);
  const canReview = !stale && !!(result.delivery && !result.delivery.submission && !missingResult
    && result.delivery.conclusion);
  const canEdit = !stale && !!(result.delivery && !result.delivery.submission && !missingResult
    && result.delivery.conclusion);
  return <section data-testid="remote-queue-result" className="space-y-2 border-t border-border/60 pt-4">
    <h3 className="font-medium">{t('remote.queue.resultTitle')}</h3>
    <p className="min-w-0 [overflow-wrap:anywhere]">{runText}</p>
    <p className="min-w-0 [overflow-wrap:anywhere]">{deliveryText}</p>
    {stale && <p role="status" data-testid="remote-result-stale" className="min-w-0 text-xs text-muted-foreground [overflow-wrap:anywhere]">
      {t('remote.delivery.staleResult')}
    </p>}
    <div className="flex flex-wrap items-center gap-2">
      {canSupplement && <Button type="button" variant="outline" size="sm" data-testid="remote-result-supplement"
        onClick={onSupplement}>{t('remote.result.supplementAction')}</Button>}
      {canReview && <Button type="button" variant="outline" size="sm" data-testid="remote-result-review-submit"
        onClick={onReview}>{t('remote.result.reviewAction')}</Button>}
      {canEdit && <Button type="button" variant="outline" size="sm" data-testid="remote-result-edit"
        onClick={onEdit}>{t('remote.result.editAction')}</Button>}
    </div>
  </section>;
}
