/** @vitest-environment jsdom */

import { act } from 'react';
import { createRoot } from 'react-dom/client';
import type { ReactNode } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

// `t` 必须跨渲染稳定：被测组件的 useEffect 依赖 [open, t]，若每次渲染返回新的 t，
// 会触发 effect 反复重跑 → 无限渲染循环、用例超时。
const stableMocks = vi.hoisted(() => ({ t: (key: string) => key }));
vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: stableMocks.t }),
  initReactI18next: { type: '3rdParty', init: () => {} },
}));

vi.mock('lucide-react', () => ({
  FileText: () => null,
  Loader2: () => null,
  RefreshCw: () => null,
  Search: () => null,
}));

vi.mock('@/components/prompt-kit/markdown', () => ({
  Markdown: ({ children }: { children: ReactNode }) => (
    <div data-testid="preview-markdown">{children}</div>
  ),
}));

vi.mock('@/components/ui/dialog', () => ({
  Dialog: ({
    open,
    onOpenChange,
    children,
  }: {
    open: boolean;
    onOpenChange?: (open: boolean) => void;
    children: ReactNode;
  }) =>
    open ? (
      <div>
        {children}
        {/* 暴露关闭触发器：模拟 Radix ESC / 遮罩点击路径（同步进行中应被拦截）。 */}
        <button type="button" data-testid="dialog-close" onClick={() => onOpenChange?.(false)} />
      </div>
    ) : null,
  DialogContent: ({ children }: { children: ReactNode }) => children,
  DialogHeader: ({ children }: { children: ReactNode }) => children,
  DialogTitle: ({ children }: { children: ReactNode }) => <h2>{children}</h2>,
  DialogFooter: ({ children }: { children: ReactNode }) => <div>{children}</div>,
}));

vi.mock('@/components/ui/select', () => ({
  Select: ({ children }: { children: ReactNode }) => <div>{children}</div>,
  SelectTrigger: ({ children }: { children: ReactNode }) => <div>{children}</div>,
  SelectValue: ({ placeholder }: { placeholder?: string }) => <span>{placeholder ?? ''}</span>,
  SelectContent: ({ children }: { children: ReactNode }) => <div>{children}</div>,
  SelectItem: ({ children }: { children: ReactNode }) => <div>{children}</div>,
}));

vi.mock('@/components/ui/button', () => ({
  Button: (props: Record<string, unknown> & { children?: ReactNode }) => (
    <button {...(props as object)}>{props.children}</button>
  ),
}));

// Checkbox 桩按当前 checked 值转发点击：非勾选（false/indeterminate）→ true，勾选 → false，
// 与 Radix Checkbox 的点击语义一致（indeterminate 点击即全选）。
vi.mock('@/components/ui/checkbox', () => ({
  Checkbox: (props: {
    checked?: boolean | 'indeterminate';
    disabled?: boolean;
    className?: string;
    'aria-label'?: string;
    onCheckedChange?: (checked: boolean) => void;
  }) => (
    <input
      type="checkbox"
      className={props.className}
      disabled={props.disabled}
      aria-label={props['aria-label']}
      data-checked={String(props.checked)}
      onClick={() => props.onCheckedChange?.(props.checked !== true)}
    />
  ),
}));

vi.mock('@/components/ui/badge', () => ({
  Badge: ({ children }: { children: ReactNode }) => <span>{children}</span>,
}));

vi.mock('@/components/ui/tooltip', () => ({
  Tooltip: ({ children }: { children: ReactNode }) => <>{children}</>,
  TooltipTrigger: ({ children }: { children: ReactNode }) => <>{children}</>,
  TooltipContent: ({ children }: { children: ReactNode }) => <>{children}</>,
}));

// 就地连接弹窗桩：按 open 门控渲染，透传 sourceLabel（注册表名片）+ 暴露 onConnected
// 触发器（模拟连接成功路径），供未连接分支的连接入口契约断言。
vi.mock('@/components/conversation/MulticaConnectDialog', () => ({
  MulticaConnectDialog: (props: {
    open?: boolean;
    sourceLabel?: string;
    onConnected?: () => void;
  }) =>
    props.open ? (
      <div data-testid="connect-dialog" data-source={props.sourceLabel ?? ''}>
        <button type="button" data-testid="connect-done" onClick={() => props.onConnected?.()}>
          done
        </button>
      </div>
    ) : null,
}));

