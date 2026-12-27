import { describe, expect, it, vi } from 'vitest';
import { createDemoApi } from '../../marketing/demo/api';
import { demoPageFromHash } from '../../marketing/demo/routes';
import { demoSidebar } from '../../marketing/demo/fixtures';
import { browserApi } from '../src/api/browser';
import type { LocalDeliveryDraftVm, LocalDeliveryReviewRequest, LocalPendingCategory, LocalPendingQuery, RecordLocalManualCheckRequest, SaveLocalDeliveryRequest } from '../src/types';

describe('demo management read contracts', () => {
  it('routes management pages and schedule creation without a server rewrite', () => {
    for (const kind of ['remote-tasks', 'scheduled-tasks', 'scheduled-task-create']) expect(demoPageFromHash(`#${kind}`)).toEqual({ kind });
    expect(demoPageFromHash('#scheduled-task-detail?id=demo-weekly')).toEqual({ kind: 'scheduled-task-detail', projectId: 'default', scheduledTaskId: 'demo-weekly' });
  });
  it('provides isolated schedule definitions, accepted Run history and valid conversation links', async () => {
    const api = createDemoApi();
    const tasks = await api.listScheduledTasks(null);
    expect(tasks.map((item) => item.mode)).toEqual(['direct', 'workflow']);
    for (const task of tasks) {
      expect(await api.getScheduledTask('default', task.id)).toMatchObject({ schedule: task.schedule, runMode: task.mode });
      const page = await api.listScheduledExecutionHistory('default', task.id);
      expect(page.items.length).toBeGreaterThan(0);
      for (const history of page.items) expect(await api.getConversationRun('default', history.taskId, history.runId)).toBeTruthy();
      expect(await api.getScheduledTaskDiagnostics('default', task.id)).toMatchObject({ runCount: 2 });
    }
    tasks[0].title = 'changed';
    expect((await api.listScheduledTasks(null))[0].title).not.toBe('changed');
    await expect(api.getScheduledTask('other', tasks[0].id)).rejects.toMatchObject({ code: 'demo.resource-not-found' });
  });
  const scope = { workspaceId: 'demo-team', bindingGeneration: 0 };
  const query = { ...scope, projectId: null, filter: 'all' as const, search: '', cursor: null, issueId: null };

  it('pages groups separately from tasks and links completed rows to real demo sessions', async () => {
    const api = createDemoApi();
    await expect(api.requestMulticaWorkspaceSync()).resolves.toBeUndefined();
    const { groups, registrationId, runtimeId, nextCursor } = await api.getRemoteTaskBoard(query);
    expect(groups.map(g => g.issueKey)).toEqual(['GB-201', 'GB-202']);
    const [refund] = groups;
    expect(refund.tasks.map(task => task.status)).toEqual(['queued', 'queued']);
    for (const field of ['goal', 'materials', 'outputFields', 'handoff']) expect(refund.tasks[0]).not.toHaveProperty(field);
    const locator = { ...scope, registrationId, runtimeId, remoteTaskId: refund.tasks[0].remoteTaskId };
    const preview = await api.previewRemoteQueuedTask(locator);
    expect(preview).toMatchObject({
      ...locator, goal: expect.any(String), materials: expect.arrayContaining([expect.any(String)]),
      outputFields: expect.arrayContaining([expect.objectContaining({ key: 'field-1', kind: 'text', required: true })]),
      handoff: expect.any(String), content: expect.any(String), execution: 'gateway',
    });
    await expect(api.previewRemoteQueuedTask({ ...locator, registrationId: 'retired' })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    await expect(api.startRemoteQueuedTask({
      locator, sourceContent: preview.content, input: { projectId: 'default', runMode: 'direct', content: preview.content },
    })).rejects.toEqual({ code: 'multica.node-delivery-unavailable', params: {} });
    // One task stands in for an input this device cannot take; nothing is executed either way.
    await expect(api.startRemoteQueuedTask({
      locator: { ...locator, remoteTaskId: refund.tasks[1].remoteTaskId }, sourceContent: preview.content,
      input: { projectId: 'default', runMode: 'direct', content: preview.content },
    })).rejects.toEqual({ code: 'multica.inputs-unavailable', params: { reason: 'too_large' } });
    const moreTasks = await api.getRemoteTaskBoard({ ...query, registrationId, cursor: refund.nextCursor, issueId: refund.issueId });
    expect(moreTasks.groups.map(g => [g.issueId, g.tasks.map(t => t.status)])).toEqual([[refund.issueId, ['failed']]]);
    const moreGroups = await api.getRemoteTaskBoard({ ...query, registrationId, cursor: nextCursor });
    expect(moreGroups.groups.map(g => g.issueKey)).toEqual(['GB-203', 'GB-204']);
    expect(moreGroups.nextCursor).toBeNull();
    const [live] = (await api.getRemoteExecutionSummary(scope.workspaceId)).tasks;
    expect(groups[1].tasks).toContainEqual(expect.objectContaining({ remoteTaskId: live.id, status: 'running' }));
    const [row] = (await api.getRemoteExecutionHistory(scope.workspaceId)).tasks;
    expect(moreGroups.groups[0].tasks).toContainEqual(expect.objectContaining({ remoteTaskId: row.id, status: 'completed' }));
    const sidebar = demoSidebar((await api.getAppBootstrap()).preferences.language);
    const local = sidebar.tasksByWorkspace[row.projectId!].find(task => task.taskId === row.localTaskId)!;
    const run = await api.getConversationRun(row.projectId!, row.localTaskId!, row.runId!);
    expect(row.title).toBe(local.title);
    expect(row.status).toBe(run.runStatus);
  });

  it('filters tasks before grouping, preserving signed plan IDs and unscheduled projects', async () => {
    const api = createDemoApi();
    const { items } = await api.getRemoteTaskOptions({ ...scope, cursor: null, projectId: null });
    const [orders, platform] = items;
    const plans = (projectId: string) => api.getRemoteTaskOptions({ ...scope, cursor: null, projectId });
    const [release] = (await plans(orders.id)).items;
    expect(release.id).toBe('9007199254740993');
    expect((await plans(platform.id)).items[0].id).toBe('-7');
    const scheduled = await api.getRemoteTaskBoard({ ...query, projectId: orders.id, planId: release.id, search: 'gb-201', filter: 'finished' });
    expect(scheduled.groups.map(g => g.tasks.map(t => t.status))).toEqual([['failed']]);
    const unscheduled = await api.getRemoteTaskBoard({ ...query, projectId: orders.id, planId: null, filter: 'queued' });
    expect(unscheduled.groups.map(g => [g.issueKey, g.planName, g.tasks.map(t => t.status)])).toEqual([['GB-202', null, ['queued']]]);
    const active = await api.getRemoteTaskBoard({ ...query, filter: 'running' });
    expect(active.groups.flatMap(g => g.tasks.map(t => t.status))).toEqual(['running', 'waiting_local_directory']);
  });
  it('serves isolated local pending categories and rejects out-of-scope requests or mismatched cursors', async () => {
    const api = createDemoApi();
    const query: LocalPendingQuery = { workspaceId: 'demo-team', bindingGeneration: 0, category: 'verify', cursor: null };
    await expect(api.listLocalPendingSubmissions({ ...query, category: 'draft' })).resolves.toMatchObject({ category: 'draft', items: [], nextCursor: null });
    const verify = await api.listLocalPendingSubmissions(query);
    expect(verify).toMatchObject({
      workspaceId: 'demo-team', bindingGeneration: 0, runtimeId: 'demo-runtime', registrationId: 'demo-registration', category: 'verify',
    });
    expect(verify.nextCursor).toEqual(expect.any(String));
    expect(verify.items).toEqual([
      expect.objectContaining({
        kind: 'submission', remoteTaskId: 'demo-statement', revision: 2, state: 'unknown', step: 'upload', field: 'report', resubmittable: false,
      }),
    ]);
    expect(verify.items[0]).not.toHaveProperty('operationId');
    const more = await api.listLocalPendingSubmissions({
      ...query, cursor: verify.nextCursor, registrationId: verify.registrationId,
    });
    expect(more.items).toEqual([
      expect.objectContaining({
        kind: 'submission', remoteTaskId: 'demo-reconciliation', revision: 2, state: 'unknown', step: 'upload', field: 'report', resubmittable: false,
        // A released execution: the sheet explains it instead of warning about a duplicate.
        detail: { code: 'delivery.released' },
      }),
    ]);
    expect(more.nextCursor).toBeNull();
    const revise = await api.listLocalPendingSubmissions({ ...query, category: 'revise' });
    expect(revise.items).toEqual([
      expect.objectContaining({
        kind: 'submission', remoteTaskId: 'demo-classify', revision: 2, state: 'failed', step: 'upload', field: 'report', resubmittable: true,
        detail: { code: 'delivery.upload_rejected', field: 'report' },
      }),
    ]);
    expect(revise.nextCursor).toBeNull();
    await expect(api.listLocalPendingSubmissions({ ...query, workspaceId: 'other' })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    await expect(api.listLocalPendingSubmissions({ ...query, bindingGeneration: 1 })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    await expect(api.listLocalPendingSubmissions({ ...query, category: 'bogus' as LocalPendingCategory })).rejects.toMatchObject({ code: 'demo.invalid-query' });
    // There is no continue category any more.
    await expect(api.listLocalPendingSubmissions({ ...query, category: 'continue' as LocalPendingCategory })).rejects.toMatchObject({ code: 'demo.invalid-query' });
    await expect(api.listLocalPendingSubmissions({ ...query, cursor: 'bad' })).rejects.toMatchObject({ code: 'demo.invalid-cursor' });
    await expect(api.listLocalPendingSubmissions({ ...query, cursor: 'demo-pending-v1:revise:1' })).rejects.toMatchObject({ code: 'demo.invalid-cursor' });
    await expect(api.listLocalPendingSubmissions({ ...query, cursor: 'demo-pending-v1:continue:1' })).rejects.toMatchObject({ code: 'demo.invalid-cursor' });
    await expect(api.listLocalPendingSubmissions({ ...query, cursor: verify.nextCursor, registrationId: 'stale' }))
      .rejects.toMatchObject({ code: 'demo.resource-not-found' });
    const manualCheckRequest: RecordLocalManualCheckRequest = {
      locator: {
        workspaceId: 'demo-team', bindingGeneration: 0, runtimeId: 'demo-runtime',
        registrationId: 'demo-registration', remoteTaskId: 'demo-statement',
      },
      revision: 2, note: 'Handled manually',
    };
    await expect(api.recordLocalManualCheck(manualCheckRequest))
      .rejects.toEqual({ code: 'delivery.authority_unavailable', params: {} });
    for (const override of [
      { workspaceId: 'other' }, { bindingGeneration: 1 }, { runtimeId: 'retired-runtime' }, { registrationId: 'retired-registration' },
    ]) {
      await expect(api.recordLocalManualCheck({
        ...manualCheckRequest, locator: { ...manualCheckRequest.locator, ...override },
      })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    }
  });
  it('serves read-only drafts for listed rows and rejects writes after validating the locator', async () => {
    const api = createDemoApi();
    const unavailable = { code: 'delivery.authority_unavailable', params: {} };
    const locator = {
      workspaceId: 'demo-team', bindingGeneration: 0, runtimeId: 'demo-runtime',
      registrationId: 'demo-registration', remoteTaskId: 'demo-statement',
    };
    const request: LocalDeliveryReviewRequest = { locator, revision: 2 };
    const statement: LocalDeliveryDraftVm = await api.reviewLocalDelivery(request);
    expect(statement).toMatchObject({
      remoteTaskId: 'demo-statement', revision: 2, conclusion: 'fail', missingResult: false, confirmed: false, writable: false, resubmittable: false,
      submission: { state: 'unknown', step: 'upload', field: 'report', detail: { code: 'delivery.upload_unknown', field: 'report' } },
      reason: expect.any(String), note: expect.any(String), bugIds: [], bugIdCount: 0,
    });
    expect(statement.fields.map((field) => field.kind)).toEqual(expect.arrayContaining(['text', 'number', 'file']));
    expect(statement.fields).toContainEqual(expect.objectContaining({
      key: 'report', kind: 'file', current: 'statement-summary.html', frozen: true,
    }));
    expect(statement.attachments).toEqual([expect.objectContaining({ field: 'report', name: expect.any(String), bytes: expect.any(Number), independent: false })]);
    expect(statement.defects.length).toBeGreaterThan(0);
    // The row stopped after one of its proposals was created, so the sheet can warn about a duplicate.
    expect(statement.created).toEqual([expect.objectContaining({ kind: 'defect', ordinal: 0 })]);
    const reconciliation = await api.reviewLocalDelivery({ ...request, locator: { ...locator, remoteTaskId: 'demo-reconciliation' } });
    expect(reconciliation).toMatchObject({ remoteTaskId: 'demo-reconciliation', conclusion: 'pass', writable: false, resubmittable: false,
      submission: { state: 'unknown', detail: { code: 'delivery.released' } } });
    expect(reconciliation.reason).toBeUndefined();
    expect(reconciliation.defects).toEqual([]);
    expect(reconciliation.created).toEqual([]);
    const classify = await api.reviewLocalDelivery({ ...request, locator: { ...locator, remoteTaskId: 'demo-classify' } });
    expect(classify).toMatchObject({ remoteTaskId: 'demo-classify', conclusion: 'fail', writable: true, resubmittable: true, submission: { state: 'failed' } });

    const conflict = { code: 'delivery.conflict', params: {} };
    await expect(api.reviewLocalDelivery({ ...request, locator: { ...locator, remoteTaskId: 'unknown-task' } })).rejects.toEqual(conflict);
    await expect(api.reviewLocalDelivery({ ...request, revision: 3 })).rejects.toEqual(conflict);
    for (const override of [
      { workspaceId: 'other' }, { bindingGeneration: 1 }, { runtimeId: 'retired-runtime' }, { registrationId: 'retired-registration' },
    ]) {
      await expect(api.reviewLocalDelivery({ ...request, locator: { ...locator, ...override } }))
        .rejects.toMatchObject({ code: 'demo.resource-not-found' });
    }
    // The demo never writes: every write command refuses once its locator is validated.
    // A result the desktop would not take again is refused with the code the desktop uses.
    const notResubmittable = { code: 'delivery.not_resubmittable', params: {} };
    const saveRequest: SaveLocalDeliveryRequest = { ...request, draft: { conclusion: 'pass' } };
    await expect(api.saveLocalDelivery(saveRequest)).rejects.toEqual(unavailable);
    await expect(api.confirmLocalDeliveryDefects(request)).rejects.toEqual(unavailable);
    await expect(api.revokeLocalDeliveryDefects(request)).rejects.toEqual(unavailable);
    await expect(api.submitLocalDelivery(request)).rejects.toEqual(notResubmittable);
    await expect(api.submitLocalDelivery({ ...request, locator: { ...locator, remoteTaskId: 'demo-classify' } })).rejects.toEqual(unavailable);
    for (const override of [
      { workspaceId: 'other' }, { bindingGeneration: 1 }, { runtimeId: 'retired-runtime' }, { registrationId: 'retired-registration' },
    ]) {
      const foreign = { ...request, locator: { ...locator, ...override } };
      await expect(api.saveLocalDelivery({ ...saveRequest, ...foreign })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
      await expect(api.confirmLocalDeliveryDefects(foreign)).rejects.toMatchObject({ code: 'demo.resource-not-found' });
      await expect(api.revokeLocalDeliveryDefects(foreign)).rejects.toMatchObject({ code: 'demo.resource-not-found' });
      await expect(api.submitLocalDelivery(foreign)).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    }
  });
  it('serves the executed task delivery from its conversation: local copies until it is accepted, then remote links only', async () => {
    const api = createDemoApi();
    const run = { projectId: 'default', taskId: 'demo-delivery', taskUuid: 'demo-delivery', runId: 'run-052' };
    await expect(api.getLocalDeliveryState({ ...run, taskId: 'mock-task' })).resolves.toBeNull();
    const locator = {
      workspaceId: 'demo-team', bindingGeneration: 0, runtimeId: 'demo-runtime', registrationId: 'demo-registration', remoteTaskId: 'demo-delivery',
    };
    const request = { locator, revision: 2 };
    // The draft is written and waits for the user; nothing is on Multica yet.
    expect(await api.getLocalDeliveryState(run)).toEqual({ locator, delivery: {
      revision: 2, conclusion: 'pass', missingResult: false, confirmed: false, resubmittable: true, submission: { state: 'none' },
    } });
    const link = (name: string) => `https://m.example/demo-team/tasks/demo-delivery/files/${name}`;
    const waiting = await api.reviewLocalDelivery(request);
    expect(waiting).toMatchObject({ writable: true, resubmittable: true });
    expect(waiting.attachments.map((file) => [file.field, file.independent, file.markdownUrl])).toEqual([
      ['report', false, null], ['evidence', false, null], ['ticket-samples.zip', true, null],
    ]);
    // The samples are listed on their own: no field carries them.
    expect(waiting.fields.map((field) => field.key)).toEqual(['summary', 'matched_store_count', 'report', 'evidence']);
    const report = await api.readLocalDeliveryFile({ ...request, field: 'report' });
    expect(report).toMatchObject({ title: 'settlement-summary.md', kind: 'remote-delivery-file', metadata: { encoding: 'text', mimeType: 'text/markdown' } });
    expect(report.content).toMatch(/^# (门店结算汇总|Store settlement summary)/);
    expect(await api.readLocalDeliveryFile({ ...request, field: 'evidence' })).toMatchObject({
      title: 'refund-chart.png', kind: 'remote-delivery-file', metadata: { encoding: 'binary', mimeType: 'image/png' },
    });
    expect(await api.readLocalDeliveryFile({ ...request, field: 'ticket-samples.zip' })).toMatchObject({
      title: 'ticket-samples.zip', kind: 'remote-delivery-file', content: '', metadata: { encoding: 'binary', mimeType: 'application/zip' },
    });
    await expect(api.readLocalDeliveryFile({ ...request, field: 'samples' })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    await expect(api.readLocalDeliveryFile({ ...request, field: 'unknown' })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    await expect(api.readLocalDeliveryFile({ ...request, locator: { ...locator, workspaceId: 'other' }, field: 'report' }))
      .rejects.toMatchObject({ code: 'demo.resource-not-found' });
    expect(await api.pickSaveDestination('settlement-summary.md')).toBe('Downloads/settlement-summary.md');
    await expect(api.exportLocalDeliveryFile({ ...request, field: 'report', destination: 'Downloads/settlement-summary.md' })).resolves.toBeUndefined();

    // Submitting recycles the local copies: the sheet rereads the replaced draft and finds it accepted.
    await expect(api.submitLocalDelivery(request)).rejects.toEqual({ code: 'delivery.conflict', params: {} });
    const accepted = await api.reviewLocalDelivery(request);
    expect(accepted).toMatchObject({ writable: false, resubmittable: false, submission: { state: 'accepted' } });
    expect(accepted.attachments.map((file) => file.markdownUrl)).toEqual([link('settlement-summary.md'), link('refund-chart.png'), link('ticket-samples.zip')]);
    // An accepted result is not taken again.
    await expect(api.submitLocalDelivery(request)).rejects.toEqual({ code: 'delivery.not_resubmittable', params: {} });
    await expect(api.readLocalDeliveryFile({ ...request, field: 'report' })).rejects.toMatchObject({ code: 'delivery.not_found' });
    await expect(api.exportLocalDeliveryFile({ ...request, field: 'report', destination: 'D:/out/report.md' })).rejects.toMatchObject({ code: 'delivery.not_found' });
    expect((await api.getLocalDeliveryState(run))!.delivery).toMatchObject({ resubmittable: false, submission: { state: 'accepted' } });
    // A fresh demo starts over.
    expect((await createDemoApi().reviewLocalDelivery(request)).submission.state).toBe('none');
  });
  it('keeps browser local pending and delivery reads explicitly unavailable', async () => {
    const unavailable = { code: 'multica.node-delivery-unavailable', params: {} };
    const request = {
      locator: { workspaceId: 'ws', bindingGeneration: 0, runtimeId: 'rt', registrationId: 'reg', remoteTaskId: 'task' },
      revision: 2,
    };
    await expect(browserApi.listLocalPendingSubmissions({
      workspaceId: 'ws', bindingGeneration: 0, category: 'verify', cursor: null,
    })).rejects.toEqual(unavailable);
    await expect(browserApi.recordLocalManualCheck({ ...request, note: 'Handled manually' })).rejects.toEqual(unavailable);
    await expect(browserApi.reviewLocalDelivery(request)).rejects.toEqual(unavailable);
    await expect(browserApi.saveLocalDelivery({ ...request, draft: { conclusion: 'pass' } })).rejects.toEqual(unavailable);
    await expect(browserApi.confirmLocalDeliveryDefects(request)).rejects.toEqual(unavailable);
    await expect(browserApi.revokeLocalDeliveryDefects(request)).rejects.toEqual(unavailable);
    await expect(browserApi.submitLocalDelivery(request)).rejects.toEqual(unavailable);
    await expect(browserApi.readLocalDeliveryFile({ ...request, field: 'report' })).rejects.toEqual(unavailable);
    await expect(browserApi.exportLocalDeliveryFile({ ...request, field: 'report', destination: 'D:/out/report.md' })).rejects.toEqual(unavailable);
    await expect(browserApi.pickSaveDestination('report.md')).resolves.toBeNull();
    await expect(browserApi.startRemoteQueuedTask({
      locator: { workspaceId: 'ws', bindingGeneration: 0, runtimeId: 'rt', registrationId: 'reg', remoteTaskId: 'task' },
      sourceContent: 'prompt', input: { projectId: 'project', runMode: 'direct', content: 'revised prompt' },
    })).rejects.toEqual({ code: 'multica.node-delivery-unavailable', params: {} });
  });
  it('reads fake source control and run files while rejecting arbitrary paths and writes', async () => {
    const api = createDemoApi();
    expect(await api.getGitCapability('default')).toMatchObject({ status: 'ready' });
    expect((await api.getSourceControlSnapshot('default', '/default')).status.staged.length).toBeGreaterThan(0);
    const locator = { projectId: 'default', taskId: 'demo-review', runId: 'run-052', roundId: 'round-002', nodeId: 'dev-test', attemptId: 'attempt-001' };
    const root = await api.listConversationDirectory(locator);
    const files = await api.listConversationDirectory({ ...locator, relativePath: root[0].relativePath });
    expect(await api.readConversationDirectoryFile({ ...locator, relativePath: files[0].relativePath })).toMatchObject({ kind: 'text', editable: false });
    await expect(api.readConversationDirectoryFile({ ...locator, relativePath: '../../secret' })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    await expect(api.listConversationDirectory({ ...locator, runId: 'other' })).rejects.toMatchObject({ code: 'demo.resource-not-found' });
    const fetchSpy = vi.spyOn(globalThis, 'fetch').mockRejectedValue(new Error('unexpected demo network request'));
    try {
      const { workspaces, bindingGeneration } = await api.getMulticaSettings();
      const workspaceId = workspaces[0].id;
      const completed = (await api.getRemoteExecutionHistory(workspaceId)).tasks.find(task => task.status === 'completed')!;
      const forbidden = { code: 'demo.operation-unavailable' };
      await expect(api.removeRemoteCompletedTask(completed.id, workspaceId, bindingGeneration, { projectId: completed.projectId!, taskId: completed.localTaskId!, runId: completed.runId! }, 'demo')).rejects.toMatchObject(forbidden);
      expect(fetchSpy).not.toHaveBeenCalled();
    } finally {
      fetchSpy.mockRestore();
    }
    for (const method of ['createScheduledTask', 'updateScheduledTask', 'deleteScheduledTask', 'setScheduledTaskEnabled', 'runScheduledTaskNow', 'disconnectMultica', 'setActiveMulticaWorkspace', 'executeGitMutation', 'startGitOperation', 'openConversationDirectoryPathInFileManager'] as const) {
      await expect(Reflect.apply(api[method], api, [])).rejects.toMatchObject({ code: 'demo.operation-unavailable' });
    }
  });
});
