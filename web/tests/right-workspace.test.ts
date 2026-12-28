import { describe, expect, it } from 'vitest';

import {
  acpAttemptWorkspaceResourceKey,
  agentTranscriptResourceKey,
  CONVERSATION_WORKSPACE_LRU_LIMIT,
  ConversationWorkspaceStore,
  conversationAssetWorkspaceResourceKey,
  conversationDirectoryWorkspaceResourceKey,
  conversationRunWorkspaceResourceKey,
  createHiddenPromptSectionWorkspaceResource,
  createDraftAttachmentWorkspaceResource,
  createConversationWorkspaceScope,
  sentAttachmentPreviewAliasKey,
  createDraftConversationWorkspaceScope,
  createInitialRightWorkspaceState,
  fileBrowserWorkspaceResourceKey,
  gitFileComparisonWorkspaceResourceKey,
  hiddenPromptSectionWorkspaceResourceKey,
  projectWorkspaceTabRoots,
  remoteDeliveryFileWorkspaceResourceKey,
  type RemoteDeliveryFileLocator,
  fileWorkspaceResourceKey,
  rightWorkspaceReducer,
  scheduledTaskConfigWorkspaceResourceKey,
  sourceControlWorkspaceResourceKey,
  browserWorkspaceResourceKey,
  draftAttachmentWorkspaceResourceKey,
  type AgentTranscriptLocator,
  type ConversationAssetWorkspaceResource,
  type FileWorkspaceResource,
  type RightWorkspaceResource,
} from '@/components/workspace/right-workspace-context';
import { MAIN_WORKSPACE_TAB_ROOT } from '@/lib/workspace-root';

const locator = (branchId: string): AgentTranscriptLocator => ({
  projectId: 'project-1',
  taskId: 'task-1',
  taskUuid: 'task-uuid-1',
  runId: 'run-1',
  roundId: 'round-1',
  nodeId: 'node-1',
  attemptId: 'attempt-1',
  branchId,
});

const agent = (branchId: string): RightWorkspaceResource => ({
  kind: 'agent-transcript',
  key: agentTranscriptResourceKey(locator(branchId)),
  scopeKey: 'draft:default',
  title: branchId,
  status: 'running',
  attention: false,
  locator: locator(branchId),
});