const mocks = vi.hoisted(() => ({
  getMulticaSettings: vi.fn(),
  listRemoteSkills: vi.fn(),
  pullRemoteSkills: vi.fn(),
  getRemoteSkillDetail: vi.fn(),
  cancelRemoteSkillPull: vi.fn(),
}));

vi.mock('@/api', () => ({
  getMulticaSettings: mocks.getMulticaSettings,
  listRemoteSkills: mocks.listRemoteSkills,
  pullRemoteSkills: mocks.pullRemoteSkills,
  getRemoteSkillDetail: mocks.getRemoteSkillDetail,
  cancelRemoteSkillPull: mocks.cancelRemoteSkillPull,
}));

import { RemoteSkillSyncDialog } from '@/components/RemoteSkillSyncDialog';

const BASE = 'contextManagement.skills.remoteSync';

function renderDialog() {
  const container = document.createElement('div');
  document.body.appendChild(container);
  const root = createRoot(container);
  return { container, root };
}

async function flushEffects() {
  // 打开 → 拉设置 → 设置生效定工作区 → 加载列表，需多轮微任务冲刷。
  for (let i = 0; i < 4; i++) {
    await act(async () => { await Promise.resolve(); });
  }
}

// 勾选框独立于卡片点击区（M5-dh：勾选只由 Checkbox 承担），按 aria-label（skill 名）定位。
function itemCheckbox(container: HTMLElement, name: string): HTMLInputElement {
  const input = [...container.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')].find(
    (candidate) => candidate.getAttribute('aria-label') === name,
  );
  if (!input) throw new Error(`checkbox for ${name} not found`);
  return input;
}

// 通过所在 <label> 的文本定位全选框（skill 名是原始数据；mock t 返回 key 文本），
// 不给生产组件加纯测试用属性。
function selectAllCheckbox(container: HTMLElement): HTMLInputElement {
  const label = [...container.querySelectorAll('label')].find(
    (l) => l.textContent?.includes(`${BASE}.selectAll`),
  );
  const input = label?.querySelector<HTMLInputElement>('input');
  if (!input) throw new Error('select-all checkbox not found');
  return input;
}

// 卡片主体点击区：切预览不切勾选。
function cardButton(container: HTMLElement, name: string): HTMLButtonElement {
  const button = [...container.querySelectorAll('button')].find(
    (b) => b.textContent?.includes(name),
  );
  if (!button) throw new Error(`card for ${name} not found`);
  return button;
}

function syncButton(container: HTMLElement): HTMLButtonElement {
  const button = [...container.querySelectorAll('button')].find(
    (b) =>
      b.textContent === `${BASE}.confirm` ||
      b.textContent === `${BASE}.confirmWithOverwrite`,
  );
  if (!button) throw new Error('sync button not found');
  return button;
}

function searchInput(container: HTMLElement): HTMLInputElement {
  const input = [...container.querySelectorAll<HTMLInputElement>('input')].find(
    (candidate) => candidate.getAttribute('aria-label') === `${BASE}.searchPlaceholder`,
  );
  if (!input) throw new Error('search input not found');
  return input;
}

