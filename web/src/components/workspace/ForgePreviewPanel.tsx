import { memo, useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { flushSync } from 'react-dom';
import { useTranslation } from 'react-i18next';
import type { TFunction } from 'i18next';
import { Check, ChevronDown, FlaskConical, Loader2, Pencil, Square, TriangleAlert } from 'lucide-react';
import { forgeConfirmGeneration, forgeRecordAnswers, forgeReviewAnswerDefinition, forgeReviewDependencies, forgeSetGroupFailure, forgeSetStageFailure } from '../../api';
import { ForgeDependencyReview } from './ForgeDependencyReview';
import { useForgePreviewSession, type ForgePreviewSession } from './forge-preview-session';
import { ForgePublicationStatus } from './ForgePublicationStatus';
import { forgeMemberPublications } from '@/lib/forge-publication';
import { Markdown } from '@/components/prompt-kit/markdown';
import { ACP_SESSION_COMPOSER_LAYOUT } from '@/lib/conversation-composer-layout';
import { DependencyCaption } from '@/components/DependencyFields';
import { dependencyReview, type ReviewEdits } from '@/lib/workflow-dependency';
import { GraphView } from '../GraphView';
import type { GraphVm, WorkflowGraphDirectionPreference } from '../../types';
import { WorkflowGraphDirectionProvider } from '@/components/workflow-direction-preference';
import {
  END_NODE,
  LAYER_SPACING,
  LAYOUT_PADDING,
  NEW_ROUND_NODE,
  NODE_HEIGHT,
  TERMINAL_NODE_HEIGHT,
  WORKFLOW_FIT_MAX_ZOOM,
} from '@/components/workflowGraph';
import type { ConversationRunLocator, ForgePreviewWorkspaceResource } from './right-workspace-context';
import type {
  ForgeErrorVm,
  ForgeOnFailureVm,
  ForgeParallelGroupVm,
  ForgeWorkflowVm,
  ForgeAnswerVm,
  ForgeQuestionVm,
  ForgeSpecVm,
  ForgeStageVm,
  ForgeTrialInfo,
  WorkflowTemplateStore,
} from '../../types';
import type { AcpDraftPrefillResult, AcpPromptSubmitResult } from '@/components/acp/ACPChatDialog';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Checkbox } from '@/components/ui/checkbox';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip';
import { displayAppError } from '@/i18n';
import { forgeCommandErrorText, forgeErrorText, forgeRepairText } from '@/lib/forge-errors';
import { createAcpPromptId } from '@/lib/acp-event-normalization';
import { forgeRepairActive } from '@/lib/forge-repair-loop';
import {
  changedForgeStageIds,
  forgeFailureTargets,
  forgeIndexedStages,
  forgeOnFailureContinuesSession,
  forgeOnFailureKind,
  forgeOnFailureTarget,
  forgeOnFailureValue,
  forgeQuestion,
  forgeSpecContentKey,
  type ForgeIndexedStage,
  type ForgeOnFailureKind,
} from '@/lib/forge-spec';
import { cn } from '@/lib/utils';

interface ForgePreviewPanelProps {
  resource: ForgePreviewWorkspaceResource;
  /** 会话宿主注入的回路/存档状态（ConversationRunPage 持有）。缺省时面板自建一份。 */
  session?: ForgePreviewSession | null;
  /// 编译落库后刷新持有方的模板库(工作流模板管理/选择器共用)。仅自建 session 时使用。
  onWorkflowTemplatesChange?: (store: WorkflowTemplateStore) => void;
  /// 试运行任务创建并启动后,由持有方导航到该会话(方案 §5.6)。
  onTrialSessionStarted?: (locator: ConversationRunLocator) => void;
  /// 经当前会话的对话栏发出一条消息：自动修正轮与「采用推荐」共用这条提交路径。缺省时只展示、不发送。仅自建 session 时使用。
  onSubmitPrompt?: (prompt: string, promptId?: string) => Promise<AcpPromptSubmitResult>;
  /// 把一段文字带进对话输入框（不发送）。缺省时阶段卡片上没有「改这一步」。
  onPrefillPrompt?: (text: string) => AcpDraftPrefillResult;
  /// 打开已保存的工作流查看。缺省时完成态里没有「查看工作流」。
  onViewWorkflow?: (templateId: string) => void;
  /// 对话正在回复：会写草稿的操作（改失败策略、采用推荐）等回复结束再做，避免被这一轮的增量覆盖。
  conversationActive?: boolean;
  /// G1 绑定检查:无任何可用 agent 时保存成功后提醒(不阻塞)。
  agentRegistry?: { agents: { diagnostic?: { available: boolean } | null }[] } | null;
}

type AdoptionState = ForgePreviewSession['adoption'];

/** 失败策略的可选项，按常见程度排列。 */
const FAILURE_KINDS: ForgeOnFailureKind[] = ['retry', 'manual-check', 'jump', 'new-round', 'new-round-from', 'end'];

/** In a conversation the page owns the save operation; a standalone preview owns its session. */
function ForgePreviewPanelComponent(props: ForgePreviewPanelProps) {
  return props.session
    ? <ForgePreviewView {...props} session={props.session} />
    : <StandaloneForgePreview key={props.resource.key} {...props} />;
}

function StandaloneForgePreview(props: ForgePreviewPanelProps) {
  const { resource, onSubmitPrompt, onWorkflowTemplatesChange } = props;
  const input = useMemo(() => ({ projectId: resource.projectId, taskId: resource.taskId,
    taskUuid: resource.taskUuid, key: resource.key, submitPrompt: onSubmitPrompt, onWorkflowTemplatesChange,
  }), [resource.projectId, resource.taskId, resource.taskUuid, resource.key, onSubmitPrompt, onWorkflowTemplatesChange]);
  const session = useForgePreviewSession(input, { keyedScope: resource.key, active: true });
  return <ForgePreviewView {...props} session={session} />;
}

