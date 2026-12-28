import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useReducer, type Dispatch, type MutableRefObject, type SetStateAction } from 'react';
import { forgeCompile, forgeGetSpec, forgeLaunchTrial, forgeStartTrial, subscribeForgeTurnSettled } from '@/api';
import type { ForgeTurnSettledEventVm } from '@/api/client';
import { createAcpPromptId } from '@/lib/acp-event-normalization';
import { forgeRepairActive, forgeRepairReducer, initialForgeRepairState, isDependencyError, type ForgeRepairEvent, type ForgeRepairState } from '@/lib/forge-repair-loop';
import { changedForgeStageIds, forgeSpecContentKey } from '@/lib/forge-spec';
import { RefreshSingleFlight } from '@/lib/refresh-single-flight';
import type { AcpPromptSubmitResult } from '@/components/acp/ACPChatDialog';
import type { ForgeCompileOutcomeVm, ForgeSpecVm, ForgeTrialInfo, WorkflowTemplateStore } from '@/types';

export type ForgeCompileSaved = Extract<ForgeCompileOutcomeVm, { status: 'saved' }>;
type FirstCompile = { catchUp?: Promise<boolean> };

/** What a finished trial request resolved to; the panel decides how to present it. */
export type ForgeTrialResult =
  | { status: 'started'; locator: { projectId: string; taskId: string; taskUuid: string; runId: string } }
  | { status: 'stale'; current: ForgeTrialInfo }
  | { status: 'failed'; error: unknown };

/** 会话内互斥的操作进行态：保存、试运行、确认生成、依赖审核、改失败策略。 */
export type ForgePreviewBusy = 'compile' | 'trial' | 'confirm' | 'dependencies' | 'answer-review' | 'stage' | 'draft-repair' | null;

export type ForgePreviewAdoptionState = { pending: ReadonlySet<string>; notice: 'busy' | 'unavailable' | null };
export const NO_FORGE_ADOPTION: ForgePreviewAdoptionState = { pending: new Set(), notice: null };

/** 头部待澄清数的轻量投影：未加载不显示 0，错误不冒充零。 */
export interface ForgeQuestionCountProjection {
  status: 'loading' | 'ready' | 'error';
  count: number | null;
  revision: number | null;
}

/**
 * True when the summary has already seen a newer draft revision than the body on screen.
 * The old body stays readable, but nothing that depends on it may be sent: a recommendation
 * written against revision 2 is not an answer to the question list of revision 3. It clears
 * as soon as the body catches up.
 */
export function forgeBodyLagging(spec: ForgeSpecVm | null | undefined, summary: ForgeQuestionCountProjection): boolean {
  const body = spec?.revision;
  const known = summary.revision;
  return body !== undefined && known !== null && body < known;
}

export interface ForgePreviewSessionInput {
  projectId: string;
  taskId: string;
  taskUuid: string;
  /** 会话作用域内的读取键（预览 Tab 的 resource key）。 */
  key: string;
  submitPrompt?: (prompt: string, promptId?: string) => Promise<AcpPromptSubmitResult>;
  onWorkflowTemplatesChange?: (store: WorkflowTemplateStore) => void;
  /** 头部待澄清数的轻量摘要读取器；缺省时不投影待办数。 */
  readSpecSummary?: typeof import('@/api').forgeGetSpecSummary;
}

/**
 * 铸造会话的宿主状态：Spec 存档投影、轮次收口订阅与保存修正回路。
 *
 * 回路原来由 ForgePreviewPanel 持有，右栏只渲染活动 Tab——切页签或收起右栏即卸载
 * 预览，在途修正轮随之丢失。移到会话宿主（ConversationRunPage）后，回路与订阅的
 * 生命周期跟随会话而不是 Tab：同会话切页签/收右栏/看历史不打断；关闭会话、换任务
 * 或进程重启不安排新的模型调用。面板只消费投影并提交意图（`ForgePreviewPanel` 的
 * `session` prop）；没有宿主注入时（独立嵌入/测试）面板用同一个 hook 自建一份。
 *
 * 事实源不变：对话记录与 Spec 存档是权威，回路状态不落盘、不持久排队。
 */