/// 受控 React input 需经原型 setter + input 事件触发 onChange（直接赋值不触发）。
async function typeSearch(container: HTMLElement, value: string) {
  const input = searchInput(container);
  const setValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set;
  await act(async () => {
    setValue?.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

beforeEach(() => {
  vi.clearAllMocks();
  mocks.getMulticaSettings.mockResolvedValue({
    enabled: true,
    toggleLocked: false,
    multicaBaseUrl: 'https://example.test',
    multicaAppUrl: null,
    patSet: true,
    daemonIdSet: true,
    workspaces: [{ id: 'ws-1', name: 'Alpha', slug: 'alpha', provider: 'claude-acp' }],
    activeWorkspaceId: 'ws-1',
    connected: true,
    connectedAccount: null,
    addressOverrideSet: false,
  });
  mocks.listRemoteSkills.mockResolvedValue([
    { id: 's-new', name: 'New One', description: '', localState: 'new', updatedAt: '2026-11-30T10:00:00Z' },
    { id: 's-exists', name: 'Old One', description: '', localState: 'exists', updatedAt: null },
  ]);
  mocks.pullRemoteSkills.mockResolvedValue({ results: [] });
  mocks.cancelRemoteSkillPull.mockResolvedValue(undefined);

});

afterEach(() => {
  document.body.innerHTML = '';
});

describe('remote skill sync dialog', () => {
  it('renders the skill list as the sole scroll region (flex chain contract)', async () => {
    const { container, root } = renderDialog();
    await act(async () => {
      root.render(
        <RemoteSkillSyncDialog open onOpenChange={() => {}} onFinished={() => {}} />,
      );
    });
    await flushEffects();

    // 修复点契约（用户实测反馈后二次整改）：滚动必须直接挂在 flex item 上
    // （overflow-y-auto + min-h-0 + flex-1），不得经 Radix ScrollArea 的 size-full
    // 视口百分比链——在 max-h 封顶的自适应高度弹窗内该百分比不可靠，视口塌到
    // 内容高度导致裁掉且不滚动。
    const scroller = container.querySelector<HTMLElement>('[class*="overflow-y-auto"]');
    expect(scroller).toBeTruthy();
    expect(scroller?.className).toContain('min-h-0');
    expect(scroller?.className).toContain('flex-1');
    expect(scroller?.className).toContain('gold-themed-scrollbar');

    // 列表加载后应渲染两个 skill 行 + 1 个全选框。
    expect(container.querySelectorAll('input[type="checkbox"]')).toHaveLength(3);
  });

  it('no preselection: all unchecked, select-all none → all → none, then single item still selectable', async () => {
    const { container, root } = renderDialog();
    await act(async () => {
      root.render(
        <RemoteSkillSyncDialog open onOpenChange={() => {}} onFinished={() => {}} />,
      );
    });
    await flushEffects();

    // M5-dh 契约：列表加载后全部不预勾选，同步按钮因空选禁用。
    expect(itemCheckbox(container, 'New One').dataset.checked).toBe('false');
    expect(itemCheckbox(container, 'Old One').dataset.checked).toBe('false');
    expect(selectAllCheckbox(container).dataset.checked).toBe('false');
    expect(syncButton(container).disabled).toBe(true);

    // 第一次点击全选：全部勾选。
    await act(async () => { selectAllCheckbox(container).click(); });
    expect(itemCheckbox(container, 'New One').dataset.checked).toBe('true');
    expect(itemCheckbox(container, 'Old One').dataset.checked).toBe('true');
    expect(selectAllCheckbox(container).dataset.checked).toBe('true');

    // 第二次点击：全部取消（用户只需连点两次即可清空，再单独勾选想要的）。
    await act(async () => { selectAllCheckbox(container).click(); });
    expect(itemCheckbox(container, 'New One').dataset.checked).toBe('false');
    expect(itemCheckbox(container, 'Old One').dataset.checked).toBe('false');
    expect(selectAllCheckbox(container).dataset.checked).toBe('false');
    expect(syncButton(container).disabled).toBe(true);

    // 全部取消后仍可单独勾选一项并同步：只拉取勾中的那一个。
    await act(async () => { itemCheckbox(container, 'Old One').click(); });
    expect(itemCheckbox(container, 'Old One').dataset.checked).toBe('true');
    expect(selectAllCheckbox(container).dataset.checked).toBe('indeterminate');

    const button = syncButton(container);
    expect(button.disabled).toBe(false);
    await act(async () => { button.click(); });
    await flushEffects();

    expect(mocks.pullRemoteSkills).toHaveBeenCalledTimes(1);
    expect(mocks.pullRemoteSkills).toHaveBeenCalledWith('ws-1', ['s-exists'], expect.any(Function));
  });

  it('reload in flight → sync disabled, submit only after fresh list lands with explicit selection', async () => {
    const { container, root } = renderDialog();
    await act(async () => {
      root.render(
        <RemoteSkillSyncDialog open onOpenChange={() => {}} onFinished={() => {}} />,
      );
    });
    await flushEffects();

    // 首次加载完成：无预勾选 → 同步按钮禁用。
    expect(syncButton(container).disabled).toBe(true);

    // 手动重载：列表请求挂起期间，同步按钮必须禁用（无选择可提交）。
    let resolveReload!: (list: unknown) => void;
    mocks.listRemoteSkills.mockImplementationOnce(
      () => new Promise((resolve) => { resolveReload = resolve; }),
    );
    const reload = [...container.querySelectorAll('button')].find(
      (b) => b.getAttribute('aria-label') === `${BASE}.reload`,
    );
    expect(reload).toBeTruthy();
    await act(async () => { reload!.click(); });
    await flushEffects();

    expect(syncButton(container).disabled).toBe(true);
    await act(async () => { syncButton(container).click(); });
    expect(mocks.pullRemoteSkills).not.toHaveBeenCalled();

    // 重载完成后显式勾选一项 → 按钮恢复，提交的是重载后列表上的选择。
    await act(async () => {
      resolveReload([
        { id: 's-new', name: 'New One', description: '', localState: 'new', updatedAt: null },
        { id: 's-exists', name: 'Old One', description: '', localState: 'exists', updatedAt: null },
      ]);
    });
    await flushEffects();
    expect(syncButton(container).disabled).toBe(true);
    await act(async () => { itemCheckbox(container, 'Old One').click(); });
    expect(syncButton(container).disabled).toBe(false);
    await act(async () => { syncButton(container).click(); });
    await flushEffects();
    expect(mocks.pullRemoteSkills).toHaveBeenCalledTimes(1);
    expect(mocks.pullRemoteSkills).toHaveBeenCalledWith('ws-1', ['s-exists'], expect.any(Function));
  });

  it('filters by name or description and distinguishes empty from no matching results', async () => {
    mocks.listRemoteSkills.mockResolvedValue([
      { id: 's-deploy', name: 'Deploy Helper', description: 'Automates deployment', localState: 'new', updatedAt: null },
      { id: 's-old', name: 'Old One', description: '', localState: 'exists', updatedAt: null },
    ]);
    const { container, root } = renderDialog();
    await act(async () => {
      root.render(
        <RemoteSkillSyncDialog open onOpenChange={() => {}} onFinished={() => {}} />,
      );
    });
    await flushEffects();

    expect(container.textContent).toContain('Deploy Helper');
    expect(container.textContent).toContain('Old One');

    // 名称匹配（大小写不敏感）。
    await typeSearch(container, 'DEPLOY');
    expect(container.textContent).toContain('Deploy Helper');
    expect(container.textContent).not.toContain('Old One');

    // 描述匹配：查询词只出现在 description 也应命中。
    await typeSearch(container, 'automates');
    expect(container.textContent).toContain('Deploy Helper');
    expect(container.textContent).not.toContain('Old One');

    // 无命中：显示既有 common.noResults，只剩全选框（禁用的空可见集合）。
    await typeSearch(container, 'zzz');
    expect(container.textContent).toContain('common.noResults');
    expect(container.textContent).not.toContain('Deploy Helper');
    expect(container.querySelectorAll('input[type="checkbox"]')).toHaveLength(1);

    // 过滤是纯客户端投影，不触发再次拉取。
    expect(mocks.listRemoteSkills).toHaveBeenCalledTimes(1);
  });

  it('select-all applies to filtered rows and preserves selections across searches', async () => {
    const { container, root } = renderDialog();
    await act(async () => {
      root.render(
        <RemoteSkillSyncDialog open onOpenChange={() => {}} onFinished={() => {}} />,
      );
    });
    await flushEffects();

    // 默认：全部未勾选。
    expect(itemCheckbox(container, 'New One').dataset.checked).toBe('false');
    expect(itemCheckbox(container, 'Old One').dataset.checked).toBe('false');

    // 搜索到旧项后全选：只勾当前可见项。
    await typeSearch(container, 'Old');
    expect(container.textContent).not.toContain('New One');
    await act(async () => { selectAllCheckbox(container).click(); });
    expect(itemCheckbox(container, 'Old One').dataset.checked).toBe('true');

    // 清空搜索：两次搜索的选择累积，全选框为部分态（隐藏项未勾）。
    await typeSearch(container, '');
    expect(itemCheckbox(container, 'New One').dataset.checked).toBe('false');
    expect(itemCheckbox(container, 'Old One').dataset.checked).toBe('true');
    expect(selectAllCheckbox(container).dataset.checked).toBe('indeterminate');

    // 手动补勾隐藏项 → 提交的是累积后的完整集合，而非最后一次过滤的可见项。
    await act(async () => { itemCheckbox(container, 'New One').click(); });
    expect(selectAllCheckbox(container).dataset.checked).toBe('true');
    await act(async () => { syncButton(container).click(); });
    await flushEffects();
    expect(mocks.pullRemoteSkills).toHaveBeenCalledWith('ws-1', ['s-new', 's-exists'], expect.any(Function));
  });

  it('clears the search query when the dialog reopens', async () => {
    const { container, root } = renderDialog();
    await act(async () => {
      root.render(
        <RemoteSkillSyncDialog open onOpenChange={() => {}} onFinished={() => {}} />,
      );
    });
    await flushEffects();

    await typeSearch(container, 'Old');
    expect(searchInput(container).value).toBe('Old');

    await act(async () => {
      root.render(
        <RemoteSkillSyncDialog open={false} onOpenChange={() => {}} onFinished={() => {}} />,
      );
    });
    await act(async () => {
      root.render(
        <RemoteSkillSyncDialog open onOpenChange={() => {}} onFinished={() => {}} />,
      );
    });
    await flushEffects();

    expect(searchInput(container).value).toBe('');
  });

  it('clicking a card fetches the preview once and caches it within the dialog session', async () => {
    mocks.getRemoteSkillDetail.mockImplementation(async (_workspaceId: string, skillId: string) => ({
      id: skillId,
      name: skillId === 's-new' ? 'New One' : 'Old One',
      description: '',
      content: `# Body of ${skillId}`,
    }));
    const { container, root } = renderDialog();
    await act(async () => {
      root.render(
        <RemoteSkillSyncDialog open onOpenChange={() => {}} onFinished={() => {}} />,
      );
    });
    await flushEffects();

    // 未点击卡片：右侧空态提示，未发起预览请求。
    expect(container.textContent).toContain(`${BASE}.preview.emptyHint`);
    expect(mocks.getRemoteSkillDetail).not.toHaveBeenCalled();

    // 点击卡片 → 预览正文渲染（Markdown 文档形态），按需拉取详情一次。
    await act(async () => { cardButton(container, 'New One').click(); });
    await flushEffects();
    expect(mocks.getRemoteSkillDetail).toHaveBeenCalledTimes(1);
    expect(mocks.getRemoteSkillDetail).toHaveBeenCalledWith('ws-1', 's-new');
    expect(container.querySelector('[data-testid="preview-markdown"]')?.textContent).toContain(
      '# Body of s-new',
    );

    // 切换卡片 → 拉取第二个详情。
    await act(async () => { cardButton(container, 'Old One').click(); });
    await flushEffects();
    expect(mocks.getRemoteSkillDetail).toHaveBeenCalledTimes(2);
    expect(mocks.getRemoteSkillDetail).toHaveBeenLastCalledWith('ws-1', 's-exists');
    expect(container.querySelector('[data-testid="preview-markdown"]')?.textContent).toContain(
      '# Body of s-exists',
    );

    // 切回第一个卡片 → 命中弹窗会话缓存，不重复请求，正文随切换恢复。
    await act(async () => { cardButton(container, 'New One').click(); });
    await flushEffects();
    expect(mocks.getRemoteSkillDetail).toHaveBeenCalledTimes(2);
    expect(container.querySelector('[data-testid="preview-markdown"]')?.textContent).toContain(
      '# Body of s-new',
    );
  });

  it('shows the remote updated time on cards', async () => {
    const { container, root } = renderDialog();
    await act(async () => {
      root.render(
        <RemoteSkillSyncDialog open onOpenChange={() => {}} onFinished={() => {}} />,
      );
    });
    await flushEffects();

    // updatedAt 可解析 → updatedAtLabel 文案；null → 不渲染。
    expect(container.textContent).toContain(`${BASE}.updatedAtLabel`);
  });

  it('long descriptions render as block+truncate so fixed-height rows never overlap', async () => {
    // 压测数据：约 90 字的长中文描述。曾因 line-clamp-1 + block 组合失效（.block 覆盖
    // line-clamp 的 display:-webkit-box）导致描述换行溢出 h-16 卡片、叠到相邻行文字。
    const longDescription =
      '在代码提交后自动运行项目评审流程，逐项检查目录结构、关键链路与潜在风险点，并输出结构化评审结论与后续行动建议，支持多工作空间并行执行与结果归档。';
    mocks.listRemoteSkills.mockResolvedValue([
      { id: 's-long', name: '项目代码评审流程规范助手', description: longDescription, localState: 'new', updatedAt: '2026-11-30T10:00:00Z' },
    ]);
    const { container, root } = renderDialog();
    await act(async () => {
      root.render(<RemoteSkillSyncDialog open onOpenChange={() => {}} onFinished={() => {}} />);
    });
    await flushEffects();

    // 卡片固定高度且裁剪溢出：内容再长也只能在行内截断，不会越出卡片叠到相邻行。
    const card = cardButton(container, '项目代码评审流程规范助手').parentElement!;
    expect(card.className).toContain('h-16');
    expect(card.className).toContain('overflow-hidden');
    // 描述必须是 block + truncate（单行省略），且不得回退到失效的 line-clamp-1 + block 组合。
    const description = [...card.querySelectorAll('span')].find((span) => span.textContent === longDescription);
    expect(description).toBeDefined();
    expect(description!.className).toContain('block');
    expect(description!.className).toContain('truncate');
    expect(description!.className).not.toContain('line-clamp');
  });

  it('sync in flight: progress events update rows, cancel button works, close is blocked, report lands after resolve', async () => {
    // 拉取挂起：模拟批次进行中。
    let resolvePull!: (report: unknown) => void;
    mocks.pullRemoteSkills.mockImplementationOnce(
      () => new Promise((resolve) => { resolvePull = resolve; }),
    );
    const onOpenChange = vi.fn();
    const onFinished = vi.fn();
    const { container, root } = renderDialog();
    await act(async () => {
      root.render(
        <RemoteSkillSyncDialog open onOpenChange={onOpenChange} onFinished={onFinished} />,
      );
    });
    await flushEffects();

    await act(async () => {
      itemCheckbox(container, 'New One').click();
      itemCheckbox(container, 'Old One').click();
    });
    await act(async () => { syncButton(container).click(); });
    await flushEffects();

    // 进行中：footer 显示进度 + 取消按钮，同步按钮消失（不可重复提交）。
    expect(container.textContent).toContain(`${BASE}.syncingProgress`);
    const cancelBtn = [...container.querySelectorAll('button')].find(
      (b) => b.textContent === `${BASE}.cancelSync`,
    );
    expect(cancelBtn).toBeTruthy();

    // 即使后端尚未确认登记，第一次点击也要保留；重复点击不发送无作用域的取消命令。
    await act(async () => { cancelBtn!.click(); cancelBtn!.click(); });
    expect(mocks.cancelRemoteSkillPull).not.toHaveBeenCalled();
    expect(cancelBtn!.disabled).toBe(true);
    const notify = mocks.pullRemoteSkills.mock.calls[0][2];
    await act(async () => { notify({ kind: 'registered', registration: 42 }); });
    expect(mocks.cancelRemoteSkillPull).toHaveBeenCalledWith(42);

    // 逐项进度事件 → 对应行显示结果徽标（outcome key 文案）。
    await act(async () => {
      notify({
        kind: 'progress',
        done: 1,
        total: 2,
        item: { id: 's-new', name: 'New One', outcome: 'created', reason: null },
      });
    });
    expect(container.textContent).toContain(`${BASE}.outcomeCreated`);

    // 进行中关闭弹窗被拦截：外部 onOpenChange 不被调用。
    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-testid="dialog-close"]')!.click();
    });
    expect(onOpenChange).not.toHaveBeenCalled();

    // 取消请求中重复点击幂等。
    await act(async () => { cancelBtn!.click(); });
    expect(mocks.cancelRemoteSkillPull).toHaveBeenCalledTimes(1);

    // 批次收尾：报告阶段呈现（含已取消行的原因文案），关闭回调触发列表刷新。
    await act(async () => {
      resolvePull({
        results: [
          { id: 's-new', name: 'New One', outcome: 'created', reason: null },
          { id: 's-exists', name: 'Old One', outcome: 'skipped', reason: 'multica.skill.cancelled' },
        ],
      });
    });
    await flushEffects();
    expect(container.textContent).toContain(`${BASE}.reportTitle`);
    expect(container.textContent).toContain(`${BASE}.outcomeCreated`);
    expect(container.textContent).toContain(`${BASE}.outcomeSkipped`);
    await act(async () => { notify({ kind: 'registered', registration: 99 }); });
    expect(mocks.cancelRemoteSkillPull.mock.calls).toEqual([[42]]);
    expect(container.textContent).toContain(`${BASE}.reason.multica.skill.cancelled`);
    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-testid="dialog-close"]')!.click();
    });
    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(onFinished).toHaveBeenCalledTimes(1);
  });

  it('rejects a busy pull without losing selection or cancelling the active batch', async () => {
    mocks.pullRemoteSkills.mockRejectedValueOnce({ code: 'multica.skill-pull-busy', params: {} });
    const { container, root } = renderDialog();
    await act(async () => {
      root.render(<RemoteSkillSyncDialog open onOpenChange={() => {}} onFinished={() => {}} />);
    });
    await flushEffects();
    await act(async () => { itemCheckbox(container, 'New One').click(); });
    await act(async () => { syncButton(container).click(); });
    expect(container.textContent).toContain('errors.multica.skill-pull-busy');
    expect(itemCheckbox(container, 'New One').dataset.checked).toBe('true');
    expect(syncButton(container).disabled).toBe(false);
    expect(mocks.cancelRemoteSkillPull).not.toHaveBeenCalled();
    await act(async () => { root.unmount(); });
  });

  it('not connected → source selector + inline connect entry; connected via dialog refetches settings', async () => {
    // 首次设置拉取返回未连接态；连接成功后的重拉返回已连接（beforeEach 默认值）。
    mocks.getMulticaSettings.mockResolvedValueOnce({
      enabled: true,
      toggleLocked: false,
      multicaBaseUrl: 'https://example.test',
      multicaAppUrl: null,
      patSet: false,
      daemonIdSet: false,
      workspaces: [],
      activeWorkspaceId: null,
      connected: false,
      connectedAccount: null,
      addressOverrideSet: false,
    });
    const { container, root } = renderDialog();
    await act(async () => {
      root.render(
        <RemoteSkillSyncDialog open onOpenChange={() => {}} onFinished={() => {}} />,
      );
    });
    await flushEffects();

    // 来源选择器（注册表驱动）+ 未连接文案 + 就地连接按钮。
    expect(container.textContent).toContain('remote.taskManagement.source.label');
    expect(container.textContent).toContain(`${BASE}.notConnected`);
    const connectBtn = [...container.querySelectorAll('button')].find(
      (b) => b.textContent === `${BASE}.connect`,
    );
    expect(connectBtn).toBeTruthy();

    // 打开连接弹窗：sourceLabel 经注册表名片解析（t 桩返回 key），不散写品牌名。
    await act(async () => { connectBtn!.click(); });
    const connectDialog = container.querySelector<HTMLElement>('[data-testid="connect-dialog"]');
    expect(connectDialog).toBeTruthy();
    expect(connectDialog?.getAttribute('data-source')).toBe('remote.taskManagement.source.multica');

    // 连接成功 → 重拉设置 → 未连接分支消失（工作空间/列表随之级联刷新）。
    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-testid="connect-done"]')!.click();
    });
    await flushEffects();
    expect(mocks.getMulticaSettings).toHaveBeenCalledTimes(2);
    expect(container.textContent).not.toContain(`${BASE}.notConnected`);
    expect(container.querySelector('[data-testid="connect-dialog"]')).toBeTruthy(); // onOpenChange 由连接弹窗自身收尾
  });
});
