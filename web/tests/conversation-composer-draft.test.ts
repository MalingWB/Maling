import { afterEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import {
  conversationComposerDraftReducer,
  createConversationComposerDraftBoundaryHandle,
  createInitialConversationComposerDraft,
  resetConversationComposerDraft,
  type ConversationComposerDraftState,
  type ConversationComposerRemoteBinding,
} from '../src/lib/conversation-composer-draft';
import { revokeAttachmentPreviewUrls, type AttachmentItem } from '../src/lib/attachment-service';

/**
 * 回归测试：会话发起 composer 的未提交草稿（正文、附件与提交模式）在离开
 * 会话主页再返回后必须保留。
 *
 * 真实场景里，跳转运行模式管理、设置页或其他会话窗口都会卸载
 * ConversationComposer，但其草稿已上提为 App 层 owner 状态，存活期独立于
 * 组件挂载。这里覆盖驱动该状态的纯函数 reducer 语义，以及图片预览 URL
 * 只在 owner 清理路径释放的资源语义。
 */
function makeAttachment(id: string): AttachmentItem {
  return { id, name: `${id}.txt`, size: 1, mime: 'text/plain', source: 'dialog' };
}

function makeImageAttachment(id: string): AttachmentItem {
  return {
    id,
    name: `${id}.png`,
    size: 1,
    mime: 'image/png',
    source: 'browser-file',
    previewUrl: `blob:${id}`,
  };
}

function makeWorkspaceFile(id: string, projectId: string, relativePath: string) {
  return {
    id,
    projectId,
    source: { kind: 'workspace' as const, projectId, relativePath },
    relativePath,
    name: relativePath.split('/').at(-1) ?? relativePath,
    byteLength: 1,
    mimeType: 'text/plain',
  };
}

describe('ConversationComposer draft cross-page retention', () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('initial draft is empty', () => {
    expect(createInitialConversationComposerDraft()).toEqual({ content: '', attachments: [], workspaceFiles: [], quotes: [], remote: null, forge: null, submission: { kind: 'send' } });
  });

  it('prefillForge overwrites the draft and clears a remote binding (sources are mutually exclusive)', () => {
    const state: ConversationComposerDraftState = {
      content: '旧正文',
      attachments: [makeAttachment('a1')],
      workspaceFiles: [],
      quotes: [],
      remote: { source: 'multica', bindingGeneration: 17, expectedIssueId: null, remoteTaskId: 'rt-1', workspaceId: 'ws-1', title: '远程任务', attachments: [], excludedAttachmentIds: [] },
      forge: null,
      submission: { kind: 'send' },
    };
    const next = conversationComposerDraftReducer(state, {
      type: 'prefillForge',
      content: '基于以下源会话铸造工作流',
      forge: { sourceTaskId: 'task-001', sourceProjectId: 'project-a', title: '源会话' },
    });
    expect(next).toEqual({
      content: '基于以下源会话铸造工作流',
      attachments: [],
      workspaceFiles: [],
      quotes: [],
      remote: null,
      forge: { sourceTaskId: 'task-001', sourceProjectId: 'project-a', title: '源会话' },
      submission: { kind: 'send' },
    });
  });

  it('clearForge keeps the body and downgrades the draft to a normal local conversation', () => {
    const state: ConversationComposerDraftState = {
      content: '基于以下源会话铸造工作流',
      attachments: [],
      workspaceFiles: [],
      quotes: [],
      remote: null,
      forge: { sourceTaskId: 'task-001', sourceProjectId: 'project-a', title: '源会话' },
      submission: { kind: 'send' },
    };
    const next = conversationComposerDraftReducer(state, { type: 'clearForge' });
    expect(next.content).toBe('基于以下源会话铸造工作流');
    expect(next.forge).toBeNull();
  });

  it('prefillForge carries skill and plugin sources through the binding (entries B/C)', () => {
    const next = conversationComposerDraftReducer(createInitialConversationComposerDraft(), {
      type: 'prefillForge',
      content: '基于以下选中的素材铸造工作流',
      forge: {
        sourceItems: [
          { catalog: 'skill', source: 'global', assetId: 'fixture-review' },
          { catalog: 'skill', source: 'project', assetId: 'fixture-tests' },
          { catalog: 'plugin', source: 'global', assetId: 'fixture-release' },
          { catalog: 'plugin', source: 'global', assetId: 'fixture-inline' },
        ],
        sourceProjectId: 'project-a',
        title: '从 4 项素材铸造工作流',
      },
    });
    expect(next.forge?.sourceItems).toHaveLength(4);
    expect(next.forge?.sourceTaskId).toBeUndefined();
    expect(next.forge?.sourceProjectId).toBe('project-a');
  });

  it('prefillForge carries the selected reply of entry A next to the source task', () => {
    const next = conversationComposerDraftReducer(createInitialConversationComposerDraft(), {
      type: 'prefillForge',
      content: '基于以下源会话铸造工作流',
      forge: { sourceTaskId: 'task-001', sourceSession: { runId: 'r', roundId: 'round', nodeId: 'n', attemptId: 'a', branchId: 'root', selected: { eventId: 'item', eventSeq: 9 } }, sourceProjectId: 'project-a', title: '源会话' },
    });
    // 所选回复与来源会话同生命周期：解除铸造绑定即一并丢弃。
    expect(next.forge?.sourceSession?.selected).toEqual({ eventId: 'item', eventSeq: 9 });
    expect(conversationComposerDraftReducer(next, { type: 'clearForge' }).forge).toBeNull();
  });

  it('remote prefill clears the forge binding', () => {
    const state: ConversationComposerDraftState = {
      content: '',
      attachments: [],
      workspaceFiles: [],
      quotes: [],
      remote: null,
      forge: { sourceTaskId: 'task-001', sourceProjectId: 'project-a', title: '源会话' },
      submission: { kind: 'send' },
    };
    const next = conversationComposerDraftReducer(state, {
      type: 'prefill',
      content: '远程需求',
      remote: { source: 'multica', bindingGeneration: 17, expectedIssueId: null, remoteTaskId: 'rt-1', workspaceId: 'ws-1', title: '远程任务', attachments: [] },
    });
    expect(next.forge).toBeNull();
    expect(next.remote?.remoteTaskId).toBe('rt-1');
  });

  it('setContent stores text without losing attachments', () => {
    const state: ConversationComposerDraftState = { content: '', attachments: [makeAttachment('a1')], workspaceFiles: [], quotes: [], remote: null, forge: null, submission: { kind: 'send' } };
    const next = conversationComposerDraftReducer(state, { type: 'setContent', content: 'hello' });
    expect(next.content).toBe('hello');
    expect(next.attachments).toHaveLength(1);
  });

  it('setAttachments stores attachments without losing text', () => {
    const state: ConversationComposerDraftState = { content: 'hello', attachments: [], workspaceFiles: [], quotes: [], remote: null, forge: null, submission: { kind: 'send' } };
    const next = conversationComposerDraftReducer(state, { type: 'setAttachments', attachments: [makeAttachment('a1'), makeAttachment('a2')] });
    expect(next.content).toBe('hello');
    expect(next.attachments.map((a) => a.id)).toEqual(['a1', 'a2']);
  });

  it('changing workspace keeps references from other workspaces', () => {
    const state: ConversationComposerDraftState = {
      content: '继续处理',
      attachments: [makeAttachment('a1')],
      workspaceFiles: [
        makeWorkspaceFile('project-a-file', 'project-a', 'src/a.ts'),
        makeWorkspaceFile('project-b-file', 'project-b', 'src/b.ts'),
      ],
      quotes: [],
      remote: null,      forge: null,      submission: { kind: 'send' },
    };

    const next = conversationComposerDraftReducer(state, {
      type: 'changeWorkspace',
      projectId: 'project-b',
    });

    expect(next).toBe(state);
    expect(next.workspaceFiles.map(file => file.id)).toEqual(['project-a-file', 'project-b-file']);
  });

  it('changing to the same workspace is a no-op (stable reference)', () => {
    const state: ConversationComposerDraftState = {
      content: 'keep',
      attachments: [],
      workspaceFiles: [makeWorkspaceFile('project-a-file', 'project-a', 'src/a.ts')],
      quotes: [],
      remote: null,      forge: null,      submission: { kind: 'send' },
    };

    const next = conversationComposerDraftReducer(state, {
      type: 'changeWorkspace',
      projectId: 'project-a',
    });

    expect(next).toBe(state);
  });

  it('setQuotes keeps frozen quotes with the draft and prefill drops them', () => {
    const quote = { id: 'q1', text: '@@ -1 +1 @@\n-a\n+b', source: { kind: 'diff' as const, path: 'src/a.ts', origin: 'agentTurn' as const, revision: null, scope: 'selection' as const } };
    const state = conversationComposerDraftReducer(createInitialConversationComposerDraft(), { type: 'setQuotes', quotes: [quote] });

    expect(state.quotes).toEqual([quote]);
    expect(conversationComposerDraftReducer(state, { type: 'setQuotes', quotes: state.quotes })).toBe(state);
    expect(conversationComposerDraftReducer(state, { type: 'setContent', content: 'more' }).quotes).toEqual([quote]);
    expect(conversationComposerDraftReducer(state, { type: 'prefill', content: 'remote', remote: { source: 'multica', bindingGeneration: 17, expectedIssueId: null, remoteTaskId: 'rt', workspaceId: 'ws', title: 'T', attachments: [] } }).quotes).toEqual([]);
    expect(conversationComposerDraftReducer(state, { type: 'reset' }).quotes).toEqual([]);
  });

  it('setContent with identical value is a no-op (stable reference)', () => {
    const state: ConversationComposerDraftState = { content: 'same', attachments: [], workspaceFiles: [], quotes: [], remote: null, forge: null, submission: { kind: 'send' } };
    const next = conversationComposerDraftReducer(state, { type: 'setContent', content: 'same' });
    expect(next).toBe(state);
  });

  /**
   * 模拟离开会话主页再返回：owner 状态本身不随 composer 卸载而改变，
   * 因此 reducer 在两次 setContent 之间不需要任何中间清理即可保留正文。
   */
  it('retains content across a simulated unmount/remount (owner state persists)', () => {
    let state = createInitialConversationComposerDraft();
    // 用户输入正文，尚未发送
    state = conversationComposerDraftReducer(state, { type: 'setContent', content: '未发送的草稿' });
    // 模拟组件卸载（跳转配置/设置/其他会话）后再挂载：owner 状态不受影响，content 仍在
    expect(state.content).toBe('未发送的草稿');
    // 返回后继续编辑
    state = conversationComposerDraftReducer(state, { type: 'setContent', content: '未发送的草稿，继续' });
    expect(state.content).toBe('未发送的草稿，继续');
  });

  it('retains attachments across a simulated unmount/remount', () => {
    let state = createInitialConversationComposerDraft();
    state = conversationComposerDraftReducer(state, { type: 'setAttachments', attachments: [makeAttachment('img')] });
    // 模拟跳转再返回：附件仍在
    expect(state.attachments).toHaveLength(1);
    expect(state.attachments[0].id).toBe('img');
  });

  it('retains scheduled-task mode and its configured schedule across a simulated unmount/remount', () => {
    let state = createInitialConversationComposerDraft();
    state = conversationComposerDraftReducer(state, { type: 'enterScheduledTask' });
    state = conversationComposerDraftReducer(state, {
      type: 'setScheduledTaskConfig',
      config: {
        schedule: { kind: 'Repeat', preset: 'Daily', hour: 9, minute: 0, timezone: 'Asia/Hong_Kong' },
        overlapPolicy: 'skip_when_running',
        sessionPolicy: 'new',
      },
    });

    expect(state.submission).toEqual({
      kind: 'scheduled-task',
      config: {
        schedule: { kind: 'Repeat', preset: 'Daily', hour: 9, minute: 0, timezone: 'Asia/Hong_Kong' },
        overlapPolicy: 'skip_when_running',
        sessionPolicy: 'new',
      },
    });

    state = conversationComposerDraftReducer(state, { type: 'setContent', content: '返回后继续编辑' });
    expect(state.submission.kind).toBe('scheduled-task');
  });

  it('exits scheduled-task mode without clearing the ordinary composer payload', () => {
    let state = createInitialConversationComposerDraft();
    state = conversationComposerDraftReducer(state, { type: 'setContent', content: '保留正文' });
    state = conversationComposerDraftReducer(state, { type: 'enterScheduledTask' });
    state = conversationComposerDraftReducer(state, { type: 'exitScheduledTask' });

    expect(state).toEqual({ content: '保留正文', attachments: [], workspaceFiles: [], quotes: [], remote: null, forge: null, submission: { kind: 'send' } });
  });

  it('does not revoke image preview URLs during ordinary cross-page retention', () => {
    const revokeSpy = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
    const attachment = makeImageAttachment('img');
    let state: ConversationComposerDraftState = { content: 'x', attachments: [attachment], workspaceFiles: [], quotes: [], remote: null, forge: null, submission: { kind: 'send' } };

    state = conversationComposerDraftReducer(state, { type: 'setContent', content: 'x after navigation' });

    expect(state.attachments[0].previewUrl).toBe('blob:img');
    expect(revokeSpy).not.toHaveBeenCalled();
  });

  it('releases preview URLs through the owner cleanup helper', () => {
    const revokeSpy = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});

    revokeAttachmentPreviewUrls([makeAttachment('plain'), makeImageAttachment('img')]);

    expect(revokeSpy).toHaveBeenCalledTimes(1);
    expect(revokeSpy).toHaveBeenCalledWith('blob:img');
  });

  it('reset clears content and attachments (used after successful create)', () => {
    let state: ConversationComposerDraftState = { content: 'x', attachments: [makeAttachment('a1')], workspaceFiles: [], quotes: [], remote: null, forge: null, submission: { kind: 'send' } };
    state = conversationComposerDraftReducer(state, { type: 'reset' });
    expect(state).toEqual({ content: '', attachments: [], workspaceFiles: [], quotes: [], remote: null, forge: null, submission: { kind: 'send' } });
  });

  it('reset clears a scheduled-task submission mode as well', () => {
    let state: ConversationComposerDraftState = { content: 'x', attachments: [makeAttachment('a1')], workspaceFiles: [], quotes: [], remote: null, forge: null, submission: { kind: 'scheduled-task', config: null } };
    state = conversationComposerDraftReducer(state, { type: 'reset' });
    expect(state).toEqual({ content: '', attachments: [], workspaceFiles: [], quotes: [], remote: null, forge: null, submission: { kind: 'send' } });
  });

  it('does not reset the shared draft from either workspace selector path', () => {
    const appSource = readFileSync(fileURLToPath(new URL('../src/App.tsx', import.meta.url)), 'utf8');
    expect(appSource.match(/onWorkspaceChange=\{\(projectId\) => \{/g)).toHaveLength(2);
    expect(appSource.match(/onWorkspaceChange=\{\(projectId\) => \{[^}]*resetConversationComposerDraft/g)).toBeNull();
  });

  it('prefill writes requirement text + remote binding and drops prior attachments and workspace files', () => {
    const state: ConversationComposerDraftState = {
      content: '本地草稿',
      attachments: [makeAttachment('a1')],
      workspaceFiles: [makeWorkspaceFile('project-a-file', 'project-a', 'src/a.ts')],
      quotes: [],
      remote: null,      forge: null,      submission: { kind: 'send' },
    };
    const binding: ConversationComposerRemoteBinding = { source: 'multica', bindingGeneration: 17, expectedIssueId: null, remoteTaskId: 'rt-1', workspaceId: 'ws-1', title: 'T1', attachments: [], excludedAttachmentIds: [] };
    const next = conversationComposerDraftReducer(state, { type: 'prefill', content: '远程任务需求正文', remote: binding });

    expect(next.content).toBe('远程任务需求正文');
    // 远程任务草稿不复用上一条本地草稿的附件与工作区文件引用（远程任务在远程工作空间执行）。
    expect(next.attachments).toEqual([]);
    expect(next.workspaceFiles).toEqual([]);
    expect(next.remote).toEqual(binding);
  });

  it('editing prefilled content keeps the remote binding (setContent preserves the binding)', () => {
    const binding: ConversationComposerRemoteBinding = { source: 'multica', bindingGeneration: 17, expectedIssueId: null, remoteTaskId: 'rt-1', workspaceId: 'ws-1', title: 'T1', attachments: [], excludedAttachmentIds: [] };
    let state = conversationComposerDraftReducer(
      { content: '需求', attachments: [], workspaceFiles: [], quotes: [], remote: null, forge: null, submission: { kind: 'send' } },
      { type: 'prefill', content: '需求', remote: binding },
    );
    // 用户在预填基础上微调正文。
    state = conversationComposerDraftReducer(state, { type: 'setContent', content: '需求（改）' });

    expect(state.content).toBe('需求（改）');
    // 绑定仍在 → 发送时仍走远程分支。
    expect(state.remote).toEqual(binding);
  });

  it('clearRemote drops the binding but keeps content and attachments (chip removed → local compose)', () => {
    const binding: ConversationComposerRemoteBinding = { source: 'multica', bindingGeneration: 17, expectedIssueId: null, remoteTaskId: 'rt-1', workspaceId: 'ws-1', title: 'T1', attachments: [], excludedAttachmentIds: [] };
    const state: ConversationComposerDraftState = { content: '需求正文', attachments: [makeAttachment('a1')], workspaceFiles: [], quotes: [], remote: binding, forge: null, submission: { kind: 'send' } };
    const next = conversationComposerDraftReducer(state, { type: 'clearRemote' });

    // 解绑后正文与附件保留，仅 remote 置空 → 发送降级为普通本地会话。
    expect(next.remote).toBeNull();
    expect(next.content).toBe('需求正文');
    expect(next.attachments.map((a) => a.id)).toEqual(['a1']);
  });

  it('clearRemote is a no-op when no binding is present (stable reference)', () => {
    const state: ConversationComposerDraftState = { content: 'x', attachments: [], workspaceFiles: [], quotes: [], remote: null, forge: null, submission: { kind: 'send' } };
    const next = conversationComposerDraftReducer(state, { type: 'clearRemote' });
    expect(next).toBe(state);
  });

  /**
   * 输入框附件可见性（元数据 chips）：prefill 携带的附件元数据随远程绑定同生命周期——
   * 编辑正文不丢、解绑/进排程即一并消失（chips 渲染只认 remote.attachments）。
   */
  it('prefill carries remote attachment metadata through the binding lifecycle', () => {
    const attachments = [
      { id: 'att-1', filename: '多值测试样本.zip', contentType: 'application/zip' },
      { id: 'att-2', filename: 'att-2', contentType: null },
    ];
    const binding: ConversationComposerRemoteBinding = { source: 'multica', bindingGeneration: 17, expectedIssueId: null, remoteTaskId: 'rt-1', workspaceId: 'ws-1', title: 'T1', attachments, excludedAttachmentIds: [] };
    let state = conversationComposerDraftReducer(
      { content: '', attachments: [], workspaceFiles: [], quotes: [], remote: null, forge: null, submission: { kind: 'send' } },
      { type: 'prefill', content: '需求正文', remote: binding },
    );

    // 元数据随绑定原样保留（展示投影，不进本地附件管线——本地 attachments 仍为空）。
    expect(state.remote?.attachments).toEqual(attachments);
    expect(state.attachments).toEqual([]);

    // 编辑正文不丢绑定，也就不丢附件可见性。
    state = conversationComposerDraftReducer(state, { type: 'setContent', content: '需求正文（改）' });
    expect(state.remote?.attachments).toEqual(attachments);

    // 解绑（删绑定 chip）→ 元数据 chips 一并消失。
    state = conversationComposerDraftReducer(state, { type: 'clearRemote' });
    expect(state.remote).toBeNull();

    // 进排程同样解绑（提交意图互斥）。
    state = conversationComposerDraftReducer(state, { type: 'prefill', content: '需求正文', remote: binding });
    state = conversationComposerDraftReducer(state, { type: 'enterScheduledTask' });
    expect(state.remote).toBeNull();
  });

  it('scopes exclusions to one prefill, even for another draft with identical task and attachment IDs', () => {
    const remote = { source: 'multica', bindingGeneration: 17, expectedIssueId: null, remoteTaskId: 'task', workspaceId: 'ws', title: 'Task', attachments: [
      { id: 'a', filename: 'same.zip', contentType: null }, { id: 'b', filename: 'same.zip', contentType: null },
    ] };
    const prefill = { type: 'prefill' as const, remote, content: 'requirement' };
    let draft = conversationComposerDraftReducer(createInitialConversationComposerDraft(), prefill);
    const local = [makeAttachment('a')];
    draft = conversationComposerDraftReducer(draft, { type: 'setAttachments', attachments: local });
    const select = (id: string, excluded: boolean) => {
      draft = conversationComposerDraftReducer(draft, { type: 'setRemoteAttachmentExcluded', binding: draft.remote!, id, excluded });
    };
    select('unknown', true);
    select('b', true);
    select('b', true);
    expect(draft.remote?.excludedAttachmentIds).toEqual(['b']);
    select('a', true);
    select('b', false);
    expect(draft.remote?.excludedAttachmentIds).toEqual(['a']);
    expect(draft.remote?.attachments).toBe(remote.attachments);
    expect(draft.attachments).toBe(local);
    const staleUndo = { type: 'setRemoteAttachmentExcluded' as const, binding: draft.remote!, id: 'a', excluded: false };
    for (const action of [{ type: 'clearRemote' }, { type: 'reset' }, { type: 'enterScheduledTask' }] as const) {
      const cleared = conversationComposerDraftReducer(draft, action);
      expect(conversationComposerDraftReducer(cleared, staleUndo)).toBe(cleared);
    }
    for (const remoteTaskId of ['other-task', 'task']) {
      draft = conversationComposerDraftReducer(draft, { ...prefill, remote: { ...remote, remoteTaskId } });
      expect(draft.remote?.excludedAttachmentIds).toEqual([]);
      select('a', true);
      expect(conversationComposerDraftReducer(draft, staleUndo)).toBe(draft);
    }
  });

  it('reset clears a leftover remote binding so the next local compose is not mistaken for a remote run', () => {
    const binding: ConversationComposerRemoteBinding = { source: 'multica', bindingGeneration: 17, expectedIssueId: null, remoteTaskId: 'rt-1', workspaceId: 'ws-1', title: 'T1', attachments: [], excludedAttachmentIds: [] };
    let state: ConversationComposerDraftState = { content: '需求', attachments: [], workspaceFiles: [], quotes: [], remote: binding, forge: null, submission: { kind: 'send' } };
    state = conversationComposerDraftReducer(state, { type: 'reset' });

    expect(state.remote).toBeNull();
    expect(state.content).toBe('');
  });

  it('prefill from scheduled-task mode returns the draft to send intent (remote prepare owns the draft)', () => {
    const binding: ConversationComposerRemoteBinding = { source: 'multica', bindingGeneration: 17, expectedIssueId: null, remoteTaskId: 'rt-1', workspaceId: 'ws-1', title: 'T1', attachments: [], excludedAttachmentIds: [] };
    let state = createInitialConversationComposerDraft();
    state = conversationComposerDraftReducer(state, { type: 'enterScheduledTask' });
    state = conversationComposerDraftReducer(state, { type: 'prefill', content: '远程任务需求正文', remote: binding });

    // prefill 是覆盖式新草稿：绑定生效且提交意图回到 send。
    expect(state.remote).toEqual(binding);
    expect(state.submission).toEqual({ kind: 'send' });
  });

  it('enterScheduledTask drops a remote binding (submission intents are mutually exclusive)', () => {
    const binding: ConversationComposerRemoteBinding = { source: 'multica', bindingGeneration: 17, expectedIssueId: null, remoteTaskId: 'rt-1', workspaceId: 'ws-1', title: 'T1', attachments: [], excludedAttachmentIds: [] };
    let state = createInitialConversationComposerDraft();
    state = conversationComposerDraftReducer(state, { type: 'prefill', content: '需求', remote: binding });
    state = conversationComposerDraftReducer(state, { type: 'enterScheduledTask' });

    // 排程与远程执行是互斥的提交意图：进入排程即本地解绑（任务仍在服务端 queued）。
    expect(state.remote).toBeNull();
    expect(state.submission.kind).toBe('scheduled-task');
  });

  it('exposes reset and workspace change to the App boundary handle', () => {
    const reset = vi.fn();
    const changeWorkspace = vi.fn();
    const handle = createConversationComposerDraftBoundaryHandle({
      draft: createInitialConversationComposerDraft(),
      sendingRemote: null, beginRemoteSend: vi.fn(), finishRemoteSend: vi.fn(), detachSendingRemote: vi.fn(),
      setContent: vi.fn(),
      setAttachments: vi.fn(),
      setWorkspaceFiles: vi.fn(),
      setQuotes: vi.fn(),
      selectDirect: vi.fn(),
      changeWorkspace,
      prefill: vi.fn(),
      clearRemote: vi.fn(),
      setRemoteAttachmentExcluded: vi.fn(),
      prefillForge: vi.fn(),
      clearForge: vi.fn(),
      enterScheduledTask: vi.fn(),
      setScheduledTaskConfig: vi.fn(),
      exitScheduledTask: vi.fn(),
      reset,
    });

    expect(handle.occupied).toBe(false);
    expect(handle.changeWorkspace).toBe(changeWorkspace);

    resetConversationComposerDraft(handle);
    expect(reset).toHaveBeenCalledTimes(1);
    expect(changeWorkspace).not.toHaveBeenCalled();
  });

  it('ignores missing boundary handles when App reset races with unmount', () => {
    expect(() => resetConversationComposerDraft(null)).not.toThrow();
    expect(() => resetConversationComposerDraft(undefined)).not.toThrow();
  });
});