export interface ForgePreviewSession {
  key: string;
  readonly ownerMounted: { readonly current: boolean };
  /** 存档投影；`undefined` 未加载，`null` 会话尚无草稿。 */
  spec: ForgeSpecVm | null | undefined;
  needsPreview: boolean;
  loadError: unknown | null;
  turnSync: 'connecting' | 'registered' | 'ready' | 'failed';
  /** 订阅失败后的重试入口（面板提示条按钮）。 */
  retryTurnSync: () => void;
  /** 只有能接收收口通知时，面板才可经对话栏发起新一轮。 */
  submitTurn: ((prompt: string, promptId?: string) => Promise<AcpPromptSubmitResult>) | undefined;
  compileResult: ForgeCompileSaved | null;
  setCompileResult: Dispatch<SetStateAction<ForgeCompileSaved | null>>;
  compiledSpecKey: string | null;
  setCompiledSpecKey: Dispatch<SetStateAction<string | null>>;
  busy: ForgePreviewBusy;
  setBusy: Dispatch<SetStateAction<ForgePreviewBusy>>;
  /** 结构化错误事实（命令错误对象或 {code}）；面板按界面语言解析文案。 */
  actionError: unknown | null;
  setActionError: Dispatch<SetStateAction<unknown | null>>;
  deltaNotice: 'titleSyncPending' | 'baselineTooLarge' | 'deltaUnconfirmed' | 'deltaInvalid' | 'turnFailed' | 'turnCancelled' | 'draftRepairUnavailable' | 'draftUnchanged' | null;
  setDeltaNotice: Dispatch<SetStateAction<ForgePreviewSession['deltaNotice']>>;
  changedStageIds: ReadonlySet<string>;
  setChangedStageIds: Dispatch<SetStateAction<ReadonlySet<string>>>;
  adoption: ForgePreviewAdoptionState;
  setAdoption: Dispatch<SetStateAction<ForgePreviewAdoptionState>>;
  pendingAdoption: MutableRefObject<string | null>;
  confirmingPrompt: MutableRefObject<string | null>;
  repairDraft: (target: ForgeSpecVm) => void;
  snapshotRef: MutableRefObject<{ spec: ForgeSpecVm | null | undefined; needsPreview: boolean }>;
  repair: ForgeRepairState;
  dispatchRepair: Dispatch<ForgeRepairEvent>;
  questionCount: ForgeQuestionCountProjection;
  /** The on-screen body is older than a revision the summary already knows about. */
  bodyLagging: boolean;
  /** 定位待澄清区的请求水位：头部/图标入口每次打开预览时 +1，面板滚动到首个问题。 */
  questionFocusNonce: number;
  requestQuestionFocus: () => void;
  consumeQuestionFocus: (nonce: number) => boolean;
  /** 读存档（single-flight）；失败时保留已有内容并返回 undefined。 */
  loadSpec: (invalidate?: boolean) => Promise<ForgeSpecVm | null | undefined>;
  /** revision 单调合并的存档接受；`definitionReceipt` 见面板原注释。 */
  acceptSpec: (next: ForgeSpecVm | null, definitionReceipt?: boolean) => boolean;
  acceptDefinition: (next: ForgeSpecVm) => boolean;
  /** 保存编译：无会话输入时拒绝（不伪造成功回执）。 */
  save: (target: ForgeSpecVm, copy?: { workflowId: string; name: string }) => Promise<void>;
  stopRepair: () => void;
  copyTarget: string | null;
  setCopyTarget: Dispatch<SetStateAction<string | null>>;
  /**
   * The template a trial this user started is still creating or launching for, or null.
   * A request for another template does not block this one: each trial belongs to one
   * reviewed template revision, so a stale in-flight request never locks a replacement.
   */
  trialPending: string | null;
  /**
   * Start one trial for an already reviewed template revision. The request belongs to the
   * task session, not the visible tab: switching away never releases it, so the same user
   * action cannot create a second task or spend model quota twice.
   */
  startTrial: (review: ForgeTrialInfo, intent: string) => Promise<void>;
  /** Result of the latest trial request, for the caller to navigate or show a reason. */
  takeTrialResult: () => ForgeTrialResult | null;
  /** 阶段 CAS 冲突后的重读与报错：面板卡片经此回调收敛。 */
  onStageConflict: (error: unknown) => Promise<void>;
}

export interface ForgePreviewSessionScope {
  /** keyedScope：任务实例身份令牌（project:task:taskUuid）。宿主以它作为 keyed host 的 key，变化即整域重建。 */
  keyedScope: string;
  /** 当前会话是否有活动操作（打开的预览 Tab / 在途修正轮）需要全文投影。 */
  active: boolean;
}

/**
 * 宿主持有的铸造会话状态。`input` 为 null 时实例惰性化（不订阅、不读取、不发
 * 修正轮）；面板已注入宿主 session 时以 null 占位调用，保证 hook 调用顺序稳定。
 *
 * `t` 不随输入传递：错误文案在面板渲染层按当前语言解析（`actionError` 存结构化
 * error，由面板本地化），宿主回调只携带事实。
 */