function ForgePreviewView({
  resource, session, onTrialSessionStarted, onPrefillPrompt, onViewWorkflow, conversationActive = false, agentRegistry,
}: ForgePreviewPanelProps & { session: ForgePreviewSession }) {
  const { t } = useTranslation();
  const cardIdPrefix = useId();
  const questionSection = useRef<HTMLElement>(null);
  const materialTrigger = useRef<HTMLButtonElement>(null);
  const [materialsOpen, setMaterialsOpen] = useState(false);
  const { spec, needsPreview } = session.snapshotRef.current;
  const loadError = session.loadError != null ? forgeCommandErrorText(t, session.loadError) ?? t('forge.preview.loadFailed') : null;
  const compileResult = session.compileResult;
  const compiledSpecKey = session.compiledSpecKey;
  const busy = session.busy;
  const setBusy = session.setBusy;
  const setActionError = session.setActionError;
  const actionError = Array.isArray(session.actionError) ? session.actionError.map(error => forgeErrorText(t, error, spec ?? null)).join(' ')
    : session.actionError != null ? forgeCommandErrorText(t, session.actionError) ?? displayAppError(t, session.actionError) : null;
  const deltaNotice = session.deltaNotice;
  const setDeltaNotice = session.setDeltaNotice;
  const repair = session.repair;
  const dispatchRepair = session.dispatchRepair;
  const changedStageIds = session.changedStageIds;
  const setChangedStageIds = session.setChangedStageIds;
  const adoption = session.adoption;
  const setAdoption = session.setAdoption;
  const pendingAdoption = session.pendingAdoption;
  const confirmingPrompt = session.confirmingPrompt;
  const snapshotRef = session.snapshotRef;
  // 面板统一使用 session 派生的 submitTurn（受 turnSync 门禁）：不回退到裸
  // onSubmitPrompt，否则收口通知不可用时仍能发出不可观察的修正轮/推荐。
  const submitTurn = session.submitTurn;
  const loadSpec = session.loadSpec;
  const acceptSpec = session.acceptSpec;
  const acceptDefinition = session.acceptDefinition;
  const { copyTarget, setCopyTarget } = session;
  const onStageConflict = session.onStageConflict;
  const [edits, setEdits] = useState<ReviewEdits | null>(null);
  const review = useMemo(() => spec && (spec.dependencyCandidates?.length || spec.dependencyPlan?.length)
    ? dependencyReview(spec, edits) : null, [spec, edits]);
  const reviewBlocked = needsPreview || (!!review && (!review.ready || (spec?.consensus === undefined && review.dirty)));
  const issues = useMemo(() => {
    const stages = new Set(spec?.workflows?.flatMap(w => w.stages.map(s => s.id)));
    const groups = new Map<string, ForgeErrorVm[]>();
    for (const issue of spec?.diagnostics ?? []) {
      const id = issue.context?.stage;
      const key = typeof id === 'string' && stages.has(id) ? id : '';
      const group = groups.get(key);
      if (group) group.push(issue); else groups.set(key, [issue]);
    }
    return groups;
  }, [spec]);
  const pendingReview = useRef(false);
  const answerReviewPending = !!spec?.answeredQuestions?.length && spec.answerReviewRequired !== false;
  const publicationBlocked = reviewBlocked || answerReviewPending || session.bodyLagging;
  /** 反投影草稿没有样例需求（intent 为空）时，试运行前先向用户收集一次样例。 */
  const [sampleTemplateId, setSampleTemplateId] = useState<string | null>(null);
  /** 蓝图与卡片之间联动的选中阶段。 */
  const [focusedStageId, setFocusedStageId] = useState<string | null>(null);
  /** 已经发给对话的「采用推荐」：在草稿更新前保持等待态，避免重复发送。 */

  const turnSync = session.turnSync;
  const shouldListen = turnSync !== 'failed';
  const ownerMounted = session.ownerMounted;
  const onStageChange = useCallback((next: ForgeSpecVm) => {
    if (ownerMounted.current && acceptDefinition(next)) setActionError(null);
  }, [acceptDefinition, ownerMounted, setActionError]);

  const questions = useMemo(() => (spec?.openQuestions ?? []).map(forgeQuestion), [spec]);
  const answered = useMemo(() => spec?.answeredQuestions ?? [], [spec]);
  // 头部/图标的定位请求：每次显式请求只定位一次。草稿未就绪（预览刚打开、
  // 问题清单还没投影）时请求保持待定，就绪后补一次，不随刷新或切回页面重抢焦点。
  const { questionFocusNonce, consumeQuestionFocus } = session;
  useEffect(() => {
    const first = questionSection.current?.querySelector<HTMLElement>('[data-forge-question]');
    if (first && consumeQuestionFocus(questionFocusNonce)) focusReviewSection(first);
  }, [questions, questionFocusNonce, consumeQuestionFocus]);
  const converged = spec !== null && spec !== undefined && spec.consensus === undefined && questions.length === 0;
  /** 逐成员发布状态：后端投影 + 最近一次保存结果的合并（见 lib/forge-publication）。 */
  const memberPublications = useMemo(() => forgeMemberPublications(spec, compileResult), [spec, compileResult]);
  const confirmGeneration = async () => {
    const current = snapshotRef.current.spec;
    if (!current?.consensus?.trim() || !current.revision || current.openQuestions?.length || !submitTurn
      || conversationActive || confirmingPrompt.current || busy || loadError || reviewBlocked || current !== spec) return;
    const id = createAcpPromptId();
    confirmingPrompt.current = id;
    setBusy('confirm');
    setActionError(null);
    setDeltaNotice(null);
    try {
      // A confirmation is only valid for the reviewed revision and this one ACP prompt.
      const confirmed = review
        ? await forgeConfirmGeneration(resource.projectId, resource.taskId, resource.taskUuid, current.revision, id, review.decisions)
        : await forgeConfirmGeneration(resource.projectId, resource.taskId, resource.taskUuid, current.revision, id);
      if (!ownerMounted.current || confirmingPrompt.current !== id) return;
      if (acceptSpec(confirmed)) {
        const result = await submitTurn(t('forge.preview.confirmMessage'), id);
        if (result === 'accepted' || !ownerMounted.current || confirmingPrompt.current !== id) return;
        setActionError(t(result === 'busy' ? 'forge.repair.busy' : 'forge.preview.confirmFailed'));
      }
    } catch (error) {
      if (!ownerMounted.current || confirmingPrompt.current !== id) return;
      setActionError(forgeCommandErrorText(t, error) ?? displayAppError(t, error));
      await loadSpec();
    }
    if (confirmingPrompt.current === id) {
      confirmingPrompt.current = null;
      setBusy(null);
    }
  };

  /** 草稿已收敛，但与上一次保存的内容不同（或还没保存过）。 */
  const fullyPublished = !!spec?.workflows?.length && spec.workflows.every(w => w.id && memberPublications?.[w.id]?.state === 'published');
  const needsSave = converged && !fullyPublished && (spec?.publications !== undefined || compiledSpecKey !== forgeSpecContentKey(spec));
  const firstMemberId = spec?.workflows?.[0]?.id;
  const firstPublished = firstMemberId && fullyPublished ? memberPublications?.[firstMemberId] : undefined;
  const initialTrial = firstPublished?.trial ?? (!needsSave ? compileResult?.trial : undefined);
  const [reconfirmedTrial, setReconfirmedTrial] = useState<{ original: string; current: ForgeTrialInfo } | null>(null);
  const reviewedTrial = initialTrial && reconfirmedTrial?.original === initialTrial.revision ? reconfirmedTrial.current : initialTrial;
  // The host keys this panel by project/task. Within it the form and its request
  // belong to the displayed template, not the revision the user is reviewing.
  const trialTemplateId = converged && !needsSave && !publicationBlocked ? reviewedTrial?.templateId : undefined;
  // A sample form belongs to one template. When the reviewed template changes, drop the
  // half-entered sample; it is not input for the replacement. This never touches a trial
  // request already in flight, which the session owns until it settles.
  useLayoutEffect(() => setSampleTemplateId(null), [trialTemplateId]);
  // A trial this session already started may finish while this panel is unmounted. On return,
  // collect its result so the navigation or the reason is never silently dropped.
  useEffect(() => {
    if (session.trialPending) return;
    const result = session.takeTrialResult();
    if (!result) return;
    if (result.status === 'started') {
      setSampleTemplateId(null);
      onTrialSessionStarted?.(result.locator);
    } else if (result.status === 'stale') {
      if (initialTrial) setReconfirmedTrial({ original: initialTrial.revision, current: result.current });
      setActionError(t('forge.preview.trialChanged'));
    } else setActionError(displayAppError(t, result.error));
    // eslint-disable-next-line react-hooks/exhaustive-deps -- collect once per pending transition
  }, [session.trialPending]);
  const repairActive = forgeRepairActive(repair);
  const repairErrors: ForgeErrorVm[] = 'errors' in repair ? repair.errors : [];
  const repairText = forgeRepairText(t, repair);

  const applyDependencies = async () => {
    if (!spec?.revision || spec !== snapshotRef.current.spec || !review?.ready || !review.dirty || busy || pendingReview.current
      || repairActive || conversationActive || loadError || spec.consensus !== undefined) return;
    pendingReview.current = true;
    setBusy('dependencies');
    setActionError(null);
    try {
      const next = await forgeReviewDependencies(resource.projectId, resource.taskId, resource.taskUuid, spec.revision, review.decisions);
      if (!ownerMounted.current || !acceptSpec(next)) return;
      setEdits(null);
      setChangedStageIds(changedForgeStageIds(spec, next));
      session.setCompileResult(null);
      session.setCompiledSpecKey(null);
      dispatchRepair({ type: 'reset' });
    } catch (error) {
      if (!ownerMounted.current || snapshotRef.current.spec?.revision !== spec.revision) return;
      if ((error as { code?: string } | null)?.code === 'forge/revision-conflict') await onStageConflict(error);
      else setActionError(forgeCommandErrorText(t, error) ?? displayAppError(t, error));
    } finally {
      pendingReview.current = false;
      if (ownerMounted.current) setBusy(null);
    }
  };

  const handleCompile = (copy?: { workflowId: string; name: string }) => {
    if (spec && !publicationBlocked && !conversationActive) return session.save(spec, copy);
  };

  /** 启动试运行。样例需求 = 草稿里的 intent；反投影草稿没有样例时由表单收集。 */
  const startTrial = (review: ForgeTrialInfo, intent: string) => session.startTrial(review, intent);

  /** 试运行入口：草稿有样例需求时一键直达；没有时先收集，空白样例不发起。 */
  const handleStartTrial = () => {
    const review = reviewedTrial;
    if (!spec || !review || busy) return;
    const intent = spec.intent.trim();
    if (intent) void startTrial(review, intent);
    else setSampleTemplateId(review.templateId);
  };

  /** 把待澄清项的推荐答案交给对话落实：一条消息说清采用哪几项。 */
  const adoptRecommendations = async (items: ForgeQuestionVm[], resend = false) => {
    if (pendingAdoption.current) return;
    const current = snapshotRef.current.spec;
    const submit = submitTurn;
    if (!submit || !current?.revision) {
      setAdoption({ pending: new Set(), notice: 'unavailable' });
      return;
    }
    const prompt = items.length === 1
      ? t('forge.preview.adoptMessage', { question: items[0].question, recommendation: items[0].recommendation })
      : t('forge.preview.adoptAllMessage', {
        items: items
          .map((item, index) => t('forge.preview.adoptAllItem', { index: index + 1, question: item.question, recommendation: item.recommendation }))
          .join('\n'),
      });
    // 用本次展示的同一个集合拦住重入；收口后到达的旧回执不能清掉新的采用请求。
    const pending = new Set(items.map((item) => item.question));
    const promptId = createAcpPromptId();
    pendingAdoption.current = promptId;
    setAdoption({ pending, notice: null });
    // The decision is a fact of the archive, recorded before the message goes out: the questions
    // resolve from this checkpoint on, whatever the reply does with them.
    try {
      if (!resend) {
        const decided = await forgeRecordAnswers(resource.projectId, resource.taskId, resource.taskUuid,
          current.revision, items.map(item => ({ question: item.question, answer: item.recommendation ?? '' })));
        if (!ownerMounted.current || !acceptSpec(decided)) throw new Error('forge/revision-conflict');
      }
    } catch {
      if (pendingAdoption.current === promptId) {
        pendingAdoption.current = null;
        setAdoption({ pending: new Set(), notice: 'unavailable' });
      }
      return;
    }
    let result: AcpPromptSubmitResult;
    try {
      result = await submit(prompt, promptId);
    } catch {
      result = 'unavailable';
    }
    if (result !== 'accepted' && pendingAdoption.current === promptId) {
      pendingAdoption.current = null;
      setAdoption({ pending: new Set(), notice: result === 'busy' ? 'busy' : 'unavailable' });
    }
  };

  const confirmAnswers = async (reviewed: ForgeSpecVm) => {
    if (!reviewed.revision || reviewed !== snapshotRef.current.spec || pendingReview.current || busy || conversationActive) return;
    pendingReview.current = true;
    setBusy('answer-review');
    setActionError(null);
    try {
      const next = await forgeReviewAnswerDefinition(resource.projectId, resource.taskId, resource.taskUuid, reviewed.revision);
      if (ownerMounted.current) acceptSpec(next);
    } catch (error) {
      if (ownerMounted.current) await onStageConflict(error);
    } finally {
      pendingReview.current = false;
      if (ownerMounted.current) setBusy(null);
    }
  };

  // 从蓝图上点了某个阶段：滚到对应的卡片（用户的显式定位）。
  useEffect(() => {
    if (!focusedStageId) return;
    document.getElementById(`${cardIdPrefix}-${focusedStageId}`)?.scrollIntoView({ block: 'nearest' });
  }, [cardIdPrefix, focusedStageId]);

  if (spec === undefined) {
    if (loadError) {
      return (
        <PanelMessage
          icon={<TriangleAlert className="size-4" />}
          text={loadError}
          action={<Button variant="outline" size="sm" onClick={() => void loadSpec(false)}>{t('common.retry')}</Button>}
        />
      );
    }
    return <PanelMessage icon={<Loader2 className="size-4 animate-spin" />} text={t('forge.preview.loading')} />;
  }
  const turnNotice = turnSync !== 'ready' && !(turnSync === 'registered' && loadError) ? (
    <div role={shouldListen ? 'status' : 'alert'} className="flex shrink-0 items-center gap-2 border-b border-border/40 px-3 py-1.5 text-xs text-muted-foreground">
      {shouldListen ? <><Loader2 className="size-3 shrink-0 animate-spin" />{t('common.loading')}</> : <>
        <TriangleAlert className="size-3 shrink-0" />
        <span className="min-w-0 flex-1 break-words">{t('forge.preview.syncUnavailable')}</span>
        <Button variant="ghost" size="sm" className="h-6 px-2 text-xs" onClick={session.retryTurnSync}>{t('common.retry')}</Button>
      </>}
    </div>
  ) : deltaNotice && !repairText ? (
    <div role="alert" data-forge-delta-notice className="flex shrink-0 items-start gap-1.5 border-b border-border/40 px-3 py-2 text-xs text-foreground">
      <TriangleAlert className="mt-0.5 size-3 shrink-0" aria-hidden="true" />
      <span className="min-w-0 break-words">{t(`forge.preview.${deltaNotice}`)}</span>
    </div>
  ) : null;
  if (spec === null) {
    if (loadError || turnNotice) return (
      <div className="flex min-h-0 flex-1 flex-col" data-right-workspace-resource="forge-preview">
        {turnNotice}
        {loadError && <PanelMessage icon={<TriangleAlert className="size-4" />} text={loadError}
          action={<Button variant="outline" size="sm" onClick={() => void loadSpec(false)}>{t('common.retry')}</Button>} />}
      </div>
    );
    return (
      <div className="flex min-h-0 flex-1 items-center justify-center px-6 text-center text-sm text-muted-foreground">
        {t('forge.preview.empty')}
      </div>
    );
  }

  const workflowName = spec.name?.trim() || spec.workflows?.[0]?.name?.trim() || t('forge.preview.untitled');
  const savedTemplateId = firstPublished?.templateId ?? compileResult?.templateIds[0];
  const savedTemplate = compileResult?.templates?.templates.find((template) => template.id === savedTemplateId);
  const trialGroup = reviewedTrial?.group;
  const savedMessage = compileResult
    ? compileResult.createdCount > 0 && compileResult.updatedCount > 0
      ? t('forge.preview.compiledMixed', { created: compileResult.createdCount, updated: compileResult.updatedCount })
      : compileResult.createdCount === 1 && savedTemplate
        ? t('forge.preview.savedCreated', { name: savedTemplate.name })
        : compileResult.updatedCount === 1 && savedTemplate
          ? t('forge.preview.savedUpdated', { name: savedTemplate.name })
          : compileResult.updatedCount > 0
            ? t('forge.preview.compiledUpdated', { count: compileResult.updatedCount })
            : t('forge.preview.compiledCount', { count: compileResult.createdCount })
    : t('forge.preview.publication.published');
  const bindingMissing = Boolean(
    agentRegistry
    && agentRegistry.agents.length > 0
    && agentRegistry.agents.every((agent) => agent.diagnostic && !agent.diagnostic.available),
  );
  const prefillFromPreview = (text: string) => {
    const result = onPrefillPrompt?.(text) ?? 'unavailable';
    setActionError(result === 'prefilled' ? null : t(prefillErrorKey(result)));
  };
  const adoptable = questions.filter((item) => item.recommendation);
  const questionList = questions.length > 0 || answered.length > 0 ? (
    <ForgeOpenQuestions
      sectionRef={questionSection}
      questions={questions}
      answered={answered}
      editing={spec.consensus === undefined}
      pending={adoption.pending}
      notice={adoption.notice}
      disabled={!submitTurn || !!busy || needsPreview || conversationActive || repairActive || adoption.pending.size > 0}
      onCustomAnswer={onPrefillPrompt}
      onAdopt={(item) => void adoptRecommendations([item])}
      onAdoptAll={() => void adoptRecommendations(adoptable)}
    />
  ) : null;
  const dependencies = needsPreview ? !loadError && (
    <p role="status" data-forge-dependency-refresh className="my-2 flex min-w-0 items-center gap-1.5 text-xs text-muted-foreground">
      <Loader2 className="size-3 shrink-0 animate-spin" />{t('workflowDependency.title')} · {t('common.loading')}
    </p>
  ) : review && <ForgeDependencyReview key={spec.revision} review={review}
    triggerRef={materialTrigger} open={spec.consensus !== undefined ? materialsOpen : undefined}
    onOpenChange={spec.consensus !== undefined ? setMaterialsOpen : undefined}
    disabled={!!busy || conversationActive || repairActive || !!loadError || !spec.revision}
    saving={busy === 'dependencies'} onEdit={setEdits} onApply={() => void applyDependencies()} />;
  if (spec.consensus !== undefined) {
    return (
      <div data-right-workspace-resource="forge-preview" className="flex min-h-0 min-w-0 flex-1 flex-col">
        <header className="shrink-0 border-b border-border/50 px-4 py-3">
          <p className="text-xs text-muted-foreground">{t('forge.preview.consensus')}</p>
          {spec.name && <h3 className="mt-1 break-words text-sm font-semibold text-foreground [overflow-wrap:anywhere]">{spec.name}</h3>}
        </header>
        {turnNotice}
        <div data-forge-plan-scroll className="min-h-0 min-w-0 flex-1 space-y-4 overflow-y-auto px-4 py-4 text-sm">
          <section data-forge-plan className="min-w-0 space-y-3">
            {spec.intent && <p className="border-s-2 border-accent ps-3 leading-relaxed text-foreground [overflow-wrap:anywhere]">{spec.intent}</p>}
            {spec.consensus.trim() ? <Markdown className="[&_p]:whitespace-pre-line [&_ol]:space-y-2">{spec.consensus}</Markdown>
              : <p className="text-xs text-muted-foreground">{t('forge.preview.clarifying')}</p>}
          </section>
          {questionList}
          {dependencies}
          {actionError && <p role="alert" className="mt-2 break-words text-xs text-destructive">{actionError}</p>}
          {loadError && <PanelMessage icon={<TriangleAlert className="size-4" />} text={loadError}
            action={<Button variant="outline" size="sm" onClick={() => void loadSpec(false)}>{t('common.retry')}</Button>} />}
        </div>
        <footer className="flex shrink-0 flex-wrap items-center gap-x-3 gap-y-1 border-t border-border/50 px-4 py-2">
          <div className="flex min-w-0 flex-1 flex-wrap items-center gap-x-3 gap-y-1">
            {questions.length > 0 && <Button type="button" variant="link" size="sm" className="h-auto max-w-full whitespace-normal px-0 text-start text-xs" onClick={() => focusReviewSection(questionSection.current)}>
              {t('forge.preview.decisionsPending', { count: questions.length })}
            </Button>}
            {!needsPreview && review && !review.ready && <Button data-forge-review-materials type="button" variant="link" size="sm" className="h-auto max-w-full whitespace-normal px-0 text-start text-xs" onClick={() => {
              // Reveal after mounting the rows: a collapsed section at the end cannot scroll to the top.
              flushSync(() => setMaterialsOpen(true));
              focusReviewSection(materialTrigger.current);
            }}>
              {review.pending ? t('forge.preview.materialsPending', { count: review.pending }) : t('forge.preview.materials')}
            </Button>}
          </div>
          <Button data-forge-confirm size="sm" className={cn(ACP_SESSION_COMPOSER_LAYOUT.actionButtonClassName, 'ms-auto max-w-full shrink-0')}
            disabled={reviewBlocked || !spec.consensus.trim() || !spec.revision || questions.length > 0 || !submitTurn || conversationActive || !!busy || !!loadError}
            onClick={() => void confirmGeneration()}>
            {busy === 'confirm' && <Loader2 className="size-3 animate-spin" />}
            <span className="truncate">{t('forge.preview.confirmGeneration')}</span>
          </Button>
        </footer>
      </div>
    );
  }

  return (
    <TooltipProvider>
      <div data-right-workspace-resource="forge-preview" className="flex min-h-0 flex-1 flex-col">
        <div className="flex shrink-0 items-center justify-between gap-2 border-b border-border/60 px-3 py-2">
          <div className="min-w-0">
            <p className="truncate text-sm font-medium text-foreground" data-forge-workflow-name>{workflowName}</p>
            {spec.intent ? <p className="mt-0.5 truncate text-xs text-muted-foreground">{spec.intent}</p> : null}
          </div>
          <div className="flex shrink-0 items-center gap-1.5">
            {repairActive ? (
              <Button
                variant="outline"
                size="sm"
                className="h-6 gap-1 px-2 text-xs"
                onClick={session.stopRepair}
              >
                <Square className="size-3" />
                {t('forge.repair.stop')}
              </Button>
            ) : issues.size > 0 ? (
              <Button data-forge-repair-draft size="sm" variant="outline" className="h-6 gap-1 px-2 text-xs"
                disabled={!submitTurn || !spec.draftRepairPrompt || busy !== null || reviewBlocked || conversationActive || !!loadError}
                onClick={() => session.repairDraft(spec)}>
                {busy === 'draft-repair' && <Loader2 className="size-3 animate-spin" />}
                {t('forge.preview.repairDraft')}
              </Button>
            ) : needsSave ? (
              <Button
                data-forge-save
                size="sm"
                className="h-6 gap-1 px-2 text-xs"
                disabled={publicationBlocked || busy !== null || conversationActive}
                onClick={() => void handleCompile()}
              >
                {busy === 'compile' ? <Loader2 className="size-3 animate-spin" /> : null}
                {t('forge.preview.compile')}
              </Button>
            ) : null}
          </div>
        </div>
        {repairText ? (
          <div data-forge-repair-status className="flex shrink-0 items-start gap-1.5 border-b border-border/40 px-3 py-1.5 text-xs text-muted-foreground">
            {repairActive ? <Loader2 className="mt-0.5 size-3 shrink-0 animate-spin" /> : <TriangleAlert className="mt-0.5 size-3 shrink-0" />}
            <span className="min-w-0 break-words">{repairText}</span>
          </div>
        ) : null}
        {turnNotice}
        {repairErrors.length > 0 ? (
          <section data-forge-compile-errors className="shrink-0 border-b border-border/40 px-3 py-2">
            <h3 className="text-xs font-medium text-foreground">{t('forge.repair.errorsTitle')}</h3>
            <ul className="mt-1 list-disc space-y-0.5 pl-4 text-xs text-muted-foreground">
              {repairErrors.map((error, index) => (
                <li key={`${error.code}:${index}`} className="break-words">
                  {forgeErrorText(t, error, spec)}
                </li>
              ))}
            </ul>
          </section>
        ) : null}
        {compileResult && needsSave ? (
          <div data-forge-stale-save className="shrink-0 px-3 py-1.5 text-xs text-muted-foreground">
            {t('forge.preview.staleAfterEdit')}
          </div>
        ) : null}
        {actionError ? (
          <div role="alert" className="shrink-0 px-3 py-1.5 text-xs text-destructive">
            <span className="inline-flex min-w-0 items-start gap-1.5">
              <TriangleAlert className="mt-0.5 size-3 shrink-0" />
              <span className="min-w-0 break-all">{actionError}</span>
            </span>
          </div>
        ) : null}
        {loadError ? (
          <div role="alert" className="flex shrink-0 items-center gap-2 border-b border-border/40 px-3 py-1.5 text-xs text-muted-foreground">
            <TriangleAlert className="size-3 shrink-0" />
            <span className="min-w-0 flex-1 break-words">{loadError}</span>
            <Button variant="ghost" size="sm" className="h-6 px-2 text-xs" onClick={() => void loadSpec(false)}>{t('common.retry')}</Button>
          </div>
        ) : null}
        <div className="min-h-0 flex-1 overflow-y-auto p-3">
          {questionList}
          {answerReviewPending && <ForgeAnswerDefinitionReview key={spec.revision} spec={spec}
            disabled={reviewBlocked || session.bodyLagging || !!busy || !!loadError || conversationActive || repairActive}
            sending={!!adoption.pending.size} canSend={!!submitTurn}
            onResend={() => void adoptRecommendations(answered.map(item => ({ question: item.question, recommendation: item.answer })), true)}
            onConfirm={() => void confirmAnswers(spec)} />}
          {dependencies}
          {(compileResult || fullyPublished) && converged && !needsSave && !publicationBlocked ? (
            <section data-forge-saved className="mb-3 rounded-lg border border-border/60 bg-card px-3 py-2.5">
              <div className="flex min-w-0 items-start gap-2">
                <Check className="mt-0.5 size-4 shrink-0 text-accent-foreground/80" aria-hidden="true" />
                <div className="min-w-0 flex-1">
                  <p className="break-words text-sm font-medium text-foreground">{savedMessage}</p>
                  {bindingMissing ? <p className="mt-1 text-xs text-foreground/70">{t('forge.preview.bindingMissing')}</p> : null}
                </div>
              </div>
              {trialGroup && <p data-forge-group-trial className="mt-2 break-words text-xs text-muted-foreground">
                {t('forge.preview.groupTrialScope', { branches: trialGroup.branches, cap: trialGroup.cap })}
              </p>}
              <div className="mt-2 flex flex-wrap gap-1.5">
                {reviewedTrial && reviewedTrial.templateId === sampleTemplateId ? (
                <ForgeTrialSampleForm
                  key={sampleTemplateId}
                  disabled={busy !== null || session.trialPending === reviewedTrial.templateId}
                  actionLabel={t(trialGroup ? 'forge.preview.startGroupTrial' : 'forge.preview.startTrial')}
                  onCancel={() => { setSampleTemplateId(null); setActionError(null); }}
                  onStart={sample => void startTrial(reviewedTrial, sample)}
                />
              ) : (
                <Button data-forge-trial size="sm" className="h-7 gap-1 px-2.5 text-xs" disabled={!reviewedTrial || busy !== null || session.trialPending === reviewedTrial?.templateId} onClick={handleStartTrial}>
                  {reviewedTrial && session.trialPending === reviewedTrial.templateId ? <Loader2 className="size-3 animate-spin" /> : <FlaskConical className="size-3" />}
                  {t(trialGroup ? 'forge.preview.startGroupTrial' : 'forge.preview.startTrial')}
                </Button>
                )}
                {onViewWorkflow && savedTemplateId ? (
                  <Button size="sm" variant="outline" className="h-7 gap-1 px-2.5 text-xs" onClick={() => onViewWorkflow(savedTemplateId)}>
                    {t('forge.preview.viewWorkflow')}
                  </Button>
                ) : null}
                {onPrefillPrompt ? (
                  <Button size="sm" variant="ghost" className="h-7 px-2.5 text-xs" onClick={() => prefillFromPreview(t('forge.preview.keepAdjustingPrompt'))}>
                    {t('forge.preview.keepAdjusting')}
                  </Button>
                ) : null}
              </div>
            </section>
          ) : null}
          <DraftIssues errors={issues.get('')} spec={spec} />
          <ForgeSpecGraph
            spec={spec}
            changedStageIds={changedStageIds}
            focusedStageId={focusedStageId}
            onFocusStage={setFocusedStageId}
          />
          {(spec.workflows ?? []).map((workflow, index) => (
            <section key={workflow.id ?? `stage:${workflow.stages[0]?.id ?? index}`} className="mt-3">
              <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
                <div className="flex min-w-0 flex-col gap-0.5">
                  <h3 className="min-w-0 break-words text-sm font-medium">{workflow.name}</h3>
                  <ForgePublicationStatus publication={workflow.id ? memberPublications?.[workflow.id] : undefined} />
                </div>
                {workflow.id && !copyTarget && converged && (memberPublications?.[workflow.id]?.templateId || compileResult?.spec?.workflows?.some(saved => saved.id === workflow.id)) && (
                  <Button type="button" variant="outline" size="sm" className="h-7 px-2 text-xs"
                    disabled={publicationBlocked || busy !== null || repairActive || conversationActive}
                    onClick={() => { setActionError(null); setCopyTarget(workflow.id!); }}>
                    {t('forge.preview.saveCopy')}
                  </Button>
                )}
              </div>
              {copyTarget && copyTarget === workflow.id && <ForgeCopyForm key={copyTarget} workflowName={workflow.name}
                disabled={publicationBlocked || busy !== null || repairActive || conversationActive}
                onCancel={() => { setCopyTarget(null); setActionError(null); }}
                onSave={name => void handleCompile({ workflowId: copyTarget, name })} />}
              {workflow.parallelGroups?.map(group => <section key={group.id} data-forge-group-card={group.id}
                className="mt-2 min-w-0 space-y-2 border-l-2 border-border pl-3">
                <h4 className="break-all text-xs font-semibold">{groupTargetLabel(t, group)}</h4>
                <FailureStrategyControl resource={resource} spec={spec} group={group} workflowIndex={index}
                  editable={Boolean(workflow.id && spec.revision) && !busy && !reviewBlocked && !conversationActive && !repairActive}
                  conversationActive={conversationActive} onStagePending={pending => setBusy(pending ? 'stage' : null)}
                  onSpecChange={onStageChange} onConflict={onStageConflict} />
              </section>)}
              <ol className="mt-1.5 space-y-2">
                {forgeIndexedStages(spec).filter((entry) => entry.workflowIndex === index).map((entry) => (
                  <ForgeStageCard
                    key={entry.id}
                    domId={`${cardIdPrefix}-${entry.id}`}
                    resource={resource}
                    spec={spec}
                    entry={entry}
                    issues={issues.get(entry.id)}
                    changed={changedStageIds.has(entry.id)}
                    focused={focusedStageId === entry.id}
                    editable={Boolean(entry.stage.id) && !busy && !reviewBlocked && !conversationActive && !repairActive}
                    onStagePending={pending => setBusy(pending ? 'stage' : null)}
                    conversationActive={conversationActive}
                    canPrefill={Boolean(onPrefillPrompt)}
                    onPrefill={() => {
                      setFocusedStageId(entry.id);
                      prefillFromPreview(t('forge.preview.modifyStagePrompt', { index: entry.ordinal, name: stageTitle(t, entry.stage) }));
                    }}
                    onSpecChange={onStageChange}
                    onConflict={onStageConflict}
                  />
                ))}
              </ol>
            </section>
          ))}
        </div>
      </div>
    </TooltipProvider>
  );
}

