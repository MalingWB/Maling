import { useEffect, useMemo, useRef, useState } from 'react';
import type { TFunction } from 'i18next';
import { useTranslation } from 'react-i18next';
import { FileText, Loader2, RefreshCw, Search } from 'lucide-react';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { Markdown } from '@/components/prompt-kit/markdown';
import { cn } from '@/lib/utils';
import {
  isRemoteTaskSource,
  REMOTE_TASK_SOURCES,
  remoteTaskSourceLabel,
  type RemoteTaskSource,
} from '@/lib/remote-sources';
import { MulticaConnectDialog } from '@/components/conversation/MulticaConnectDialog';
import {
  cancelRemoteSkillPull,
  getMulticaSettings,
  getRemoteSkillDetail,
  listRemoteSkills,
  pullRemoteSkills,
} from '../api';
import { displayAppError } from '../i18n';
import type {
  RemoteSkillDetailVm,
  RemoteSkillPullItemResultVm,
  RemoteSkillPullReportVm,
  MulticaSettingsVm,
  RemoteSkillListItemVm,
} from '../types';

interface PullOperation {
  registration?: number;
  cancelRequested: boolean;
}

interface RemoteSkillSyncDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /// 同步完成（弹窗关闭）后回调，调用方刷新本地 SKILL 列表。
  onFinished: () => void;
}