describe('right workspace resource model', () => {
  it('reactivates an artifact tab and preserves independent tabs for different sources', () => {
    const makeArtifact = (attemptId: string): ConversationAssetWorkspaceResource => {
      const source = { ...locator('branch-a'), attemptId };
      return { kind: 'conversation-asset', key: conversationAssetWorkspaceResourceKey('artifact', source, 'report.md'), assetKind: 'artifact', locator: source, name: 'report.md', title: 'report.md', scopeKey: 'conversation:project-1:task-uuid-1:run-1', attention: false };
    };
    const first = makeArtifact('attempt-a');
    const second = makeArtifact('attempt-b');
    let state = rightWorkspaceReducer(createInitialRightWorkspaceState(), { type: 'open', resource: first });
    state = rightWorkspaceReducer(state, { type: 'open', resource: second });
    state = rightWorkspaceReducer(state, { type: 'open', resource: first });
    expect(state.tabs).toHaveLength(2);
    expect(state.activeTabKey).toBe(first.key);
    expect((state.tabs[1] as ConversationAssetWorkspaceResource).locator.attemptId).toBe('attempt-b');
  });
  it('keeps one file-surface tab per remote delivery file, whatever revision it is read at', () => {
    const delivery = (field: string, revision = 3): RemoteDeliveryFileLocator => ({
      locator: { workspaceId: 'ws', bindingGeneration: 2, runtimeId: 'rt', registrationId: 'reg', remoteTaskId: 'remote' }, revision, field,
    });
    const file = (at: RemoteDeliveryFileLocator): RightWorkspaceResource => ({
      kind: 'conversation-asset', key: remoteDeliveryFileWorkspaceResourceKey(at), scopeKey: 'conversation:project-1:task-uuid-1:run-1',
      title: at.field, attention: false, name: at.field, path: null, assetKind: 'remote-delivery-file', delivery: at,
    });
    const report = file(delivery('report'));
    const evidence = file(delivery('evidence'));
    expect(report.key).toBe(remoteDeliveryFileWorkspaceResourceKey(delivery('report', 9)));
    expect(report.key).not.toBe(evidence.key);
    expect(report.key).not.toBe(file({ ...delivery('report'), locator: { ...delivery('report').locator, remoteTaskId: 'other' } }).key);
    let state = rightWorkspaceReducer(createInitialRightWorkspaceState(), { type: 'open', resource: report });
    state = rightWorkspaceReducer(state, { type: 'open', resource: evidence });
    // The same file at a newer revision takes over its tab instead of opening a second one.
    state = rightWorkspaceReducer(state, { type: 'open', resource: file(delivery('report', 4)) });
    expect(state.tabs.map(tab => tab.key)).toEqual([report.key, evidence.key]);
    expect((state.tabs[0] as ConversationAssetWorkspaceResource & { delivery: RemoteDeliveryFileLocator }).delivery.revision).toBe(4);
    expect(state.activeTabKey).toBe(report.key);
  });
  it('returns to the chosen view rather than a hidden sibling when another tool closes', () => {
    const base = { scopeKey: 'draft:default', title: 'Diagram', attention: false };
    let state = createInitialRightWorkspaceState();
    for (const key of ['first', 'second']) state = rightWorkspaceReducer(state, {
      type: 'open', resource: { ...base, kind: 'mermaid-diagram', source: key, key },
    });
    state = rightWorkspaceReducer(state, { type: 'activate', key: 'first' });
    state = rightWorkspaceReducer(state, { type: 'open', resource: { ...base, kind: 'terminal', key: 'terminal' } });
    expect(rightWorkspaceReducer(state, { type: 'close', key: 'terminal' }).activeTabKey).toBe('first');
  });

  it('bounds read-only conversation previews and keeps the recently revisited file', () => {
    let state = createInitialRightWorkspaceState();
    const open = (key: string) => {
      state = rightWorkspaceReducer(state, { type: 'open', resource: {
        kind: 'file-version', key, scopeKey: 'draft:default', title: 'report.md', attention: false,
        locator: locator('main'), changeSetId: 'set', changeId: key,
      } });
    };
    state = rightWorkspaceReducer(state, { type: 'open', resource: {
      kind: 'turn-attachment', key: 'editable', scopeKey: 'draft:default', title: 'report.md', attention: false,
      locator: locator('main'), changeSetId: 'set', attachmentId: 'editable',
    } });
    for (let i = 0; i < 100; i++) open(String(i));
    state = rightWorkspaceReducer(state, { type: 'activate', key: '88' });
    open('100');
    expect(state.tabs.filter(tab => tab.kind === 'file-version')).toHaveLength(12);
    expect(state.tabs.some(tab => tab.key === 'editable')).toBe(true);
    expect(state.tabs.some(tab => tab.key === '88')).toBe(true);
    expect(state.tabs.some(tab => tab.key === '89')).toBe(false);
    expect(state.activeTabKey).toBe('100');
  });
  it('keeps one source-control tab and only projects a different workspace identity', () => {
    const resource: RightWorkspaceResource = {
      kind: 'source-control',
      key: sourceControlWorkspaceResourceKey('project-1'),
      scopeKey: 'conversation:project-1:task-1:run-1',
      projectId: 'project-1',
      root: MAIN_WORKSPACE_TAB_ROOT,
      browseMain: false,
      title: 'Source control',
      attention: false,
    };
    const main = rightWorkspaceReducer(createInitialRightWorkspaceState(), { type: 'open', resource });

    expect(sourceControlWorkspaceResourceKey('project-1')).toBe('source-control:project-1');
    expect(projectWorkspaceTabRoots(main, MAIN_WORKSPACE_TAB_ROOT)).toBe(main);

    const worktreeRoot = { kind: 'available', workspacePath: 'D:/repo/worktrees/worker-a' } as const;
    const worktree = projectWorkspaceTabRoots(main, worktreeRoot);
    expect(worktree.tabs).toHaveLength(1);
    expect(worktree.activeTabKey).toBe(resource.key);
    expect(worktree.tabs[0]).toMatchObject({ key: resource.key, root: worktreeRoot });
    expect(projectWorkspaceTabRoots(worktree, { kind: 'available', workspacePath: 'd:\\REPO\\worktrees\\worker-a\\' })).toBe(worktree);
  });

  it('never shows project-root files for a reclaimed worktree unless the user chooses to', () => {
    const worktreePath = 'D:/repo/worktrees/worker-a';
    const selectedFile = {
      kind: 'file' as const,
      key: fileWorkspaceResourceKey('project-1', `${worktreePath}/a.ts`),
      scopeKey: 'conversation:project-1:task-1:run-1',
      projectId: 'project-1',
      workspacePath: worktreePath,
      title: 'a.ts',
      attention: false,
      locator: { projectId: 'project-1', canonicalPath: `${worktreePath}/a.ts`, relativePath: 'a.ts', scope: 'workspace' as const },
      target: null,
      targetRevision: 0,
    };
    const state = rightWorkspaceReducer(createInitialRightWorkspaceState(), { type: 'open', resource: selectedFile });
    const worktree = { kind: 'available', workspacePath: worktreePath } as const;
    const released = { kind: 'unavailable', reason: 'released', workspacePath: worktreePath } as const;
    expect(state.tabs[0]).toMatchObject({ kind: 'file-browser', root: worktree, browseMain: false });

    // Reclaimed: the tab reports the unavailable root and keeps the file for a return.
    const unavailable = projectWorkspaceTabRoots(state, released);
    expect(unavailable.tabs[0]).toMatchObject({ root: released, selectedFile: { key: selectedFile.key } });

    // Browsing main is explicit and drops the worktree file, which does not exist in main.
    const browsing = rightWorkspaceReducer(state, {
      type: 'open',
      resource: { ...(unavailable.tabs[0] as Extract<RightWorkspaceResource, { kind: 'file-browser' }>), browseMain: true },
    });
    expect(projectWorkspaceTabRoots(browsing, released).tabs[0]).toMatchObject({
      root: MAIN_WORKSPACE_TAB_ROOT,
      browseMain: true,
      selectedFile: null,
    });

    // Once the session works in a worktree again, the explicit choice no longer applies.
    expect(projectWorkspaceTabRoots(browsing, worktree).tabs[0]).toMatchObject({ root: worktree, browseMain: false });
  });

  it('uses stable locator-only keys for conversation and ACP resources', () => {
    const runLocator = { projectId: 'project-1', taskId: 'task-1', taskUuid: 'task-uuid-1', runId: 'run-1' };
    expect(conversationRunWorkspaceResourceKey('workflow-view', runLocator)).toBe(
      'workflow-view:project-1:task-uuid-1:run-1',
    );
    expect(acpAttemptWorkspaceResourceKey('raw-frames', locator('agent-a'))).toBe(
      'raw-frames:project-1:task-uuid-1:run-1:round-1:node-1:attempt-1:::agent-a',
    );
    const taskInputPath = 'task-inputs/preview.png';
    expect(conversationAssetWorkspaceResourceKey('input-attachment', locator('attempt-a'), 'preview.png', taskInputPath)).toBe(
      'conversation-asset:input-attachment:project-1:task-uuid-1:task-inputs/preview.png',
    );
    expect(conversationAssetWorkspaceResourceKey('input-attachment', locator('attempt-b'), 'preview.png', taskInputPath)).toBe(
      conversationAssetWorkspaceResourceKey('input-attachment', locator('attempt-a'), 'preview.png', taskInputPath),
    );
    expect(hiddenPromptSectionWorkspaceResourceKey({
      ...locator('agent-a'),
      eventId: 'prompt-1',
      eventSeq: 42,
      partIndex: 2,
    })).toBe(
      'hidden-prompt-section:project-1:task-uuid-1:run-1:round-1:node-1:attempt-1:::agent-a:prompt-1:42:2',
    );
    expect(hiddenPromptSectionWorkspaceResourceKey({
      ...locator('agent-b'),
      eventId: 'prompt-1',
      eventSeq: 42,
      partIndex: 2,
    })).not.toBe(hiddenPromptSectionWorkspaceResourceKey({
      ...locator('agent-a'),
      eventId: 'prompt-1',
      eventSeq: 42,
      partIndex: 2,
    }));

    expect(createHiddenPromptSectionWorkspaceResource({
      scopeKey: 'conversation:project-1:task-1:run-1',
      title: 'Hidden runtime context',
      locator: locator('agent-a'),
      eventId: 'prompt-1',
      eventSeq: 42,
      partIndex: 2,
    })).toEqual({
      kind: 'hidden-prompt-section',
      key: 'hidden-prompt-section:project-1:task-uuid-1:run-1:round-1:node-1:attempt-1:::agent-a:prompt-1:42:2',
      scopeKey: 'conversation:project-1:task-1:run-1',
      title: 'Hidden runtime context',
      description: null,
      attention: false,
      locator: {
        ...locator('agent-a'),
        eventId: 'prompt-1',
        eventSeq: 42,
        partIndex: 2,
      },
    });
  });

  it('isolates same-name message attachments by canonical path and every locator dimension', () => {
    const base = { ...locator('root'), outerNodeId: 'outer-node-1', outerAttemptId: 'outer-attempt-1' };
    const path = `user-inputs/${'a'.repeat(32)}/image.png`;
    const key = (scope: typeof base, canonicalPath = path) => conversationAssetWorkspaceResourceKey(
      'message-attachment', scope, 'image.png', canonicalPath,
    );
    const scoped = (Object.keys(base) as (keyof typeof base)[])
      // taskUuid is the canonical task identity; taskId is only its display locator.
      .filter((field) => field !== 'taskId')
      .map((field) => ({ ...base, [field]: `${base[field]}-other` }));
    const resources: ConversationAssetWorkspaceResource[] = [base, ...scoped].map((scope) => ({
      kind: 'conversation-asset', key: key(scope), scopeKey: 'draft:default', title: 'image.png', attention: false,
      assetKind: 'message-attachment', locator: scope, name: 'image.png', path,
    }));
    const otherPath = `user-inputs/${'b'.repeat(32)}/image.png`;
    resources.push({ ...resources[0]!, key: key(base, otherPath), path: otherPath });
    let state = createInitialRightWorkspaceState();
    for (const resource of resources) state = rightWorkspaceReducer(state, { type: 'open', resource });
    expect(new Set(resources.map((resource) => resource.key)).size).toBe(resources.length);
    expect(state.tabs).toHaveLength(resources.length);
    state = rightWorkspaceReducer(state, { type: 'open', resource: resources[0]! });
    expect(state.tabs).toHaveLength(resources.length);
    expect(state.activeTabKey).toBe(resources[0]!.key);
  });

  it('keeps one run-directory tab bound to the selected attempt without activating unrelated resources', () => {
    const scopeKey = 'conversation:project-1:task-1:run-1';
    const locator = {
      projectId: 'project-1',
      taskId: 'task-1',
      runId: 'run-1',
      roundId: 'round-1',
      nodeId: 'node-1',
      attemptId: 'attempt-1',
    };
    const firstDirectory: RightWorkspaceResource = {
      kind: 'conversation-directory',
      key: conversationDirectoryWorkspaceResourceKey(locator),
      scopeKey,
      title: 'Run directory',
      attention: false,
      locator,
    };
    const workspace: RightWorkspaceResource = {
      kind: 'file-browser',
      key: fileBrowserWorkspaceResourceKey('project-1'),
      scopeKey,
      projectId: 'project-1',
      title: 'Workspace',
      attention: false,
    };
    const nextDirectory: RightWorkspaceResource = {
      ...firstDirectory,
      locator: { ...locator, nodeId: 'node-2', attemptId: 'attempt-2' },
    };

    expect(conversationDirectoryWorkspaceResourceKey(nextDirectory.locator)).toBe(firstDirectory.key);
    let state = rightWorkspaceReducer(createInitialRightWorkspaceState(), { type: 'open', resource: firstDirectory });
    state = rightWorkspaceReducer(state, { type: 'open', resource: workspace });
    state = rightWorkspaceReducer(state, { type: 'synchronize', resource: nextDirectory });

    expect(state.tabs).toHaveLength(2);
    expect(state.activeTabKey).toBe(workspace.key);
    expect(state.tabs.find((tab) => tab.kind === 'conversation-directory')).toEqual(nextDirectory);
    expect(state.tabs.find((tab) => tab.kind === 'file-browser')).toBe(workspace);
  });

  it('opens, activates, and deduplicates resources by stable key', () => {
    let state = createInitialRightWorkspaceState();
    state = rightWorkspaceReducer(state, { type: 'open', resource: agent('agent-a') });
    state = rightWorkspaceReducer(state, { type: 'open', resource: agent('agent-b') });
    state = rightWorkspaceReducer(state, {
      type: 'open',
      resource: { ...agent('agent-a'), title: 'Agent A updated', attention: true },
    });

    expect(state.tabs).toHaveLength(2);
    expect(state.activeTabKey).toBe(agent('agent-a').key);
    expect(state.tabs[0]).toMatchObject({ title: 'Agent A updated', attention: true });
  });

  it('models scheduled authoring as one stable tab per draft scope', () => {
    const scopeKey = 'draft:project-1';
    const key = scheduledTaskConfigWorkspaceResourceKey(scopeKey);
    const resource: RightWorkspaceResource = {
      kind: 'scheduled-task-config',
      key,
      scopeKey,
      title: 'Scheduled task settings',
      attention: false,
    };
    let state = rightWorkspaceReducer(createInitialRightWorkspaceState(), { type: 'open', resource });
    state = rightWorkspaceReducer(state, { type: 'open', resource: { ...resource, title: 'Updated settings' } });

    expect(key).toBe('scheduled-task-config:draft:project-1');
    expect(state.tabs).toEqual([{ ...resource, title: 'Updated settings' }]);
    expect(state).toMatchObject({ activeTabKey: key });
  });

  it('projects in-app browser as one stable tab per scope', () => {
    const resource: RightWorkspaceResource = {
      kind: 'browser',
      key: browserWorkspaceResourceKey(),
      scopeKey: 'draft:project-1',
      title: '浏览器',
      attention: false,
    };
    let state = rightWorkspaceReducer(createInitialRightWorkspaceState(), { type: 'open', resource });
    state = rightWorkspaceReducer(state, { type: 'open', resource: { ...resource, title: 'Browser' } });
    expect(browserWorkspaceResourceKey()).toBe('browser');
    expect(state.tabs).toEqual([{ ...resource, title: 'Browser' }]);
    expect(state.activeTabKey).toBe('browser');
  });

  it('keys draft attachment previews by draft scope and stable attachment identity', () => {
    expect(draftAttachmentWorkspaceResourceKey('draft:project-1', 'attachment-1')).toBe(
      'draft-attachment:draft:project-1:attachment-1',
    );
    expect(draftAttachmentWorkspaceResourceKey('draft:project-2', 'attachment-1')).not.toBe(
      draftAttachmentWorkspaceResourceKey('draft:project-1', 'attachment-1'),
    );
  });

  it('maps every draft attachment type to the same workspace resource contract', () => {
    const attachment = {
      id: 'attachment-1',
      name: 'notes.md',
      size: 128,
      mime: 'text/markdown',
      path: 'D:/notes.md',
      contentUrl: 'asset://notes',
      source: 'dialog' as const,
    };

    expect(createDraftAttachmentWorkspaceResource({
      scopeKey: 'draft:project-1',
      projectId: 'project-1',
      attachment,
    })).toEqual({
      kind: 'draft-attachment',
      key: 'draft-attachment:draft:project-1:attachment-1',
      scopeKey: 'draft:project-1',
      projectId: 'project-1',
      title: 'notes.md',
      description: 'D:/notes.md',
      attention: false,
      attachment,
    });
  });

  it('closes the active tab to its adjacent tab and collapses after the last tab closes', () => {
    let state = createInitialRightWorkspaceState();
    for (const branch of ['agent-a', 'agent-b', 'agent-c']) {
      state = rightWorkspaceReducer(state, { type: 'open', resource: agent(branch) });
    }
    state = rightWorkspaceReducer(state, { type: 'activate', key: agent('agent-b').key });
    state = rightWorkspaceReducer(state, { type: 'close', key: agent('agent-b').key });
    expect(state.activeTabKey).toBe(agent('agent-c').key);

    state = rightWorkspaceReducer(state, { type: 'close', key: agent('agent-c').key });
    state = rightWorkspaceReducer(state, { type: 'close', key: agent('agent-a').key });
    expect(state).toMatchObject({ tabs: [], activeTabKey: null });
  });

  it('stores open intent per scope while sharing the width preference', () => {
    const store = new ConversationWorkspaceStore();
    const draft = createDraftConversationWorkspaceScope('project-1');
    const conversation = createConversationWorkspaceScope({ projectId: 'project-1', taskId: 'task-1', runId: 'run-1' });
    expect(store.peekShellState(draft)).toMatchObject({ requestedOpen: false, openRevision: 0 });

    store.openWorkspace(draft, { explicit: true });
    expect(store.peekShellState(draft)).toMatchObject({ requestedOpen: true, openRevision: 1 });
    expect(store.peekShellState(conversation)).toMatchObject({ requestedOpen: false, openRevision: 0 });
    expect(store.hydrateWidth(720)).toBe(false);
    expect(store.setWidth(760)).toBe(true);
    expect(store.hydrateWidth(800)).toBe(false);
    expect(store.peekShellState(draft)).toMatchObject({ requestedOpen: true, width: 760 });
    expect(store.peekShellState(conversation)).toMatchObject({ requestedOpen: false, width: 760 });

    store.closeWorkspace(draft);
    expect(store.peekShellState(draft)).toMatchObject({ requestedOpen: false, width: 760 });
  });

  it('normalizes project files into one locator-only file browser tab', () => {
    const file: FileWorkspaceResource = {
      kind: 'file',
      key: 'file:D:/repo/src/main.rs',
      scopeKey: 'draft:default',
      projectId: 'default',
      title: 'main.rs',
      attention: false,
      locator: {
        projectId: 'default',
        canonicalPath: 'D:/repo/src/main.rs',
        relativePath: 'src/main.rs',
        scope: 'workspace',
      },
      target: null,
      targetRevision: 1,
    };
    const state = rightWorkspaceReducer(createInitialRightWorkspaceState(), { type: 'open', resource: file });
    expect(state.tabs).toHaveLength(1);
    expect(state.tabs[0]).toMatchObject({
      kind: 'file-browser',
      key: fileBrowserWorkspaceResourceKey('default'),
      selectedFile: file,
    });
    expect(state.tabs[0]).not.toHaveProperty('content');
  });

  it('keeps Git comparison tabs isolated by worktree and GitHub pull request', () => {
    const first = gitFileComparisonWorkspaceResourceKey('project-1', {
      kind: 'workspace',
      workspacePath: 'D:/repo/worktree-a',
      path: 'src/main.rs',
      area: 'unstaged',
    });
    const second = gitFileComparisonWorkspaceResourceKey('project-1', {
      kind: 'workspace',
      workspacePath: 'D:/repo/worktree-b',
      path: 'src/main.rs',
      area: 'unstaged',
    });
    const pullRequest = gitFileComparisonWorkspaceResourceKey('project-1', {
      kind: 'github-pr',
      workspacePath: 'D:/repo/worktree-a',
      host: 'github.com',
      repository: 'acme/widgets',
      prNumber: 42,
      baseOid: '1111111111111111111111111111111111111111',
      headOid: '2222222222222222222222222222222222222222',
      path: 'src/main.rs',
    });

    expect(first).not.toBe(second);
    expect(pullRequest).toContain('github-pr:github.com:acme/widgets:42:1111111111111111111111111111111111111111:2222222222222222222222222222222222222222::src/main.rs');
  });

  it('isolates resource and open state by conversation scope', () => {
    const store = new ConversationWorkspaceStore();
    const first = createConversationWorkspaceScope({ projectId: 'project-1', taskId: 'task-1', taskUuid: 'task-uuid-1', runId: 'run-1' });
    const second = createConversationWorkspaceScope({ projectId: 'project-1', taskId: 'task-2', taskUuid: 'task-uuid-2', runId: 'run-1' });
    store.save(first, createInitialRightWorkspaceState());
    store.save(second, {
      ...createInitialRightWorkspaceState(),
      tabs: [{ ...agent('agent-b'), scopeKey: second.key }],
      activeTabKey: agent('agent-b').key,
    });
    store.openWorkspace(second, { explicit: true });

    expect(store.restore(first)).toMatchObject({ tabs: [] });
    expect(store.restore(second)).toMatchObject({ activeTabKey: agent('agent-b').key });
    expect(store.peekShellState(first).requestedOpen).toBe(false);
    expect(store.peekShellState(second).requestedOpen).toBe(true);

    store.closeWorkspace(second);
    expect(store.peekShellState(first).requestedOpen).toBe(false);
    expect(store.peekShellState(second).requestedOpen).toBe(false);
  });

  it('evicts the least recently used conversation workspace after 24 stateful scopes', () => {
    const store = new ConversationWorkspaceStore();
    const scopes = Array.from({ length: CONVERSATION_WORKSPACE_LRU_LIMIT + 1 }, (_, index) => (
      createConversationWorkspaceScope({
        projectId: 'project-1',
        taskId: `task-${index}`,
        taskUuid: `task-uuid-${index}`,
        runId: 'run-1',
      })
    ));
    for (const scope of scopes.slice(0, CONVERSATION_WORKSPACE_LRU_LIMIT)) {
      store.save(scope, createInitialRightWorkspaceState());
    }
    store.restore(scopes[0]);
    store.save(scopes.at(-1)!, createInitialRightWorkspaceState());

    expect(store.has(scopes[0])).toBe(true);
    expect(store.has(scopes[1])).toBe(false);
    expect(store.restore(scopes[1])).toEqual(createInitialRightWorkspaceState());
  });

  it('promotes draft tabs and their content locators when a conversation is created', () => {
    const store = new ConversationWorkspaceStore();
    const draft = createDraftConversationWorkspaceScope('project-1');
    const conversation = createConversationWorkspaceScope({
      projectId: 'project-1',
      taskId: 'task-1',
      taskUuid: 'task-uuid-1',
      runId: 'run-1',
    });
    const attachment = {
      id: 'attachment-1',
      name: 'preview.png',
      size: 128,
      mime: 'image/png',
      previewUrl: 'blob:preview',
      source: 'paste' as const,
    };
    const sameName = {
      ...attachment,
      id: 'attachment-2',
      previewUrl: 'blob:preview-2',
    };
    const draftAttachment: RightWorkspaceResource = {
      kind: 'draft-attachment',
      key: draftAttachmentWorkspaceResourceKey(draft.key, attachment.id),
      scopeKey: draft.key,
      projectId: draft.projectId,
      title: attachment.name,
      attention: false,
      attachment,
    };
    store.save(draft, {
      ...createInitialRightWorkspaceState(),
      tabs: [
        { ...agent('draft-agent'), scopeKey: draft.key },
        draftAttachment,
        createDraftAttachmentWorkspaceResource({
          scopeKey: draft.key,
          projectId: draft.projectId,
          attachment: sameName,
        }),
      ],
      activeTabKey: draftAttachment.key,
      toolKeys: [draftAttachment.key, draftAttachmentWorkspaceResourceKey(draft.key, sameName.id)],
    });
    store.openWorkspace(draft, { explicit: true });
    store.promoteDraft(draft, conversation);

    expect(store.has(draft)).toBe(false);
    const promoted = store.restore(conversation);
    expect(promoted.toolKeys).toEqual([attachment.id, sameName.id].map(id => draftAttachmentWorkspaceResourceKey(conversation.key, id)));
    expect(promoted.tabs.filter((tab) => tab.kind === 'draft-attachment')).toEqual([
      expect.objectContaining({
        key: draftAttachmentWorkspaceResourceKey(conversation.key, attachment.id),
        scopeKey: conversation.key,
        attachment: expect.objectContaining({ id: attachment.id, name: 'preview.png', previewUrl: 'blob:preview' }),
      }),
      expect.objectContaining({
        key: draftAttachmentWorkspaceResourceKey(conversation.key, sameName.id),
        scopeKey: conversation.key,
        attachment: expect.objectContaining({ id: sameName.id, name: 'preview.png', previewUrl: 'blob:preview-2' }),
      }),
    ]);
    expect(promoted.activeTabKey).toBe(draftAttachmentWorkspaceResourceKey(conversation.key, attachment.id));
    expect(promoted.tabs.some((tab) => tab.kind === 'conversation-asset')).toBe(false);
    expect(store.peekShellState(conversation).requestedOpen).toBe(true);
  });

  it('reuses an open draft preview when a sent message uses the same attachment id', () => {
    const store = new ConversationWorkspaceStore();
    const draft = createDraftConversationWorkspaceScope('project-1');
    const conversation = createConversationWorkspaceScope({
      projectId: 'project-1',
      taskId: 'task-1',
      taskUuid: 'task-uuid-1',
      runId: 'run-1',
    });
    const attempt = {
      projectId: 'project-1',
      taskId: 'task-1',
      taskUuid: 'task-uuid-1',
      runId: 'run-1',
      roundId: 'round-1',
      nodeId: 'node-1',
      attemptId: 'attempt-1',
      branchId: 'root',
    };
    const attachment = {
      id: 'attachment-1',
      name: 'image.png',
      size: 4,
      mime: 'image/png',
      previewUrl: 'blob:open-preview',
      source: 'paste' as const,
    };
    const other = { ...attachment, id: 'attachment-2', previewUrl: 'blob:other-preview' };
    store.save(draft, {
      tabs: [
        createDraftAttachmentWorkspaceResource({ scopeKey: draft.key, projectId: 'project-1', attachment }),
        createDraftAttachmentWorkspaceResource({ scopeKey: draft.key, projectId: 'project-1', attachment: other }),
      ],
      activeTabKey: draftAttachmentWorkspaceResourceKey(draft.key, attachment.id),
    });
    store.promoteDraft(draft, conversation);
    const aliasKey = sentAttachmentPreviewAliasKey({
      assetKind: 'input-attachment',
      locator: attempt,
      name: attachment.name,
    });

    expect(store.aliasDraftAttachmentPreview(conversation.key, attachment.id, aliasKey)).toBe(true);
    expect(store.aliasDraftAttachmentPreview(conversation.key, 'missing', aliasKey)).toBe(false);

    const reused = store.draftAttachmentForPreviewAlias(conversation.key, aliasKey);
    expect(reused?.attachment).toMatchObject({ id: attachment.id, previewUrl: 'blob:open-preview' });
    expect(reused?.kind).toBe('draft-attachment');
    expect(store.draftAttachmentForPreviewAlias(conversation.key, conversationAssetWorkspaceResourceKey(
      'message-attachment',
      { ...attempt, attemptId: 'attempt-2' },
      attachment.name,
      `user-inputs/${'a'.repeat(32)}/${attachment.name}`,
    ))).toBeNull();
    expect(store.restore(conversation).tabs.filter((tab) => tab.kind === 'draft-attachment')).toHaveLength(2);
  });

  it('keeps draft promotion isolated to the same project and idempotent after success', () => {
    const store = new ConversationWorkspaceStore();
    const draft = createDraftConversationWorkspaceScope('project-1');
    const conversation = createConversationWorkspaceScope({ projectId: 'project-1', taskId: 'task-1', taskUuid: 'task-uuid-1', runId: 'run-1' });
    const siblingConversation = createConversationWorkspaceScope({ projectId: 'project-1', taskId: 'task-2', taskUuid: 'task-uuid-2', runId: 'run-1' });
    const otherProjectConversation = createConversationWorkspaceScope({ projectId: 'project-2', taskId: 'task-1', taskUuid: 'task-uuid-1', runId: 'run-1' });
    store.save(draft, {
      tabs: [{ ...agent('draft-agent'), scopeKey: draft.key }],
      activeTabKey: agent('draft-agent').key,
    });
    store.save(siblingConversation, {
      tabs: [{ ...agent('sibling-agent'), scopeKey: siblingConversation.key }],
      activeTabKey: agent('sibling-agent').key,
    });
    store.openWorkspace(draft, { explicit: true });

    store.promoteDraft(draft, otherProjectConversation);
    expect(store.has(draft)).toBe(true);
    expect(store.has(otherProjectConversation)).toBe(false);

    store.promoteDraft(draft, conversation);
    store.promoteDraft(draft, conversation);
    expect(store.restore(conversation)).toMatchObject({
      tabs: [{ key: agent('draft-agent').key, scopeKey: conversation.key }],
      activeTabKey: agent('draft-agent').key,
    });
    expect(store.restore(siblingConversation)).toMatchObject({
      tabs: [{ key: agent('sibling-agent').key, scopeKey: siblingConversation.key }],
      activeTabKey: agent('sibling-agent').key,
    });
    expect(store.peekShellState(conversation).requestedOpen).toBe(true);
    expect(store.peekShellState(siblingConversation).requestedOpen).toBe(false);
  });

  it('keeps the open tabs when a conversation scope refines its identity', () => {
    // 回归：deep link 进入会话页时 task uuid 先未知、后由运行数据补齐，scope 键随之从
    // 占位键变为真实键。这是同一会话的身份细化，不是切换会话——已经打开的页签
    //（例如自动打开的铸造预览）不能跟着旧键一起消失。
    const store = new ConversationWorkspaceStore();
    const pending = createConversationWorkspaceScope({ projectId: 'project-1', taskId: 'task-1', runId: 'run-1' });
    const resolved = createConversationWorkspaceScope({ projectId: 'project-1', taskId: 'task-1', taskUuid: 'task-uuid-1', runId: 'run-1' });
    expect(pending.key).not.toBe(resolved.key);
    const preview: RightWorkspaceResource = {
      kind: 'forge-preview',
      taskUuid: 'task-uuid-1',
      key: 'forge-preview:project-1:task-1:task-uuid-1',
      scopeKey: pending.key,
      title: '铸造预览',
      attention: false,
      projectId: 'project-1',
      taskId: 'task-1',
    };
    const file: RightWorkspaceResource = {
      kind: 'file-browser',
      key: fileBrowserWorkspaceResourceKey('project-1', 'D:/repo'),
      scopeKey: pending.key,
      projectId: 'project-1',
      title: 'repo',
      attention: false,
      root: MAIN_WORKSPACE_TAB_ROOT,
      selectedFile: {
        key: 'file',
        scopeKey: pending.key,
        locator: { projectId: 'project-1', canonicalPath: 'D:/repo/README.md', relativePath: 'README.md', scope: 'workspace' },
        target: null,
        targetRevision: 0,
      },
    } as RightWorkspaceResource;
    store.save(pending, { tabs: [preview, file], activeTabKey: preview.key });
    store.openWorkspace(pending, { explicit: true });

    expect(store.carryOver(pending, resolved)).toBe(true);

    expect(store.has(pending)).toBe(false);
    expect(store.restore(resolved)).toEqual({
      tabs: [{ ...preview, scopeKey: resolved.key }, { ...file, scopeKey: resolved.key, selectedFile: { ...file.selectedFile, scopeKey: resolved.key } }],
      activeTabKey: preview.key,
    });
    expect(store.peekShellState(resolved).requestedOpen).toBe(true);
    // 身份再次变化（例如运行快照短暂不带 uuid）时同样带走，方向不限。
    expect(store.carryOver(resolved, pending)).toBe(true);
    expect(store.restore(pending).tabs.map((tab) => tab.scopeKey)).toEqual([pending.key, pending.key]);
  });

  it('carries tabs over only between scopes of the same conversation and never over the target', () => {
    const store = new ConversationWorkspaceStore();
    const pending = createConversationWorkspaceScope({ projectId: 'project-1', taskId: 'task-1', runId: 'run-1' });
    const sameConversation = createConversationWorkspaceScope({ projectId: 'project-1', taskId: 'task-1', taskUuid: 'task-uuid-1', runId: 'run-1' });
    const otherTask = createConversationWorkspaceScope({ projectId: 'project-1', taskId: 'task-2', taskUuid: 'task-uuid-2', runId: 'run-1' });
    const otherRun = createConversationWorkspaceScope({ projectId: 'project-1', taskId: 'task-1', taskUuid: 'task-uuid-1', runId: 'run-2' });
    const otherProject = createConversationWorkspaceScope({ projectId: 'project-2', taskId: 'task-1', taskUuid: 'task-uuid-1', runId: 'run-1' });
    const draft = createDraftConversationWorkspaceScope('project-1');
    store.save(pending, { tabs: [{ ...agent('pending-agent'), scopeKey: pending.key }], activeTabKey: agent('pending-agent').key });

    expect(store.carryOver(pending, pending)).toBe(false);
    expect(store.carryOver(pending, otherTask)).toBe(false);
    expect(store.carryOver(pending, otherRun)).toBe(false);
    expect(store.carryOver(pending, otherProject)).toBe(false);
    expect(store.carryOver(pending, draft)).toBe(false);
    expect(store.carryOver(draft, pending)).toBe(false);
    expect(store.has(pending)).toBe(true);
    for (const target of [otherTask, otherRun, otherProject]) expect(store.has(target)).toBe(false);

    // 目标 scope 已经有自己的内容时不覆盖。
    store.save(sameConversation, { tabs: [{ ...agent('resolved-agent'), scopeKey: sameConversation.key }], activeTabKey: agent('resolved-agent').key });
    expect(store.carryOver(pending, sameConversation)).toBe(false);
    expect(store.restore(sameConversation).tabs.map((tab) => tab.key)).toEqual([agent('resolved-agent').key]);
    expect(store.restore(pending).tabs.map((tab) => tab.key)).toEqual([agent('pending-agent').key]);

    // 源 scope 没有内容时无事发生。
    expect(store.carryOver(otherTask, otherRun)).toBe(false);
    expect(store.has(otherRun)).toBe(false);
  });
});

