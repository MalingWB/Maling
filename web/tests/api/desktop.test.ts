import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { RuntimeResumeOfferVm } from '../../src/types';

const runtimeContinueOffer: RuntimeResumeOfferVm = {
  locator: {
    projectId: 'project-1', taskId: 'task-1', runId: 'run-1',
    roundId: 'round-1', nodeId: 'node-1', attemptId: 'attempt-1',
  },
  sourceIdentity: { taskUuid: 'task-uuid-1', runUuid: 'run-uuid-1' },
  kind: 'continueCurrentAttempt',
  boundary: { kind: 'runExecution', revision: 7 },
};

const openerMocks = vi.hoisted(() => ({
  openPath: vi.fn(() => Promise.resolve()),
  openUrl: vi.fn(() => Promise.resolve()),
}));
const dialogMocks = vi.hoisted(() => ({
  save: vi.fn<() => Promise<string | null>>(() => Promise.resolve(null)),
}));

const eventMocks = vi.hoisted(() => ({ listen: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => eventMocks);
vi.mock('../../src/api/shared', () => ({
  isTauriRuntime: () => true,
  invokeCommand: vi.fn(() => Promise.resolve({
    profiles: [],
    preferences: { wallpapers: { recentWallpapers: [] } },
  })),
  toRoundSelectionInput: vi.fn((selection) => selection),
}));
vi.mock('@tauri-apps/plugin-opener', () => openerMocks);
vi.mock('@tauri-apps/plugin-dialog', () => dialogMocks);

import { desktopApi } from '../../src/api/desktop';
import { invokeCommand } from '../../src/api/shared';

describe('desktopApi', () => {
  it('carries the reservation through edit confirmation and release, separate from user deletion', async () => {
    const locator = ['project', 'task', 'run', 'round', 'node', 'attempt', 'item'] as const;
    const target = {
      projectId: 'project', taskId: 'task', runId: 'run', roundId: 'round',
      nodeId: 'node', attemptId: 'attempt', itemId: 'item', outerNodeId: 'outer', outerAttemptId: 'outer-1',
    };
    await desktopApi.releaseConversationQueuedPromptEdit(...locator, 9, 'outer', 'outer-1');
    expect(invokeCommand).toHaveBeenCalledWith('release_conversation_queued_prompt_edit', { ...target, editRevision: 9 });
    await desktopApi.deleteConversationQueuedPrompt(...locator, { confirmEdit: 11 }, 'outer', 'outer-1');
    expect(invokeCommand).toHaveBeenCalledWith('delete_conversation_queued_prompt', { ...target, intent: { confirmEdit: 11 } });
    await desktopApi.deleteConversationQueuedPrompt(...locator, 'user', 'outer', 'outer-1');
    expect(invokeCommand).toHaveBeenCalledWith('delete_conversation_queued_prompt', { ...target, intent: 'user' });
  });

  describe('ACP maintenance', () => {
    const target = {
      projectId: 'project-a', taskId: 'task-1', taskUuid: 'uuid-1', runId: 'run-1',
      roundId: 'round-1', nodeId: 'dynamic', attemptId: 'inner-1',
      outerNodeId: 'outer', outerAttemptId: 'outer-1', branchId: 'root',
    };
    it('sends the complete turn owner and maintenance locator in one request', async () => {
      const input = { ...target, expected: { turnId: 't', operationId: 'o', revision: 19 } };
      await desktopApi.reenterAcpSession(input);
      expect(invokeCommand).toHaveBeenCalledWith('reenter_acp_session', { input });
    });
    it.each(['timeline', 'raw'] as const)('keeps %s inspection separate from explicit confirmation', async kind => {
      const input = { ...target, kind, requestId: 'operation' };
      await desktopApi.inspectAcpLogDamage(input);
      expect(invokeCommand).toHaveBeenCalledWith('inspect_acp_log_damage', { input });
      await desktopApi.cancelAcpLogInspection(input.requestId);
      expect(invokeCommand).toHaveBeenCalledWith('cancel_acp_log_inspection', { requestId: input.requestId });
      const confirmed = { ...target, kind, token: 'proof' };
      await desktopApi.repairAcpLogTail(confirmed);
      expect(invokeCommand).toHaveBeenCalledWith('repair_acp_log_tail', { input: confirmed });
    });
  });
  it('submits a failed-node rerun with its complete historical locator', async () => {
    const request = { projectId: 'project-1', taskId: 'task-1', runId: 'run-1', expectedRoundId: 'round-1', expectedNodeId: 'worker', expectedAttemptId: 'attempt-001' };
    await desktopApi.rerunFailedNode(request);
    expect(invokeCommand).toHaveBeenCalledWith('rerun_failed_node', request);
  });
  it('passes a controlled file source to metadata and reveal without sending a local absolute path', async () => {
    const source = { kind: 'git-file' as const, projectId: 'project-a', workspacePath: null, relativePath: 'src/a.ts' };
    await desktopApi.resolveRightWorkspaceFileTarget(source);
    await desktopApi.revealRightWorkspaceFile(source);
    expect(invokeCommand).toHaveBeenCalledWith('resolve_right_workspace_file_target', { source });
    expect(invokeCommand).toHaveBeenCalledWith('reveal_right_workspace_file', { source });
  });
  it('binds Forge confirmation to the reviewed revision, task instance and one prompt', async () => {
    await desktopApi.forgeConfirmGeneration('project-a', 'task-002', 'original', 4, 'prompt-5');
    expect(invokeCommand).toHaveBeenCalledWith('forge_confirm_generation', {
      projectId: 'project-a', taskId: 'task-002', taskUuid: 'original', revision: 4, promptId: 'prompt-5',
    });
  });
  it('sends reviewed decisions only on explicit confirmation and routes grants by saved template and project', async () => {
    const decisions = [{ candidateId: 'lint', stageId: 'check', action: 'external', purpose: 'Check', usage: 'required' }] as const;
    await desktopApi.forgeConfirmGeneration('atlas', 'task-1', 'instance', 9, 'prompt', [...decisions]);
    expect(invokeCommand).toHaveBeenLastCalledWith('forge_confirm_generation', {
      projectId: 'atlas', taskId: 'task-1', taskUuid: 'instance', revision: 9, promptId: 'prompt', decisions,
    });
    await desktopApi.forgeReviewDependencies('atlas', 'task-1', 'instance', 10, [...decisions]);
    expect(invokeCommand).toHaveBeenLastCalledWith('forge_review_dependencies', {
      projectId: 'atlas', taskId: 'task-1', taskUuid: 'instance', revision: 10, decisions,
    });
    const target = { templateId: 'tmpl', updatedAt: 'revision-A', workerId: 'check', dependencyId: 'lint' };
    const grant = { kind: 'cli' as const, args: ['--check'] };
    await desktopApi.pickWorkflowDependency('atlas', 'document');
    expect(invokeCommand).toHaveBeenLastCalledWith('pick_workflow_dependency', { projectId: 'atlas', kind: 'document' });
    await desktopApi.grantWorkflowDependency('atlas', target, grant);
    expect(invokeCommand).toHaveBeenLastCalledWith('grant_workflow_dependency', { projectId: 'atlas', target, grant });
    await desktopApi.revokeWorkflowDependency('atlas', target);
    expect(invokeCommand).toHaveBeenLastCalledWith('revoke_workflow_dependency', { projectId: 'atlas', target });
  });
  it('binds a pending draft save to the original forge task generation', async () => {
    const spec = { specVersion: '0.1', intent: 'fixture', workflows: [], sourceSkills: [], openQuestions: [] };
    await desktopApi.forgeSaveSpec('project-a', 'task-002', spec, 'old-forge-generation');
    expect(invokeCommand).toHaveBeenCalledWith('forge_save_spec', {
      projectId: 'project-a', taskId: 'task-002', spec, taskUuid: 'old-forge-generation',
    });
  });
  it('passes scoped option, group, task continuation and preview requests without coercing plan IDs', async () => {
    const scope = { workspaceId: 'ws-A', bindingGeneration: 3 };
    const options = { ...scope, projectId: 'remote-project', cursor: null };
    const query = { ...options, filter: 'queued' as const, search: 'GB-4', issueId: null };
    const unscheduled = { ...query, planId: null };
    const registrationId = 'reg-7';
    const more = { ...query, registrationId, issueId: 'issue-4', cursor: 'opaque/+==', planId: '-9007199254740993' };
    const locator = { ...scope, registrationId, runtimeId: 'current-runtime', remoteTaskId: 'task-2' };
    await desktopApi.getRemoteTaskOptions(options);
    await desktopApi.getRemoteTaskBoard(query);
    await desktopApi.getRemoteTaskBoard(unscheduled);
    await desktopApi.getRemoteTaskBoard(more);
    await desktopApi.previewRemoteQueuedTask(locator);
    expect(vi.mocked(invokeCommand).mock.calls).toStrictEqual([
      ['get_remote_task_options', { query: options }],
      ['get_remote_task_board', { query }],
      ['get_remote_task_board', { query: unscheduled }],
      ['get_remote_task_board', { query: more }],
      ['preview_remote_queued_task', { locator }],
    ]);
  });
  it('sends scoped auto-run choices independently of the machine limit and launch mode', async () => {
    const entry = { workspaceId: 'ws', remoteProjectId: 'cloud', enabled: true, projectId: 'local',
      baseBranch: 'release', direct: { agentType: 'example', permissionMode: 'ask' } };
    await desktopApi.getMulticaAutoExecuteSettings();
    await desktopApi.saveMulticaAutoExecuteProject(entry);
    await desktopApi.saveMulticaAutoExecuteConcurrency(3);
    expect(vi.mocked(invokeCommand).mock.calls).toStrictEqual([
      ['get_multica_auto_execute_settings'], ['save_multica_auto_execute_project', { entry }],
      ['save_multica_auto_execute_concurrency', { value: 3 }],
    ]);
  });
  it('passes only a scoped issue identity for an expanded workflow', async () => {
    const locator = { workspaceId: 'ws', bindingGeneration: 7, runtimeId: 'rt', registrationId: 'reg', issueId: 'e52a3e84-7358-452e-aad0-558ed04a4109' };
    await desktopApi.getRemoteIssueProgress(locator);
    expect(invokeCommand).toHaveBeenCalledExactlyOnceWith('get_remote_issue_progress', { locator });
  });
  it('forwards a terminal worker failure code without exposing raw diagnostics', async () => {
    const listener = vi.fn();
    eventMocks.listen.mockResolvedValueOnce(() => {});
    const close = await desktopApi.subscribeRemoteTaskUpdates!(listener);
    const receive = eventMocks.listen.mock.calls.at(-1)![1];
    receive({ payload: { origin: null, errorCode: 'delivery.file', diagnostics: 'private' } });
    expect(listener).toHaveBeenCalledExactlyOnceWith(null, undefined, 'delivery.file');
    close();
  });
  it('keeps edited input separate from the claim check and resolves delivery by local run', async () => {
    const locator = { workspaceId: 'ws', registrationId: 'reg', bindingGeneration: 2, runtimeId: 'rt', remoteTaskId: 'remote' };
    const input = { projectId: 'p', runMode: 'direct' as const, content: 'edited text' };
    const request = { locator, input, sourceContent: 'original' };
    const run = { projectId: 'p', taskId: 't', taskUuid: 'uuid', runId: 'r' };
    await desktopApi.startRemoteQueuedTask(request);
    await desktopApi.getLocalDeliveryState(run);
    await desktopApi.continueRemoteTask(run);
    await desktopApi.abandonRemoteTask(run);
    const delivery = { locator, revision: 3 };
    await desktopApi.acknowledgeLocalDelivery(delivery);
    expect(vi.mocked(invokeCommand).mock.calls).toStrictEqual([
      ['start_remote_queued_task', { request }], ['get_local_delivery_state', { run }],
      ['continue_remote_task', { run }], ['abandon_remote_task', { run }],
      ['acknowledge_local_delivery', { request: delivery }],
    ]);
  });
  it('reads execution and history separately and binds local removal to its original locator', async () => {
    const workspaceId = 'ws-A', bindingGeneration = 3;
    await desktopApi.getRemoteExecutionSummary(workspaceId);
    await desktopApi.getRemoteExecutionHistory(workspaceId);
    const locator = { projectId: 'p', taskId: 't', runId: 'r' };
    await desktopApi.removeRemoteCompletedTask('t', workspaceId, bindingGeneration, locator, 'page');
    expect(vi.mocked(invokeCommand).mock.calls).toEqual([
      ['get_remote_execution_summary', { workspaceId }],
      ['get_remote_execution_history', { workspaceId }],
      ['remove_remote_completed_task', { remoteTaskId: 't', workspaceId, bindingGeneration, locator, origin: 'page' }],
    ]);
  });
  it('requires the confirmed task generation at the delete IPC boundary', async () => {
    await desktopApi.deleteConversationTask('project-a', 'task-001', 'uuid-a');
    expect(invokeCommand).toHaveBeenCalledWith('delete_conversation_task', {
      projectId: 'project-a', taskId: 'task-001', taskUuid: 'uuid-a',
    });
  });
  it('reads only the selected conversation summary with its canonical identity', async () => {
    await desktopApi.getConversationTaskSummary('project-a', 'task-001', 'uuid-a');
    expect(invokeCommand).toHaveBeenCalledWith('get_conversation_task_summary', {
      projectId: 'project-a', taskId: 'task-001', taskUuid: 'uuid-a',
    });
  });
  beforeEach(() => {
    vi.mocked(invokeCommand).mockClear();
    openerMocks.openUrl.mockClear();
    dialogMocks.save.mockReset();
    dialogMocks.save.mockResolvedValue(null);
  });

  it('opens Markdown web targets with the desktop URL opener', async () => {
    await desktopApi.openExternalUrl('https://github.com/diodeme/Gold-Band/stargazers');

    expect(openerMocks.openUrl).toHaveBeenCalledWith('https://github.com/diodeme/Gold-Band/stargazers');
  });

  it('reads global Skills without invoking the aggregate or project scan', async () => {
    const snapshot: Awaited<ReturnType<typeof desktopApi.listGlobalSkills>> = [];
    vi.mocked(invokeCommand).mockResolvedValueOnce(snapshot);
    expect(await desktopApi.listGlobalSkills()).toBe(snapshot);
    expect(invokeCommand).toHaveBeenCalledExactlyOnceWith('list_global_skills');
  });

  it('forwards deleteProfile directly to the Tauri command path', async () => {
    await desktopApi.deleteProfile('pf-missing', true);

    expect(invokeCommand).toHaveBeenCalledWith('delete_profile', { id: 'pf-missing', force: true });
  });

  it('forwards profile creation without a scope selector', async () => {
    const input = { name: 'Custom role', summary: 'Reusable role', content: 'body' };

    await desktopApi.createProfile(input);

    expect(invokeCommand).toHaveBeenCalledWith('create_profile', { input });
  });

  it('forwards profile folder imports through the typed command contract', async () => {
    await desktopApi.importProfilesFromFolder('D:/roles', true);

    expect(invokeCommand).toHaveBeenCalledWith('import_profiles_from_folder', {
      input: { folderPath: 'D:/roles', dynamicTemplate: true },
    });
  });

  it('forwards recent workspace removal to the Tauri command path', async () => {
    vi.mocked(invokeCommand).mockResolvedValueOnce({
      preferences: {
        wallpapers: { recentWallpapers: [] },
      },
    });

    await desktopApi.removeRecentWorkspace('D:/Projects/code/ai/Gold-Band');

    expect(invokeCommand).toHaveBeenCalledWith('remove_recent_workspace', {
      workspace: 'D:/Projects/code/ai/Gold-Band',
    });
  });

  it('loads task authoring from the requested conversation workspace', async () => {
    await desktopApi.getWorkflow('task-1', 'project-1');

    expect(invokeCommand).toHaveBeenCalledWith('get_workflow', {
      projectId: 'project-1',
      taskId: 'task-1',
    });
  });

  it('normalizes updater override URL before invoking Tauri', async () => {
    await desktopApi.saveUpdaterSettings('  https://example.com/feed.json  ');

    expect(invokeCommand).toHaveBeenCalledWith('save_updater_settings', {
      overrideUrl: 'https://example.com/feed.json',
    });
  });

  it('passes active session locator to Tauri stop command', async () => {
    await desktopApi.stopActiveSession('project-1', 'task-1', 'run-1', 'round-1', 'node-1', 'attempt-1', null, null, null);

    expect(invokeCommand).toHaveBeenCalledWith('stop_active_session', {
      projectId: 'project-1',
      taskId: 'task-1',
      runId: 'run-1',
      roundId: 'round-1',
      nodeId: 'node-1',
      attemptId: 'attempt-1',
      outerNodeId: null,
      outerAttemptId: null,
    });
  });

  it('passes the complete canonical locator to the current-node retry command', async () => {
    await desktopApi.retryCurrentNode({
      projectId: 'project-1',
      taskId: 'task-1',
      runId: 'run-1',
      expectedRoundId: 'round-1',
      expectedNodeId: 'node-1',
      expectedAttemptId: 'attempt-1',
    });

    expect(invokeCommand).toHaveBeenCalledWith('retry_current_node', {
      projectId: 'project-1',
      taskId: 'task-1',
      runId: 'run-1',
      expectedRoundId: 'round-1',
      expectedNodeId: 'node-1',
      expectedAttemptId: 'attempt-1',
    });
  });

  it('forwards the visible input and attachments with one runtime continue command', async () => {
    const resumeOffer: RuntimeResumeOfferVm = {
      ...runtimeContinueOffer,
      locator: {
        ...runtimeContinueOffer.locator,
        outerNodeId: 'outer-node-1', outerAttemptId: 'outer-attempt-1',
      },
      boundary: { kind: 'dynamicLeaf', revision: 11 },
    };
    const input = {
      displayText: '请继续并补充测试',
      quotes: [{ id: 'quote-1', sourceMessageKey: 'answer-1', text: '原始回答' }],
    };

    await desktopApi.continueConversationRuntime(
      'project-1',
      'task-1',
      'run-1',
      'round-1',
      'node-1',
      'attempt-1',
      resumeOffer,
      'outer-node-1',
      'outer-attempt-1',
      input,
      'prompt-1',
      ['C:/attachments/example.png'],
    );

    expect(invokeCommand).toHaveBeenCalledWith('continue_conversation_runtime', {
      projectId: 'project-1',
      taskId: 'task-1',
      runId: 'run-1',
      roundId: 'round-1',
      nodeId: 'node-1',
      attemptId: 'attempt-1',
      resumeOffer,
      outerNodeId: 'outer-node-1',
      outerAttemptId: 'outer-attempt-1',
      input,
      promptId: 'prompt-1',
      attachmentPaths: ['C:/attachments/example.png'],
    });
  });

  it('sends the local conversation input without additional task metadata', async () => {
    const input = { projectId: 'project-1', attachmentPaths: ['C:/local/same.zip'] } as Parameters<typeof desktopApi.createConversationRun>[0];
    await desktopApi.createConversationRun(input);
    expect(vi.mocked(invokeCommand).mock.calls).toEqual([
      ['create_conversation_run', { input }],
    ]);
  });

  it('preserves the project-scoped runtime admission command contracts', async () => {
    const createInput = { projectId: 'project-1' } as Parameters<typeof desktopApi.createConversationRun>[0];
    const promptInput = { displayText: '继续', quotes: [] };
    const recoveryOffer: RuntimeResumeOfferVm = {
      ...runtimeContinueOffer, kind: 'recoverCompletedAttempt',
    };

    await desktopApi.validateConversationCreate(createInput);
    await desktopApi.createConversationRun(createInput);
    await desktopApi.rerunConversationTask('project-1', 'task-1');
    await desktopApi.continueRun('project-1', 'task-1', 'run-1', runtimeContinueOffer);
    await desktopApi.recoverConversationRuntime(
      'project-1',
      'task-1',
      'run-1',
      'round-1',
      'node-1',
      'attempt-1',
      recoveryOffer,
    );
    await desktopApi.submitConversationPrompt(
      'project-1',
      'task-1',
      'run-1',
      'round-1',
      'node-1',
      'attempt-1',
      promptInput,
      'prompt-1',
      null,
      'outer-node-1',
      'outer-attempt-1',
      ['D:/attachments/context.md'],
    );

    expect(vi.mocked(invokeCommand).mock.calls.slice(-6)).toEqual([
      ['validate_conversation_create', { input: createInput }],
      ['create_conversation_run', { input: createInput }],
      ['rerun_conversation_task', { projectId: 'project-1', taskId: 'task-1' }],
      ['continue_run', { projectId: 'project-1', taskId: 'task-1', runId: 'run-1', resumeOffer: runtimeContinueOffer }],
      ['recover_conversation_runtime', {
        projectId: 'project-1',
        taskId: 'task-1',
        runId: 'run-1',
        roundId: 'round-1',
        nodeId: 'node-1',
        attemptId: 'attempt-1',
        resumeOffer: recoveryOffer,
      }],
      ['submit_conversation_prompt', {
        projectId: 'project-1',
        taskId: 'task-1',
        runId: 'run-1',
        roundId: 'round-1',
        nodeId: 'node-1',
        attemptId: 'attempt-1',
        input: promptInput,
        promptId: 'prompt-1',
        outerNodeId: 'outer-node-1',
        outerAttemptId: 'outer-attempt-1',
        attachmentPaths: ['D:/attachments/context.md'],
      }],
    ]);
  });

  it('routes ordinary run stop to the Tauri pause command', async () => {
    await desktopApi.pauseRun('task-1', 'run-1', 'project-1');

    expect(invokeCommand).toHaveBeenCalledWith('pause_run', {
      taskId: 'task-1',
      runId: 'run-1',
      projectId: 'project-1',
    });
  });

  it('requests global generation history by default and forwards explicit scope and cursor', async () => {
    await desktopApi.getGenerationHistoryPage({});
    expect(invokeCommand).toHaveBeenLastCalledWith('get_generation_history_page', {});
    const query = { projectId: 'atlas', origin: 'forge-trial' as const, query: 'release', cursor: 'older', limit: 20 };
    await desktopApi.getGenerationHistoryPage(query);
    expect(invokeCommand).toHaveBeenLastCalledWith('get_generation_history_page', query);
  });

  it('forwards conversation search to the desktop command contract', async () => {
    await desktopApi.searchConversationTasks('hello', 20);

    expect(invokeCommand).toHaveBeenCalledWith('search_conversation_tasks', {
      query: 'hello',
      limit: 20,
    });
  });

  it('forwards frontend fatal diagnostics through the bounded Tauri command contract', async () => {
    const input = {
      kind: 'react-uncaught' as const,
      message: 'render failed',
      stack: 'at ConversationPage',
      pathname: '/conversation/task-001',
    };

    await desktopApi.reportFrontendError(input);

    expect(invokeCommand).toHaveBeenCalledWith('report_frontend_error', { input });
  });

  it('copies a path-backed image through the native clipboard command', async () => {
    const input = {
      source: { kind: 'path' as const, path: 'D:/images/shot.png' },
      fileName: 'shot.png',
      mime: 'image/png',
    };

    await desktopApi.copyImageToClipboard(input);

    expect(invokeCommand).toHaveBeenCalledWith('copy_image_to_clipboard', {
      source: input.source,
    });
  });

  it('saves through the system dialog and treats cancellation as a normal result', async () => {
    const input = {
      source: { kind: 'bytes' as const, dataBase64: 'AQID' },
      fileName: 'pasted.png',
      mime: 'image/png',
    };
    dialogMocks.save.mockResolvedValueOnce('D:/exports/pasted.png');

    await expect(desktopApi.saveImageAs(input)).resolves.toBe(true);
    expect(dialogMocks.save).toHaveBeenCalledWith({
      defaultPath: 'pasted.png',
      filters: [{ name: 'Image', extensions: ['png'] }],
    });
    expect(invokeCommand).toHaveBeenCalledWith('save_image_as', {
      input: { source: input.source, destinationPath: 'D:/exports/pasted.png' },
    });

    vi.mocked(invokeCommand).mockClear();
    await expect(desktopApi.saveImageAs(input)).resolves.toBe(false);
    expect(invokeCommand).not.toHaveBeenCalled();
  });

  it('reads and exports a delivery file by its delivery locator, after the save dialog names the destination', async () => {
    const request = {
      locator: { workspaceId: 'ws', bindingGeneration: 2, runtimeId: 'rt', registrationId: 'reg', remoteTaskId: 'remote' },
      revision: 4, field: 'report',
    };
    await desktopApi.readLocalDeliveryFile(request);
    await desktopApi.exportLocalDeliveryFile({ ...request, destination: 'D:/exports/report.md' });
    expect(vi.mocked(invokeCommand).mock.calls).toStrictEqual([
      ['read_local_delivery_file', { request }],
      ['export_local_delivery_file', { request: { ...request, destination: 'D:/exports/report.md' } }],
    ]);

    dialogMocks.save.mockResolvedValueOnce('D:/exports/evidence.png');
    await expect(desktopApi.pickSaveDestination('evidence.png')).resolves.toBe('D:/exports/evidence.png');
    expect(dialogMocks.save).toHaveBeenCalledWith({ defaultPath: 'evidence.png' });
    // A cancelled dialog names no destination and invokes nothing.
    vi.mocked(invokeCommand).mockClear();
    await expect(desktopApi.pickSaveDestination('evidence.png')).resolves.toBeNull();
    expect(invokeCommand).not.toHaveBeenCalled();
  });

  it('acknowledges the exact Direct terminal event through a scoped command input', async () => {
    await desktopApi.acknowledgeConversationTerminalResult('project-1', 'task-1', 'event-1');

    expect(invokeCommand).toHaveBeenCalledWith('acknowledge_conversation_terminal_result', {
      input: {
        projectId: 'project-1',
        taskId: 'task-1',
        eventId: 'event-1',
      },
    });
  });

  it('marks a Direct conversation unread through a scoped command input', async () => {
    await desktopApi.markConversationTaskUnread('project-1', 'task-1', 'uuid-1');

    expect(invokeCommand).toHaveBeenCalledWith('mark_conversation_task_unread', {
      input: {
        projectId: 'project-1',
        taskId: 'task-1',
        taskUuid: 'uuid-1',
      },
    });
  });

  it('loads workspace options without requesting the full conversation sidebar', async () => {
    await desktopApi.getConversationWorkspaces();

    expect(invokeCommand).toHaveBeenCalledWith('get_conversation_workspaces');
  });

  it('loads the conversation sidebar through bounded progressive commands', async () => {
    await desktopApi.getConversationSidebarBootstrap();
    expect(invokeCommand).toHaveBeenCalledWith('get_conversation_sidebar_bootstrap');

    await desktopApi.getConversationTaskPage('project-1', 'task-24', 24);
    expect(invokeCommand).toHaveBeenCalledWith('get_conversation_task_page', {
      projectId: 'project-1',
      cursor: 'task-24',
      limit: 24,
    });

    await desktopApi.getConversationPinnedTaskPage('pin-24', 24);
    expect(invokeCommand).toHaveBeenCalledWith('get_conversation_pinned_task_page', {
      cursor: 'pin-24',
      limit: 24,
    });

    await desktopApi.getConversationRecentTaskPage('recent-10', 10);
    expect(invokeCommand).toHaveBeenCalledWith('get_conversation_recent_task_page', {
      cursor: 'recent-10',
      limit: 10,
    });

    await desktopApi.getConversationRunSummaryPage('project-1', 'task-1', 'run-20', 20);
    expect(invokeCommand).toHaveBeenCalledWith('get_conversation_run_summary_page', {
      projectId: 'project-1',
      taskId: 'task-1',
      cursor: 'run-20',
      limit: 20,
    });
  });

  it('exposes branch picker reads and mutations through the desktop runtime contract', async () => {
    await desktopApi.getGitBranchPickerSnapshot('project-1', 'D:/repo');
    expect(invokeCommand).toHaveBeenCalledWith('get_git_branch_picker_snapshot', {
      projectId: 'project-1',
      workspacePath: 'D:/repo',
    });

    const input = { kind: 'switch' as const, name: 'feature/test', expectedRevision: 'revision-1' };
    await desktopApi.changeGitBranch('project-1', 'D:/repo', input);
    expect(invokeCommand).toHaveBeenCalledWith('change_git_branch', {
      projectId: 'project-1',
      workspacePath: 'D:/repo',
      input,
    });
  });

  it('forwards scheduled occurrence diagnostics commands', async () => {
    await desktopApi.getScheduledTaskDiagnostics('project-1', 'scheduled-1');
    expect(invokeCommand).toHaveBeenCalledWith('get_scheduled_task_diagnostics', {
      projectId: 'project-1',
      scheduledTaskId: 'scheduled-1',
    });

    await desktopApi.runScheduledTaskNow('project-1', 'scheduled-1');
    expect(invokeCommand).toHaveBeenCalledWith('run_scheduled_task_now', {
      projectId: 'project-1',
      scheduledTaskId: 'scheduled-1',
    });
  });

  it('queries a captured turn change set with the complete branch locator', async () => {
    const locator = {
      projectId: 'project-1', taskId: 'task-1', runId: 'run-1', roundId: 'round-1',
      nodeId: 'node-1', attemptId: 'attempt-1', outerNodeId: 'dynamic-1',
      outerAttemptId: 'dynamic-attempt-1', branchId: 'agent-1',
    };

    await desktopApi.getTurnFileChangeSet(locator, 'change-set-1');

    expect(invokeCommand).toHaveBeenCalledWith('get_turn_file_change_set', {
      ...locator,
      changeSetId: 'change-set-1',
    });
  });

  it('queries a historical comparison by change-set and change identity', async () => {
    const locator = {
      projectId: 'project-1', taskId: 'task-1', runId: 'run-1', roundId: 'round-1',
      nodeId: 'node-1', attemptId: 'attempt-1', branchId: 'root',
    };

    await desktopApi.getFileComparison(locator, 'change-set-1', 'change-1');

    expect(invokeCommand).toHaveBeenCalledWith('get_file_comparison', {
      ...locator,
      changeSetId: 'change-set-1',
      changeId: 'change-1',
    });
  });
});