export function useForgePreviewSession(input: ForgePreviewSessionInput | null, scope: ForgePreviewSessionScope): ForgePreviewSession {
  const keyedScope = scope.keyedScope;
  const [snapshot, setSnapshot] = useState<{ spec: ForgeSpecVm | null | undefined; needsPreview: boolean }>({ spec: undefined, needsPreview: false });
  const snapshotRef = useRef(snapshot);
  const missingProjection = useRef({ dependencies: false, diagnostics: false, decisions: false });
  const draftTurn = useRef<string | null>(null);
  const settledDraftTurn = useRef<string | null>(null);
  const [loadError, setLoadError] = useState<unknown | null>(null);
  const [compileResult, setCompileResult] = useState<ForgeCompileSaved | null>(null);
  const [compiledSpecKey, setCompiledSpecKey] = useState<string | null>(null);
  const [busy, setBusy] = useState<ForgePreviewBusy>(null);
  // Synchronous mirror: call-time guards must see the value before React commits a re-render.
  const busyRef = useRef<ForgePreviewBusy>(null);
  busyRef.current = busy;
  // Declared before any operation that reports into this session: a result that arrives
  // after the session owner unmounted belongs to no task and must be dropped.
  const ownerMounted = useRef(true);
  // A commit observed during validation must be reconciled before sending its repair prompt.
  const firstCompile = useRef<FirstCompile | null>(null);
  const [copyTarget, setCopyTarget] = useState<string | null>(null);
  const [actionError, setActionError] = useState<unknown | null>(null);
  const [deltaNotice, setDeltaNotice] = useState<ForgePreviewSession['deltaNotice']>(null);
  const [repair, dispatchRepair] = useReducer(forgeRepairReducer, initialForgeRepairState);
  const [changedStageIds, setChangedStageIds] = useState<ReadonlySet<string>>(() => new Set());
  const [adoption, setAdoption] = useState<ForgePreviewAdoptionState>(NO_FORGE_ADOPTION);
  // One in-flight trial per task session. It outlives the preview tab, so a tab switch
  // can neither release the request nor let the user launch the same trial twice. The
  // value is the template the request is for, so another template stays launchable.
  const [trialPending, setTrialPending] = useState<string | null>(null);
  const trialPendingRef = useRef<string | null>(null);
  const trialResult = useRef<ForgeTrialResult | null>(null);
  const [questionCount, setQuestionCount] = useState<ForgeQuestionCountProjection>({ status: 'loading', count: null, revision: null });
  const [questionFocusNonce, setQuestionFocusNonce] = useState(0);
  const requestQuestionFocus = useCallback(() => setQuestionFocusNonce(n => n + 1), []);
  const handledFocus = useRef(0);
  const consumeQuestionFocus = useCallback((nonce: number) => {
    if (nonce <= handledFocus.current) return false;
    handledFocus.current = nonce;
    return true;
  }, []);
  const questionCountRef = useRef(questionCount);
  const acceptQuestionCount = useCallback((revision: number, count: number) => {
    if (revision < (questionCountRef.current.revision ?? 0)) return;
    const next = { status: 'ready', count, revision } as const;
    questionCountRef.current = next;
    setQuestionCount(next);
  }, []);
  const pendingAdoption = useRef<string | null>(null);
  const confirmingPrompt = useRef<string | null>(null);
  const [turnSync, setTurnSync] = useState<'connecting' | 'registered' | 'ready' | 'failed'>('connecting');
  const retryTurnSync = useCallback(() => setTurnSync('connecting'), []);
  const [reads] = useState(() => new RefreshSingleFlight());
  const active = scope.active && input != null;

  // 换任务实例（keyedScope 变化）由宿主以 <host key={keyedScope}> 承担：key 变化触发
  // React 卸载/重建整个状态域——旧 repair 的事件被卸载清理丢弃，不会投递到新实例。
  // 这里不做同 render 的逐 state 手工重置。

  const acceptSpec = useCallback((next: ForgeSpecVm | null, definitionReceipt = false) => {
    const { spec: previous, needsPreview: pending } = snapshotRef.current;
    if ((next?.revision ?? 0) < (questionCountRef.current.revision ?? 0)) return false;
    // Candidates are frozen at task creation. A field-level CAS can skip another author's
    // dependency review, so even an adjacent revision must never borrow the previous plan.
    const dependencies = definitionReceipt && (missingProjection.current.dependencies || !!previous?.dependencyCandidates?.length)
      && !(next?.dependencyCandidates?.length && next.dependencyPlan?.length);
    const diagnostics = definitionReceipt && (missingProjection.current.diagnostics || previous?.diagnostics !== undefined) && next?.diagnostics === undefined;
    // Definition-only receipts cannot attest that decisions were checked. Refresh the full
    // projection before exposing publication or trial controls.
    const decisions = definitionReceipt && (missingProjection.current.decisions || !!previous?.answeredQuestions?.length)
      && next?.answerReviewRequired === undefined;
    const incomplete = dependencies || diagnostics || decisions;
    if (incomplete && !pending && next?.revision === previous?.revision) return true;
    missingProjection.current = { dependencies, diagnostics, decisions };
    const accepted = { spec: next, needsPreview: incomplete };
    snapshotRef.current = accepted;
    setSnapshot(accepted);
    acceptQuestionCount(next?.revision ?? 0, next?.openQuestions?.length ?? 0);
    return true;
  }, [acceptQuestionCount]);

  const readSpec = useCallback(async (): Promise<ForgeSpecVm | null | undefined> => {
    if (!input) return undefined;
    const generation = reads.generation(keyedScope);
    try {
      const next = await forgeGetSpec(input.projectId, input.taskId, input.taskUuid);
      // 迟到的响应不覆盖更新的读取结果。
      if (!reads.isCurrent(keyedScope, generation)) return undefined;
      if (missingProjection.current.dependencies && !(next?.dependencyCandidates?.length && next.dependencyPlan?.length)) {
        setLoadError({ code: 'workflow-dependency.review-required' });
        return undefined;
      }
      if ((missingProjection.current.decisions && (!next?.answeredQuestions?.length || next.answerReviewRequired === undefined))
        || (missingProjection.current.diagnostics && next?.diagnostics === undefined) || !acceptSpec(next)) {
        setLoadError({ code: 'forge/revision-conflict' });
        return undefined;
      }
      setLoadError(null);
      return next;
    } catch (error) {
      if (!reads.isCurrent(keyedScope, generation)) return undefined;
      setLoadError(error);
      return undefined;
    }
  }, [acceptSpec, input, keyedScope, reads]);

  // Registration and settlements invalidate reads started before them; manual retries
  // can join. Only the latest caller can declare the registered preview synchronized.
  const loadGenerationRef = useRef(0);
  const loadSpec = useCallback(async (invalidate = true) => {
    const generation = ++loadGenerationRef.current;
    const next = await reads.run(keyedScope, readSpec, invalidate);
    if (generation !== loadGenerationRef.current) return undefined;
    setTurnSync(state => state === 'registered' || state === 'ready'
      ? next === undefined ? 'registered' : 'ready'
      : state);
    return next;
  }, [keyedScope, readSpec, reads]);

  const acceptDefinition = useCallback((next: ForgeSpecVm) => {
    if (!acceptSpec(next, true)) return false;
    // Refresh the preview independently of the completed save or repair. Retry is a read only.
    if (snapshotRef.current.needsPreview) void loadSpec();
    return true;
  }, [acceptSpec, loadSpec]);

  /** 阶段 CAS 冲突后的重读与报错（错误存结构化事实，面板按语言解析）。 */
  const onStageConflict = useCallback(async (error: unknown) => {
    setActionError(error);
    await loadSpec();
  }, [loadSpec]);

  const compileSpec = useCallback(
    (target: ForgeSpecVm, repairAttempt: number, copy?: { workflowId: string; name: string }) => {
      // 无会话输入时不伪造保存回执：以命令级错误拒绝，面板照常显示。
      if (!input) return Promise.reject(new Error('forge.preview.session-inactive'));
      // Candidate provenance and suggestions belong to the archive, not to the writable definition.
      const { answeredQuestions: _answers, answerReviewRequired: _review, dependencyCandidates: _c, dependencyPlan: _p, publications: _pub, diagnostics: _d, draftRepairPrompt: _prompt, ...definition } = target;
      const owner = { taskId: input.taskId, taskUuid: input.taskUuid };
      return copy
        ? forgeCompile(input.projectId, definition, owner, repairAttempt, copy)
        : forgeCompile(input.projectId, definition, owner, repairAttempt);
    },
    [input],
  );

  // 订阅与回路步骤在宿主存活期间只读最新值,不因回调身份变化重新订阅或重复执行。
  // A body behind the known revision may be read, but nothing may be sent from it. Every
  // send goes through this one gate, so recommendations and repair prompts cannot escape it.
  const submitTurn = input?.submitPrompt && turnSync === 'ready' && !loadError && !forgeBodyLagging(snapshot.spec, questionCount)
    ? input.submitPrompt : undefined;
  const submitPromptRef = useRef(submitTurn);
  submitPromptRef.current = submitTurn;
  const onWorkflowTemplatesChangeRef = useRef(input?.onWorkflowTemplatesChange);
  onWorkflowTemplatesChangeRef.current = input?.onWorkflowTemplatesChange;
  const loadSpecRef = useRef(loadSpec);
  loadSpecRef.current = loadSpec;
  const compileSpecRef = useRef(compileSpec);
  compileSpecRef.current = compileSpec;

  const repairDraft = useCallback(async (target: ForgeSpecVm) => {
    if (!submitTurn || !target.draftRepairPrompt || !target.diagnostics?.length || snapshotRef.current.spec !== target
      || snapshotRef.current.needsPreview || draftTurn.current || busy || firstCompile.current || forgeRepairActive(repair)) return;
    const id = createAcpPromptId();
    draftTurn.current = id;
    setBusy('draft-repair');
    setActionError(null);
    setDeltaNotice(null);
    const result = await Promise.resolve().then(() => submitTurn(target.draftRepairPrompt!, id)).catch(() => 'unavailable');
    if (draftTurn.current === id && settledDraftTurn.current !== id && result !== 'accepted') {
      draftTurn.current = null;
      setBusy(null);
      setDeltaNotice('draftRepairUnavailable');
    }
  }, [submitTurn, busy, repair]);

  const showSaved = useCallback((saved: ForgeCompileSaved, specKey: string) => {
    if (saved.spec && !acceptDefinition(saved.spec)) return;
    setCompileResult(saved);
    setCompiledSpecKey(saved.spec ? forgeSpecContentKey(saved.spec) : specKey);
    setActionError(null);
    if (saved.templates) onWorkflowTemplatesChangeRef.current?.(saved.templates);
  }, [acceptDefinition]);
  const save = useCallback(async (target: ForgeSpecVm, copy?: { workflowId: string; name: string }) => {
    if (snapshotRef.current.spec !== target || snapshotRef.current.needsPreview || target.diagnostics?.length || draftTurn.current || firstCompile.current || busy || forgeRepairActive(repair)) return;
    const operation: FirstCompile = {};
    firstCompile.current = operation;
    setBusy('compile');
    setActionError(null);
    setDeltaNotice(null);
    dispatchRepair({ type: 'reset' });
    if (!copy) {
      setCompileResult(null);
      setCompiledSpecKey(null);
    }
    try {
      const outcome = await compileSpec(target, 1, copy);
      if (firstCompile.current !== operation) return;
      while (outcome.status === 'repairable' && operation.catchUp) {
        const catchUp = operation.catchUp;
        const current = await catchUp;
        if (firstCompile.current !== operation) return;
        if (operation.catchUp !== catchUp) continue;
        if (!current) { setActionError({ code: 'forge/revision-conflict' }); return; }
        break;
      }
      if (outcome.status === 'saved') {
        if (copy && (target.workflows?.length ?? 0) > 1) {
          if (outcome.spec && !acceptDefinition(outcome.spec)) return;
          setCompileResult(null);
          setCompiledSpecKey(null);
          if (outcome.templates) onWorkflowTemplatesChangeRef.current?.(outcome.templates);
        } else showSaved(outcome, forgeSpecContentKey(target));
        setCopyTarget(null);
      } else if ((target.revision ?? 0) < (questionCountRef.current.revision ?? 0)) {
        // The first compiler result describes an earlier draft. Do not send its errors to the model.
        setActionError({ code: 'forge/revision-conflict' });
      } else if (copy) setActionError(outcome.errors);
      else dispatchRepair({ type: 'repair-needed', promptId: createAcpPromptId(), prompt: outcome.repairPrompt, errors: outcome.errors });
    } catch (error) {
      if (firstCompile.current !== operation) return;
      const failure = error as { code?: string; params?: { workflow?: string } } | null;
      if ((failure?.code === 'forge/target-unavailable' || failure?.code === 'forge/role-revision-conflict') && failure.params?.workflow) {
        setCopyTarget(failure.params.workflow);
      }
      setActionError(error);
      // A failed batch may have durably published earlier members.
      await loadSpecRef.current();
    } finally {
      if (firstCompile.current === operation) {
        firstCompile.current = null;
        setBusy(null);
      }
    }
  }, [acceptDefinition, busy, compileSpec, repair, showSaved]);
  const showSavedRef = useRef(showSaved);
  showSavedRef.current = showSaved;

  // Read the live scope at call time. `input` is a fresh object per render and the task
  // can change under a long-lived session; a captured first-render scope would send a
  // trial to the previous project.
  const inputRef = useRef(input);
  inputRef.current = input;
  const startTrial = useCallback(async (review: ForgeTrialInfo, intent: string) => {
    const scope = inputRef.current;
    const draft = snapshotRef.current.spec;
    if (!scope || !draft?.revision || snapshotRef.current.needsPreview || draft.answerReviewRequired) return;
    // Re-read the live flags at call time: a double click fires twice before React re-renders.
    // A trial for the same template that is already in flight is the same user action.
    if (trialPendingRef.current === review.templateId || busyRef.current !== null) return;
    trialPendingRef.current = review.templateId;
    setTrialPending(review.templateId);
    setActionError(null);
    let result: ForgeTrialResult;
    try {
      // Creation confirms this user action even if the preview is no longer visible.
      const trial = await forgeStartTrial(scope.projectId, review.templateId, review.revision, intent,
        { taskId: scope.taskId, taskUuid: scope.taskUuid, draftRevision: draft.revision });
      const run = await forgeLaunchTrial(trial.projectId, trial.taskId, trial.taskUuid);
      result = { status: 'started', locator: { projectId: trial.projectId, taskId: trial.taskId, taskUuid: trial.taskUuid, runId: run.id } };
    } catch (error) {
      const stale = error as { code?: string; params?: { current?: ForgeTrialInfo } } | null;
      result = stale?.code === 'forge/stale-trial' && stale.params?.current?.templateId === review.templateId
        ? { status: 'stale', current: stale.params.current }
        : { status: 'failed', error };
    } finally {
      // Always release the lock: a settled request is settled even if its panel went away.
      // Only the result delivery below is scoped to a live owner. Release only this
      // request's own lock so a concurrent trial for another template keeps its own.
      if (trialPendingRef.current === review.templateId) {
        trialPendingRef.current = null;
        setTrialPending(null);
      }
    }
    // A result that outlived its session owner, or arrived after the task changed, is
    // dropped; it must not reach another task. Compare stable identity, not object
    // identity: a fresh `input` object for the same task is still the same task.
    const now = inputRef.current;
    const sameTask = now !== null && now !== undefined
      && now.projectId === scope.projectId && now.taskId === scope.taskId && now.taskUuid === scope.taskUuid;
    if (!ownerMounted.current || !sameTask) return;
    trialResult.current = result;
  }, []);

  // 轮次收口:重读存档刷新投影,标出这一轮改动的阶段,并把结果交给修正回路(只在回路
  // 等待这一轮时生效)。收口也同步头部的待澄清数(同 revision 的已读事实)。
  const handleTurnSettledRef = useRef((_event: ForgeTurnSettledEventVm) => {});
  handleTurnSettledRef.current = (event) => {
    if (event.promptId && event.promptId === settledDraftTurn.current) return;
    const unconfirmed = event.error?.code === 'forge/turn-unconfirmed';
    const handBack = unconfirmed && event.promptId == null;
    if (draftTurn.current && (event.promptId === draftTurn.current || handBack)) {
      const id = draftTurn.current;
      settledDraftTurn.current = id;
      const before = snapshotRef.current.spec;
      setDeltaNotice(unconfirmed ? 'deltaUnconfirmed' : event.outcome === 'cancelled' ? 'turnCancelled' : event.outcome === 'failed' ? 'turnFailed'
        : event.error?.code === 'forge/title-sync-pending' ? 'titleSyncPending' : event.error ? 'deltaInvalid'
        : !event.specUpdated ? 'draftUnchanged' : null);
      void loadSpecRef.current().then(next => {
        if (draftTurn.current !== id) return;
        if (next) setChangedStageIds(changedForgeStageIds(before, next));
        draftTurn.current = null;
        setBusy(null);
      });
      return;
    }
    // Active repair owns its one post-settlement archive read. Ordinary refreshes must
    // not invalidate that read when a previous turn or duplicate notification arrives.
    if (confirmingPrompt.current && (event.promptId === confirmingPrompt.current || handBack)) {
      confirmingPrompt.current = null;
      setBusy(null);
      if (!event.specUpdated && !event.error && event.outcome === 'completed') setActionError({ code: 'forge.confirm-failed' });
    }
    const titlePending = event.specUpdated && event.error?.code === 'forge/title-sync-pending';
    if (titlePending) setDeltaNotice('titleSyncPending');
    if (!forgeRepairActive(repair)) {
      const before = snapshotRef.current.spec;
      const refresh = scopeActiveRef.current ? loadSpecRef.current().then(next => {
        if (next) setChangedStageIds(changedForgeStageIds(before, next));
        return next !== undefined;
      }) : loadSummary();
      if (firstCompile.current && event.specUpdated) firstCompile.current.catchUp = refresh;
      if (event.promptId && event.promptId === pendingAdoption.current) {
        pendingAdoption.current = null;
        setAdoption(NO_FORGE_ADOPTION);
      }
      if (event.outcome === 'cancelled') setDeltaNotice('turnCancelled');
      else if (event.outcome === 'failed') setDeltaNotice('turnFailed');
      else if (titlePending) setDeltaNotice('titleSyncPending');
      else if (event.error?.code === 'forge/baseline-too-large') setDeltaNotice('baselineTooLarge');
      else if (event.error && isDependencyError(event.error.code)) {
        setDeltaNotice(null);
        setActionError({ code: event.error.code });
      } else if (event.error) setDeltaNotice(event.error.code === 'forge/turn-unconfirmed' ? 'deltaUnconfirmed' : 'deltaInvalid');
      else if (event.specUpdated) setDeltaNotice(null);
      return;
    }
    dispatchRepair({
      type: 'turn-settled',
      promptId: event.promptId,
      unconfirmed: event.error?.code === 'forge/turn-unconfirmed',
      outcome: event.outcome,
      specUpdated: event.specUpdated,
      invalidDelta: !event.specUpdated && Boolean(event.error),
    });
  };

  const shouldListen = input != null && turnSync !== 'failed';
  const listenProjectId = input?.projectId;
  const listenTaskId = input?.taskId;
  const listenTaskUuid = input?.taskUuid;
  const summaryKey = `summary:${keyedScope}`;
  const reader = input?.readSpecSummary;
  const loadSummary = useCallback(() => {
    if (!reader || !listenProjectId || !listenTaskId || !listenTaskUuid) return;
    const generation = reads.generation(summaryKey);
    return reads.run(summaryKey, async () => {
      const before = questionCountRef.current;
      try {
        const summary = await reader(listenProjectId, listenTaskId, listenTaskUuid);
        if (!reads.isCurrent(summaryKey, generation)) return false;
        acceptQuestionCount(summary?.revision ?? 0, summary?.openQuestionCount ?? 0);
        return true;
      } catch {
        if (reads.isCurrent(summaryKey, generation) && questionCountRef.current === before) {
          questionCountRef.current = { ...before, status: 'error' };
          setQuestionCount(questionCountRef.current);
        }
        return false;
      }
    }, true);
  }, [acceptQuestionCount, listenProjectId, listenTaskId, listenTaskUuid, reader, reads, summaryKey]);
  const scopeActiveRef = useRef(active);
  scopeActiveRef.current = active;
  // One derived fact shared by the send gate, the repair loop and the panel.
  const bodyLagging = forgeBodyLagging(snapshot.spec, questionCount);
  useEffect(() => {
    if (!shouldListen || !listenProjectId || !listenTaskId || !listenTaskUuid) return;
    let active = true;
    let dispose: (() => void) | null = null;
    void subscribeForgeTurnSettled((event) => {
      if (!active || event.projectId !== listenProjectId || event.taskId !== listenTaskId || event.taskUuid !== listenTaskUuid) return;
      handleTurnSettledRef.current(event);
    }).then(
      (unlisten) => {
        if (!active) return unlisten();
        dispose = unlisten;
        setTurnSync('registered');
        // Only a read started after registration covers commits missed before it. Read
        // only when a full projection is needed (open preview or in-flight repair);
        // otherwise the summary watermark below covers the header count.
        if (scopeActiveRef.current) void loadSpecRef.current();
        else void loadSummary();
      },
      () => {
        if (!active) return;
        setTurnSync('failed');
        if (!scopeActiveRef.current) void loadSummary();
      },
    );
    // A synchronous registration receipt needs only the authoritative read above.
    // Otherwise start the visible preview without waiting for listener setup or recovery.
    queueMicrotask(() => {
      if (active && !dispose && scopeActiveRef.current && snapshotRef.current.spec === undefined) void loadSpecRef.current(false);
    });
    return () => {
      active = false;
      dispose?.();
    };
  }, [shouldListen, listenProjectId, listenTaskId, listenTaskUuid, loadSummary]);

  // A hidden settlement loaded only the badge. Opening the preview must read the current
  // archive, except while the save loop itself owns that read.
  const previouslyVisible = useRef(active);
  useEffect(() => {
    const opened = active && !previouslyVisible.current;
    previouslyVisible.current = active;
    if (opened && !forgeRepairActive(repair)) void loadSpecRef.current(false);
  }, [active, repair]);

  // 回路的两个异步环节(发出修正轮、重新保存)由状态推进触发,结果再交回状态机。
  const repairStepRef = useRef<string | null>(null);
  const stopRepair = useCallback(() => {
    // Invalidate the async continuation at click time, not at the next passive effect.
    repairStepRef.current = null;
    dispatchRepair({ type: 'abort' });
  }, []);
  useLayoutEffect(() => {
    ownerMounted.current = true;
    return () => {
      ownerMounted.current = false;
      confirmingPrompt.current = null;
      draftTurn.current = null;
      trialPendingRef.current = null;
      trialResult.current = null;
      ++loadGenerationRef.current;
      reads.invalidate(keyedScope);
      reads.invalidate(summaryKey);
      firstCompile.current = null;
      repairStepRef.current = null;
    };
  }, [reads, keyedScope, summaryKey]);
  useEffect(() => {
    if (repair.status !== 'submitting' && repair.status !== 'recompiling') {
      // 离开异步环节后清掉标记:下一次回路可以复用同样的轮次编号。
      repairStepRef.current = null;
      return;
    }
    const step = `${repair.status}:${repair.promptId}`;
    // 同一步只执行一次(开发态 StrictMode 会把 effect 跑两遍)。
    if (repairStepRef.current === step) return;
    if (repair.status === 'submitting' && !submitPromptRef.current) {
      // Distinguish "cannot send at all" from "the body is behind, wait for it". The
      // first is a real stop; the second must not consume this step, so the effect runs
      // again once the caught-up body restores the submit gate.
      if (forgeBodyLagging(snapshotRef.current.spec, questionCountRef.current)) return;
      repairStepRef.current = step;
      dispatchRepair({ type: 'submit-settled', promptId: repair.promptId, result: 'unavailable' });
      return;
    }
    // Both asynchronous steps mark the same way; a held-back step never reaches this line.
    repairStepRef.current = step;
    if (repair.status === 'submitting') {
      submitPromptRef.current!(repair.prompt, repair.promptId).then(
        (result) => dispatchRepair({ type: 'submit-settled', promptId: repair.promptId, result }),
        () => dispatchRepair({ type: 'submit-settled', promptId: repair.promptId, result: 'unavailable' }),
      );
      return;
    }
    void (async () => {
      // 修正轮的增量已落档:重新保存前重读,用这一轮之后的存档。
      const before = snapshotRef.current.spec;
      const latest = await loadSpecRef.current();
      if (repairStepRef.current !== step) return;
      if (!latest) {
        dispatchRepair({ type: 'recompiled', promptId: repair.promptId, outcome: 'failed' });
        return;
      }
      try {
        setChangedStageIds(changedForgeStageIds(before, latest));
        const outcome = await compileSpecRef.current(latest, repair.nextAttempt);
        if (repairStepRef.current !== step) {
          // Stop cancels later steps, not a write the backend already accepted.
          if (ownerMounted.current && outcome.status === 'saved') void loadSpecRef.current();
          return;
        }
        if (outcome.status === 'saved') {
          showSavedRef.current(outcome, forgeSpecContentKey(latest));
          dispatchRepair({ type: 'recompiled', promptId: repair.promptId, outcome: 'saved' });
        } else {
          // The compile ran on `latest`, but the draft may have moved on while it was in
          // flight. Re-read before turning its errors into a prompt: errors from an older
          // revision are not instructions for the newer draft. The summary is not refreshed
          // while a repair is active, so the archive is the only authority here.
          const settled = await loadSpecRef.current();
          if (repairStepRef.current !== step) return;
          if (settled && (settled.revision ?? 0) > (latest.revision ?? 0)) {
            setActionError({ code: 'forge/revision-conflict' });
            dispatchRepair({ type: 'recompiled', promptId: repair.promptId, outcome: 'superseded' });
            return;
          }
          setCompileResult(null);
          setCompiledSpecKey(null);
          dispatchRepair({
            type: 'recompiled',
            promptId: repair.promptId,
            nextPromptId: createAcpPromptId(),
            outcome: 'repairable',
            errors: outcome.errors,
            prompt: outcome.repairPrompt,
          });
        }
      } catch {
        if (!ownerMounted.current) return;
        if (repairStepRef.current === step) dispatchRepair({ type: 'recompiled', promptId: repair.promptId, outcome: 'failed' });
        void loadSpecRef.current(); // A failed batch may still have committed earlier members.
      }
    })();
    // `bodyLagging` re-runs a submitting step that was held back, once the body catches up.
  }, [repair, bodyLagging]);

  return useMemo<ForgePreviewSession>(() => ({
    key: input?.key ?? '',
    ownerMounted,
    spec: snapshot.spec,
    needsPreview: snapshot.needsPreview,
    loadError,
    turnSync,
    retryTurnSync,
    submitTurn,
    compileResult,
    setCompileResult,
    compiledSpecKey,
    setCompiledSpecKey,
    busy,
    setBusy,
    actionError,
    setActionError,
    deltaNotice,
    setDeltaNotice,
    changedStageIds,
    setChangedStageIds,
    adoption,
    setAdoption,
    pendingAdoption,
    confirmingPrompt,
    repairDraft,
    snapshotRef,
    repair,
    dispatchRepair,
    questionCount,
    bodyLagging,
    questionFocusNonce,
    requestQuestionFocus,
    consumeQuestionFocus,
    loadSpec,
    acceptSpec,
    acceptDefinition,
    save,
    stopRepair,
    copyTarget,
    setCopyTarget,
    trialPending,
    startTrial,
    takeTrialResult: () => {
      const result = trialResult.current;
      trialResult.current = null;
      return result;
    },
    onStageConflict,
  }), [repairDraft, acceptDefinition, acceptSpec, actionError, adoption, bodyLagging, busy, changedStageIds, compileResult, compiledSpecKey, save, startTrial, stopRepair, copyTarget, deltaNotice, loadError, loadSpec, onStageConflict, questionCount, questionFocusNonce, requestQuestionFocus, consumeQuestionFocus, repair, showSaved, snapshot.spec, snapshot.needsPreview, submitTurn, trialPending, turnSync]);
}