describe('right workspace pin and close family', () => {
  const file = (name: string) => ({
    kind: 'file' as const,
    key: fileWorkspaceResourceKey('project-1', `D:/repo/${name}`),
    scopeKey: 'conversation:project-1:task-1:run-1',
    projectId: 'project-1',
    workspacePath: null,
    title: name,
    attention: false,
    locator: { projectId: 'project-1', canonicalPath: `D:/repo/${name}`, relativePath: name, scope: 'workspace' as const },
    target: null,
    targetRevision: 0,
  });
  const tool = (key: string) => ({ kind: 'terminal' as const, key, scopeKey: 'conversation:project-1:task-1:run-1', title: key, attention: false });

  it('pins a tab explicitly and keeps the file-browser pin when another file is opened in it', () => {
    let state = rightWorkspaceReducer(createInitialRightWorkspaceState(), { type: 'open', resource: file('a.ts') });
    expect(state.tabs[0].pinned).toBeUndefined();
    state = rightWorkspaceReducer(state, { type: 'pin', key: state.tabs[0].key, pinned: true });
    expect(state.tabs[0].pinned).toBe(true);
    state = rightWorkspaceReducer(state, { type: 'open', resource: file('b.ts') });
    expect(state.tabs[0]).toMatchObject({ kind: 'file-browser', pinned: true, selectedFile: { title: 'b.ts' } });
    // Pinning twice is a no-op; unpinning clears the flag and a later file open drops it entirely.
    const pinned = state;
    expect(rightWorkspaceReducer(pinned, { type: 'pin', key: pinned.tabs[0].key, pinned: true })).toBe(pinned);
    state = rightWorkspaceReducer(pinned, { type: 'pin', key: pinned.tabs[0].key, pinned: false });
    expect(state.tabs[0].pinned).toBe(false);
    state = rightWorkspaceReducer(state, { type: 'open', resource: file('c.ts') });
    expect(state.tabs[0].pinned).toBeUndefined();
  });

  it('does not let pinning change which tab is active or reorder tabs', () => {
    let state = rightWorkspaceReducer(createInitialRightWorkspaceState(), { type: 'open', resource: tool('terminal') });
    state = rightWorkspaceReducer(state, { type: 'open', resource: file('a.ts') });
    const active = state.activeTabKey;
    const keys = state.tabs.map((tab) => tab.key);
    state = rightWorkspaceReducer(state, { type: 'pin', key: 'terminal', pinned: true });
    expect(state.activeTabKey).toBe(active);
    expect(state.tabs.map((tab) => tab.key)).toEqual(keys);
  });
});