/** The confirmation is inside the opened, revision-keyed definition. A newer draft closes it. */
function ForgeAnswerDefinitionReview({ spec, disabled, sending, canSend, onResend, onConfirm }: {
  spec: ForgeSpecVm; disabled: boolean; sending: boolean; canSend: boolean; onResend: () => void; onConfirm: () => void;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const [details, setDetails] = useState(false);
  return <Collapsible data-forge-answer-review open={open} onOpenChange={setOpen} className="mb-3 space-y-2 text-xs">
    <p>{t('forge.preview.answerReviewRequired')}</p>
    <div className="flex flex-wrap gap-2">
      <CollapsibleTrigger asChild><Button size="sm" variant="outline">{t('forge.preview.reviewDefinition', { revision: spec.revision })}</Button></CollapsibleTrigger>
      <Button size="sm" variant="ghost" disabled={disabled || sending || !canSend} onClick={onResend}>{t('forge.preview.resendDecisions')}</Button>
    </div>
    <CollapsibleContent>{open && <>
      {spec.workflows?.map(workflow => <div key={workflow.id ?? workflow.name} className="my-2">
        <h4 className="break-words font-medium">{workflow.name}</h4>
        <ul>{workflow.stages.map(stage => <li key={stage.id} className="break-words" data-forge-review-stage={stage.id}>
          {stageTitle(t, stage)} · {t('forge.preview.onFailureLabel')}: {failureLabel(t, stage, workflow)}
        </li>)}</ul>
      </div>)}
      <Collapsible open={details} onOpenChange={setDetails}>
        <CollapsibleTrigger asChild><Button size="sm" variant="link">{t('forge.preview.technicalDetails')}</Button></CollapsibleTrigger>
        <CollapsibleContent>{details && <pre className="max-h-72 overflow-auto whitespace-pre-wrap break-all py-2" dir="auto">{JSON.stringify({ name: spec.name, intent: spec.intent, sourceSkills: spec.sourceSkills, workflows: spec.workflows }, null, 2)}</pre>}</CollapsibleContent>
      </Collapsible>
      <Button size="sm" disabled={disabled || !spec.workflows?.length || !!spec.openQuestions?.length} onClick={onConfirm}>{t('forge.preview.confirmAnswerDefinition', { revision: spec.revision })}</Button>
    </>}</CollapsibleContent>
  </Collapsible>;
}

function DraftIssues({ errors, spec }: { errors?: ForgeErrorVm[]; spec: ForgeSpecVm }) {
  const { t } = useTranslation();
  return errors?.length ? <ul className="mt-2 space-y-1 text-xs text-destructive">
    {errors.map((error, index) => <li data-forge-diagnostic key={`${error.code}:${index}`} className="break-words">{forgeErrorText(t, error, spec)}</li>)}
  </ul> : null;
}

/** 反投影草稿缺少样例需求时，试运行前收集本次执行的样例；空白样例不发起。 */
function ForgeTrialSampleForm({ disabled, actionLabel, onCancel, onStart }: { disabled: boolean; actionLabel: string; onCancel: () => void; onStart: (sample: string) => void }) {
  const { t } = useTranslation();
  const [sample, setSample] = useState('');
  return <form data-forge-trial-sample className="flex w-full min-w-0 flex-wrap items-center gap-2" onSubmit={event => {
    event.preventDefault();
    const trimmed = sample.trim();
    if (!disabled && trimmed) onStart(trimmed);
  }}>
    <Input autoFocus value={sample} onChange={event => setSample(event.target.value)} className="min-w-28 flex-1" disabled={disabled}
      aria-label={t('forge.preview.trialSampleLabel')} placeholder={t('forge.preview.trialSamplePlaceholder')} />
    <Button type="submit" size="sm" disabled={disabled || !sample.trim()}>{actionLabel}</Button>
    <Button type="button" variant="ghost" size="sm" disabled={disabled} onClick={onCancel}>{t('common.cancel')}</Button>
  </form>;
}

function ForgeCopyForm({ workflowName, disabled, onSave, onCancel }: { workflowName: string; disabled: boolean; onSave: (name: string) => void; onCancel: () => void }) {
  const { t } = useTranslation();
  const [name, setName] = useState('');
  return <form data-forge-copy className="flex flex-wrap items-center gap-2 px-3 pb-2" onSubmit={event => {
    event.preventDefault();
    if (!disabled && name.trim()) onSave(name.trim());
  }}>
    <Input autoFocus value={name} onChange={event => setName(event.target.value)} className="min-w-28 flex-1" disabled={disabled}
      aria-label={t('forge.preview.copyName', { name: workflowName })} placeholder={t('forge.preview.copyName', { name: workflowName })} />
    <Button type="submit" size="sm" disabled={disabled || !name.trim()}>{t('forge.preview.saveCopy')}</Button>
    <Button type="button" variant="ghost" size="sm" disabled={disabled} onClick={onCancel}>{t('common.cancel')}</Button>
  </form>;
}

function PanelMessage({ icon, text, action }: { icon: React.ReactNode; text: string; action?: React.ReactNode }) {
  return (
    <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-2 px-6 text-center text-sm text-muted-foreground">
      <span className="inline-flex items-center gap-2">
        {icon}
        {text}
      </span>
      {action}
    </div>
  );
}

export const ForgePreviewPanel = memo(ForgePreviewPanelComponent);

function prefillErrorKey(reason: Exclude<AcpDraftPrefillResult, 'prefilled'>) {
  return reason === 'command-draft' ? 'forge.preview.commandDraftPending' : 'forge.preview.composerUnavailable';
}

function focusReviewSection(element: HTMLElement | null) {
  element?.focus({ preventScroll: true });
  element?.scrollIntoView?.({ block: 'start' });
}

/** 待澄清：真正影响流程走向、需要用户拍板的事项。有推荐答案的可以一键采用。 */
function ForgeOpenQuestions({
  sectionRef,
  editing,
  questions,
  answered,
  pending,
  notice,
  disabled,
  onAdopt,
  onAdoptAll,
  onCustomAnswer,
}: {
  sectionRef: React.Ref<HTMLElement>;
  editing: boolean;
  questions: ForgeQuestionVm[];
  answered: ForgeAnswerVm[];
  pending: ReadonlySet<string>;
  notice: AdoptionState['notice'];
  disabled: boolean;
  onAdopt: (item: ForgeQuestionVm) => void;
  onAdoptAll: () => void;
  onCustomAnswer?: ForgePreviewPanelProps['onPrefillPrompt'];
}) {
  const { t } = useTranslation();
  const [prefillProblem, setPrefillProblem] = useState<{ item: ForgeQuestionVm; reason: Exclude<AcpDraftPrefillResult, 'prefilled'> } | null>(null);
  const adoptable = questions.filter((item) => item.recommendation);
  return (
    <section data-forge-open-questions ref={sectionRef} tabIndex={-1} className="mb-3 min-w-0 scroll-mt-3 border-t border-border/50 pt-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="inline-flex items-baseline gap-2 text-sm font-medium text-foreground">
          {t(editing ? 'forge.preview.openQuestions' : 'forge.preview.decisions')}
          <span className="text-xs font-normal tabular-nums text-muted-foreground">{questions.length}</span>
        </h3>
        {adoptable.length > 1 ? (
          <Button
            data-forge-adopt-all
            size="sm"
            variant="outline"
            className="h-6 px-2 text-xs"
            disabled={disabled}
            onClick={onAdoptAll}
          >
            {t('forge.preview.adoptAll', { count: adoptable.length })}
          </Button>
        ) : null}
      </div>
      <ol className="mt-1 divide-y divide-border/35">
        {questions.map((item, index) => (
          <li key={`${index}:${item.question}`} data-forge-question tabIndex={-1} className="grid min-w-0 grid-cols-[auto_minmax(0,1fr)] items-start gap-x-2.5 gap-y-1.5 py-2.5 text-xs">
            <span className="mt-0.5 inline-flex min-w-4 justify-center text-xs font-medium tabular-nums text-muted-foreground">
              {index + 1}
            </span>
            <div className="min-w-0 flex-1">
              <p className="text-sm font-medium leading-5 text-foreground [overflow-wrap:anywhere]">{item.question}</p>
              {item.recommendation ? (
                <p className="mt-0.5 break-words text-muted-foreground" data-forge-recommendation>
                  {t('forge.preview.recommendationLabel')}: {item.recommendation}
                </p>
              ) : null}
            </div>
            {(item.recommendation || onCustomAnswer) && <div className="col-start-2 flex min-w-0 flex-wrap items-center gap-1.5">
              {item.recommendation && (pending.has(item.question) ? (
                <span className="inline-flex items-center gap-1 text-muted-foreground" data-forge-adopt-pending>
                  <Loader2 className="size-3 animate-spin" />{t('forge.preview.adoptSent')}
                </span>
              ) : (
                <Button type="button" size="sm" variant="outline" className="h-6 max-w-full px-2 text-xs"
                  disabled={disabled} onClick={() => onAdopt(item)}>{t('forge.preview.adoptRecommendation')}</Button>
              ))}
              {onCustomAnswer && <Button type="button" data-forge-custom-answer size="sm" variant="ghost" className="h-6 max-w-full px-2 text-xs"
                aria-label={t('forge.preview.customAnswerFor', { question: item.question })}
                disabled={disabled} onClick={() => {
                  const result = onCustomAnswer(t('forge.preview.customAnswerDraft', { question: item.question }));
                  setPrefillProblem(result === 'prefilled' ? null : { item, reason: result });
                }}>{t('forge.preview.customAnswer')}</Button>}
            </div>}
            {prefillProblem?.item === item && <p role="alert" className="col-start-2 text-xs text-destructive">
              {t(prefillErrorKey(prefillProblem.reason))}
            </p>}
          </li>
        ))}
      </ol>
      {notice ? (
        <p role="alert" className="mt-1.5 text-xs text-muted-foreground">
          {t(notice === 'busy' ? 'forge.repair.busy' : 'forge.preview.adoptUnavailable')}
        </p>
      ) : null}
      {answered.length > 0 ? (
        <div className="mt-2" data-forge-answered-questions>
          <h4 className="text-xs font-medium text-muted-foreground">{t('forge.preview.decided', { count: answered.length })}</h4>
          <ul className="mt-1 space-y-1">
            {answered.map((item) => (
              <li key={item.question} data-forge-answered-question className="grid min-w-0 grid-cols-[auto_minmax(0,1fr)] gap-x-2 text-xs text-muted-foreground">
                <Check className="mt-0.5 size-3.5 shrink-0 text-gold-success" aria-hidden="true" />
                <span className="min-w-0 [overflow-wrap:anywhere]">{item.question}<span className="block">{item.answer}</span></span>
                {pending.has(item.question) ? (
                  <span className="mt-0.5 inline-flex items-center gap-1 text-muted-foreground" data-forge-adopt-pending>
                    <Loader2 className="size-3 animate-spin" />{t('forge.preview.adoptSent')}
                  </span>
                ) : null}
              </li>
            ))}
          </ul>
        </div>
      ) : null}
      {editing && questions.length > 0 && <p className="mt-1.5 text-xs text-muted-foreground">{t('forge.preview.compileBlocked')}</p>}
    </section>
  );
}

/// goal 四要素的结构化解析:接受协议示例的 `<输入>` 标记与模型常见的
/// 「输入：…；」前缀两种形式;命中不足两段视为不可结构化,调用方回退整段展示。
type GoalElements = { key: 'input' | 'output' | 'boundary' | 'acceptance'; text: string }[];

function parseGoalElements(goal: ForgeStageVm['goal']): GoalElements | null {
  if (typeof goal !== 'string') {
    if ('original' in goal) return null;
    return (['input', 'output', 'boundary', 'acceptance'] as const).map(key => ({ key, text: goal[key] }));
  }
  const elements: Array<{ key: 'input' | 'output' | 'boundary' | 'acceptance'; name: string }> = [
    { key: 'input', name: '输入' },
    { key: 'output', name: '产出' },
    { key: 'boundary', name: '边界' },
    { key: 'acceptance', name: '验收' },
  ];
  const hits: Array<{ key: 'input' | 'output' | 'boundary' | 'acceptance'; contentStart: number; start: number }> = [];
  for (const element of elements) {
    const angle = goal.indexOf(`<${element.name}>`);
    if (angle >= 0) {
      hits.push({ key: element.key, start: angle, contentStart: angle + element.name.length + 2 });
      continue;
    }
    const colon = goal.indexOf(`${element.name}：`) >= 0
      ? goal.indexOf(`${element.name}：`)
      : goal.indexOf(`${element.name}:`);
    if (colon >= 0) {
      hits.push({ key: element.key, start: colon, contentStart: colon + element.name.length + 1 });
    }
  }
  if (hits.length < 2) return null;
  hits.sort((left, right) => left.start - right.start);
  return hits.map((hit, position) => {
    const end = position + 1 < hits.length ? hits[position + 1].start : goal.length;
    return {
      key: hit.key,
      text: goal.slice(hit.contentStart, end).replace(/^[\s:：]+/, '').replace(/[；;\s]+$/, '').trim(),
    };
  }).filter((item) => item.text.length > 0);
}

/// stage 的角色名:内置角色是其种类,custom 角色是生成时起的 profile 名。
function stageRoleName(stage: ForgeStageVm): string {
  return typeof stage.role === 'string' ? stage.role : stage.role.custom.profileName;
}

/// 角色的展示文案(内置角色按界面语言本地化)。
function stageRoleLabel(t: TFunction, stage: ForgeStageVm): string {
  const role = stageRoleName(stage);
  return typeof stage.role === 'string' && ['dev', 'test', 'review', 'plan', 'accept', 'unassigned'].includes(role) ? t(`forge.preview.role.${role}`) : role;
}

/// 与编辑器保持一致：节点名标识步骤；不同步骤可以使用相同的产物名。
function stageTitle(t: TFunction, stage: ForgeStageVm): string {
  return stage.id?.trim() || stageRoleLabel(t, stage);
}

function stageOptionLabel(t: TFunction, entry: ForgeIndexedStage): string {
  return `${entry.ordinal}. ${stageTitle(t, entry.stage)}`;
}

function groupTargetLabel(t: TFunction, group: ForgeParallelGroupVm): string {
  return t('forge.preview.groupTarget', {
    group: group.id, steps: group.branches.map(branch => branch.stages.join(' → ')).join(' / '),
  });
}

function failureLabel(t: TFunction, stage: ForgeStageVm, workflow?: ForgeWorkflowVm): string {
  const kind = forgeOnFailureKind(stage.onFailure);
  const target = forgeOnFailureTarget(stage.onFailure);
  if (kind === 'retry') return t('forge.preview.retryOnly', { stage: stageTitle(t, stage) });
  if (kind === 'end' && workflow?.parallelGroups?.some(g => g.branches.some(b => b.stages.includes(stage.id ?? '')))) {
    return t('forge.preview.endBranch');
  }
  if (target) {
    const group = workflow?.parallelGroups?.find(g => g.id === target);
    const name = group ? groupTargetLabel(t, group) : target;
    if (group && kind === 'jump') return t('forge.preview.repeatGroup', { target: name });
    return kind === 'jump'
      ? t(forgeOnFailureContinuesSession(stage.onFailure) ? 'forge.preview.onFailure.jump-continue-detail' : 'forge.preview.onFailure.jump-detail', { stage: name })
      : t('forge.preview.onFailure.new-round-from-detail', { stage: name });
  }
  return t(`forge.preview.onFailure.${kind}`);
}

/// 阶段卡片：目标四要素 + 可直接修改的失败策略；技术字段默认折叠。
function ForgeStageCard({
  domId,
  issues,
  resource,
  spec,
  entry,
  changed,
  focused,
  editable,
  conversationActive,
  canPrefill,
  onPrefill,
  onStagePending,
  onSpecChange,
  onConflict,
}: {
  domId: string;
  issues?: ForgeErrorVm[];
  resource: ForgePreviewWorkspaceResource;
  spec: ForgeSpecVm;
  entry: ForgeIndexedStage;
  changed: boolean;
  focused: boolean;
  /** 没有稳定 id 的阶段、对话回复中、自动修正进行中都不能直接改。 */
  editable: boolean;
  conversationActive: boolean;
  canPrefill: boolean;
  onPrefill: () => void;
  onStagePending: (pending: boolean) => void;
  onSpecChange: (spec: ForgeSpecVm) => void;
  onConflict: (error: unknown) => Promise<void>;
}) {
  const { t } = useTranslation();
  const [detailsOpen, setDetailsOpen] = useState(false);
  const { stage } = entry;
  const roleLabel = stageRoleLabel(t, stage);
  const title = stageTitle(t, stage);
  const elements = parseGoalElements(stage.goal ?? '');
  const branch = spec.workflows?.[entry.workflowIndex]?.parallelGroups?.flatMap(g =>
    g.branches.filter(b => b.stages.includes(entry.id)).map(b => ({group: g.id, branch: b.id})),
  )[0];
  return (
    <li
      id={domId}
      data-forge-stage-card={entry.id}
      className={cn(
        'rounded-lg border bg-card px-3.5 py-2.5 transition-colors',
        focused ? 'border-primary/60' : 'border-border/60',
        changed && 'border-primary/40',
      )}
    >
      <div className="flex min-w-0 items-center gap-2">
        <button
          type="button"
          className="group flex min-w-0 flex-1 items-center gap-2 text-left"
          disabled={!canPrefill}
          onClick={onPrefill}
          aria-label={canPrefill ? t('forge.preview.modifyStagePrompt', { index: entry.ordinal, name: title }) : undefined}
        >
          <span className="inline-flex size-4.5 shrink-0 items-center justify-center rounded-full bg-foreground/10 text-[0.65rem] font-medium tabular-nums text-foreground">
            {entry.ordinal}
          </span>
          <span className="min-w-0 truncate text-xs font-medium text-foreground">{title}</span>
        </button>
        {changed ? (
          <span className="shrink-0 rounded border border-primary/35 bg-primary/10 px-1.5 py-px text-[0.65rem] text-primary">
            {t('forge.preview.changedBadge')}
          </span>
        ) : null}
        <span className="shrink-0 rounded border border-border/60 px-1.5 py-px text-[0.65rem] text-muted-foreground">{roleLabel}</span>
        {canPrefill ? (
          <Tooltip>
            <TooltipTrigger asChild>
              <span className="inline-flex shrink-0">
                <Button
                  variant="ghost"
                  size="icon"
                  className="size-5"
                  aria-label={t('forge.preview.modifyStage')}
                  onClick={(event) => { event.stopPropagation(); onPrefill(); }}
                >
                  <Pencil className="size-3" />
                </Button>
              </span>
            </TooltipTrigger>
            <TooltipContent>{t('forge.preview.modifyStage')}</TooltipContent>
          </Tooltip>
        ) : null}
      </div>
      <DraftIssues errors={issues} spec={spec} />
      {branch && <p className="mt-1 break-all text-xs text-muted-foreground">{t('forge.preview.parallelBranch', branch)}</p>}
      {elements ? (
        <dl className="mt-2 space-y-1">
          {elements.map((element) => (
            <div key={element.key} className="flex gap-2 text-xs leading-relaxed">
              <dt className="w-7 shrink-0 text-right text-muted-foreground/80">
                {t(`forge.preview.element.${element.key}`)}
              </dt>
              <dd className="min-w-0 flex-1 break-words text-foreground/85">{element.text}</dd>
            </div>
          ))}
        </dl>
      ) : (
        <p className="mt-2 whitespace-pre-wrap break-words text-xs leading-relaxed text-foreground/85">{typeof stage.goal === 'string' ? stage.goal : 'original' in stage.goal ? stage.goal.original : null}</p>
      )}
      {!!stage.dependencies?.length && <Collapsible className="mt-2 min-w-0 text-xs" data-stage-dependencies>
        <CollapsibleTrigger asChild>
          <Button size="sm" variant="ghost" className="h-auto max-w-full whitespace-normal px-0 py-1 text-xs">
            {t('workflowDependency.title')} · {stage.dependencies.length} <ChevronDown className="size-3" />
          </Button>
        </CollapsibleTrigger>
        <CollapsibleContent>
          <ul className="divide-y divide-border/40">{stage.dependencies.map(item => <li key={item.id} className="min-w-0 py-1.5">
            <DependencyCaption item={item} />
            <p className="break-all">{t(`workflowDependency.usage.${item.usage}`)} · {item.purpose}</p>
          </li>)}</ul>
        </CollapsibleContent>
      </Collapsible>}
      <div className="mt-2 space-y-1.5 border-t border-border/40 pt-2">
        {stage.manualCheck || stage.onFailure === 'manual-check' ? <p className="text-xs text-muted-foreground">{t('workflowEditor.manualCheck')}</p>
          : stage.outputKind === 'json' && stage.successCondition ? <p className="break-all text-xs text-muted-foreground">
            {t('forge.preview.successCondition')} · <code>{stage.successCondition}</code>
          </p> : null}
        <FailureStrategyControl
          onStagePending={onStagePending}
          resource={resource}
          spec={spec}
          entry={entry}
          editable={editable}
          conversationActive={conversationActive}
          onSpecChange={onSpecChange}
          onConflict={onConflict}
        />
      </div>
      <Collapsible open={detailsOpen} onOpenChange={setDetailsOpen}>
        <CollapsibleTrigger asChild>
          <button
            type="button"
            className="mt-1.5 inline-flex items-center gap-1 text-[0.7rem] text-muted-foreground hover:text-foreground"
            aria-expanded={detailsOpen}
          >
            {t('forge.preview.technicalDetails')}
            <ChevronDown className={cn('size-3 transition-transform', detailsOpen && 'rotate-180')} />
          </button>
        </CollapsibleTrigger>
        <CollapsibleContent className="pt-1.5 text-[0.7rem] leading-relaxed text-muted-foreground">
          <dl className="space-y-1">
            <div className="flex gap-2">
              <dt className="w-14 shrink-0">{t('forge.preview.outputKindLabel')}</dt>
              <dd>{t(`forge.preview.outputKind.${stage.outputKind}`)}{stage.artifact ? ` · ${stage.artifact}` : ''}</dd>
            </div>
            {stage.roleDefinition ? (
              <div className="flex gap-2">
                <dt className="w-14 shrink-0">{t('forge.preview.roleDefinition')}</dt>
                <dd className="min-w-0 flex-1 whitespace-pre-wrap break-words">{stage.roleDefinition}</dd>
              </div>
            ) : null}
          </dl>
        </CollapsibleContent>
      </Collapsible>
    </li>
  );
}

/// 失败策略：下拉选择；跳转与“从指定阶段重开”再选一个目标阶段。改动经后端落档后
/// 以返回的草稿为准更新界面。
function FailureStrategyControl({
  resource,
  spec,
  entry,
  group,
  workflowIndex = entry?.workflowIndex,
  editable,
  conversationActive,
  onStagePending,
  onSpecChange,
  onConflict,
}: {
  resource: ForgePreviewWorkspaceResource;
  spec: ForgeSpecVm;
  editable: boolean;
  conversationActive: boolean;
  onStagePending: (pending: boolean) => void;
  onSpecChange: (spec: ForgeSpecVm) => void;
  onConflict: (error: unknown) => Promise<void>;
} & ({ entry: ForgeIndexedStage; group?: never; workflowIndex?: never } | { group: ForgeParallelGroupVm; workflowIndex: number; entry?: never })) {
  const { t } = useTranslation();
  const workflow = spec.workflows?.[workflowIndex!];
  const subject = group ?? entry!.stage;
  const kind = forgeOnFailureKind(subject.onFailure);
  const currentTarget = forgeOnFailureTarget(subject.onFailure);
  const continuesSession = forgeOnFailureContinuesSession(subject.onFailure);
  const targets = forgeFailureTargets(spec, (group ?? entry!).id, workflowIndex!);
  const groups = workflow?.parallelGroups ?? [];
  const member = !!entry && groups.some(g => g.branches.some(b => b.stages.includes(entry.id)));
  const groupTargets = member ? [] : groups;
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const apply = async (nextKind: ForgeOnFailureKind, options: { target: string | null; continueSession: boolean }) => {
    const value = forgeOnFailureValue(nextKind, { ...options, continueSession: !group && options.continueSession && !groupTargets.some(g => g.id === options.target) });
    if (!value || !subject.id || !editable || saving || (group && !workflow?.id)) return;
    onStagePending(true);
    setSaving(true);
    setError(null);
    try {
      const baseline = { revision: spec.revision ?? 0, onFailure: subject.onFailure };
      onSpecChange(group
        ? await forgeSetGroupFailure(resource.projectId, resource.taskId, resource.taskUuid, group.id, value, { ...baseline, workflowId: workflow!.id! })
        : await forgeSetStageFailure(resource.projectId, resource.taskId, subject.id, value, resource.taskUuid, { ...baseline, manualCheck: entry!.stage.manualCheck }));
    } catch (failure) {
      if ((failure as { code?: string } | null)?.code === 'forge/revision-conflict') await onConflict(failure);
      else setError(forgeCommandErrorText(t, failure) ?? displayAppError(t, failure));
    } finally {
      setSaving(false);
      onStagePending(false);
    }
  };

  // 默认目标：紧邻的上一个阶段；已经是第一阶段时取下一个阶段。
  const defaultTarget = [...targets].reverse().find((candidate) => entry && candidate.ordinal < entry.ordinal)?.id
    ?? targets[0]?.id ?? groupTargets[0]?.id
    ?? null;
  const needsTarget = kind === 'jump' || kind === 'new-round-from';
  const disabled = !editable || saving;

  return (
    <div data-forge-stage-failure={entry?.id}>
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1.5 text-xs">
        <span className="shrink-0 text-muted-foreground">{t('forge.preview.onFailureLabel')}</span>
        <Select
          value={kind}
          disabled={disabled}
          onValueChange={(value) => {
            const next = value as ForgeOnFailureKind;
            void apply(next, {
              target: currentTarget ?? defaultTarget,
              // 新改成跳转时默认续接目标阶段的会话；已经是跳转的保持原设置。
              continueSession: next === 'jump' ? (kind === 'jump' ? continuesSession : true) : true,
            });
          }}
        >
          <SelectTrigger size="sm" className="h-6 w-auto max-w-[11rem] text-xs" aria-label={t('forge.preview.onFailureLabel')}>
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {FAILURE_KINDS.filter(k => group ? k !== 'manual-check' : !member || ['end', 'retry', 'jump'].includes(k)).map((candidate) => (
              <SelectItem
                key={candidate}
                value={candidate}
                disabled={(candidate === 'jump' || candidate === 'new-round-from') && targets.length + groupTargets.length === 0}
              >
                {group && candidate === 'retry' ? t('forge.preview.repeatGroup', { target: group.id }) : t(`forge.preview.onFailure.${candidate}`)}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        {needsTarget ? (
          <Select
            value={currentTarget ?? ''}
            disabled={disabled}
            onValueChange={(target) => void apply(kind, { target, continueSession: kind === 'jump' ? continuesSession : true })}
          >
            <SelectTrigger
              size="sm"
              className="h-6 w-auto max-w-[11rem] text-xs"
              aria-label={t(kind === 'jump' ? 'forge.preview.failureTargetLabel' : 'forge.preview.restartTargetLabel')}
            >
              <SelectValue placeholder={t('forge.preview.failureTargetPlaceholder')} />
            </SelectTrigger>
            <SelectContent>
              {targets.map((candidate) => (
                <SelectItem key={candidate.id} value={candidate.id}>{stageOptionLabel(t, candidate)}</SelectItem>
              ))}
              {groupTargets.map(g => <SelectItem key={g.id} value={g.id}>{groupTargetLabel(t, g)}</SelectItem>)}
            </SelectContent>
          </Select>
        ) : null}
        {kind === 'jump' && !group && !groupTargets.some(g => g.id === currentTarget) ? (
          <label className="inline-flex items-center gap-1.5 text-muted-foreground">
            <Checkbox
              className="size-3.5"
              checked={continuesSession}
              disabled={disabled}
              onCheckedChange={(checked) => void apply('jump', { target: currentTarget, continueSession: checked === true })}
            />
            {t('forge.preview.continueSessionLabel')}
          </label>
        ) : null}
        {saving ? <Loader2 className="size-3 animate-spin text-muted-foreground" aria-label={t('common.loading')} /> : null}
      </div>
      {error ? <p role="alert" className="mt-1 text-xs text-destructive">{error}</p> : null}
      {entry && (kind === 'retry' || needsTarget || (member && kind === 'end')) && (
        <p className="mt-1 break-words text-xs text-muted-foreground">{failureLabel(t, entry.stage, workflow)}</p>
      )}
      {!editable && subject.id && conversationActive ? (
        <p className="mt-1 text-[0.7rem] text-muted-foreground">{t('forge.preview.conversationActiveHint')}</p>
      ) : null}
    </div>
  );
}

/// Spec → 蓝图投影(§6.3/§7.2:对话与图同屏生长)。纯前端投影,Spec
/// 结构事件(轮完成存档刷新)驱动整图重建——≤10 节点,重建成本可忽略,
/// 与 token 流完全解耦。
///
/// 阶段名是卡片标题，「角色 · 失败去向」是第二行；链尾接「结束」端点。失败即终止的
/// 阶段有一条失败边指向「结束」，开启新一轮的指向「新一轮」端点，跳回前面阶段的连回
/// 那个阶段。重试原阶段是失败自环；人工复核是判定方式，而不是失败边。
function specToGraph(spec: ForgeSpecVm, t: TFunction): GraphVm {
  const nodes: GraphVm['nodes'] = [];
  const edges: GraphVm['edges'] = [];
  const idle = { code: 'draft', tone: 'neutral', icon: 'dot', resumable: false, blockingError: false } as const;
  const entries = forgeIndexedStages(spec);
  const addWorker = (entry: ForgeIndexedStage) => {
    const { stage } = entry;
    const role = stageRoleLabel(t, stage);
    nodes.push({
      id: entry.id,
      nodeId: entry.id,
      label: stageTitle(t, stage),
      nodeType: 'worker',
      runtimeDisplay: { ...idle, terminal: false },
      artifactCount: stage.outputKind === 'json' ? 1 : 0,
      attachmentCount: 0,
      current: false,
      retryable: false,
      attemptCount: 0,
      attempts: [],
      detail: `${role} · ${failureLabel(t, stage, spec.workflows?.[entry.workflowIndex])}`,
    });
  };
  // Marker appearance does not imply a sink: start, fork and join have outgoing links.
  const terminal = (id: string, label: string): GraphVm['nodes'][number] => ({
    id,
    label,
    nodeType: 'terminal',
    runtimeDisplay: { ...idle, terminal: true },
    artifactCount: 0,
    attachmentCount: 0,
    current: false,
    retryable: false,
    attemptCount: 0,
    attempts: [],
  });
  for (const [index, workflow] of (spec.workflows ?? []).entries()) {
    const steps = entries.filter(e => e.workflowIndex === index);
    if (!steps.length) continue;
    const prefix = `$forge:${workflow.id || index}:`;
    const groups = new Map((workflow.parallelGroups ?? []).map(g => [g.id, g]));
    const inlet = (id: string) => groups.has(id) ? `${prefix}fork:${id}` : id;
    const outlet = (id: string) => groups.has(id) ? `${prefix}join:${id}` : id;
    const owner = new Map<string, string>();
    const connect = (from: string, to: string, label = 'success') => edges.push({from, to, label});
    const failure = (from: string, strategy: ForgeOnFailureVm, end: string) => {
      const kind = forgeOnFailureKind(strategy);
      if (kind === 'retry') connect(from, from, 'failure');
      if (kind === 'end') connect(from, end, 'failure');
      if (kind === 'new-round' || kind === 'new-round-from') connect(from, NEW_ROUND_NODE, 'failure');
      if (kind === 'jump') {
        const target = forgeOnFailureTarget(strategy);
        if (target) connect(from, inlet(target), 'failure');
      }
    };
    for (const group of groups.values()) {
      for (const branch of group.branches) for (const member of branch.stages) owner.set(member, group.id);
    }
    const outer = [...new Set(steps.map(s => owner.get(s.id) ?? s.id))];
    const byId = new Map(steps.map(step => [step.id, step]));
    const start = `${prefix}start`;
    nodes.push(terminal(start, t('workflowEditor.nodeLabels.start')));
    connect(start, inlet(outer[0]));
    // ELK breaks cycles by model order. Emit the success path, with feedback
    // links pointing backwards, just as the authoring graph does.
    for (const id of outer) {
      const group = groups.get(id);
      if (!group) {
        addWorker(byId.get(id)!);
        continue;
      }
      const fork = inlet(id), join = outlet(id);
      nodes.push(terminal(fork, t('forge.preview.parallelFork', {id, cap: group.maxParallel})));
      for (const branch of group.branches) {
        let previous = fork;
        for (const member of branch.stages) {
          const step = byId.get(member);
          if (!step) continue;
          addWorker(step);
          connect(previous, member);
          previous = member;
        }
        connect(previous, join);
      }
      nodes.push(terminal(join, t('forge.preview.parallelJoin', {id})));
      if (group.onFailure === 'retry') connect(join, fork, 'failure');
      else failure(join, group.onFailure, END_NODE);
    }
    outer.forEach((id, i) => connect(outlet(id), outer[i + 1] ? inlet(outer[i + 1]) : END_NODE));
    for (const step of steps) {
      const group = owner.get(step.id);
      // A failed leaf settles its own branch, never ends the entire run directly.
      if (!group || step.stage.onFailure !== 'end') failure(step.id, step.stage.onFailure, END_NODE);
    }
  }
  if (edges.some((edge) => edge.to === END_NODE)) nodes.push(terminal(END_NODE, t('workflowEditor.nodeLabels.end')));
  if (edges.some((edge) => edge.to === NEW_ROUND_NODE)) nodes.push(terminal(NEW_ROUND_NODE, t('status.new-round')));
  return { nodes, edges, groups: [] };
}

/** 蓝图画布的适配边距（每侧）：画布外框已经留白，不再让适配视图重复留白。 */
const BLUEPRINT_FIT_PADDING = 0.05;
/** 蓝图画布高度的下限与上限（像素）：上限之内卡片按接近原始大小显示，超出后缩小。 */
const BLUEPRINT_MIN_HEIGHT = 230;
const BLUEPRINT_MAX_HEIGHT = 560;

/// 蓝图画布的高度：按「阶段卡片纵向堆叠 + 端点 + 布局留白」的内容高度，反推出让
/// 适配缩放落在上限附近所需的画布高度，并封顶。
///
/// `GraphView` 跟随父容器高度（其它页面把它放在撑满高度的容器里）；这里的父容器在
/// 滚动区里，必须自己给出确定高度，否则画布塌缩成一条线——图渲染了却看不见。
function forgeGraphHeight(graph: GraphVm): number {
  // The projection is already in success-topology order. Budget the longest
  // path, not the sum of parallel siblings or a failure/retry detour.
  const predecessors = new Map<string, string[]>();
  for (const edge of graph.edges) {
    if (edge.label !== 'success') continue;
    const incoming = predecessors.get(edge.to);
    if (incoming) incoming.push(edge.from);
    else predecessors.set(edge.to, [edge.from]);
  }
  const bottom = new Map<string, number>();
  for (const node of graph.nodes) {
    const top = Math.max(0, ...(predecessors.get(node.id) ?? []).map(id => (bottom.get(id) ?? 0) + LAYER_SPACING));
    bottom.set(node.id, top + (node.nodeType === 'worker' ? NODE_HEIGHT : TERMINAL_NODE_HEIGHT));
  }
  const content = Math.max(0, ...bottom.values()) + LAYOUT_PADDING * 2;
  const height = Math.ceil(content * WORKFLOW_FIT_MAX_ZOOM / (1 - BLUEPRINT_FIT_PADDING * 2));
  return Math.min(BLUEPRINT_MAX_HEIGHT, Math.max(BLUEPRINT_MIN_HEIGHT, height));
}

function ForgeSpecGraph({
  spec,
  changedStageIds,
  focusedStageId,
  onFocusStage,
}: {
  spec: ForgeSpecVm;
  changedStageIds: ReadonlySet<string>;
  focusedStageId: string | null;
  onFocusStage: (stageId: string) => void;
}) {
  const { t } = useTranslation();
  // 侧栏又窄又高：蓝图默认纵向排布（自动方向会选横向，把卡片缩到看不清）；
  // 画布控件里仍然可以切换，且只影响这一张图。
  const [direction, setDirection] = useState<WorkflowGraphDirectionPreference>('vertical');
  const graph = useMemo(() => specToGraph(spec, t), [spec, t]);
  const height = useMemo(() => forgeGraphHeight(graph), [graph]);
  const handleNodeSelect = useCallback((node: GraphVm['nodes'][number]) => {
    if (node.nodeType === 'worker') onFocusStage(node.id);
  }, [onFocusStage]);
  if (graph.nodes.length === 0) return null;
  return (
    <div data-forge-spec-graph className="mb-3" style={{ height }}>
      <WorkflowGraphDirectionProvider value={{ preference: direction, setPreference: setDirection }}>
        <GraphView
          graph={graph}
          variant="workflow"
          allowFullscreen={false}
          density="compact"
          fitPadding={BLUEPRINT_FIT_PADDING}
          highlightedNodeIds={changedStageIds}
          selectedNodeId={focusedStageId}
          onNodeSelect={handleNodeSelect}
        />
      </WorkflowGraphDirectionProvider>
    </div>
  );
}
