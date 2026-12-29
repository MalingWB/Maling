import { afterEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import {
  conversationComposerDraftReducer,
  createConversationComposerDraftBoundaryHandle,
  createInitialConversationComposerDraft,
  resetConversationComposerDraft,
  type ConversationComposerDraftState,
} from '../src/lib/conversation-composer-draft';
import { revokeAttachmentPreviewUrls, type AttachmentItem } from '../src/lib/attachment-service';
import {
  ConversationWorkspaceStore, createDraftAttachmentWorkspaceResource, createDraftConversationWorkspaceScope,
} from '../src/components/workspace/right-workspace-context';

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
    expect(createInitialConversationComposerDraft()).toEqual({ content: '', attachments: [], workspaceFiles: [], quotes: [], forge: null, submission: { kind: 'send' } });
  });

  it('keeps an editable remote task distinct from scheduled tasks and Forge, including across workspace changes', () => {
    const remoteTask = {
      locator: { workspaceId: 'ws', runtimeId: 'rt', registrationId: 'reg', bindingGeneration: 1, remoteTaskId: 'remote' },
      sourceContent: 'unchanged source', title: 'GB-1 · dev',
    };
    const scope = { projectId: 'one', connection: null };
    const prefill = { type: 'prefillRemoteTask', content: 'from board', remoteTask, scope } as const;
    const initial = createInitialConversationComposerDraft();
    const withConfig = conversationComposerDraftReducer(initial, { type: 'selectDirect', projectId: 'one', config: { agentType: 'codex' } });
    const bound = conversationComposerDraftReducer(withConfig, prefill);
    const edited = conversationComposerDraftReducer(bound, { type: 'setContent', content: 'edited' });
    expect(edited.submission).toEqual({ kind: 'remote-task', binding: remoteTask });
    expect(edited.directSelectionsByProject?.get('one')?.agentType).toBe('codex');
    expect(conversationComposerDraftReducer(edited, { type: 'changeWorkspace', projectId: 'two' })).toBe(edited);
    expect(conversationComposerDraftReducer(edited, { type: 'enterScheduledTask' })).toBe(edited);
    expect(conversationComposerDraftReducer(edited, { type: 'exitScheduledTask' })).toBe(edited);
    const forge = { type: 'prefillForge', content: 'forge', forge: { sourceProjectId: 'one', title: 'workflow' } } as const;
    expect(conversationComposerDraftReducer(edited, forge)).toBe(edited);
    expect(conversationComposerDraftReducer(edited, { ...prefill, remoteTask: structuredClone(remoteTask) })).toBe(edited);
    expect(conversationComposerDraftReducer({ ...edited, content: '  ' }, prefill).content).toBe('from board');
    for (const occupied of [conversationComposerDraftReducer(initial, forge),
      conversationComposerDraftReducer(initial, { type: 'enterScheduledTask' })]) {
      const remote = conversationComposerDraftReducer(occupied, prefill);
      expect(remote).toMatchObject({ content: 'from board', submission: { kind: 'remote-task', binding: remoteTask }, forge: null });
      expect(conversationComposerDraftReducer(remote, { type: 'reset' })).toBe(occupied);
    }
    expect(conversationComposerDraftReducer(edited, { type: 'clearRemoteTask' })).toMatchObject({
      content: 'edited', submission: { kind: 'send' },
    });
  });

  it('isolates home input and replaces, rather than stacking, a different task or changed source', () => {
    const scope = { projectId: 'one', connection: { id: 'conn', name: 'My server' } };
    const locator = { workspaceId: 'ws', runtimeId: 'rt', registrationId: 'reg', bindingGeneration: 1, remoteTaskId: 'remote' };
    const task = { locator, sourceContent: 'body', title: 'GB-1' };
    const home: ConversationComposerDraftState = {
      ...createInitialConversationComposerDraft(), content: 'private', role: { profileId: 'role', name: 'review', content: 'local role' },
      quotes: [{ id: 'quote', text: 'local quote', source: { kind: 'agentMessage', messageKey: 'msg' } }],
      attachments: [makeImageAttachment('local')], workspaceFiles: [makeWorkspaceFile('file', 'one', 'src/a.ts')],
    };
    const remote = conversationComposerDraftReducer(home, { type: 'prefillRemoteTask', content: 'A', remoteTask: task, scope });
    expect(remote).toMatchObject({ content: 'A', attachments: [], workspaceFiles: [], quotes: [], forge: null });
    expect(remote.role).toBeUndefined();
    expect(conversationComposerDraftReducer(remote, { type: 'changeWorkspace', projectId: 'two' })).toBe(remote);
    const removed = conversationComposerDraftReducer(remote, { type: 'changeWorkspace', projectId: 'two', removedProjectId: 'one' });
    expect(conversationComposerDraftReducer(removed, { type: 'reset' })).toEqual(createInitialConversationComposerDraft());
    const edited = { ...remote, content: 'my A edits', attachments: [makeAttachment('A')] };
    for (const changed of [
      ...Object.keys(locator).map(key => ({ ...task, locator: { ...locator, [key]: key === 'bindingGeneration' ? 2 : 'other' } })),
      { ...task, sourceContent: 'changed' },
    ]) {
      const next = conversationComposerDraftReducer(edited, {
        type: 'prefillRemoteTask', content: 'B', remoteTask: changed, scope: { projectId: 'two', connection: null },
      });
      expect(next).toMatchObject({ content: 'B', attachments: [], submission: { kind: 'remote-task', binding: changed } });
      expect(next.parked?.scope).toBe(scope);
      expect(conversationComposerDraftReducer(next, { type: 'reset' })).toBe(home);
    }
  });

  it('closes only draft input tabs without revoking the parked image', () => {
    const store = new ConversationWorkspaceStore();
    const draft = createDraftConversationWorkspaceScope('one');
    const preview = createDraftAttachmentWorkspaceResource({ scopeKey: draft.key, projectId: 'one', attachment: makeImageAttachment('local') });
    const schedule = { kind: 'scheduled-task-config' as const, scopeKey: draft.key, key: 'config', title: 'config', attention: false };
    const keep = { ...schedule, key: 'other', kind: 'browser' as const };
    const revoke = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
    store.save(draft, { ...store.peek(draft), tabs: [preview, schedule, keep], activeTabKey: preview.key });
    store.closeDraftInputTabs();
    expect(store.peek(draft)).toMatchObject({ tabs: [keep], activeTabKey: keep.key });
    expect(revoke).not.toHaveBeenCalled();
  });

  it('prefillForge replaces the ordinary draft and its attachments', () => {
    const state: ConversationComposerDraftState = {
      content: '旧正文',
      attachments: [makeAttachment('a1')],
      workspaceFiles: [],
      quotes: [],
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

  it('setContent stores text without losing attachments', () => {
    const state: ConversationComposerDraftState = { content: '', attachments: [makeAttachment('a1')], workspaceFiles: [], quotes: [], forge: null, submission: { kind: 'send' } };
    const next = conversationComposerDraftReducer(state, { type: 'setContent', content: 'hello' });
    expect(next.content).toBe('hello');
    expect(next.attachments).toHaveLength(1);
  });

  it('setAttachments stores attachments without losing text', () => {
    const state: ConversationComposerDraftState = { content: 'hello', attachments: [], workspaceFiles: [], quotes: [], forge: null, submission: { kind: 'send' } };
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
      forge: null,
      submission: { kind: 'send' },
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
      forge: null,
      submission: { kind: 'send' },
    };

    const next = conversationComposerDraftReducer(state, {
      type: 'changeWorkspace',
      projectId: 'project-a',
    });

    expect(next).toBe(state);
  });

  it('setQuotes keeps frozen quotes with the draft and forge prefill drops them', () => {
    const quote = { id: 'q1', text: '@@ -1 +1 @@\n-a\n+b', source: { kind: 'diff' as const, path: 'src/a.ts', origin: 'agentTurn' as const, revision: null, scope: 'selection' as const } };
    const state = conversationComposerDraftReducer(createInitialConversationComposerDraft(), { type: 'setQuotes', quotes: [quote] });

    expect(state.quotes).toEqual([quote]);
    expect(conversationComposerDraftReducer(state, { type: 'setQuotes', quotes: state.quotes })).toBe(state);
    expect(conversationComposerDraftReducer(state, { type: 'setContent', content: 'more' }).quotes).toEqual([quote]);
    expect(conversationComposerDraftReducer(state, { type: 'prefillForge', content: 'forge', forge: { sourceTaskId: 'task', sourceProjectId: 'project', title: 'source' } }).quotes).toEqual([]);
    expect(conversationComposerDraftReducer(state, { type: 'reset' }).quotes).toEqual([]);
  });

  it('setContent with identical value is a no-op (stable reference)', () => {
    const state: ConversationComposerDraftState = { content: 'same', attachments: [], workspaceFiles: [], quotes: [], forge: null, submission: { kind: 'send' } };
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

    expect(state).toEqual({ content: '保留正文', attachments: [], workspaceFiles: [], quotes: [], forge: null, submission: { kind: 'send' } });
  });

  it('does not revoke image preview URLs during ordinary cross-page retention', () => {
    const revokeSpy = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
    const attachment = makeImageAttachment('img');
    let state: ConversationComposerDraftState = { content: 'x', attachments: [attachment], workspaceFiles: [], quotes: [], forge: null, submission: { kind: 'send' } };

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
    let state: ConversationComposerDraftState = { content: 'x', attachments: [makeAttachment('a1')], workspaceFiles: [], quotes: [], forge: null, submission: { kind: 'send' } };
    state = conversationComposerDraftReducer(state, { type: 'reset' });
    expect(state).toEqual({ content: '', attachments: [], workspaceFiles: [], quotes: [], forge: null, submission: { kind: 'send' } });
  });

  it('reset clears a scheduled-task submission mode as well', () => {
    let state: ConversationComposerDraftState = { content: 'x', attachments: [makeAttachment('a1')], workspaceFiles: [], quotes: [], forge: null, submission: { kind: 'scheduled-task', config: null } };
    state = conversationComposerDraftReducer(state, { type: 'reset' });
    expect(state).toEqual({ content: '', attachments: [], workspaceFiles: [], quotes: [], forge: null, submission: { kind: 'send' } });
  });

  it('does not reset the shared draft from either workspace selector path', () => {
    const appSource = readFileSync(fileURLToPath(new URL('../src/App.tsx', import.meta.url)), 'utf8');
    expect(appSource.match(/onWorkspaceChange=\{\(projectId\) => \{/g)).toHaveLength(2);
    expect(appSource.match(/onWorkspaceChange=\{\(projectId\) => \{[^}]*resetConversationComposerDraft/g)).toBeNull();
  });

  it('exposes reset and workspace change to the App boundary handle', () => {
    const reset = vi.fn();
    const changeWorkspace = vi.fn();
    const handle = createConversationComposerDraftBoundaryHandle({
      draft: createInitialConversationComposerDraft(),
      setRole: vi.fn(),
      setContent: vi.fn(),
      setAttachments: vi.fn(),
      setWorkspaceFiles: vi.fn(),
      setQuotes: vi.fn(),
      selectDirect: vi.fn(),
      changeWorkspace,
      prefillForge: vi.fn(),
      clearForge: vi.fn(),
      prefillRemoteTask: vi.fn(),
      clearRemoteTask: vi.fn(),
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