/// SKILL 管理页「从远程同步」弹窗（M5-dh 重构：左列表 + 右预览 master-detail）：
/// 选择远程来源 → 工作空间 → 卡片式远端 SKILL 列表（默认全部不勾选）→ 点击卡片右侧预览
/// SKILL.md 正文（按需拉取 + 弹窗会话内缓存，frontmatter 已由后端剥离）→ 勾选后同步。
/// 同步进行中：列表行经逐项进度事件实时显示结果徽标，footer 显示进度并提供「取消同步」
/// （未开始的项按已取消 skipped 入报告，已开始的项写完不半途丢弃）；弹窗禁止中途误关。
/// 筛选只投影当前可见集合；全选作用于可见项并保留其他搜索下已勾选项；计数保持全局口径，
/// 确保过滤时同步范围不会被低估。
/// 来源选择器由注册表驱动（与需求管理页同款，单来源也显示）；文案零品牌名——来源名只作为
/// 选择器数据出现。当前 wire 无来源参数（单来源在架），来源相关的连接状态/列表拉取以
/// 单一 helper 收口，P2 引入 SkillSource wire 参数时只扩 helper、弹窗结构不动。
/// 拉取走 PAT REST（list_remote_skills / pull_remote_skills 命令），与心跳推送通道无关。
export function RemoteSkillSyncDialog({
  open,
  onOpenChange,
  onFinished,
}: RemoteSkillSyncDialogProps) {
  const { t } = useTranslation();
  // phase：select = 选择阶段；report = 同步结果报告阶段（不可回退，关闭后由调用方刷新列表）。
  const [phase, setPhase] = useState<'select' | 'report'>('select');
  const [source, setSource] = useState<RemoteTaskSource>(REMOTE_TASK_SOURCES[0].value);
  const [settings, setSettings] = useState<MulticaSettingsVm | null>(null);
  const [workspaceId, setWorkspaceId] = useState('');
  const [skills, setSkills] = useState<RemoteSkillListItemVm[]>([]);
  // 当前列表的瞬时过滤条件：生命周期与列表/勾选一起重置（打开、换来源、换工作空间）。
  const [query, setQuery] = useState('');
  // 勾选默认全部为空：不预勾选（M5-dh），同步范围由用户显式勾选/全选决定。
  const [selected, setSelected] = useState<Record<string, boolean>>({});
  const [loadingList, setLoadingList] = useState(false);
  const [pullState, setPullState] = useState<'idle' | 'running' | 'cancelling'>('idle');
  const pulling = pullState !== 'idle';
  const activePull = useRef<PullOperation | null>(null);
  // 同步进行中的逐项进度：pullStatus[item.id] = 该项已完成结果；done/total 供 footer 计数。
  const [pullStatus, setPullStatus] = useState<Record<string, RemoteSkillPullItemResultVm>>({});
  const [pullDone, setPullDone] = useState(0);
  const [pullTotal, setPullTotal] = useState(0);
  // 手动「重新加载」用 nonce 触发列表 effect 重跑（工作空间 id 不变时也生效）。
  const [reloadNonce, setReloadNonce] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [report, setReport] = useState<RemoteSkillPullReportVm | null>(null);
  // 右侧预览：当前预览项 + 详情 + 状态 + 重试 nonce；详情按弹窗会话缓存（Map ref）。
  const [previewSkillId, setPreviewSkillId] = useState<string | null>(null);
  const [previewDetail, setPreviewDetail] = useState<RemoteSkillDetailVm | null>(null);
  const [previewState, setPreviewState] = useState<'idle' | 'loading' | 'ready' | 'error'>('idle');
  const [previewError, setPreviewError] = useState<string | null>(null);
  const [previewNonce, setPreviewNonce] = useState(0);
  const previewCacheRef = useRef<Map<string, RemoteSkillDetailVm>>(new Map());
  // 未连接分支的就地连接弹窗（复用需求管理页同款连接弹窗，连接成功重拉设置与列表）。
  const [connectOpen, setConnectOpen] = useState(false);

  /// 来源展示名（注册表名片）：未连接文案与连接按钮的 {{source}} 插值来源，不散写品牌名。
  const sourceLabel = remoteTaskSourceLabel(t, source);

  // 按所选来源拉取连接状态 + 工作空间列表。当前注册表单来源：设置即该来源适配器的
  // 连接状态（getMulticaSettings）；P2 来源入 wire 后在此按 source 分发，弹窗其余不动。
  function fetchSettings(cancelled: () => boolean) {
    getMulticaSettings()
      .then((next) => { if (!cancelled()) setSettings(next); })
      .catch((err) => { if (!cancelled()) setError(displayAppError(t, err)); });
  }

  // 每次打开：重置到选择阶段（含预览与进度），拉取连接状态 + 工作空间列表。
  useEffect(() => {
    if (!open) return;
    setPhase('select');
    setSettings(null);
    setWorkspaceId('');
    setSkills([]);
    setQuery('');
    setSelected({});
    setPullStatus({});
    setPullDone(0);
    setPullTotal(0);
    resetPreview();
    setError(null);
    setReport(null);
    let cancelled = false;
    fetchSettings(() => cancelled);
    return () => { cancelled = true; };
  }, [open, t]);

  // 连接就绪后选定默认工作空间（活跃空间优先，否则第一个）并加载远端 SKILL 列表。
  useEffect(() => {
    if (!open || !settings) return;
    if (!settings.connected || settings.workspaces.length === 0) return;
    const fallback =
      settings.activeWorkspaceId && settings.workspaces.some((w) => w.id === settings.activeWorkspaceId)
        ? settings.activeWorkspaceId
        : settings.workspaces[0].id;
    setWorkspaceId((current) => current || fallback);
  }, [open, settings]);

  // 工作空间确定/切换/手动重载后加载列表：全部不预勾选（M5-dh）。
  // 加载开始即清空旧选择与预览（含缓存）——挂起期间列表是上一份的，旧选择/旧预览
  // 留在后台会指向另一个工作空间的内容，被误用会提交/展示到错误的数据集。
  useEffect(() => {
    if (!open || !workspaceId) return;
    let cancelled = false;
    setLoadingList(true);
    setSelected({});
    resetPreview();
    previewCacheRef.current.clear();
    setError(null);
    listRemoteSkills(workspaceId)
      .then((list) => {
        if (cancelled) return;
        setSkills(list);
      })
      .catch((err) => {
        if (cancelled) return;
        setSkills([]);
        setSelected({});
        setError(displayAppError(t, err));
      })
      .finally(() => { if (!cancelled) setLoadingList(false); });
    return () => { cancelled = true; };
  }, [open, workspaceId, reloadNonce, t]);

  // 预览详情按需拉取：缓存命中即渲染；未命中拉取并在成功后入缓存。快速切换卡片时
  // 上一次挂起请求经 cancelled 标志丢弃，仅最后一次落 UI（单飞行语义）。
  useEffect(() => {
    if (!open || !previewSkillId || !workspaceId) return;
    const cached = previewCacheRef.current.get(previewSkillId);
    if (cached) {
      setPreviewDetail(cached);
      setPreviewState('ready');
      return;
    }
    let cancelled = false;
    setPreviewDetail(null);
    setPreviewError(null);
    setPreviewState('loading');
    getRemoteSkillDetail(workspaceId, previewSkillId)
      .then((detail) => {
        if (cancelled) return;
        previewCacheRef.current.set(previewSkillId, detail);
        setPreviewDetail(detail);
        setPreviewState('ready');
      })
      .catch((err) => {
        if (cancelled) return;
        setPreviewError(displayAppError(t, err));
        setPreviewState('error');
      });
    return () => { cancelled = true; };
  }, [open, previewSkillId, workspaceId, previewNonce, t]);

  function resetPreview() {
    setPreviewSkillId(null);
    setPreviewDetail(null);
    setPreviewState('idle');
    setPreviewError(null);
  }

  // 客户端过滤已加载列表：名称或描述的大小写不敏感子串匹配；trim 空查询不过滤。
  // 远端列表本就一次性全量拉取，不引入服务端搜索契约。
  const visibleSkills = useMemo(() => {
    const normalized = query.trim().toLowerCase();
    if (!normalized) return skills;
    return skills.filter(
      (item) =>
        item.name.toLowerCase().includes(normalized) ||
        item.description.toLowerCase().includes(normalized),
    );
  }, [skills, query]);

  const selectedIds = skills.filter((item) => selected[item.id]);
  const selectedExistsCount = selectedIds.filter((item) => item.localState === 'exists').length;
  const visibleSelectedCount = visibleSkills.filter((item) => selected[item.id]).length;
  const selectAllVisible =
    visibleSkills.length > 0 && visibleSelectedCount === visibleSkills.length;

  // 全选开关作用于当前可见（过滤后的）项，并保留其他搜索下已勾选项——支持「搜 A 选 A，
  // 再搜 B 选 B」跨多次搜索累积目标 SKILL。计数仍是全局口径，同步范围不会被过滤低估。
  function handleToggleSelectAll(selectAll: boolean) {
    if (visibleSkills.length === 0) return;
    setSelected((prev) => {
      const next = { ...prev };
      for (const item of visibleSkills) next[item.id] = selectAll;
      return next;
    });
  }

  // 换来源 → 工作空间、查询与勾选随来源重置（fallback effect 重选默认空间后列表 effect 重拉）。
  function handleSourceChange(next: string) {
    if (!isRemoteTaskSource(next) || next === source) return;
    setSource(next);
    setWorkspaceId('');
    setQuery('');
    setSelected({});
  }

  async function handleSync() {
    // 列表加载中不提交：此时勾选属于上一份列表，提交会同步到错误的工作空间/内容集。
    if (activePull.current || loadingList || selectedIds.length === 0 || !workspaceId) return;
    const operation: PullOperation = { cancelRequested: false };
    activePull.current = operation;
    setPullState('running');
    setPullStatus({});
    setPullDone(0);
    setPullTotal(selectedIds.length);
    setError(null);
    try {
      const nextReport = await pullRemoteSkills(
        workspaceId,
        selectedIds.map((item) => item.id),
        (event) => {
          if (activePull.current !== operation) return;
          if (event.kind === 'registered') {
            operation.registration = event.registration;
            if (operation.cancelRequested) void sendCancel(operation);
          } else {
            setPullStatus((prev) => ({ ...prev, [event.item.id]: event.item }));
            setPullDone(event.done);
            setPullTotal(event.total);
          }
        },
      );
      setReport(nextReport);
      setPhase('report');
    } catch (err) {
      setError(displayAppError(t, err));
    } finally {
      activePull.current = null;
      setPullState('idle');
    }
  }

  function handleCancelSync() {
    const operation = activePull.current;
    if (!operation || operation.cancelRequested) return;
    operation.cancelRequested = true;
    setPullState('cancelling');
    if (operation.registration !== undefined) void sendCancel(operation);
  }

  async function sendCancel(operation: PullOperation) {
    if (operation.registration === undefined) return;
    try {
      await cancelRemoteSkillPull(operation.registration);
    } catch (err) {
      if (activePull.current !== operation) return;
      operation.cancelRequested = false;
      setPullState('running');
      setError(displayAppError(t, err));
    }
  }

  function handleClose() {
    // 同步进行中禁止误关：中途关闭会丢弃已写入项的结果视图且后端仍在写盘；
    // 先「取消同步」或等待批次收尾进报告。
    if (activePull.current) return;
    onOpenChange(false);
    // 有同步结果（即使部分失败）才刷新列表；纯取消不触发。
    if (report) onFinished();
  }

  function handlePreviewRetry() {
    if (!previewSkillId) return;
    previewCacheRef.current.delete(previewSkillId);
    setPreviewNonce((n) => n + 1);
  }

  function renderSelectPhase() {
    const notConnected = settings !== null && !settings.connected;
    // 提交顺序 = selectedIds 顺序：已完成 pullDone 项，第 pullDone 项正在执行（未取消时）。
    const inFlightId = pulling && pullDone < pullTotal ? selectedIds[pullDone]?.id : undefined;
    return (
      <>
      <div className="flex min-h-0 flex-1">
        {/* 左列：来源 / 工作空间 / 筛选 / 勾选 + 卡片列表。 */}
        <div className="flex w-[340px] shrink-0 flex-col gap-3 border-r border-border/60 p-5">
          {/* 来源选择（注册表驱动，与需求管理页同款；单来源也显示，P2 来源入 wire 后真实分发）。 */}
          <div className="shrink-0 space-y-1">
            <div className="text-xs font-medium text-muted-foreground">
              {t('remote.taskManagement.source.label')}
            </div>
            <Select value={source} onValueChange={handleSourceChange}>
              <SelectTrigger className="h-9 text-xs">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {REMOTE_TASK_SOURCES.map((s) => (
                  <SelectItem key={s.value} value={s.value} className="text-xs">
                    {remoteTaskSourceLabel(t, s.value)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          {notConnected && (
            <div className="shrink-0 space-y-3">
              <p className="text-xs leading-relaxed text-muted-foreground">
                {t('contextManagement.skills.remoteSync.notConnected', { source: sourceLabel })}
              </p>
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="w-full"
                onClick={() => setConnectOpen(true)}
              >
                {t('contextManagement.skills.remoteSync.connect', { source: sourceLabel })}
              </Button>
            </div>
          )}
          {!notConnected && (
            <>
              <div className="flex shrink-0 items-end gap-2">
                <div className="min-w-0 flex-1 space-y-1">
                  <div className="text-xs font-medium text-muted-foreground">
                    {t('contextManagement.skills.remoteSync.workspace')}
                  </div>
                  <Select
                    value={workspaceId || undefined}
                    onValueChange={(next) => { setWorkspaceId(next); setQuery(''); }}
                    disabled={loadingList || pulling || (settings?.workspaces.length ?? 0) < 2}
                  >
                    <SelectTrigger className="h-9 min-w-0 text-xs">
                      <SelectValue placeholder={loadingList ? '…' : t('contextManagement.skills.remoteSync.workspace')} />
                    </SelectTrigger>
                    <SelectContent>
                      {(settings?.workspaces ?? []).map((ws) => (
                        <SelectItem key={ws.id} value={ws.id} className="text-xs">{ws.name}</SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                </div>
                <Button
                  type="button"
                  variant="outline"
                  size="icon"
                  className="size-9 shrink-0"
                  disabled={!workspaceId || loadingList || pulling}
                  aria-label={t('contextManagement.skills.remoteSync.reload')}
                  onClick={() => setReloadNonce((n) => n + 1)}
                >
                  <RefreshCw className={cn('size-4', loadingList && 'animate-spin')} />
                </Button>
              </div>

              {workspaceId && (
                <div className="relative shrink-0">
                  <Search className="pointer-events-none absolute left-2.5 top-1/2 size-3.5 -translate-y-1/2 text-muted-foreground" />
                  <Input
                    className="h-9 pl-8 text-xs"
                    value={query}
                    onChange={(event) => setQuery(event.target.value)}
                    placeholder={t('contextManagement.skills.remoteSync.searchPlaceholder')}
                    aria-label={t('contextManagement.skills.remoteSync.searchPlaceholder')}
                    disabled={loadingList || pulling}
                  />
                </div>
              )}

              {!loadingList && skills.length > 0 && (
                <label className="flex shrink-0 cursor-pointer items-center gap-2 px-1">
                  <Checkbox
                    checked={
                      selectAllVisible
                        ? true
                        : visibleSelectedCount > 0
                          ? 'indeterminate'
                          : false
                    }
                    disabled={pulling || visibleSkills.length === 0}
                    onCheckedChange={(checked) => handleToggleSelectAll(checked === true)}
                  />
                  <span className="text-xs font-medium">
                    {t('contextManagement.skills.remoteSync.selectAll')}
                  </span>
                  <span className="ml-auto text-[11px] text-muted-foreground">
                    {t('contextManagement.skills.remoteSync.selectedCount', {
                      selected: selectedIds.length,
                      total: skills.length,
                    })}
                  </span>
                </label>
              )}

              <div className="gold-themed-scrollbar min-h-0 flex-1 overflow-y-auto">
                <div className="space-y-1.5 pr-0.5">
                  {loadingList && (
                    <div className="flex items-center justify-center gap-2 p-6 text-xs text-muted-foreground">
                      <Loader2 className="size-3.5 animate-spin" />
                    </div>
                  )}
                  {!loadingList && skills.length === 0 && (
                    <p className="p-6 text-center text-xs text-muted-foreground">
                      {t('contextManagement.skills.remoteSync.empty')}
                    </p>
                  )}
                  {!loadingList && skills.length > 0 && visibleSkills.length === 0 && (
                    <p className="p-6 text-center text-xs text-muted-foreground">
                      {t('common.noResults')}
                    </p>
                  )}
                  {!loadingList && visibleSkills.map((item) => {
                    const status = pullStatus[item.id];
                    return (
                      <div
                        key={item.id}
                        className={cn(
                          'flex h-16 items-center gap-2 overflow-hidden rounded-md border px-2 py-1.5 transition-colors',
                          previewSkillId === item.id
                            ? 'border-primary/40 bg-accent/60'
                            : 'border-border/50 hover:bg-muted/50',
                        )}
                      >
                        <Checkbox
                          className="shrink-0"
                          checked={!!selected[item.id]}
                          disabled={pulling}
                          aria-label={item.name}
                          onCheckedChange={(checked) =>
                            setSelected((prev) => ({ ...prev, [item.id]: checked === true }))
                          }
                        />
                        <button
                          type="button"
                          className="min-w-0 flex-1 cursor-pointer text-left"
                          onClick={() => setPreviewSkillId(item.id)}
                        >
                          <span className="flex items-center gap-1.5">
                            <span className="truncate text-xs font-medium">{item.name}</span>
                            {item.localState === 'new' ? (
                              <Badge variant="secondary" className="h-4 shrink-0 px-1.5 text-[10px]">
                                {t('contextManagement.skills.remoteSync.newBadge')}
                              </Badge>
                            ) : (
                              <Badge variant="outline" className="h-4 shrink-0 px-1.5 text-[10px] text-muted-foreground">
                                {t('contextManagement.skills.remoteSync.existsBadge')}
                              </Badge>
                            )}
                          </span>
                          {item.description && (
                            <span className="mt-0.5 block truncate text-[11px] leading-snug text-muted-foreground">
                              {item.description}
                            </span>
                          )}
                          {item.updatedAt && (
                            <span className="mt-0.5 block text-[10px] text-muted-foreground/70">
                              {formatUpdatedAt(item.updatedAt, t)}
                            </span>
                          )}
                        </button>
                        {pulling && (status ? (
                          <Badge variant="outline" className={cn('h-4 shrink-0 px-1.5 text-[10px]', outcomeBadgeClass(status.outcome))}>
                            {t(`contextManagement.skills.remoteSync.outcome${cap(status.outcome)}`, {
                              defaultValue: status.outcome,
                            })}
                          </Badge>
                        ) : item.id === inFlightId ? (
                          <Loader2 className="mt-0.5 size-3.5 shrink-0 animate-spin text-muted-foreground" />
                        ) : null)}
                      </div>
                    );
                  })}
                </div>
              </div>
            </>
          )}
          {error && <p className="shrink-0 text-xs text-destructive">{error}</p>}
        </div>

        {/* 右列：选中卡片的 SKILL.md 正文预览。 */}
        <div className="flex min-w-0 flex-1 flex-col p-5">
          {renderPreviewPane()}
        </div>
      </div>

      {!notConnected && (
        <DialogFooter className="shrink-0 border-t border-border/60 p-5 pt-3">
          {pulling ? (
            <>
              <Button
                type="button"
                variant="outline"
                size="sm"
                disabled={pullState === 'cancelling'}
                onClick={handleCancelSync}
              >
                {pullState === 'cancelling' && <Loader2 className="mr-1.5 size-3.5 animate-spin" />}
                {t('contextManagement.skills.remoteSync.cancelSync')}
              </Button>
              <Button type="button" size="sm" disabled>
                <Loader2 className="mr-1.5 size-3.5 animate-spin" />
                {t('contextManagement.skills.remoteSync.syncingProgress', {
                  done: pullDone,
                  total: pullTotal,
                })}
              </Button>
            </>
          ) : (
            <Button
              type="button"
              size="sm"
              disabled={loadingList || selectedIds.length === 0}
              onClick={() => void handleSync()}
            >
              {selectedExistsCount > 0
                ? t('contextManagement.skills.remoteSync.confirmWithOverwrite', { count: selectedExistsCount })
                : t('contextManagement.skills.remoteSync.confirm')}
            </Button>
          )}
        </DialogFooter>
      )}
      </>
    );
  }

  function renderPreviewPane() {
    if (!previewSkillId) {
      return (
        <div className="flex flex-1 flex-col items-center justify-center gap-2 px-6 text-center">
          <FileText className="size-8 text-muted-foreground/40" />
          <p className="max-w-[220px] text-xs text-muted-foreground">
            {t('contextManagement.skills.remoteSync.preview.emptyHint')}
          </p>
        </div>
      );
    }
    if (previewState === 'loading') {
      return (
        <div className="flex flex-1 items-center justify-center">
          <Loader2 className="size-4 animate-spin text-muted-foreground" />
        </div>
      );
    }
    if (previewState === 'error') {
      return (
        <div className="flex flex-1 flex-col items-center justify-center gap-3 px-6 text-center">
          <p className="text-xs text-destructive">
            {previewError ?? t('contextManagement.skills.remoteSync.preview.failed')}
          </p>
          <Button type="button" variant="outline" size="sm" onClick={handlePreviewRetry}>
            {t('contextManagement.skills.remoteSync.preview.retry')}
          </Button>
        </div>
      );
    }
    if (!previewDetail) return null;
    return (
      <>
        <div className="shrink-0 border-b border-border/60 pb-3">
          <h3 className="truncate text-sm font-medium">{previewDetail.name}</h3>
          {previewDetail.description && (
            <p className="mt-1 text-xs leading-relaxed text-muted-foreground">
              {previewDetail.description}
            </p>
          )}
        </div>
        <div className="gold-themed-scrollbar min-h-0 flex-1 overflow-y-auto pt-3">
          {previewDetail.content ? (
            <Markdown flavor="document" className="text-xs">
              {previewDetail.content}
            </Markdown>
          ) : (
            <p className="text-xs text-muted-foreground">
              {t('contextManagement.skills.remoteSync.preview.emptyContent')}
            </p>
          )}
        </div>
      </>
    );
  }

  function renderReportPhase() {
    const results = report?.results ?? [];
    const counts = results.reduce(
      (acc, item) => { acc[item.outcome] = (acc[item.outcome] ?? 0) + 1; return acc; },
      {} as Record<string, number>,
    );
    return (
      <>
        <div className="gold-themed-scrollbar min-h-0 flex-1 space-y-3 overflow-y-auto p-6">
          <p className="text-xs text-muted-foreground">
            {t('contextManagement.skills.remoteSync.reportSummary', {
              created: counts.created ?? 0,
              overwritten: counts.overwritten ?? 0,
              skipped: counts.skipped ?? 0,
              failed: counts.failed ?? 0,
            })}
          </p>
          <div className="space-y-1">
            {results.map((item) => (
              <ReportRow key={item.id} item={item} t={t} />
            ))}
          </div>
        </div>
        <DialogFooter className="shrink-0 border-t border-border/60 p-6 pt-4">
          <Button type="button" size="sm" onClick={handleClose}>
            {t('common.close')}
          </Button>
        </DialogFooter>
      </>
    );
  }

  return (
    <Dialog open={open} onOpenChange={(next) => { if (!next) handleClose(); else onOpenChange(next); }}>
      <DialogContent
        showCloseButton={!pulling}
        className={cn(
          'flex flex-col overflow-hidden gap-0 p-0',
          phase === 'select' ? 'h-[640px] max-h-[85vh] sm:max-w-6xl' : 'max-h-[85vh] sm:max-w-md',
        )}
      >
        <DialogHeader className="shrink-0 p-5 pb-0">
          <DialogTitle>
            {phase === 'select'
              ? t('contextManagement.skills.remoteSync.title')
              : t('contextManagement.skills.remoteSync.reportTitle')}
          </DialogTitle>
        </DialogHeader>
        {phase === 'select' ? renderSelectPhase() : renderReportPhase()}
      </DialogContent>
      {/* 未连接分支的就地连接入口：连接成功 → 重拉设置，工作空间/列表随之级联刷新。 */}
      <MulticaConnectDialog
        open={connectOpen}
        onOpenChange={setConnectOpen}
        settingsVm={settings}
        sourceLabel={sourceLabel}
        onConnected={() => fetchSettings(() => false)}
      />
    </Dialog>
  );
}

function cap(value: string) {
  return value.charAt(0).toUpperCase() + value.slice(1);
}

/// 列表卡片的远端更新时间：可解析为日期则本地化展示，否则原样透传（老 server 格式不可期）。
function formatUpdatedAt(value: string, t: TFunction) {
  const time = new Date(value);
  if (Number.isNaN(time.getTime())) return value;
  return t('contextManagement.skills.remoteSync.updatedAtLabel', { time: time.toLocaleString() });
}

/// 报告阶段单行：名称 + 结果徽标 + （跳过/失败时）原因文案。
/// 原因/结果文案用 i18n key 兜底原始值（新增错误码未翻译时不至于显示空白）。
function ReportRow({ item, t }: { item: RemoteSkillPullItemResultVm; t: TFunction }) {
  const reasonText = item.reason
    ? t(`contextManagement.skills.remoteSync.reason.${item.reason}`, {
        defaultValue: item.reason,
      })
    : null;
  return (
    <div className="flex items-center gap-2 rounded-md px-2 py-1.5">
      <span className="min-w-0 flex-1 truncate text-xs">{item.name}</span>
      <Badge variant="outline" className={cn('h-4 shrink-0 px-1.5 text-[10px]', outcomeBadgeClass(item.outcome))}>
        {t(`contextManagement.skills.remoteSync.outcome${cap(item.outcome)}`, {
          defaultValue: item.outcome,
        })}
      </Badge>
      {reasonText && (
        <Tooltip>
          <TooltipTrigger asChild>
            <span className="max-w-[45%] shrink-0 truncate text-[11px] text-muted-foreground">
              {reasonText}
            </span>
          </TooltipTrigger>
          <TooltipContent>{reasonText}</TooltipContent>
        </Tooltip>
      )}
    </div>
  );
}

/// 结果徽标配色：created 主色、overwritten 中性、failed 错误色、skipped 弱化。
function outcomeBadgeClass(outcome: string) {
  switch (outcome) {
    case 'created':
      return 'bg-primary/15 text-primary border-transparent';
    case 'overwritten':
      return 'bg-muted text-foreground border-transparent';
    case 'failed':
      return 'bg-destructive/15 text-destructive border-transparent';
    default:
      return 'text-muted-foreground';
  }
}
